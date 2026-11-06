//! Requests only the human may grant: a scope an agent lacks, a forget beyond the session budget,
//! a plugin, a network or secrets environment, a terminal command. One pending request per
//! agent, kind and subject; unanswered for 24 h it expires, which counts as denied. An approved
//! terminal command runs once (`used_at`).

use atoma_core::{Error, ErrorCode, HUMAN, Result, fmt_ts, now};
use atoma_store::{db_err, rusqlite};
use chrono::{Duration, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

pub const SCOPE: &str = "scope";
pub const DELETE: &str = "delete";
pub const PLUGIN: &str = "plugin";
/// One command line for the terminal connector; approving it lets it run once.
pub const TERMINAL: &str = "terminal";
/// Hours a request waits for the human, and hours a denial keeps the same request from being
/// filed again.
pub const TTL_HOURS: i64 = 24;
const STATUSES: [&str; 4] = ["pending", "approved", "denied", "expired"];

/// What filing a request did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filed {
    /// A new request.
    New(i64),
    /// The same request was already waiting.
    Pending(i64),
    /// The human denied the same request less than 24 h ago; nothing was filed.
    Denied(i64),
}

impl Filed {
    pub fn id(self) -> i64 {
        match self {
            Self::New(n) | Self::Pending(n) | Self::Denied(n) => n,
        }
    }
}

/// A request to file.
pub struct Request<'a> {
    /// [`SCOPE`] or [`DELETE`].
    pub kind: &'a str,
    pub agent: &'a str,
    pub session: Option<i64>,
    /// What is asked for: `files:atoma`, `m12,m13`.
    pub subject: &'a str,
    pub reason: &'a str,
    pub details: Option<&'a Value>,
}

/// A decision just taken.
#[derive(Debug)]
pub struct Decided {
    pub id: i64,
    pub kind: String,
    pub agent: String,
    pub subject: String,
    pub reason: Option<String>,
    pub details: Option<Value>,
    pub approved: bool,
}

/// Files `r` unless the same request is pending (returned instead) or was denied in the last
/// 24 h (returned, nothing filed).
pub fn file(c: &Connection, r: &Request) -> Result<Filed> {
    expire(c)?;
    let find = |status: &str, after: Option<&str>| -> Result<Option<i64>> {
        c.prepare_cached(
            "SELECT id FROM approvals WHERE kind = ?1 AND agent_id = ?2 AND subject = ?3 AND status = ?4
             AND (?5 IS NULL OR decided_at > ?5) ORDER BY id DESC LIMIT 1",
        )
        .and_then(|mut st| st.query_row(params![r.kind, r.agent, r.subject, status, after], |row| row.get(0)).optional())
        .map_err(db_err)
    };
    if let Some(id) = find("denied", Some(&fmt_ts(Utc::now() - Duration::hours(TTL_HOURS))))? {
        return Ok(Filed::Denied(id));
    }
    if let Some(id) = find("pending", None)? {
        return Ok(Filed::Pending(id));
    }
    c.execute(
        "INSERT INTO approvals(kind, agent_id, session_id, subject, reason, details, created_at, expires_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            r.kind,
            r.agent,
            r.session,
            r.subject,
            r.reason,
            r.details.map(Value::to_string),
            now(),
            fmt_ts(Utc::now() + Duration::hours(TTL_HOURS))
        ],
    )
    .map_err(db_err)?;
    Ok(Filed::New(c.last_insert_rowid()))
}

/// Marks pending requests past their expiry `expired` (decided at their expiry time).
pub fn expire(c: &Connection) -> Result<usize> {
    c.execute("UPDATE approvals SET status = 'expired', decided_at = expires_at WHERE status = 'pending' AND expires_at <= ?1", [now()])
        .map_err(db_err)
}

/// Withdraws pending request `id` because it is moot (a newer plugin version supersedes it):
/// `expired` now, decided by `by`, with `note`. False when it was no longer pending.
pub fn withdraw(c: &Connection, id: i64, by: &str, note: &str) -> Result<bool> {
    c.execute(
        "UPDATE approvals SET status = 'expired', decided_at = ?2, decided_by = ?3, note = ?4 WHERE id = ?1 AND status = 'pending'",
        params![id, now(), by, note],
    )
    .map(|n| n == 1)
    .map_err(db_err)
}

/// `[{id, kind, agent, session, subject, reason, details, status, created_at, expires_at,
/// decided_at, decided_by, note, used_at}]`, newest first: with `status` only those, ids below `before`, at most
/// `limit`. A pending request past its expiry reads as `expired` before [`expire`] marks it.
pub fn list(c: &Connection, status: Option<&str>, before: Option<i64>, limit: i64) -> Result<Vec<Value>> {
    if let Some(s) = status.filter(|s| !STATUSES.contains(s)) {
        return Err(Error::invalid(format!("unknown approval status '{s}'")).fix(format!("use one of: {}", STATUSES.join(", "))));
    }
    rows(c, None, status, before, limit)
}

/// One request as in [`list`], or `None`.
pub fn get(c: &Connection, id: i64) -> Result<Option<Value>> {
    Ok(rows(c, Some(id), None, None, 1)?.pop())
}

fn rows(c: &Connection, id: Option<i64>, status: Option<&str>, before: Option<i64>, limit: i64) -> Result<Vec<Value>> {
    let mut st = c
        .prepare_cached(
            "SELECT * FROM (
               SELECT id, kind, agent_id, session_id, subject, reason, details,
                      CASE WHEN status = 'pending' AND expires_at <= ?1 THEN 'expired' ELSE status END AS status,
                      created_at, expires_at,
                      CASE WHEN status = 'pending' AND expires_at <= ?1 THEN expires_at ELSE decided_at END, decided_by, note, used_at
               FROM approvals WHERE (?2 IS NULL OR id = ?2) AND (?3 IS NULL OR id < ?3))
             WHERE ?4 IS NULL OR status = ?4 ORDER BY id DESC LIMIT ?5",
        )
        .map_err(db_err)?;
    let rows = st
        .query_map(params![now(), id, before, status, limit], |r| {
            let details: Option<String> = r.get(6)?;
            Ok(json!({
                "id": format!("a{}", r.get::<_, i64>(0)?),
                "kind": r.get::<_, String>(1)?,
                "agent": r.get::<_, String>(2)?,
                "session": r.get::<_, Option<i64>>(3)?.map(|s| format!("s{s}")),
                "subject": r.get::<_, String>(4)?,
                "reason": r.get::<_, Option<String>>(5)?,
                "details": details.and_then(|d| serde_json::from_str::<Value>(&d).ok()),
                "status": r.get::<_, String>(7)?,
                "created_at": r.get::<_, String>(8)?,
                "expires_at": r.get::<_, String>(9)?,
                "decided_at": r.get::<_, Option<String>>(10)?,
                "decided_by": r.get::<_, Option<String>>(11)?,
                "note": r.get::<_, Option<String>>(12)?,
                "used_at": r.get::<_, Option<String>>(13)?,
            }))
        })
        .map_err(db_err)?;
    rows.collect::<rusqlite::Result<_>>().map_err(db_err)
}

/// The human approves or denies pending request `id`, with an optional `note` kept on it.
/// Approving a scope grants it to the agent (`granted_by human`); what other kinds do on approval
/// is the caller's.
pub fn decide(c: &Connection, id: i64, approve: bool, note: Option<&str>) -> Result<Decided> {
    expire(c)?;
    let row: Option<(Decided, String)> = c
        .query_row("SELECT kind, agent_id, subject, reason, details, status FROM approvals WHERE id = ?1", [id], |r| {
            let details: Option<String> = r.get(4)?;
            let details = details.and_then(|d| serde_json::from_str(&d).ok());
            let d = Decided { id, kind: r.get(0)?, agent: r.get(1)?, subject: r.get(2)?, reason: r.get(3)?, details, approved: approve };
            Ok((d, r.get(5)?))
        })
        .optional()
        .map_err(db_err)?;
    let Some((d, status)) = row else {
        return Err(Error::not_found(format!("approval a{id} not found")).fix("GET /api/approvals?status=pending lists what waits"));
    };
    if status != "pending" {
        return Err(Error::new(ErrorCode::Conflict, format!("approval a{id} is already {status}"))
            .fix("nothing to do; GET /api/approvals?status=pending lists what still waits"));
    }
    let ts = now();
    c.execute(
        "UPDATE approvals SET status = ?2, decided_at = ?3, decided_by = ?4, note = ?5 WHERE id = ?1",
        params![id, if approve { "approved" } else { "denied" }, ts, HUMAN, note],
    )
    .map_err(db_err)?;
    // A scope request grants its scope; a terminal command an agent asked for without the
    // terminal scope grants that scope with it (`details.grants`), so its first command is one
    // decision for the human, not two.
    let grant = match d.kind.as_str() {
        SCOPE => Some(d.subject.clone()),
        TERMINAL => d.details.as_ref().and_then(|v| v["grants"].as_str()).filter(|s| *s == "connector:terminal").map(String::from),
        _ => None,
    };
    if approve && let Some(scope) = grant {
        c.execute(
            "INSERT OR IGNORE INTO permissions(agent_id, scope, granted_by, granted_at) VALUES (?1, ?2, ?3, ?4)",
            params![d.agent, scope, HUMAN, ts],
        )
        .map_err(db_err)?;
    }
    Ok(d)
}

#[cfg(test)]
mod tests {
    use atoma_store::Store;

    use super::*;

    fn store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(&dir.path().join("brain.db")).unwrap();
        s.write(|c| c.execute("INSERT INTO agents VALUES ('codex', 'codex', NULL, 't', 't')", []).map_err(db_err)).unwrap();
        (dir, s)
    }

    fn ask(s: &Store, subject: &str) -> Filed {
        let r = Request { kind: SCOPE, agent: "codex", session: Some(3), subject, reason: "files_write needs it", details: None };
        s.write(|c| file(c, &r)).unwrap()
    }

    fn sql(s: &Store, q: &str) {
        s.write(|c| c.execute_batch(q).map_err(db_err)).unwrap();
    }

    #[test]
    fn dedupes_while_pending_and_grants_on_approval() {
        let (_d, s) = store();
        let Filed::New(id) = ask(&s, "files:x") else { panic!() };
        assert_eq!(ask(&s, "files:x"), Filed::Pending(id));
        assert!(matches!(ask(&s, "files:y"), Filed::New(_)));
        let one = s.read(|c| get(c, id)).unwrap().unwrap();
        assert_eq!((one["id"].as_str(), one["status"].as_str(), one["session"].as_str()), (Some("a1"), Some("pending"), Some("s3")));
        let d = s.write(|c| decide(c, id, true, Some("for the docs only"))).unwrap();
        assert!(d.approved && d.subject == "files:x");
        assert_eq!(s.read(|c| get(c, id)).unwrap().unwrap()["note"], "for the docs only");
        assert_eq!(s.read(|c| crate::scopes(c, "codex")).unwrap(), ["files:x"]);
        assert_eq!(s.write(|c| decide(c, id, false, None)).unwrap_err().code, ErrorCode::Conflict);
        assert_eq!(s.write(|c| decide(c, 99, true, None)).unwrap_err().code, ErrorCode::NotFound);
        let pending = s.read(|c| list(c, Some("pending"), None, 10)).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0]["subject"], "files:y");
        assert!(s.read(|c| list(c, Some("open"), None, 10)).is_err());
    }

    #[test]
    fn denial_holds_for_a_day_and_expiry_counts_as_denied() {
        let (_d, s) = store();
        let id = ask(&s, "files:x").id();
        assert!(!s.write(|c| decide(c, id, false, None)).unwrap().approved);
        assert_eq!(ask(&s, "files:x"), Filed::Denied(id), "not filed again");
        assert!(s.read(|c| crate::scopes(c, "codex")).unwrap().is_empty());
        sql(&s, "UPDATE approvals SET decided_at = '2020-01-01T00:00:00.000Z'");
        let again = ask(&s, "files:x");
        assert!(matches!(again, Filed::New(n) if n != id), "{again:?}");

        sql(&s, "UPDATE approvals SET expires_at = '2020-01-01T00:00:00.000Z' WHERE status = 'pending'");
        assert_eq!(s.read(|c| get(c, again.id())).unwrap().unwrap()["status"], "expired", "reads as expired at once");
        assert_eq!(s.write(|c| decide(c, again.id(), true, None)).unwrap_err().code, ErrorCode::Conflict, "too late to approve");
        assert!(s.read(|c| crate::scopes(c, "codex")).unwrap().is_empty());
        assert!(matches!(ask(&s, "files:x"), Filed::New(_)), "an expired request may be asked again");
    }
}
