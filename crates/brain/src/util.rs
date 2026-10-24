//! Helpers shared by the tools: provenance, timeline events, version snapshots, name lookups.

use agentsuite_core::{Error, HUMAN, ItemId, Result, now, parse_ts, truncate};
use agentsuite_store::{db_err, rusqlite};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

use crate::live::{self, LiveEvent};
use crate::{Brain, Ctx};

/// Who is acting: the agent and its session (provenance for every write and event).
pub(crate) struct Who {
    pub agent: String,
    pub session: Option<i64>,
}

impl Who {
    pub fn of(ctx: &Ctx) -> Self {
        Self { agent: ctx.agent_id.clone().unwrap_or_default(), session: ctx.session_id }
    }

    /// The person who owns the brain, editing in the desktop app: no session.
    pub fn human() -> Self {
        Self { agent: HUMAN.into(), session: None }
    }
}

/// Whether a row last written by `by` at `at` is a human edit agents may not overwrite yet:
/// human edits win over agent edits made in the same minute (AGENTSUITE.md, editing rules).
pub(crate) fn human_wins(by: &str, at: &str) -> bool {
    by == HUMAN && at > agentsuite_core::fmt_ts(chrono::Utc::now() - chrono::Duration::seconds(60)).as_str()
}

/// Appends a timeline event. `summary` is squeezed to one line of at most 160 chars. Every
/// event but `tool.called` and `note` (sent live on their own) is queued as a live `event`,
/// sent when the write commits.
pub(crate) fn event(
    c: &Connection,
    who: &Who,
    ty: &str,
    item: Option<ItemId>,
    entity: Option<i64>,
    summary: &str,
    data: Option<&Value>,
) -> Result<i64> {
    let (ts, summary, item) = (now(), line(summary, 160), item.map(|i| i.to_string()));
    c.prepare_cached(
        "INSERT INTO events(ts, type, agent_id, session_id, item_id, entity_id, summary, data)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
    )
    .and_then(|mut st| st.execute(params![ts, ty, who.agent, who.session, item, entity, summary, data.map(Value::to_string)]))
    .map_err(db_err)?;
    let id = c.last_insert_rowid();
    if !matches!(ty, "tool.called" | "note") {
        live::defer(LiveEvent::Event {
            ts,
            id: format!("t{id}"),
            event: ty.to_string(),
            agent: who.agent.clone(),
            session: who.session.map(|s| format!("s{s}")),
            item,
            entity: entity.map(|e| format!("e{e}")),
            summary,
        });
    }
    Ok(id)
}

/// Copies memory `id` as JSON into `memory_versions` before it changes.
pub(crate) fn version_memory(c: &Connection, id: i64, who: &Who, reason: &str) -> Result<()> {
    c.prepare_cached(
        "INSERT OR REPLACE INTO memory_versions(item_id, version, data, changed_by, session_id, changed_at, reason)
         SELECT 'm' || id, version, json_object('kind', kind, 'title', title, 'text', text, 'tags', json(tags),
                'importance', importance, 'pinned', pinned, 'entity_id', entity_id, 'source', source, 'review', review,
                'created_by', created_by, 'session_id', session_id, 'created_at', created_at,
                'updated_by', updated_by, 'updated_at', updated_at),
                ?2, ?3, ?4, ?5
         FROM memories WHERE id = ?1",
    )
    .and_then(|mut st| st.execute(params![id, who.agent, who.session, now(), reason]))
    .map_err(db_err)?;
    Ok(())
}

/// Copies entity `id` as JSON into `memory_versions` before it changes.
pub(crate) fn version_entity(c: &Connection, id: i64, who: &Who, reason: &str) -> Result<()> {
    c.prepare_cached(
        "INSERT OR REPLACE INTO memory_versions(item_id, version, data, changed_by, session_id, changed_at, reason)
         SELECT 'e' || id, version, json_object('kind', kind, 'name', name, 'summary', summary, 'status', status,
                'importance', importance, 'pinned', pinned, 'source', source, 'created_by', created_by,
                'session_id', session_id, 'created_at', created_at, 'updated_by', updated_by, 'updated_at', updated_at),
                ?2, ?3, ?4, ?5
         FROM entities WHERE id = ?1",
    )
    .and_then(|mut st| st.execute(params![id, who.agent, who.session, now(), reason]))
    .map_err(db_err)?;
    Ok(())
}

/// Resolves an entity reference: an id (`e7`) or a name (case-insensitive, any kind; a project
/// wins ties). Returns `(id, name)`, or a teaching error naming the call that creates it.
pub(crate) fn resolve_entity(c: &Connection, s: &str) -> Result<(i64, String)> {
    let s = s.trim();
    if let Ok(id) = s.parse::<ItemId>() {
        let ItemId::Entity(n) = id else {
            return Err(Error::invalid(format!("'{s}' is not an entity id (entity ids look like e7)"))
                .fix(format!("brain_search({{\"query\":\"{s}\",\"kinds\":[\"project\",\"topic\"]}})")));
        };
        let name: Option<String> = c
            .prepare_cached("SELECT name FROM entities WHERE id = ?1 AND deleted_at IS NULL")
            .and_then(|mut st| st.query_row([n], |r| r.get(0)).optional())
            .map_err(db_err)?;
        return name.map(|name| (n, name)).ok_or_else(|| {
            Error::not_found(format!("entity {s} does not exist or was forgotten"))
                .fix(format!("brain_get({{\"id\":\"{s}\"}}) shows whether it was forgotten; brain_forget({{\"ids\":[\"{s}\"],\"reason\":\"...\",\"restore\":true}}) restores it"))
        });
    }
    find_entity(c, s)?.ok_or_else(|| {
        Error::not_found(format!("no entity named '{s}'"))
            .fix(format!("brain_link({{\"entities\":[{{\"name\":\"{s}\",\"kind\":\"project\"}}]}}) creates it"))
    })
}

/// Looks up a live entity by name (case-insensitive), optionally of one kind.
pub(crate) fn find_entity(c: &Connection, name: &str) -> Result<Option<(i64, String)>> {
    c.prepare_cached(
        "SELECT id, name FROM entities WHERE name = ?1 COLLATE NOCASE AND deleted_at IS NULL
         ORDER BY kind = 'project' DESC, updated_at DESC LIMIT 1",
    )
    .and_then(|mut st| st.query_row([name.trim()], |r| Ok((r.get(0)?, r.get(1)?))).optional())
    .map_err(db_err)
}

/// One line, whitespace collapsed, at most `max` chars.
pub(crate) fn line(s: &str, max: usize) -> String {
    truncate(&s.split_whitespace().collect::<Vec<_>>().join(" "), max)
}

/// Parses a `since`/`until` argument to the stored timestamp format, or teaches the format.
pub(crate) fn ts_arg(field: &str, s: &str, example: &str) -> Result<String> {
    parse_ts(s.trim()).map(agentsuite_core::fmt_ts).ok_or_else(|| {
        Error::invalid(format!("{field}: '{s}' is not a date; use YYYY-MM-DD or RFC 3339 (2026-10-21T13:00:00Z)")).fix(example)
    })
}

/// `[1,2,3]` as a JSON string, bound to `json_each(?)` so one cached statement fits any list.
pub(crate) fn json_ids(ids: impl IntoIterator<Item = i64>) -> String {
    Value::from(ids.into_iter().collect::<Vec<_>>()).to_string()
}

pub(crate) fn has_table(c: &Connection, name: &str) -> Result<bool> {
    c.prepare_cached("SELECT 1 FROM sqlite_master WHERE name = ?1")
        .and_then(|mut st| st.exists([name]))
        .map_err(db_err)
}

/// A tag as the brain stores it: trimmed, lowercase, without a leading `#` (Obsidian's and
/// chat's hashtag spelling), so `#Ops` and `ops` are one tag.
pub fn norm_tag(t: &str) -> String {
    t.trim().trim_start_matches('#').trim().to_lowercase()
}

/// Normalized ([`norm_tag`]), deduplicated tags, or a teaching error.
pub(crate) fn clean_tags(tags: &[String], example: &str) -> Result<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for t in tags {
        let t = norm_tag(t);
        if t.is_empty() || out.contains(&t) {
            continue;
        }
        if t.chars().count() > 40 {
            return Err(Error::invalid(format!("tag '{}' is longer than 40 chars", truncate(&t, 50))).fix(example));
        }
        out.push(t);
    }
    if out.len() > 12 {
        return Err(Error::invalid(format!("{} tags given; at most 12 allowed", out.len())).fix(example));
    }
    Ok(out)
}

impl Brain {
    /// Stores the vector of a memory (`memory_vec`) or entity (`entity_vec`) in vec0 and the
    /// in-RAM index.
    pub(crate) fn put_vec(&self, c: &Connection, table: &str, id: i64, v: &[f32]) -> Result<()> {
        c.prepare_cached(&format!("DELETE FROM {table} WHERE rowid = ?1")).and_then(|mut st| st.execute([id])).map_err(db_err)?;
        c.prepare_cached(&format!("INSERT INTO {table}(rowid, embedding) VALUES (?1, ?2)"))
            .and_then(|mut st| st.execute(params![id, agentsuite_store::vec_blob(v)]))
            .map_err(db_err)?;
        self.0.vindex.put(table, id, v);
        Ok(())
    }

    /// Drops a vector (purged row, or text changed while no embedder was ready: backfill
    /// re-embeds it).
    pub(crate) fn drop_vec(&self, c: &Connection, table: &str, id: i64) -> Result<()> {
        if has_table(c, table)? {
            c.prepare_cached(&format!("DELETE FROM {table} WHERE rowid = ?1")).and_then(|mut st| st.execute([id])).map_err(db_err)?;
        }
        self.0.vindex.remove(table, id);
        Ok(())
    }
}
