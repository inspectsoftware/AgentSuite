//! Who may do what: credentials (agent tokens and API keys) and the [`Principal`] a bearer
//! resolves to, scopes, per-credential rate limits, and approvals the human decides. Plain SQL
//! over the brain's store: the brain wraps the writes that need timeline events and audit lines,
//! and the daemon resolves principals through it.

pub mod approvals;
pub mod credentials;

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use agentsuite_core::{Error, Result};
use agentsuite_store::{db_err, rusqlite};
pub use credentials::{Kind, NewCredential, Principal};
use rusqlite::Connection;

/// Every scope there is: `brain:read`, `brain:write`, `files:<project>`, `env:exec`,
/// `env:network`, `plugins:create`, `connector:<name>`.
pub const SCOPES: &str = "brain:read, brain:write, files:<project>, env:exec, env:network, plugins:create, connector:<name>";

/// Fails with the list of valid scopes unless `s` is one of [`SCOPES`].
pub fn check_scope(s: &str) -> Result<()> {
    let ok = match s.split_once(':') {
        Some(("brain", "read" | "write") | ("env", "exec" | "network") | ("plugins", "create")) => true,
        Some(("files" | "connector", rest)) => !rest.is_empty() && rest.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)),
        _ => false,
    };
    if ok { Ok(()) } else { Err(Error::invalid(format!("'{s}' is not a scope")).fix(format!("use any of: {SCOPES}"))) }
}

/// What scope `s` lets an agent do, in a few words for the human deciding on it.
pub fn describe_scope(s: &str) -> String {
    match s.split_once(':') {
        Some(("brain", "read")) => "read memories, entities, links, the timeline and tasks".into(),
        Some(("brain", "write")) => "save, change and forget memories, entities, links and tasks".into(),
        Some(("files", p)) => format!("read and write the files of workspace {p}"),
        Some(("env", "exec")) => "run commands in sandboxed environments".into(),
        Some(("env", "network")) => "give its environments network access".into(),
        Some(("plugins", "create")) => "write and register new tools (plugins)".into(),
        Some(("connector", c)) => format!("use the {c} connector"),
        _ => format!("{s} (unknown scope)"),
    }
}

/// The scopes granted to `agent`, sorted.
pub fn scopes(c: &Connection, agent: &str) -> Result<Vec<String>> {
    let mut st = c.prepare_cached("SELECT scope FROM permissions WHERE agent_id = ?1 ORDER BY scope").map_err(db_err)?;
    st.query_map([agent], |r| r.get(0)).map_err(db_err)?.collect::<rusqlite::Result<_>>().map_err(db_err)
}

/// Requests per credential per rolling minute, in memory: a daemon restart starts every window
/// afresh.
#[derive(Debug, Default)]
pub struct RateLimiter(Mutex<HashMap<i64, VecDeque<Instant>>>);

impl RateLimiter {
    /// Counts one request of credential `id`. `Err(seconds to wait)` when it already made
    /// `per_min` requests in the last minute; a refused request does not count.
    pub fn check(&self, id: i64, per_min: u32) -> std::result::Result<(), u64> {
        let window = Duration::from_secs(60);
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let seen = all.entry(id).or_default();
        while seen.front().is_some_and(|t| t.elapsed() >= window) {
            seen.pop_front();
        }
        if seen.len() >= per_min as usize {
            return Err(window.saturating_sub(seen[0].elapsed()).as_secs() + 1);
        }
        seen.push_back(Instant::now());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scopes_are_checked() {
        for ok in ["brain:read", "brain:write", "files:agentsuite", "files:my_proj.v2", "env:exec", "connector:git"] {
            check_scope(ok).unwrap();
        }
        for bad in ["brain:wirte", "files:", "files:a b", "files:../x", "admin", "brain", ""] {
            let e = check_scope(bad).unwrap_err();
            assert!(e.fix.unwrap().contains("brain:read"), "{bad}");
        }
    }

    #[test]
    fn rate_limiter_counts_per_credential() {
        let l = RateLimiter::default();
        for _ in 0..3 {
            l.check(1, 3).unwrap();
        }
        let wait = l.check(1, 3).unwrap_err();
        assert!((1..=61).contains(&wait), "{wait}");
        l.check(2, 3).unwrap();
        assert!(l.check(1, 3).is_err(), "refusals do not reset the window");
    }
}
