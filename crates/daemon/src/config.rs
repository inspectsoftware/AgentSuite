//! `config.toml`: written from a commented template on first start, read on every start.

use std::path::Path;

use agentsuite_core::paths;
use serde::{Deserialize, Serialize};

/// Daemon settings. Missing keys take the defaults below; unknown keys are warned about.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub server: Server,
    pub embedding: Embedding,
    pub limits: Limits,
    pub maintenance: Maintenance,
    pub sync: SyncRepo,
    pub watcher: Watcher,
    pub envs: agentsuite_brain::EnvsConfig,
    pub plugins: agentsuite_plugins::Config,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Server {
    pub bind: String,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Embedding {
    pub model: String,
    pub idle_unload_secs: u64,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Limits {
    pub writes_per_minute: u32,
    pub forgets_per_session: u32,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Maintenance {
    pub snapshot_keep_days: u32,
    pub soft_delete_days: u32,
    pub session_idle_minutes: u32,
}

/// `[sync]`: the private git repo `agentsuited sync` moves the brain through ("" = none yet).
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncRepo {
    pub repo: String,
}

/// `[watcher]`: folders watched besides the workspaces and the notes.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Watcher {
    pub folders: Vec<String>,
}

impl Default for Server {
    fn default() -> Self {
        Self { bind: "127.0.0.1:7878".into() }
    }
}

// Brain defaults are the single source; the sections below only regroup them.
impl Default for Embedding {
    fn default() -> Self {
        let b = agentsuite_brain::Config::default();
        Self { model: b.embedding_model, idle_unload_secs: b.embed_idle_unload_secs }
    }
}

impl Default for Limits {
    fn default() -> Self {
        let b = agentsuite_brain::Config::default();
        Self { writes_per_minute: b.writes_per_minute, forgets_per_session: b.forgets_per_session }
    }
}

impl Default for Maintenance {
    fn default() -> Self {
        let b = agentsuite_brain::Config::default();
        Self {
            snapshot_keep_days: b.snapshot_keep_days,
            soft_delete_days: b.soft_delete_days,
            session_idle_minutes: b.session_idle_minutes,
        }
    }
}

const TEMPLATE: &str = r#"# AgentSuite daemon settings (agentsuited reads this at start).
# Delete this file to get the defaults back.

[server]
# Where agentsuited listens. Keep it on loopback: /mcp also needs the bearer token in daemon.token.
bind = "127.0.0.1:7878"

[embedding]
# "bge-small-en-v1.5" (local model, downloaded once into models/), "hash" (offline, no download)
# or "none" (keyword search only).
model = "bge-small-en-v1.5"
# Unload the model after this many seconds unused, to keep idle RAM low.
idle_unload_secs = 600

[limits]
# Write calls one agent may make per rolling minute.
writes_per_minute = 60
# Items one agent may forget per rolling hour; beyond it a forget waits for your approval.
forgets_per_session = 5

[maintenance]
# Days to keep snapshots of brain.db (daily ones and the pre-import ones).
snapshot_keep_days = 30
# Days before forgotten items are purged for good.
soft_delete_days = 30
# Open sessions idle this many minutes are closed with a digest (1 or more).
session_idle_minutes = 120

[watcher]
# Folders to watch besides the project workspaces (always watched). New and changed files there
# show up in the next agent's briefing under Inbox. Absolute paths, e.g.
# folders = ['C:\Users\you\Downloads']
folders = []

[envs]
# Where env_create builds environments: "auto" (Docker or Podman when one answers, else venvs),
# "container" (Docker or Podman only) or "venv" (uv or python -m venv: not sandboxed).
runtime = "auto"
# What one container job may use (venvs cannot be limited).
cpus = 2.0
memory_mb = 2048
# Longest a job may run, in seconds; env_exec's timeout_secs may only lower it.
timeout_secs = 300
# OS keychain service the env secrets are kept under (Settings > Secrets).
keyring_service = "agentsuite"

[plugins]
# How plugins_create builds plugins: "auto" (in Docker or Podman when one answers, else with the
# toolchains below or on PATH), "container" or "local".
build = "auto"
# A folder of local toolchains (python/ from pip --target, node/ from npm install, cargo/ as
# CARGO_HOME); "" = PATH only. See docs/PLUGINS.md.
toolchains = ""

# [sync]
# Private git repo that `agentsuited sync` moves the brain through between devices.
# `agentsuited sync --repo URL` adds this section for you.
# repo = "https://github.com/YOU/AgentSuite-brain"
"#;

impl Config {
    /// Reads `config.toml` under `home`, writing the commented template first if it is missing.
    /// Unknown keys are logged and ignored; invalid TOML or wrong types are an error naming the
    /// file, the line and the problem.
    pub fn load(home: &Path) -> Result<Config, String> {
        let path = paths::config(home);
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                std::fs::write(&path, TEMPLATE).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
                tracing::info!("wrote default {}", path.display());
                TEMPLATE.to_string()
            }
            Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
        };
        let invalid = |e: toml::de::Error| {
            format!("invalid {}: {e}\nfix: correct that line, or delete the file to get the defaults back", path.display())
        };
        let table: toml::Table = toml::from_str(&text).map_err(invalid)?;
        let known = toml::Table::try_from(Config::default()).expect("defaults serialize");
        for key in unknown_keys(&table, &known, "") {
            tracing::warn!("{}: unknown key '{key}' ignored", path.display());
        }
        let cfg: Config = toml::from_str(&text).map_err(invalid)?;
        cfg.check().map_err(|e| format!("invalid {}: {e}", path.display()))?;
        Ok(cfg)
    }

    /// Values TOML types cannot rule out, each refused with the line that fixes it.
    fn check(&self) -> Result<(), String> {
        if self.maintenance.session_idle_minutes == 0 {
            return Err("[maintenance] session_idle_minutes = 0 would close every session at once\nfix: session_idle_minutes = 120 (any value from 1)".into());
        }
        if agentsuite_plugins::Mode::parse(&self.plugins.build).is_none() {
            return Err(format!("[plugins] build = \"{}\" is not auto, container or local\nfix: build = \"auto\"", self.plugins.build));
        }
        let e = &self.envs;
        if !["auto", "container", "venv"].contains(&e.runtime.as_str()) {
            return Err(format!("[envs] runtime = \"{}\" is not auto, container or venv\nfix: runtime = \"auto\"", e.runtime));
        }
        if !(e.cpus > 0.0 && e.memory_mb >= 64 && e.timeout_secs >= 1 && !e.keyring_service.trim().is_empty()) {
            return Err("[envs] needs cpus above 0, memory_mb of 64 or more, timeout_secs of 1 or more and a keyring_service\nfix: cpus = 2.0, memory_mb = 2048, timeout_secs = 300, keyring_service = \"agentsuite\"".into());
        }
        Ok(())
    }

    pub fn brain(&self) -> agentsuite_brain::Config {
        agentsuite_brain::Config {
            embedding_model: self.embedding.model.clone(),
            embed_idle_unload_secs: self.embedding.idle_unload_secs,
            writes_per_minute: self.limits.writes_per_minute,
            forgets_per_session: self.limits.forgets_per_session,
            snapshot_keep_days: self.maintenance.snapshot_keep_days,
            soft_delete_days: self.maintenance.soft_delete_days,
            session_idle_minutes: self.maintenance.session_idle_minutes,
            envs: self.envs.clone(),
        }
    }
}

/// Checks `text` before it replaces `config.toml`: TOML syntax (the error names line and
/// column), value types, and the embedding model, so a saved config never stops the daemon
/// from starting.
pub fn validate(text: &str) -> Result<(), String> {
    let cfg: Config = toml::from_str(text).map_err(|e| e.to_string())?;
    cfg.check()?;
    // Embedder::new in agentsuite-brain accepts these.
    let models = ["bge-small-en-v1.5", "hash", "none"];
    if !models.contains(&cfg.embedding.model.as_str()) {
        return Err(format!("[embedding] model = \"{}\" is not one of: {}", cfg.embedding.model, models.join(", ")));
    }
    // A relative folder would be watched relative to wherever the daemon happens to start.
    if let Some(f) = cfg.watcher.folders.iter().find(|f| !Path::new(f).is_absolute()) {
        return Err(format!("[watcher] folders: '{f}' is not an absolute path; use one like 'C:\\Users\\you\\Downloads' or '/home/you/Downloads'"));
    }
    Ok(())
}

/// Every setting `text` gives as JSON, defaults filled in; `None` when it does not parse.
pub fn values(text: &str) -> Option<serde_json::Value> {
    toml::from_str::<Config>(text).ok().and_then(|c| serde_json::to_value(c).ok())
}

/// Appends `[sync] repo = "<repo>"` to `config.toml` when the file has no `[sync]` table yet,
/// leaving everything else (comments included) as it was. Returns whether it wrote.
pub fn save_sync_repo(home: &Path, repo: &str) -> Result<bool, String> {
    let path = paths::config(home);
    let text = std::fs::read_to_string(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let table: toml::Table = toml::from_str(&text).map_err(|e| format!("invalid {}: {e}", path.display()))?;
    if table.contains_key("sync") {
        return Ok(false);
    }
    let sep = if text.is_empty() || text.ends_with('\n') { "" } else { "\n" };
    let text = format!("{text}{sep}\n[sync]\nrepo = {}\n", toml::Value::from(repo));
    std::fs::write(&path, text).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok(true)
}

/// Dotted paths of keys in `t` that `known` (the serialized defaults) does not have.
fn unknown_keys(t: &toml::Table, known: &toml::Table, prefix: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (k, v) in t {
        let path = format!("{prefix}{k}");
        match (v, known.get(k)) {
            (_, None) => out.push(path),
            (toml::Value::Table(sub), Some(toml::Value::Table(ksub))) => out.extend(unknown_keys(sub, ksub, &format!("{path}."))),
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_matches_defaults_and_unknown_keys_are_found() {
        assert_eq!(toml::from_str::<Config>(TEMPLATE).unwrap(), Config::default());
        let known = toml::Table::try_from(Config::default()).unwrap();
        assert!(unknown_keys(&toml::from_str(TEMPLATE).unwrap(), &known, "").is_empty());
        let t: toml::Table = toml::from_str("top = 1\n[server]\nbind = \"x\"\nport = 2\n[extra]\na = 1").unwrap();
        let mut found = unknown_keys(&t, &known, "");
        found.sort();
        assert_eq!(found, ["extra", "server.port", "top"]);
    }

    #[test]
    fn load_writes_template_then_reports_bad_toml() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::load(dir.path()).unwrap();
        assert_eq!(cfg, Config::default());
        assert!(std::fs::read_to_string(paths::config(dir.path())).unwrap().starts_with("# AgentSuite"));

        std::fs::write(paths::config(dir.path()), "[limits]\nwrites_per_minute = 5\n").unwrap();
        let cfg = Config::load(dir.path()).unwrap();
        assert_eq!((cfg.limits.writes_per_minute, cfg.server.bind.as_str()), (5, "127.0.0.1:7878"));

        std::fs::write(paths::config(dir.path()), "[server\nbind = 1").unwrap();
        let e = Config::load(dir.path()).unwrap_err();
        assert!(e.contains("config.toml") && e.contains("line 1") && e.contains("fix:"), "{e}");
        std::fs::write(paths::config(dir.path()), "[server]\nbind = 7878").unwrap();
        let e = Config::load(dir.path()).unwrap_err();
        assert!(e.contains("bind"), "{e}");
        std::fs::write(paths::config(dir.path()), "[maintenance]\nsession_idle_minutes = 0").unwrap();
        let e = Config::load(dir.path()).unwrap_err();
        assert!(e.contains("session_idle_minutes = 0") && e.contains("fix:"), "{e}");
        assert!(validate("[maintenance]\nsession_idle_minutes = 0").is_err() && validate("[maintenance]\nsession_idle_minutes = 1").is_ok());
    }

    #[test]
    fn sync_repo_is_appended_once_keeping_comments() {
        let dir = tempfile::tempdir().unwrap();
        Config::load(dir.path()).unwrap();
        let repo = r"C:\Users\me\brain.git";
        assert!(save_sync_repo(dir.path(), repo).unwrap());
        let text = std::fs::read_to_string(paths::config(dir.path())).unwrap();
        assert!(text.starts_with(TEMPLATE), "{text}");
        assert_eq!(Config::load(dir.path()).unwrap().sync.repo, repo);
        assert!(!save_sync_repo(dir.path(), "https://example.com/other.git").unwrap(), "an existing [sync] is left alone");
        assert_eq!(Config::load(dir.path()).unwrap().sync.repo, repo);

        // No trailing newline; a hand-written [sync] without a repo also counts as present.
        std::fs::write(paths::config(dir.path()), "# mine\n[server]\nbind = \"127.0.0.1:1\"").unwrap();
        assert!(save_sync_repo(dir.path(), "https://github.com/me/brain").unwrap());
        let cfg = Config::load(dir.path()).unwrap();
        assert_eq!((cfg.sync.repo.as_str(), cfg.server.bind.as_str()), ("https://github.com/me/brain", "127.0.0.1:1"));
        assert!(std::fs::read_to_string(paths::config(dir.path())).unwrap().starts_with("# mine\n"));
        std::fs::write(paths::config(dir.path()), "[sync]\n").unwrap();
        assert!(!save_sync_repo(dir.path(), "x").unwrap());
    }
}
