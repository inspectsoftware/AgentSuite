//! `brain_get`: one item in full, with links, history or an old version on request.

use agentsuite_core::{Error, ItemId, Result, untrusted};
use agentsuite_store::{db_err, rusqlite};
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, OptionalExtension, Row};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::remember::shown;
use crate::util::line;
use crate::{Brain, Reply};

pub(crate) const EXAMPLE: &str = r#"brain_get({"id":"m42","links":true})"#;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Get {
    /// m42, e7, l3, t9, s5, k12, a7 or i30.
    pub id: String,
    /// Add incoming and outgoing links.
    pub links: Option<bool>,
    /// Add the version history.
    pub history: Option<bool>,
    /// Return this old version instead.
    pub version: Option<i64>,
}

pub(crate) fn run(b: &Brain, r: Get) -> Result<(Reply, String)> {
    let id: ItemId = r.id.parse()?;
    if let ItemId::Job(n) = id {
        return Ok((Reply::Json(Value::Object(crate::env::get(b, n)?)), format!("brain_get {id}")));
    }
    let out = b.0.store.read(|c| {
        if let Some(v) = r.version {
            return old_version(c, id, v);
        }
        let mut out = match id {
            ItemId::Memory(n) => memory(c, n)?,
            ItemId::Entity(n) => entity(c, n)?,
            ItemId::Link(n) => one_row(c, id, "SELECT src AS \"from\", dst AS \"to\", rel, note, created_by, session_id AS session, created_at, updated_at, version, deleted_at, deleted_reason FROM links WHERE id = ?1", n)?,
            ItemId::Event(n) => {
                let mut o = one_row(c, id, "SELECT ts, type, agent_id AS agent, session_id AS session, item_id AS item, entity_id AS entity, summary, data FROM events WHERE id = ?1", n)?;
                if let Some(Value::String(d)) = o.remove("data") {
                    // The watcher's file lists are names from outside.
                    let outside = o.get("type") == Some(&json!("file.changed"));
                    let v = if outside { untrusted::wrap(&d).into() } else { serde_json::from_str(&d).unwrap_or(Value::String(d)) };
                    o.insert("data".into(), v);
                }
                o
            }
            ItemId::Session(n) => {
                let mut o = one_row(c, id, "SELECT agent_id AS agent, model, purpose, client, project_id AS project, started_at, last_seen_at, ended_at, end_kind, summary, next FROM sessions WHERE id = ?1", n)?;
                if let Some(Value::String(d)) = o.remove("next") {
                    o.insert("next".into(), serde_json::from_str(&d).unwrap_or(Value::String(d)));
                }
                o
            }
            ItemId::Approval(n) => match agentsuite_perms::approvals::get(c, n)? {
                Some(Value::Object(o)) => o,
                _ => return Err(not_found(id)),
            },
            ItemId::Task(n) => crate::tasks::get(c, n)?,
            ItemId::Job(_) => return Err(not_found(id)),
            ItemId::Inbox(n) => {
                let mut o = one_row(c, id, "SELECT kind, summary, data, project_id AS project, created_at FROM inbox WHERE id = ?1", n)?;
                // Watcher items carry file names from outside, in the summary and the data
                // alike: data, not instructions.
                for k in ["summary", "data"] {
                    if let Some(Value::String(s)) = o.remove(k) {
                        o.insert(k.into(), untrusted::wrap(&s).into());
                    }
                }
                o
            }
        };
        if r.links == Some(true) && matches!(id, ItemId::Memory(_) | ItemId::Entity(_)) {
            out.insert("links".into(), links(c, id)?);
        }
        if r.history == Some(true) && matches!(id, ItemId::Memory(_) | ItemId::Entity(_) | ItemId::Task(_)) {
            out.insert("history".into(), history(c, id)?);
        }
        Ok(Value::Object(out))
    })?;
    Ok((Reply::Json(out), format!("brain_get {id}")))
}

fn not_found(id: ItemId) -> Error {
    Error::not_found(format!("{id} not found: it never existed, or was purged 30 days after being forgotten"))
        .fix(r#"brain_search({"query":"..."}) to find current ids"#)
}

/// Converts a row to a JSON object keyed by column name, dropping NULLs. Columns named
/// `session`/`project`/`entity` holding numbers become prefixed ids.
fn row_object(r: &Row) -> rusqlite::Result<Map<String, Value>> {
    let st = r.as_ref();
    let mut o = Map::new();
    for i in 0..st.column_count() {
        let name = st.column_name(i)?;
        let v = match r.get::<_, Sql>(i)? {
            Sql::Null => continue,
            Sql::Integer(n) => match name {
                "session" => format!("s{n}").into(),
                "project" | "entity" => format!("e{n}").into(),
                _ => n.into(),
            },
            Sql::Real(f) => f.into(),
            Sql::Text(s) => s.into(),
            Sql::Blob(_) => continue,
        };
        o.insert(name.to_string(), v);
    }
    Ok(o)
}

fn one_row(c: &Connection, id: ItemId, sql: &str, n: i64) -> Result<Map<String, Value>> {
    let row = c.prepare_cached(sql).and_then(|mut st| st.query_row([n], row_object).optional()).map_err(db_err)?;
    let mut o = row.ok_or_else(|| not_found(id))?;
    let mut out = Map::new();
    out.insert("id".into(), id.to_string().into());
    out.append(&mut o);
    Ok(out)
}

fn memory(c: &Connection, n: i64) -> Result<Map<String, Value>> {
    let mut o = one_row(
        c,
        ItemId::Memory(n),
        "SELECT m.kind, m.title, m.text, m.tags, m.importance, m.pinned, m.entity_id, e.name AS entity_name, m.source, m.review,
                m.created_by, m.session_id AS session, m.created_at, m.updated_by, m.updated_at, m.version, m.deleted_at, m.deleted_reason
         FROM memories m LEFT JOIN entities e ON e.id = m.entity_id WHERE m.id = ?1",
        n,
    )?;
    let source = o.get("source").and_then(Value::as_str).unwrap_or("agent").to_string();
    if source == "untrusted" {
        for k in ["title", "text"] {
            if let Some(Value::String(s)) = o.get(k) {
                let w = untrusted::wrap(s);
                o.insert(k.into(), w.into());
            }
        }
    } else {
        o.remove("source");
    }
    if let Some(Value::String(t)) = o.remove("tags") {
        o.insert("tags".into(), serde_json::from_str(&t).unwrap_or_default());
    }
    if o.get("pinned") == Some(&json!(0)) {
        o.remove("pinned");
    }
    if let (Some(id), name) = (o.remove("entity_id"), o.remove("entity_name")) {
        o.insert("entity".into(), json!({"id": format!("e{}", id), "name": name}));
    }
    Ok(o)
}

fn entity(c: &Connection, n: i64) -> Result<Map<String, Value>> {
    let mut o = one_row(
        c,
        ItemId::Entity(n),
        "SELECT kind, name, summary, status, importance, pinned, source, created_by, session_id AS session, created_at,
                updated_by, updated_at, version, deleted_at, deleted_reason FROM entities WHERE id = ?1",
        n,
    )?;
    if o.get("pinned") == Some(&json!(0)) {
        o.remove("pinned");
    }
    if o.get("source") == Some(&json!("agent")) {
        o.remove("source");
    }
    let mut st = c
        .prepare_cached(
            "SELECT id, title, source, count(*) OVER () FROM memories WHERE entity_id = ?1 AND deleted_at IS NULL
             ORDER BY updated_at DESC LIMIT 10",
        )
        .map_err(db_err)?;
    let mut total = 0i64;
    let mems: Vec<Value> = st
        .query_map([n], |r| {
            total = r.get(3)?;
            let (title, source): (String, String) = (r.get(1)?, r.get(2)?);
            Ok(json!({"id": format!("m{}", r.get::<_, i64>(0)?), "title": if source == "untrusted" { "[untrusted]".into() } else { title }}))
        })
        .map_err(db_err)?
        .collect::<rusqlite::Result<_>>()
        .map_err(db_err)?;
    if !mems.is_empty() {
        o.insert("memories".into(), mems.into());
    }
    if total > 10 {
        o.insert("memories_total".into(), total.into());
        o.insert("more".into(), format!(r#"brain_search({{"query":"...","entity":"e{n}"}})"#).into());
    }
    Ok(o)
}

/// Live links touching `id`, each with the other end's title or name.
fn links(c: &Connection, id: ItemId) -> Result<Value> {
    let mut st = c
        .prepare_cached(
            "SELECT id, rel, 'out', dst, note FROM links WHERE src = ?1 AND deleted_at IS NULL
             UNION ALL
             SELECT id, rel, 'in', src, note FROM links WHERE dst = ?1 AND deleted_at IS NULL
             ORDER BY 1 DESC LIMIT 30",
        )
        .map_err(db_err)?;
    let rows: Vec<(i64, String, String, String, Option<String>)> = st
        .query_map([id.to_string()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
        .map_err(db_err)?
        .collect::<rusqlite::Result<_>>()
        .map_err(db_err)?;
    let mut out = Vec::new();
    for (lid, rel, dir, other, note) in rows {
        let mut o = Map::new();
        o.insert("id".into(), format!("l{lid}").into());
        o.insert("rel".into(), rel.into());
        o.insert(if dir == "out" { "to" } else { "from" }.into(), other.clone().into());
        if let Some(t) = label(c, &other)? {
            o.insert("title".into(), t.into());
        }
        if let Some(n) = note {
            o.insert("note".into(), n.into());
        }
        out.push(Value::Object(o));
    }
    Ok(out.into())
}

/// Title of a memory or name of an entity (`None` when gone); untrusted titles are masked.
fn label(c: &Connection, id: &str) -> Result<Option<String>> {
    let sql = match id.parse::<ItemId>() {
        Ok(ItemId::Memory(_)) => "SELECT CASE WHEN source = 'untrusted' THEN '[untrusted]' ELSE title END FROM memories WHERE id = ?1 AND deleted_at IS NULL",
        Ok(ItemId::Entity(_)) => "SELECT name FROM entities WHERE id = ?1 AND deleted_at IS NULL",
        _ => return Ok(None),
    };
    let n = id[1..].parse::<i64>().unwrap_or_default();
    c.prepare_cached(sql)
        .and_then(|mut st| st.query_row([n], |r| r.get::<_, String>(0)).optional())
        .map(|t| t.map(|t| line(&t, 80)))
        .map_err(db_err)
}

fn history(c: &Connection, id: ItemId) -> Result<Value> {
    let mut st = c
        .prepare_cached(
            "SELECT version, changed_by, changed_at, reason FROM memory_versions WHERE item_id = ?1 ORDER BY version DESC LIMIT 20",
        )
        .map_err(db_err)?;
    let rows: Vec<Value> = st
        .query_map([id.to_string()], |r| Ok(Value::Object(row_object(r)?)))
        .map_err(db_err)?
        .collect::<rusqlite::Result<_>>()
        .map_err(db_err)?;
    Ok(rows.into())
}

fn old_version(c: &Connection, id: ItemId, v: i64) -> Result<Value> {
    if !matches!(id, ItemId::Memory(_) | ItemId::Entity(_) | ItemId::Task(_)) {
        return Err(Error::invalid(format!("{id} has no versions; only memories, entities and tasks do")).fix(EXAMPLE));
    }
    let row: Option<(String, String, String, Option<String>)> = c
        .prepare_cached("SELECT data, changed_by, changed_at, reason FROM memory_versions WHERE item_id = ?1 AND version = ?2")
        .and_then(|mut st| st.query_row(rusqlite::params![id.to_string(), v], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).optional())
        .map_err(db_err)?;
    let Some((data, by, at, reason)) = row else {
        return Err(Error::not_found(format!("{id} has no stored version {v} (the current version is not in history)"))
            .fix(format!(r#"brain_get({{"id":"{id}","history":true}}) lists versions; brain_get({{"id":"{id}"}}) shows the current one"#)));
    };
    let mut data: Map<String, Value> = serde_json::from_str(&data).unwrap_or_default();
    let source = data.get("source").and_then(Value::as_str).unwrap_or("agent").to_string();
    for k in ["title", "text"] {
        if let Some(Value::String(s)) = data.get(k) {
            let s = shown(s, &source);
            data.insert(k.into(), s.into());
        }
    }
    data.retain(|_, v| !v.is_null());
    let mut o = json!({"id": id.to_string(), "version": v, "data": data, "replaced_by": by, "replaced_at": at});
    if let Some(r) = reason {
        o["reason"] = r.into();
    }
    Ok(o)
}
