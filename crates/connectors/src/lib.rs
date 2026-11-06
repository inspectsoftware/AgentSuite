//! Connectors: scoped bridges from the brain to this computer. Calendars (ICS), browser bookmarks
//! and history (read-only), the clipboard, the terminal and git repositories. Each is a scope the
//! human grants per agent (`connector:<name>`); the brain checks it, files the per-command
//! approvals the terminal needs and wraps what comes back as untrusted data. This crate only
//! reads and runs; it knows nothing of agents.

pub mod browser;
pub mod calendar;
pub mod clipboard;
pub mod git;
pub mod terminal;

use std::future::Future;
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};

/// Every connector, in the order the overview lists them.
pub const NAMES: [&str; 5] = ["calendar", "browser", "clipboard", "terminal", "git"];

pub const CALENDAR_EXAMPLE: &str = r#"connector({"name":"calendar","action":"events","from":"2026-11-06","to":"2026-11-13"})"#;
pub const GIT_EXAMPLE: &str = r#"connector({"name":"git","action":"log","repo":"atoma","limit":5})"#;

/// `[connectors]` in config.toml.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// ICS files (absolute paths) and `https://` or `webcal://` feed URLs.
    pub calendars: Vec<String>,
    /// Repository folders (absolute paths) the git connector reads.
    pub git_repos: Vec<String>,
    /// Browser profile folders to read; empty: every Chrome, Edge, Brave, Chromium, Vivaldi
    /// and Firefox profile found.
    pub browser_profiles: Vec<String>,
    /// Longest a terminal command may run, in seconds.
    pub terminal_timeout_secs: u32,
}

impl Default for Config {
    fn default() -> Self {
        Self { calendars: Vec::new(), git_repos: Vec::new(), browser_profiles: Vec::new(), terminal_timeout_secs: 120 }
    }
}

impl Config {
    /// What config.toml may not hold, with the line that fixes it.
    pub fn check(&self) -> Result<(), String> {
        for c in &self.calendars {
            let url = c.starts_with("https://") || c.starts_with("http://") || c.starts_with("webcal://");
            if !url && !std::path::Path::new(c).is_absolute() {
                return Err(format!("[connectors] calendars: '{c}' is neither an https:// or webcal:// URL nor an absolute path to an .ics file"));
            }
        }
        if let Some(r) = self.git_repos.iter().chain(&self.browser_profiles).find(|r| !std::path::Path::new(r).is_absolute()) {
            return Err(format!("[connectors]: '{r}' is not an absolute path; use one like 'C:\\code\\webapp' or '/home/you/code/webapp'"));
        }
        if self.terminal_timeout_secs == 0 {
            return Err("[connectors] terminal_timeout_secs = 0 would stop every command at once\nfix: terminal_timeout_secs = 120".into());
        }
        Ok(())
    }
}

/// Runs `f` to completion from sync code: on the caller's runtime when it has one (the daemon's
/// blocking threads), else on a small one of this crate's own.
pub(crate) fn block_on<F: Future>(f: F) -> F::Output {
    static RT: LazyLock<tokio::runtime::Runtime> =
        LazyLock::new(|| tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().expect("connectors runtime"));
    match tokio::runtime::Handle::try_current() {
        Ok(h) => h.block_on(f),
        Err(_) => RT.block_on(f),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_checks() {
        assert!(Config::default().check().is_ok());
        let bad = Config { calendars: vec!["cal.ics".into()], ..Config::default() };
        assert!(bad.check().unwrap_err().contains("calendars"));
        let ok = Config { calendars: vec!["webcal://example.com/a.ics".into()], ..Config::default() };
        assert!(ok.check().is_ok());
        let bad = Config { git_repos: vec!["code/x".into()], ..Config::default() };
        assert!(bad.check().is_err());
    }
}
