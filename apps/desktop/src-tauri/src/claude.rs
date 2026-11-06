//! Registering `atoma-mcp` with Claude Desktop (its JSON config files) and Claude Code (its CLI).

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde::Serialize;
use serde_json::{Value, json};

use crate::daemon::{Failure, find_bin, no_window};

const NAME: &str = "atoma";

/// Full path of the stdio shim the clients start: next to this app, else on `PATH`.
pub fn shim() -> Result<PathBuf, Failure> {
    find_bin("atoma-mcp").ok_or_else(|| Failure::new("atoma-mcp was not found next to Atoma or on PATH", "reinstall Atoma"))
}

#[derive(Debug, Default, Serialize)]
pub struct DesktopStatus {
    /// A Claude Desktop config folder exists.
    installed: bool,
    /// Config files that register `atoma`.
    connected: Vec<String>,
}

/// The `claude_desktop_config.json` files to manage: `%APPDATA%\Claude`'s and each Microsoft Store
/// (MSIX) install's copy. `ATOMA_CLAUDE_DESKTOP_CONFIG` replaces them with one file (tests).
fn desktop_files() -> Vec<PathBuf> {
    if let Some(file) = std::env::var_os("ATOMA_CLAUDE_DESKTOP_CONFIG").filter(|f| !f.is_empty()) {
        return vec![file.into()];
    }
    let mut files = Vec::new();
    // macOS, and the Linux builds of Claude Desktop (~/.config/Claude).
    if !cfg!(windows)
        && let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty())
    {
        let dir = if cfg!(target_os = "macos") { "Library/Application Support/Claude" } else { ".config/Claude" };
        files.push(Path::new(&home).join(dir).join("claude_desktop_config.json"));
    }
    if let Some(roaming) = std::env::var_os("APPDATA").filter(|_| cfg!(windows)) {
        files.push(Path::new(&roaming).join(r"Claude\claude_desktop_config.json"));
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA")
        && let Ok(packages) = std::fs::read_dir(Path::new(&local).join("Packages"))
    {
        for p in packages.flatten().filter(|p| p.file_name().to_string_lossy().starts_with("Claude_")) {
            files.push(p.path().join(r"LocalCache\Roaming\Claude\claude_desktop_config.json"));
        }
    }
    files
}

fn read(file: &Path) -> Result<String, Failure> {
    match std::fs::read_to_string(file) {
        Ok(text) => Ok(text.trim_start_matches('\u{feff}').to_owned()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(Failure::new(format!("cannot read {}: {e}", file.display()), "close programs that lock it, then try again")),
    }
}

pub fn desktop_status() -> DesktopStatus {
    let files = desktop_files();
    let has = |f: &Path| read(f).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).is_some_and(|v| v["mcpServers"].get(NAME).is_some());
    DesktopStatus {
        installed: files.iter().any(|f| f.parent().is_some_and(Path::is_dir)),
        connected: files.iter().filter(|f| has(f)).map(|f| f.display().to_string()).collect(),
    }
}

/// Adds `atoma` (the shim's full path) to every config file, backing each up first.
pub fn desktop_connect() -> Result<String, Failure> {
    let command = shim()?.display().to_string();
    let files = desktop_files();
    let mut changed = 0;
    for file in &files {
        let text = read(file)?;
        let next = with_server(&text, &command).map_err(|e| invalid(file, &e))?;
        if let Some(next) = next {
            write_backed_up(file, &next)?;
            changed += 1;
        }
    }
    Ok(match changed {
        0 => "Claude Desktop already has Atoma".to_owned(),
        _ => "Added Atoma to Claude Desktop. Restart Claude Desktop to load it.".to_owned(),
    })
}

/// Removes `atoma` from every config file that has it, backing each up first.
pub fn desktop_disconnect() -> Result<String, Failure> {
    desktop_remove(None)?;
    Ok("Removed Atoma from Claude Desktop. Restart Claude Desktop to apply it.".to_owned())
}

/// The uninstaller's [`desktop_disconnect`]: only entries that run this install's shim, so
/// another copy's stays. Nothing to remove is not an error.
pub fn desktop_disconnect_own() -> Result<String, Failure> {
    Ok(match desktop_remove(Some(&own_shim()?))? {
        0 => "Claude Desktop does not run this Atoma: nothing to remove".to_owned(),
        _ => "Removed Atoma from Claude Desktop.".to_owned(),
    })
}

/// Removes `atoma` (only where it runs `only`, if given) from every config file, backing
/// each up first. Returns how many files changed.
fn desktop_remove(only: Option<&str>) -> Result<usize, Failure> {
    let mut changed = 0;
    for file in desktop_files() {
        let text = read(&file)?;
        if let Some(next) = without_server(&text, only).map_err(|e| invalid(&file, &e))? {
            write_backed_up(&file, &next)?;
            changed += 1;
        }
    }
    Ok(changed)
}

/// The shim beside this app, as Setup registered it, whether or not the file is still there.
fn own_shim() -> Result<String, Failure> {
    let exe = std::env::current_exe().map_err(|e| Failure::new(format!("cannot find Atoma.exe: {e}"), "run it from the install folder"))?;
    Ok(exe.with_file_name(format!("atoma-mcp{}", std::env::consts::EXE_SUFFIX)).display().to_string())
}

fn invalid(file: &Path, why: &str) -> Failure {
    Failure::new(format!("{} is not a valid Claude Desktop config: {why}", file.display()), "fix the file (or move it away), then try again")
}

/// `text` (a Claude Desktop config, possibly empty) with `mcpServers.atoma` running
/// `command`, everything else kept as it was; `None` when it already has exactly that.
fn with_server(text: &str, command: &str) -> Result<Option<String>, String> {
    let mut cfg: Value = if text.trim().is_empty() { json!({}) } else { serde_json::from_str(text).map_err(|e| e.to_string())? };
    let servers = cfg
        .as_object_mut()
        .ok_or("the top level is not a JSON object")?
        .entry("mcpServers")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or("mcpServers is not a JSON object")?;
    let entry = json!({ "command": command });
    if servers.get(NAME) == Some(&entry) {
        return Ok(None);
    }
    servers.insert(NAME.to_owned(), entry);
    Ok(Some(pretty(&cfg)))
}

/// `text` without `mcpServers.atoma` (only when it runs `only`, if given); `None` when
/// there is nothing to remove.
fn without_server(text: &str, only: Option<&str>) -> Result<Option<String>, String> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    let mut cfg: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let Some(servers) = cfg.get_mut("mcpServers").and_then(Value::as_object_mut) else { return Ok(None) };
    let runs = |e: &Value| only.is_none_or(|cmd| e["command"].as_str().is_some_and(|c| c.eq_ignore_ascii_case(cmd)));
    if !servers.get(NAME).is_some_and(runs) {
        return Ok(None);
    }
    servers.shift_remove(NAME);
    Ok(Some(pretty(&cfg)))
}

fn pretty(cfg: &Value) -> String {
    serde_json::to_string_pretty(cfg).unwrap_or_default() + "\n"
}

/// Writes `text` (UTF-8 without a byte-order mark, which Claude Desktop cannot parse) after
/// copying the old file to `<file>.bak-<UTC time>`.
fn write_backed_up(file: &Path, text: &str) -> Result<(), Failure> {
    let fail = |e: std::io::Error| Failure::new(format!("cannot write {}: {e}", file.display()), "close Claude Desktop, then try again");
    if file.exists() {
        let stamp: String = atoma_core::now().chars().filter(char::is_ascii_digit).take(14).collect();
        std::fs::copy(file, format!("{}.bak-{stamp}", file.display())).map_err(fail)?;
    } else if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(fail)?;
    }
    std::fs::write(file, text).map_err(fail)
}

#[derive(Debug, Default, Serialize)]
pub struct CodeStatus {
    installed: bool,
    connected: bool,
}

/// `claude` on `PATH` in a form Windows can run (npm's extensionless shell script is skipped).
fn claude_bin() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let names: &[&str] = if cfg!(windows) { &["claude.exe", "claude.cmd", "claude.bat"] } else { &["claude"] };
    std::env::split_paths(&path).flat_map(|dir| names.iter().map(move |n| dir.join(n))).find(|p| p.is_file())
}

fn claude(bin: &Path, args: &[&str]) -> Result<Output, Failure> {
    no_window(Command::new(bin).args(args).stdin(Stdio::null()))
        .output()
        .map_err(|e| Failure::new(format!("cannot run {}: {e}", bin.display()), "check that Claude Code runs in a terminal (claude --version)"))
}

fn not_installed() -> Failure {
    Failure::new("Claude Code (claude) is not on PATH", "install Claude Code, then try again")
}

pub fn code_status() -> CodeStatus {
    let Some(bin) = claude_bin() else { return CodeStatus::default() };
    let connected = claude(&bin, &["mcp", "get", NAME]).is_ok_and(|o| o.status.success());
    CodeStatus { installed: true, connected }
}

/// `claude mcp add --scope user atoma -- <shim>`, replacing an older registration (whose
/// path may point at a previous install).
pub fn code_connect() -> Result<String, Failure> {
    let bin = claude_bin().ok_or_else(not_installed)?;
    let shim = shim()?.display().to_string();
    let _ = claude(&bin, &["mcp", "remove", "--scope", "user", NAME]);
    let out = claude(&bin, &["mcp", "add", "--scope", "user", NAME, "--", &shim])?;
    match out.status.success() {
        true => Ok("Registered Atoma with Claude Code (user scope).".to_owned()),
        false => Err(Failure::new(
            format!("claude mcp add failed: {}", String::from_utf8_lossy(&out.stderr).trim()),
            format!("run in a terminal: claude mcp add --scope user atoma -- \"{shim}\""),
        )),
    }
}

pub fn code_disconnect() -> Result<String, Failure> {
    let bin = claude_bin().ok_or_else(not_installed)?;
    let out = claude(&bin, &["mcp", "remove", "--scope", "user", NAME])?;
    match out.status.success() {
        true => Ok("Removed Atoma from Claude Code.".to_owned()),
        false => Err(Failure::new(
            format!("claude mcp remove failed: {}", String::from_utf8_lossy(&out.stderr).trim()),
            "run in a terminal: claude mcp remove --scope user atoma",
        )),
    }
}

/// The uninstaller's [`code_disconnect`]: only when `atoma` runs this install's shim.
/// Claude Code missing, or registered to another copy, is nothing to remove.
pub fn code_disconnect_own() -> Result<String, Failure> {
    let Some(bin) = claude_bin() else { return Ok("Claude Code is not on PATH: nothing to remove".to_owned()) };
    let shim = own_shim()?.to_lowercase();
    let get = claude(&bin, &["mcp", "get", NAME])?;
    if !get.status.success() || !String::from_utf8_lossy(&get.stdout).to_lowercase().contains(&shim) {
        return Ok("Claude Code does not run this Atoma: nothing to remove".to_owned());
    }
    code_disconnect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_keeps_other_servers_and_keys_in_order() {
        let text = r#"{"zeta":1,"mcpServers":{"other":{"command":"x"}},"alpha":true}"#;
        let merged = with_server(text, r"C:\A S\atoma-mcp.exe").unwrap().unwrap();
        let v: Value = serde_json::from_str(&merged).unwrap();
        assert_eq!(v["mcpServers"]["other"]["command"], "x");
        assert_eq!(v["mcpServers"]["atoma"]["command"], r"C:\A S\atoma-mcp.exe");
        assert!(merged.find("zeta").unwrap() < merged.find("alpha").unwrap(), "{merged}");
        assert_eq!(with_server(&merged, r"C:\A S\atoma-mcp.exe").unwrap(), None);
        assert!(with_server(&merged, "other.exe").unwrap().is_some());

        // The uninstaller removes only its own install's entry.
        assert_eq!(without_server(&merged, Some(r"D:\Other\atoma-mcp.exe")).unwrap(), None);
        assert!(without_server(&merged, Some(r"c:\a s\ATOMA-MCP.exe")).unwrap().is_some());
        let removed = without_server(&merged, None).unwrap().unwrap();
        let v: Value = serde_json::from_str(&removed).unwrap();
        assert!(v["mcpServers"].get("atoma").is_none() && v["mcpServers"].get("other").is_some());
        assert_eq!(without_server(&removed, None).unwrap(), None);
        assert_eq!(without_server("", None).unwrap(), None);
        assert_eq!(without_server("{}", Some("x")).unwrap(), None);
    }

    #[test]
    fn merge_creates_and_refuses_bad_files() {
        let created = with_server("", "s.exe").unwrap().unwrap();
        assert_eq!(serde_json::from_str::<Value>(&created).unwrap(), json!({"mcpServers": {"atoma": {"command": "s.exe"}}}));
        assert!(with_server("{oops", "s.exe").is_err());
        assert!(with_server("[]", "s.exe").unwrap_err().contains("not a JSON object"));
        assert!(with_server(r#"{"mcpServers":3}"#, "s.exe").unwrap_err().contains("mcpServers"));
    }

    #[test]
    fn files_are_backed_up_before_writing() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("Claude").join("claude_desktop_config.json");
        write_backed_up(&file, "{}\n").unwrap();
        assert_eq!(std::fs::read_dir(file.parent().unwrap()).unwrap().count(), 1, "no backup of a new file");
        write_backed_up(&file, "{\"a\":1}\n").unwrap();
        let names: Vec<String> = std::fs::read_dir(file.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        let backup = names.iter().find(|n| n.contains(".bak-")).expect("a backup");
        assert_eq!(std::fs::read_to_string(file.with_file_name(backup)).unwrap(), "{}\n");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "{\"a\":1}\n");
        // A BOM some editors add is dropped on read.
        std::fs::write(&file, "\u{feff}{}").unwrap();
        assert_eq!(read(&file).unwrap(), "{}");
    }
}
