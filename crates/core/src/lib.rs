//! Shared vocabulary for AgentSuite: item ids, kinds, errors that teach, timestamps and paths.

mod error;
mod ids;
mod kinds;
pub mod paths;
pub mod untrusted;

pub use error::{Error, ErrorCode, Result};
pub use ids::ItemId;
pub use kinds::{EntityKind, LinkRel, MemoryKind, Source};

/// Agent id reserved for edits made by the human (viewer, Markdown files).
pub const HUMAN: &str = "human";

/// Scopes granted to every newly registered agent.
pub const DEFAULT_SCOPES: [&str; 2] = ["brain:read", "brain:write"];

/// Current UTC time as a fixed-width RFC 3339 string (`2026-10-22T13:45:00.123Z`).
/// Fixed width keeps lexical order equal to time order in SQLite.
pub fn now() -> String {
    fmt_ts(chrono::Utc::now())
}

pub fn fmt_ts(t: chrono::DateTime<chrono::Utc>) -> String {
    t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// Parses a timestamp written by [`now`], or any RFC 3339 / `YYYY-MM-DD` input from a model.
pub fn parse_ts(s: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    if let Ok(t) = chrono::DateTime::parse_from_rfc3339(s) {
        return Some(t.with_timezone(&chrono::Utc));
    }
    chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d")
        .ok()
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .map(|t| t.and_utc())
}

/// Rough token count used for budgets (4 chars per token).
pub fn approx_tokens(s: &str) -> usize {
    s.len().div_ceil(4)
}

/// Lowercase slug for agent ids: `"Claude Code"` -> `"claude-code"`.
pub fn slug(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.trim().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    out.trim_end_matches('-').chars().take(48).collect()
}

/// Cuts `s` to at most `max` chars on a char boundary, adding `…` when cut.
pub fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slug_and_truncate() {
        assert_eq!(slug("  Claude Code (Opus) "), "claude-code-opus");
        assert_eq!(slug("llama.cpp"), "llama-cpp");
        assert_eq!(truncate("héllo world", 5), "héll…");
        assert_eq!(truncate("short", 10), "short");
    }

    #[test]
    fn timestamps_round_trip_and_sort() {
        let a = now();
        assert_eq!(a.len(), 24);
        assert!(parse_ts(&a).is_some());
        assert!(parse_ts("2026-10-22").is_some());
        assert!(parse_ts("yesterday").is_none());
    }
}
