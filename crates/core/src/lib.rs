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

/// A stored timestamp as this computer's local time with its UTC offset, for Markdown a model
/// reads next to the human's own clock: `10-23 13:00 +03` (`+05:30` when the zone has minutes).
/// JSON fields stay RFC 3339 UTC. Unparsable input comes back as it is.
pub fn local_short(ts: &str) -> String {
    parse_ts(ts).map_or_else(|| ts.to_string(), |t| short_at(t.with_timezone(&chrono::Local).fixed_offset()))
}

fn short_at(t: chrono::DateTime<chrono::FixedOffset>) -> String {
    let off = t.offset().local_minus_utc();
    let (sign, off) = if off < 0 { ('-', -off) } else { ('+', off) };
    let (h, m) = (off / 3600, off % 3600 / 60);
    let zone = if m == 0 { format!("{sign}{h:02}") } else { format!("{sign}{h:02}:{m:02}") };
    format!("{} {zone}", t.format("%m-%d %H:%M"))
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

    #[test]
    fn local_times_carry_their_offset() {
        let t = parse_ts("2026-10-23T10:00:00.000Z").unwrap();
        let at = |secs| short_at(t.with_timezone(&chrono::FixedOffset::east_opt(secs).unwrap()));
        assert_eq!(at(3 * 3600), "10-23 13:00 +03");
        assert_eq!(at(5 * 3600 + 1800), "10-23 15:30 +05:30");
        assert_eq!(at(-11 * 3600), "10-22 23:00 -11");
        assert_eq!(at(0), "10-23 10:00 +00");
        let local = local_short("2026-10-23T10:00:00.000Z");
        assert!(local.len() >= 15 && local[12..].starts_with(['+', '-']), "{local}");
        assert_eq!(local_short("nonsense"), "nonsense");
    }
}
