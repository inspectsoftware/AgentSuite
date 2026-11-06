//! Where the brain lives on disk. `ATOMA_HOME` overrides everything (tests, portable installs).

use std::path::{Path, PathBuf};

/// `%APPDATA%\Atoma` on Windows, `~/.atoma` elsewhere, or `$ATOMA_HOME`.
pub fn home() -> PathBuf {
    if let Some(h) = std::env::var_os("ATOMA_HOME").filter(|h| !h.is_empty()) {
        return PathBuf::from(h);
    }
    if cfg!(windows)
        && let Some(d) = dirs::config_dir()
    {
        return d.join("Atoma");
    }
    dirs::home_dir().unwrap_or_else(|| PathBuf::from(".")).join(".atoma")
}

pub fn config(home: &Path) -> PathBuf {
    home.join("config.toml")
}

pub fn db(home: &Path) -> PathBuf {
    home.join("brain.db")
}

pub fn audit_log(home: &Path) -> PathBuf {
    home.join("audit.log")
}

/// Bearer token the daemon requires on `/mcp`; the stdio shim reads it from here.
pub fn token(home: &Path) -> PathBuf {
    home.join("daemon.token")
}

/// `host:port` of the running daemon, written after it binds and removed on clean exit.
pub fn daemon_addr(home: &Path) -> PathBuf {
    home.join("daemon.addr")
}

/// Locked (OS file lock) by the running daemon for its lifetime, so one daemon serves a home;
/// `atomad import` takes it too, so it never swaps `brain.db` under a running daemon.
pub fn lock(home: &Path) -> PathBuf {
    home.join("daemon.lock")
}

/// Local clone of the brain data repo that `atomad sync` commits exports to.
pub fn sync(home: &Path) -> PathBuf {
    home.join("sync")
}

/// Repo, content hash and last event id of the last successful sync. Kept outside `brain.db`,
/// so a sync that only pushes never writes the database of a running daemon.
pub fn sync_state(home: &Path) -> PathBuf {
    home.join("sync-state.json")
}

pub fn snapshots(home: &Path) -> PathBuf {
    home.join("snapshots")
}

pub fn models(home: &Path) -> PathBuf {
    home.join("models")
}

pub fn logs(home: &Path) -> PathBuf {
    home.join("logs")
}

/// Project workspaces for `files_*`: `workspaces/<project-slug>/`.
pub fn workspaces(home: &Path) -> PathBuf {
    home.join("workspaces")
}

/// The Markdown mirror of memories and entities (an Obsidian vault): `notes/`.
pub fn notes(home: &Path) -> PathBuf {
    home.join("notes")
}

/// Remote mode's self-signed certificate and key (`cert.pem`, `key.pem`): `tls/`.
pub fn tls(home: &Path) -> PathBuf {
    home.join("tls")
}

/// The human's own home folder (where a terminal command runs by default).
pub fn user_home() -> Option<PathBuf> {
    dirs::home_dir()
}
