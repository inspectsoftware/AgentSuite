//! Start the daemon at sign-in, the way each OS does it:
//! - Windows: `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, value `Atoma`.
//! - macOS: a LaunchAgent, `~/Library/LaunchAgents/com.inspectsoftware.atoma.plist`.
//! - Linux: an XDG autostart entry, `~/.config/autostart/atoma.desktop`.
//!
//! Each runs `"<this exe>" --start-daemon` (an AppImage runs itself, not its mount).

use std::path::Path;
#[cfg(not(windows))]
use std::path::PathBuf;

use crate::daemon::Failure;

#[cfg(windows)]
const VALUE: &str = "Atoma";

/// The Run key, or `ATOMA_RUN_KEY` (another HKCU subkey) so tests never touch the real one.
#[cfg(windows)]
fn key() -> String {
    std::env::var("ATOMA_RUN_KEY").ok().filter(|k| !k.is_empty()).unwrap_or_else(|| r"Software\Microsoft\Windows\CurrentVersion\Run".to_owned())
}

/// What Windows runs at sign-in.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn command_line(exe: &Path) -> String {
    format!("\"{}\" --start-daemon", exe.display())
}

/// The macOS LaunchAgent for `exe`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn launch_agent(exe: &Path) -> String {
    let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>com.inspectsoftware.atoma</string>
  <key>ProgramArguments</key>
  <array><string>{}</string><string>--start-daemon</string></array>
  <key>RunAtLoad</key><true/>
  <key>ProcessType</key><string>Background</string>
</dict>
</plist>
"#,
        esc(&exe.display().to_string())
    )
}

/// The XDG autostart entry for `exe` (Exec quoting as the Desktop Entry spec has it).
#[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
pub fn desktop_entry(exe: &Path) -> String {
    let mut q = String::new();
    for c in exe.display().to_string().chars() {
        if matches!(c, '"' | '`' | '$' | '\\') {
            q.push('\\');
        }
        q.push(c);
    }
    format!("[Desktop Entry]\nType=Application\nName=Atoma daemon\nComment=Starts the Atoma brain at sign-in\nExec=\"{q}\" --start-daemon\nTerminal=false\nNoDisplay=true\nX-GNOME-Autostart-enabled=true\n")
}

#[cfg(windows)]
fn fail(e: std::io::Error) -> Failure {
    Failure::new(format!("cannot change HKCU\\{}: {e}", key()), "check that your account may edit its own registry settings")
}

#[cfg(windows)]
pub fn get() -> Result<bool, Failure> {
    match winreg::HKCU.open_subkey(key()) {
        Ok(k) => Ok(k.get_value::<String, _>(VALUE).is_ok()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(fail(e)),
    }
}

#[cfg(windows)]
pub fn set(on: bool) -> Result<(), Failure> {
    let (k, _) = winreg::HKCU.create_subkey(key()).map_err(fail)?;
    if on {
        let exe = std::env::current_exe().map_err(fail)?;
        return k.set_value(VALUE, &command_line(&exe)).map_err(fail);
    }
    match k.delete_value(VALUE) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(fail(e)),
        _ => Ok(()),
    }
}

/// The entry's file: in `ATOMA_AUTOSTART_DIR` (tests), else where this OS looks.
#[cfg(not(windows))]
fn entry_file() -> Result<PathBuf, Failure> {
    let name = if cfg!(target_os = "macos") { "com.inspectsoftware.atoma.plist" } else { "atoma.desktop" };
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    let dir = var("ATOMA_AUTOSTART_DIR")
        .or_else(|| if cfg!(target_os = "macos") { var("HOME").map(|h| h.join("Library/LaunchAgents")) } else { var("XDG_CONFIG_HOME").or_else(|| var("HOME").map(|h| h.join(".config"))).map(|c| c.join("autostart")) })
        .ok_or_else(|| Failure::new("HOME is not set", "start Atoma from your desktop session"))?;
    Ok(dir.join(name))
}

#[cfg(not(windows))]
pub fn get() -> Result<bool, Failure> {
    Ok(entry_file()?.is_file())
}

#[cfg(not(windows))]
pub fn set(on: bool) -> Result<(), Failure> {
    let file = entry_file()?;
    let fail = |e: std::io::Error| Failure::new(format!("cannot change {}: {e}", file.display()), "check that you may write that folder");
    if !on {
        return match std::fs::remove_file(&file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(fail(e)),
            _ => Ok(()),
        };
    }
    // An AppImage runs from a temporary mount: the entry must start the AppImage file itself.
    let exe = std::env::var_os("APPIMAGE").filter(|a| !a.is_empty()).map(PathBuf::from).map_or_else(std::env::current_exe, Ok).map_err(fail)?;
    let text = if cfg!(target_os = "macos") { launch_agent(&exe) } else { desktop_entry(&exe) };
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(fail)?;
    }
    std::fs::write(&file, text).map_err(fail)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_line_quotes_the_exe() {
        let exe = Path::new(r"C:\Users\A B\AppData\Local\Programs\Atoma\Atoma.exe");
        assert_eq!(command_line(exe), r#""C:\Users\A B\AppData\Local\Programs\Atoma\Atoma.exe" --start-daemon"#);
    }

    #[test]
    fn entries_quote_the_exe_for_their_os() {
        let plist = launch_agent(Path::new("/Applications/A & B.app/Contents/MacOS/Atoma"));
        assert!(plist.contains("<string>/Applications/A &amp; B.app/Contents/MacOS/Atoma</string><string>--start-daemon</string>"), "{plist}");
        assert!(plist.contains("<key>RunAtLoad</key><true/>"));
        let entry = desktop_entry(Path::new("/home/me/Apps/Atoma \"x\" $1.AppImage"));
        assert!(entry.contains(r#"Exec="/home/me/Apps/Atoma \"x\" \$1.AppImage" --start-daemon"#), "{entry}");
        assert!(entry.starts_with("[Desktop Entry]\nType=Application\n"));
    }

    /// Round trip in a throwaway HKCU key (never the real Run key).
    #[cfg(windows)]
    #[test]
    fn set_get_round_trip() {
        let test_key = format!(r"Software\AtomaTest-{}", std::process::id());
        // SAFETY: the only test that reads or writes this variable.
        unsafe { std::env::set_var("ATOMA_RUN_KEY", &test_key) };
        assert!(!get().unwrap());
        set(true).unwrap();
        assert!(get().unwrap());
        let value: String = winreg::HKCU.open_subkey(&test_key).unwrap().get_value(VALUE).unwrap();
        assert!(value.ends_with("\" --start-daemon"), "{value}");
        set(false).unwrap();
        set(false).unwrap();
        assert!(!get().unwrap());
        winreg::HKCU.delete_subkey_all(&test_key).unwrap();
    }

    /// Round trip in a temp folder (never the real autostart folder).
    #[cfg(not(windows))]
    #[test]
    fn set_get_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        // SAFETY: the only test that reads or writes this variable.
        unsafe { std::env::set_var("ATOMA_AUTOSTART_DIR", dir.path()) };
        assert!(!get().unwrap());
        set(true).unwrap();
        assert!(get().unwrap());
        let text = std::fs::read_to_string(entry_file().unwrap()).unwrap();
        assert!(text.contains("--start-daemon"), "{text}");
        set(false).unwrap();
        set(false).unwrap();
        assert!(!get().unwrap());
    }
}
