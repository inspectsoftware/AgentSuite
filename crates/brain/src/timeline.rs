//! `timeline_query`: the append-only event log, newest first.

use agentsuite_core::{Error, ItemId, Result};
use agentsuite_store::{db_err, rusqlite};
use rusqlite::types::Value as Sql;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::util;
use crate::{Brain, Reply};

pub(crate) const EXAMPLE: &str = r#"timeline_query({"since":"2026-10-20","entity":"webapp","limit":10})"#;

/// Every event type the brain records.
pub const EVENT_TYPES: &[&str] = &[
    "session.started",
    "session.ended",
    "memory.created",
    "memory.updated",
    "memory.merged",
    "memory.proposed",
    "memory.forgotten",
    "memory.restored",
    "decision.made",
    "entity.created",
    "entity.updated",
    "entity.forgotten",
    "entity.restored",
    "link.created",
    "link.updated",
    "link.forgotten",
    "link.restored",
    "digest.created",
    "tool.called",
    "note",
    "approval.requested",
    "approval.decided",
    "task.created",
    "task.changed",
    "task.claimed",
    "task.released",
    "file.written",
    "file.changed",
    "question.answered",
    "scopes.changed",
    "env.created",
    "env.deleted",
    "plugin.loaded",
];

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Timeline {
    /// From this time (YYYY-MM-DD or RFC 3339).
    pub since: Option<String>,
    /// Before this time.
    pub until: Option<String>,
    /// Agent id, e.g. "claude-code".
    pub agent: Option<String>,
    /// Entity id or name.
    pub entity: Option<String>,
    /// Session id (s5).
    pub session: Option<String>,
    /// Event types, e.g. ["memory.created","decision.made"]; tool.called and note only when listed.
    pub types: Option<Vec<String>>,
    /// Default 10, max 50.
    #[schemars(range(min = 1, max = 50))]
    pub limit: Option<u32>,
    /// next_cursor from the previous page.
    pub cursor: Option<String>,
}

pub(crate) fn run(b: &Brain, r: Timeline) -> Result<(Reply, String)> {
    let limit = r.limit.unwrap_or(10).clamp(1, 50) as i64;
    let mut sql = String::from("SELECT id, ts, type, agent_id, item_id, summary FROM events WHERE 1 = 1");
    let mut args: Vec<Sql> = Vec::new();
    let mut cond = |sql_part: &str, v: Sql| {
        sql += sql_part;
        args.push(v);
    };
    if let Some(c) = &r.cursor {
        let before = c.strip_prefix('b').and_then(|n| n.parse::<i64>().ok()).ok_or_else(|| {
            Error::invalid(format!("cursor '{c}' was not issued by timeline_query; pass next_cursor from the previous response")).fix(EXAMPLE)
        })?;
        cond(" AND id < ?", Sql::Integer(before));
    }
    if let Some(s) = &r.since {
        cond(" AND ts >= ?", Sql::Text(util::ts_arg("since", s, EXAMPLE)?));
    }
    if let Some(s) = &r.until {
        cond(" AND ts < ?", Sql::Text(util::ts_arg("until", s, EXAMPLE)?));
    }
    if let Some(a) = &r.agent {
        cond(" AND agent_id = ?", Sql::Text(agentsuite_core::slug(a)));
    }
    if let Some(e) = &r.entity {
        let (id, _) = b.0.store.read(|c| util::resolve_entity(c, e))?;
        cond(" AND entity_id = ?", Sql::Integer(id));
    }
    if let Some(s) = &r.session {
        let id = match s.parse::<ItemId>().or_else(|_| format!("s{}", s.trim()).parse()) {
            Ok(ItemId::Session(n)) => n,
            _ => return Err(Error::invalid(format!("session '{s}' is not a session id (s5)")).fix(EXAMPLE)),
        };
        cond(" AND session_id = ?", Sql::Integer(id));
    }
    match r.types.as_deref() {
        Some(types) if !types.is_empty() => {
            if let Some(bad) = types.iter().find(|t| !EVENT_TYPES.contains(&t.as_str())) {
                return Err(Error::invalid(format!("unknown event type '{bad}'. Types: {}", EVENT_TYPES.join(", "))).fix(EXAMPLE));
            }
            cond(" AND type IN (SELECT value FROM json_each(?))", Sql::Text(Value::from(types.to_vec()).to_string()));
        }
        _ => sql += " AND type NOT IN ('tool.called', 'note')",
    }
    sql += " ORDER BY id DESC LIMIT ?";
    args.push(Sql::Integer(limit + 1));
    let mut events: Vec<(i64, Value)> = b.0.store.read(|c| {
        let mut st = c.prepare_cached(&sql).map_err(db_err)?;
        let rows = st
            .query_map(rusqlite::params_from_iter(args), |r| {
                let id: i64 = r.get(0)?;
                let ts: String = r.get(1)?;
                let mut o = Map::new();
                o.insert("id".into(), format!("t{id}").into());
                // Second precision is plenty for a model and saves tokens.
                o.insert("ts".into(), format!("{}Z", ts.get(..19).unwrap_or(&ts)).into());
                o.insert("type".into(), r.get::<_, String>(2)?.into());
                if let Some(a) = r.get::<_, Option<String>>(3)? {
                    o.insert("agent".into(), a.into());
                }
                let summary: String = r.get(5)?;
                // The brain's summaries name their item ("remembered m12 ..."); repeat it only when not.
                if let Some(i) = r.get::<_, Option<String>>(4)?.filter(|i| !summary.contains(i.as_str())) {
                    o.insert("item".into(), i.into());
                }
                o.insert("summary".into(), summary.into());
                Ok((id, Value::Object(o)))
            })
            .map_err(db_err)?;
        rows.collect::<rusqlite::Result<_>>().map_err(db_err)
    })?;
    let more = events.len() as i64 > limit;
    events.truncate(limit as usize);
    let mut out = json!({"events": events.iter().map(|(_, e)| e.clone()).collect::<Vec<_>>()});
    if more && let Some((last, _)) = events.last() {
        out["next_cursor"] = format!("b{last}").into();
    }
    Ok((Reply::Json(out), format!("timeline_query -> {} event{}", events.len(), if events.len() == 1 { "" } else { "s" })))
}
