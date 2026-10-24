//! The human's window into the brain (the daemon's `/api`, used by the desktop app): paged lists,
//! full items with history, and edits. Edits need no session, skip scopes and the forget budget,
//! and are versioned, evented and audited under agent `human`. Text comes back raw: `source`
//! tells the app which memories to badge as untrusted.

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::time::Instant;

use agentsuite_core::{EntityKind, Error, ErrorCode, HUMAN, ItemId, MemoryKind, Result, now};
use agentsuite_store::{db_err, rusqlite};
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, OptionalExtension, Row, params, params_from_iter};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value, json};

use crate::search::{self, Key, Search};
use crate::timeline::EVENT_TYPES;
use crate::util::{self, Who, line};
use crate::{Brain, audit, forget, link, memory_embed_text, remember};

/// Query of `GET /api/sessions`.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionList {
    /// Only open (true) or only ended (false) sessions.
    pub open: Option<bool>,
    /// Only this agent's sessions.
    pub agent: Option<String>,
    /// 1-100, default 50.
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}

/// Query of `GET /api/memories`.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryList {
    /// Hybrid search (digests included); without it, newest `updated_at` first.
    pub query: Option<String>,
    pub kind: Option<String>,
    /// Entity id or name.
    pub entity: Option<String>,
    /// Only flagged (true) or only unflagged (false) memories.
    pub flagged: Option<bool>,
    /// Forgotten memories instead of live ones.
    pub deleted: Option<bool>,
    /// Only memories this agent wrote (`created_by`).
    pub agent: Option<String>,
    /// 1-100, default 50.
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}

/// Query of `GET /api/entities`.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntityList {
    /// Part of the name or summary.
    pub query: Option<String>,
    pub kind: Option<String>,
    /// 1-100, default 50.
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}

/// Query of `GET /api/timeline`.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimelineList {
    /// Comma-separated event types; when given, exactly these.
    pub types: Option<String>,
    pub agent: Option<String>,
    /// Session id (s5).
    pub session: Option<String>,
    /// Entity id or name: events filed under it (its memories, tasks, sessions, files).
    pub entity: Option<String>,
    /// Include `tool.called` and `note` events (when `types` is not given).
    pub calls: Option<bool>,
    /// Only the calls of this tool (`plugin_word_count`): its `tool.called` events.
    pub tool: Option<String>,
    /// 1-200, default 100.
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}

/// Body of `POST /api/memories`.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewMemory {
    pub text: String,
    pub title: Option<String>,
    pub kind: Option<MemoryKind>,
    pub tags: Option<Vec<String>>,
    pub importance: Option<u8>,
    /// Entity id or name.
    pub entity: Option<String>,
    pub pinned: Option<bool>,
}

/// Body of `PATCH /api/memories/{id}`: only the fields to change.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryPatch {
    pub title: Option<String>,
    pub text: Option<String>,
    pub kind: Option<MemoryKind>,
    pub tags: Option<Vec<String>>,
    pub importance: Option<u8>,
    /// Entity id or name; `null` detaches the memory.
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub entity: Option<Option<String>>,
    pub pinned: Option<bool>,
    /// Only `null`: clears the review flag.
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub review: Option<Option<String>>,
}

/// Body of `PATCH /api/entities/{id}`: only the fields to change.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntityPatch {
    pub name: Option<String>,
    pub summary: Option<String>,
    /// One line; `""` clears it.
    pub status: Option<String>,
    pub importance: Option<u8>,
    pub pinned: Option<bool>,
}

/// `Some(None)` for an explicit `null`, so a patch can clear a field; absent stays `None`.
fn present<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(d).map(Some)
}

/// A human change to a memory; `None` keeps the stored value.
#[derive(Default)]
struct Change {
    kind: Option<String>,
    title: Option<String>,
    text: Option<String>,
    /// JSON array.
    tags: Option<String>,
    importance: Option<i64>,
    entity: Option<Option<i64>>,
    pinned: Option<bool>,
    source: Option<String>,
    clear_review: bool,
}

const KINDS: &str = "pick one of the kinds the error lists";
const TAGS: &str = "use at most 12 tags of up to 40 chars each";
const MEMORY_FIELDS: &str = r#"send at least one of title, text, kind, tags, importance, entity, pinned, or "review": null"#;

impl Brain {
    /// Runs a human edit and writes its audit line (agent `human`, `op` in place of a tool).
    pub(crate) fn human(&self, op: &str, args: Value, f: impl FnOnce(&Who) -> Result<Value>) -> Result<Value> {
        let started = Instant::now();
        let res = f(&Who::human());
        let bytes = res.as_ref().map_or_else(|e| e.to_string().len(), |v| v.to_string().len());
        self.0.audit.record(Some(HUMAN), None, op, audit::redact(&args), res.as_ref().err(), bytes, started.elapsed());
        res
    }

    /// `{"sessions":[{id, agent, model, purpose, client, project:{id,name}|null, started_at,
    /// last_seen_at, ended_at, end_kind, summary, next:[..], calls, writes, last_tool,
    /// last_summary}], "next_cursor"}`, newest first. `calls` counts recorded tool calls,
    /// `writes` the memories, decisions, entities and links the session changed.
    pub fn sessions(&self, q: SessionList) -> Result<Value> {
        let limit = limit(q.limit, 50, 100);
        let before = cursor(q.cursor.as_deref(), 'b')?;
        let rows = self.0.store.read(|c| {
            let mut st = c
                .prepare_cached(
                    "SELECT s.id, s.agent_id, s.model, s.purpose, s.client, s.project_id, e.name, s.started_at, s.last_seen_at,
                            s.ended_at, s.end_kind, s.summary, s.next,
                            (SELECT count(*) FROM events WHERE session_id = s.id AND type = 'tool.called'),
                            (SELECT count(*) FROM events WHERE session_id = s.id
                               AND (type GLOB 'memory.*' OR type GLOB 'entity.*' OR type GLOB 'link.*' OR type = 'decision.made')),
                            (SELECT json_extract(data, '$.tool') FROM events WHERE session_id = s.id AND type = 'tool.called' ORDER BY id DESC LIMIT 1),
                            (SELECT summary FROM events WHERE session_id = s.id AND type = 'tool.called' ORDER BY id DESC LIMIT 1)
                     FROM sessions s LEFT JOIN entities e ON e.id = s.project_id
                     WHERE (?1 IS NULL OR (s.ended_at IS NULL) = ?1) AND (?2 IS NULL OR s.id < ?2) AND (?4 IS NULL OR s.agent_id = ?4)
                     ORDER BY s.id DESC LIMIT ?3",
                )
                .map_err(db_err)?;
            let rows = st
                .query_map(params![q.open, before, limit + 1, q.agent.as_deref().map(agentsuite_core::slug)], |r| {
                    let id: i64 = r.get(0)?;
                    let next: Option<String> = r.get(12)?;
                    Ok(json!({
                        "id": format!("s{id}"),
                        "agent": r.get::<_, String>(1)?,
                        "model": r.get::<_, Option<String>>(2)?,
                        "purpose": r.get::<_, Option<String>>(3)?,
                        "client": r.get::<_, Option<String>>(4)?,
                        "project": item_ref('e', r.get(5)?, r.get(6)?),
                        "started_at": r.get::<_, String>(7)?,
                        "last_seen_at": r.get::<_, String>(8)?,
                        "ended_at": r.get::<_, Option<String>>(9)?,
                        "end_kind": r.get::<_, Option<String>>(10)?,
                        "summary": r.get::<_, Option<String>>(11)?,
                        "next": next.and_then(|n| serde_json::from_str::<Value>(&n).ok()).unwrap_or_else(|| json!([])),
                        "calls": r.get::<_, i64>(13)?,
                        "writes": r.get::<_, i64>(14)?,
                        "last_tool": r.get::<_, Option<String>>(15)?,
                        "last_summary": r.get::<_, Option<String>>(16)?,
                    }))
                })
                .map_err(db_err)?;
            rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db_err)
        })?;
        Ok(keyset("sessions", rows, limit, 's'))
    }

    /// `{"items":[{id, kind, title, snippet, entity:{id,name}|null, tags, importance, pinned,
    /// source, review, created_by, updated_by, updated_at, deleted_at, score?}], "mode"?,
    /// "next_cursor"}`. With `query` (live memories): hybrid search ranking with `score` and
    /// `mode`; otherwise newest `updated_at` first, `query` then matching title or text.
    pub fn memories(&self, q: MemoryList) -> Result<Value> {
        let limit = limit(q.limit, 50, 100);
        let offset = cursor(q.cursor.as_deref(), 'o')?.unwrap_or(0);
        let kind = q.kind.as_deref().map(str::parse::<MemoryKind>).transpose().map_err(|e| e.fix(KINDS))?;
        let deleted = q.deleted.unwrap_or(false);
        let query = q.query.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let agent = q.agent.as_deref().map(agentsuite_core::slug);
        let entity = match &q.entity {
            Some(e) => Some(self.0.store.read(|c| util::resolve_entity(c, e))?.0),
            None => None,
        };
        if let Some(query) = query.filter(|_| !deleted) {
            let kinds = kind.map_or_else(|| MemoryKind::ALL.to_vec(), |k| vec![k]);
            let ranked = search::rank(
                self,
                &Search {
                    query: query.to_string(),
                    kinds: Some(kinds.iter().map(|k| k.as_str().to_string()).collect()),
                    tags: None,
                    entity: entity.map(|e| format!("e{e}")),
                    agent: agent.clone(),
                    since: None,
                    include_entities: Some(false),
                    limit: None,
                    cursor: None,
                },
            )?;
            let hits: Vec<(i64, f64)> = ranked.hits.iter().filter_map(|&(k, s)| if let Key::Memory(n) = k { Some((n, s)) } else { None }).collect();
            let mut rows: HashMap<i64, Value> = self.0.store.read(|c| {
                let sql = format!("SELECT {MEMORY_COLS} FROM memories m LEFT JOIN entities e ON e.id = m.entity_id WHERE m.id IN (SELECT value FROM json_each(?1))");
                let mut st = c.prepare_cached(&sql).map_err(db_err)?;
                let rows = st.query_map([util::json_ids(hits.iter().map(|h| h.0))], |r| list_item(r, &ranked.terms)).map_err(db_err)?;
                rows.collect::<rusqlite::Result<_>>().map_err(db_err)
            })?;
            let items: Vec<Value> = hits
                .iter()
                .filter_map(|(n, score)| {
                    let mut o = rows.remove(n)?;
                    let flagged = !o["review"].is_null();
                    if q.flagged.is_some_and(|f| f != flagged) {
                        return None;
                    }
                    o["score"] = ((score * 1000.0).round() / 1000.0).into();
                    Some(o)
                })
                .collect();
            let more = items.len() as i64 > offset + limit;
            let page: Vec<Value> = items.into_iter().skip(offset as usize).take(limit as usize).collect();
            let next = more.then(|| format!("o{}", offset + limit));
            return Ok(json!({"items": page, "mode": ranked.mode, "next_cursor": next}));
        }
        let like = query.map(like_pattern);
        let items = self.0.store.read(|c| {
            let sql = format!(
                "SELECT {MEMORY_COLS} FROM memories m LEFT JOIN entities e ON e.id = m.entity_id
                 WHERE (m.deleted_at IS NOT NULL) = ?1 AND (?2 IS NULL OR m.kind = ?2) AND (?3 IS NULL OR m.entity_id = ?3)
                   AND (?4 IS NULL OR (m.review IS NOT NULL) = ?4)
                   AND (?5 IS NULL OR m.title LIKE ?5 ESCAPE '\\' OR m.text LIKE ?5 ESCAPE '\\') AND (?8 IS NULL OR m.created_by = ?8)
                 ORDER BY m.updated_at DESC, m.id DESC LIMIT ?6 OFFSET ?7"
            );
            let mut st = c.prepare_cached(&sql).map_err(db_err)?;
            let rows = st
                .query_map(params![deleted, kind.map(MemoryKind::as_str), entity, q.flagged, like, limit + 1, offset, agent], |r| list_item(r, &[]))
                .map_err(db_err)?;
            rows.map(|r| r.map(|(_, v)| v)).collect::<rusqlite::Result<Vec<_>>>().map_err(db_err)
        })?;
        Ok(offset_page("items", items, limit, offset))
    }

    /// One memory in full: every column (raw text), `entity:{id,name}|null`, `links:[{id, rel,
    /// dir, other, other_title, note}]` and `history:[{version, changed_by, changed_at, reason,
    /// data}]` (each a replaced version, newest first; the current one is the item itself).
    pub fn memory(&self, id: &str) -> Result<Value> {
        let n = memory_id(id)?;
        self.0.store.read(|c| {
            let row = c
                .query_row(
                    "SELECT m.kind, m.title, m.text, m.tags, m.importance, m.pinned, m.source, m.review, m.entity_id, e.name,
                            m.created_by, m.session_id, m.created_at, m.updated_by, m.updated_at, m.version,
                            m.deleted_at, m.deleted_by, m.deleted_reason
                     FROM memories m LEFT JOIN entities e ON e.id = m.entity_id WHERE m.id = ?1",
                    [n],
                    |r| {
                        Ok(json!({
                            "id": format!("m{n}"),
                            "kind": r.get::<_, String>(0)?,
                            "title": r.get::<_, String>(1)?,
                            "text": r.get::<_, String>(2)?,
                            "tags": tags(&r.get::<_, String>(3)?),
                            "importance": r.get::<_, i64>(4)?,
                            "pinned": r.get::<_, bool>(5)?,
                            "source": r.get::<_, String>(6)?,
                            "review": r.get::<_, Option<String>>(7)?,
                            "entity": item_ref('e', r.get(8)?, r.get(9)?),
                            "created_by": r.get::<_, String>(10)?,
                            "session": r.get::<_, Option<i64>>(11)?.map(|s| format!("s{s}")),
                            "created_at": r.get::<_, String>(12)?,
                            "updated_by": r.get::<_, String>(13)?,
                            "updated_at": r.get::<_, String>(14)?,
                            "version": r.get::<_, i64>(15)?,
                            "deleted_at": r.get::<_, Option<String>>(16)?,
                            "deleted_by": r.get::<_, Option<String>>(17)?,
                            "deleted_reason": r.get::<_, Option<String>>(18)?,
                        }))
                    },
                )
                .optional()
                .map_err(db_err)?;
            let mut o = row.ok_or_else(|| not_found(&format!("m{n}")))?;
            o["links"] = links(c, &format!("m{n}"))?;
            o["history"] = history(c, &format!("m{n}"))?;
            Ok(o)
        })
    }

    /// Saves a memory the human wrote (`source` human): no dedupe, never flagged. `{"id"}`.
    pub fn human_create_memory(&self, m: NewMemory) -> Result<Value> {
        self.human("api.memory.create", serde_json::to_value(&m)?, |who| {
            let text = m.text.trim();
            check_text(text)?;
            let title = match m.title.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
                Some(t) => check_title(t)?,
                None => remember::default_title(text),
            };
            let kind = m.kind.unwrap_or(MemoryKind::Fact);
            check_kind(kind)?;
            let tags = util::clean_tags(m.tags.as_deref().unwrap_or_default(), TAGS)?;
            let importance = check_importance(m.importance.unwrap_or(3))?;
            let entity = match &m.entity {
                Some(e) => Some(self.0.store.read(|c| util::resolve_entity(c, e))?.0),
                None => None,
            };
            let vec = self.0.embed.embed_one(memory_embed_text(&title, text, &tags));
            let id = self.write(|tx| {
                let ts = now();
                tx.execute(
                    "INSERT INTO memories(kind, title, text, tags, importance, pinned, entity_id, source, created_by, created_at, updated_by, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'human', ?8, ?9, ?8, ?9)",
                    params![kind.as_str(), title, text, Value::from(tags).to_string(), importance, m.pinned.unwrap_or(false), entity, who.agent, ts],
                )
                .map_err(db_err)?;
                let id = tx.last_insert_rowid();
                let (ty, summary) = match kind {
                    MemoryKind::Decision => ("decision.made", format!("decided m{id} \"{}\"", line(&title, 60))),
                    _ => ("memory.created", format!("remembered m{id} \"{}\" ({kind})", line(&title, 60))),
                };
                util::event(tx, who, ty, Some(ItemId::Memory(id)), entity, &summary, None)?;
                self.store_vec(tx, id, vec.as_deref())?;
                Ok(id)
            })?;
            Ok(json!({"id": format!("m{id}")}))
        })
    }

    /// Changes a memory as the human: `{"id", "version"}`. `"review": null` clears its flag.
    /// Once the human has edited it, agents' changes to it become proposals.
    pub fn human_patch_memory(&self, id: &str, p: MemoryPatch) -> Result<Value> {
        let n = memory_id(id)?;
        let mut args = serde_json::to_value(&p)?;
        args["id"] = id.into();
        self.human("api.memory.patch", args, |who| {
            let title = p.title.as_deref().map(str::trim).map(check_title).transpose()?;
            let text = p.text.as_deref().map(str::trim).map(|t| check_text(t).map(|()| t.to_string())).transpose()?;
            if let Some(k) = p.kind {
                check_kind(k)?;
            }
            let tags = p.tags.as_deref().map(|t| util::clean_tags(t, TAGS).map(|t| Value::from(t).to_string())).transpose()?;
            let importance = p.importance.map(check_importance).transpose()?;
            let entity = match &p.entity {
                Some(Some(e)) => Some(Some(self.0.store.read(|c| util::resolve_entity(c, e))?.0)),
                Some(None) => Some(None),
                None => None,
            };
            let clear_review = match &p.review {
                Some(None) => true,
                Some(Some(_)) => {
                    return Err(Error::invalid("review can only be cleared, not set").fix(r#"send "review": null to clear the flag"#));
                }
                None => false,
            };
            let ch = Change { kind: p.kind.map(|k| k.as_str().into()), title, text, tags, importance, entity, pinned: p.pinned, source: None, clear_review };
            if ch.kind.is_none()
                && ch.title.is_none()
                && ch.text.is_none()
                && ch.tags.is_none()
                && ch.importance.is_none()
                && ch.entity.is_none()
                && ch.pinned.is_none()
                && !clear_review
            {
                return Err(Error::invalid("nothing to change").fix(MEMORY_FIELDS));
            }
            self.edit_memory(who, n, ch, "edited by the human", |label| format!("updated m{n} {label}"))
        })
    }

    /// Writes old version `version` of a memory back as a new version: `{"id", "version"}`.
    /// Content, kind, tags, importance, pin, entity (unless purged since) and source come back;
    /// the review flag stays as it is.
    pub fn human_revert_memory(&self, id: &str, version: i64) -> Result<Value> {
        let n = memory_id(id)?;
        self.human("api.memory.revert", json!({"id": id, "version": version}), |who| {
            let (data, entity_exists) = self.0.store.read(|c| {
                let data: Option<String> = c
                    .query_row("SELECT data FROM memory_versions WHERE item_id = ?1 AND version = ?2", params![format!("m{n}"), version], |r| r.get(0))
                    .optional()
                    .map_err(db_err)?;
                let Some(data) = data else { return Ok((None, false)) };
                let d: Map<String, Value> = serde_json::from_str(&data)?;
                let entity = d.get("entity_id").and_then(Value::as_i64);
                let exists = match entity {
                    Some(e) => c.query_row("SELECT 1 FROM entities WHERE id = ?1", [e], |_| Ok(())).optional().map_err(db_err)?.is_some(),
                    None => false,
                };
                Ok((Some(d), exists))
            })?;
            let Some(d) = data else {
                return Err(Error::not_found(format!("m{n} has no stored version {version}"))
                    .fix(format!("pick a version from the history of GET /api/memories/m{n}")));
            };
            let s = |k: &str| d.get(k).and_then(Value::as_str).map(String::from);
            let ch = Change {
                kind: s("kind"),
                title: s("title"),
                text: s("text"),
                tags: d.get("tags").filter(|t| t.is_array()).map(Value::to_string),
                importance: d.get("importance").and_then(Value::as_i64),
                entity: Some(d.get("entity_id").and_then(Value::as_i64).filter(|_| entity_exists)),
                pinned: d.get("pinned").and_then(Value::as_i64).map(|p| p != 0),
                source: s("source"),
                clear_review: false,
            };
            self.edit_memory(who, n, ch, &format!("reverted to version {version}"), |label| format!("reverted m{n} to version {version}: {label}"))
        })
    }

    /// Soft-deletes a memory as the human (no budget, pinned ones too): `{"forgotten"}`.
    pub fn human_forget_memory(&self, id: &str, reason: Option<&str>) -> Result<Value> {
        let n = memory_id(id)?;
        let reason = reason.map(|r| line(r, 500)).filter(|r| !r.is_empty()).unwrap_or_else(|| "forgotten by the human".into());
        self.human("api.memory.forget", json!({"id": id, "reason": reason}), |who| {
            self.write(|tx| {
                let it = forget::load(tx, ItemId::Memory(n))?;
                match (it.found, it.deleted) {
                    (false, _) => Err(not_found(&format!("m{n}"))),
                    (true, true) => Err(Error::new(ErrorCode::Conflict, format!("m{n} is already forgotten"))
                        .fix(format!("POST /api/memories/m{n}/restore brings it back"))),
                    (true, false) => forget::set_deleted(tx, &it, Some(&now()), who, &reason),
                }
            })?;
            Ok(json!({"forgotten": format!("m{n}")}))
        })
    }

    /// Undoes a forget: `{"restored"}`.
    pub fn human_restore_memory(&self, id: &str) -> Result<Value> {
        let n = memory_id(id)?;
        self.human("api.memory.restore", json!({"id": id}), |who| {
            self.write(|tx| {
                let it = forget::load(tx, ItemId::Memory(n))?;
                match (it.found, it.deleted) {
                    (false, _) => Err(not_found(&format!("m{n}"))),
                    (true, false) => Err(Error::new(ErrorCode::Conflict, format!("m{n} is not forgotten")).fix("reload it")),
                    (true, true) => forget::set_deleted(tx, &it, None, who, "restored by the human"),
                }
            })?;
            Ok(json!({"restored": format!("m{n}")}))
        })
    }

    /// `{"items":[{id, kind, name, summary, status, importance, pinned, memories}],
    /// "next_cursor"}`: live entities, newest `updated_at` first; with `query`, names
    /// containing it first. `memories` counts its live memories.
    pub fn entities(&self, q: EntityList) -> Result<Value> {
        let limit = limit(q.limit, 50, 100);
        let offset = cursor(q.cursor.as_deref(), 'o')?.unwrap_or(0);
        let kind = q.kind.as_deref().map(str::parse::<EntityKind>).transpose().map_err(|e| e.fix(KINDS))?;
        let like = q.query.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(like_pattern);
        let items = self.0.store.read(|c| {
            let mut st = c
                .prepare_cached(
                    "SELECT x.id, x.kind, x.name, x.summary, x.status, x.importance, x.pinned,
                            (SELECT count(*) FROM memories WHERE entity_id = x.id AND deleted_at IS NULL)
                     FROM entities x WHERE x.deleted_at IS NULL AND (?1 IS NULL OR x.kind = ?1)
                       AND (?2 IS NULL OR x.name LIKE ?2 ESCAPE '\\' OR x.summary LIKE ?2 ESCAPE '\\')
                     ORDER BY x.name LIKE ?2 ESCAPE '\\' DESC, x.updated_at DESC, x.id DESC LIMIT ?3 OFFSET ?4",
                )
                .map_err(db_err)?;
            let rows = st
                .query_map(params![kind.map(EntityKind::as_str), like, limit + 1, offset], |r| {
                    Ok(json!({
                        "id": format!("e{}", r.get::<_, i64>(0)?),
                        "kind": r.get::<_, String>(1)?,
                        "name": r.get::<_, String>(2)?,
                        "summary": r.get::<_, String>(3)?,
                        "status": r.get::<_, Option<String>>(4)?,
                        "importance": r.get::<_, i64>(5)?,
                        "pinned": r.get::<_, bool>(6)?,
                        "memories": r.get::<_, i64>(7)?,
                    }))
                })
                .map_err(db_err)?;
            rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db_err)
        })?;
        Ok(offset_page("items", items, limit, offset))
    }

    /// One entity in full: every column, `memories:[{id, kind, title, updated_at}]` (20 newest
    /// live), `memories_total`, `links` and `history` as for a memory.
    pub fn entity(&self, id: &str) -> Result<Value> {
        let n = entity_id(id)?;
        self.0.store.read(|c| {
            let row = c
                .query_row(
                    "SELECT kind, name, summary, status, importance, pinned, source, created_by, session_id, created_at,
                            updated_by, updated_at, version, deleted_at, deleted_by, deleted_reason
                     FROM entities WHERE id = ?1",
                    [n],
                    |r| {
                        Ok(json!({
                            "id": format!("e{n}"),
                            "kind": r.get::<_, String>(0)?,
                            "name": r.get::<_, String>(1)?,
                            "summary": r.get::<_, String>(2)?,
                            "status": r.get::<_, Option<String>>(3)?,
                            "importance": r.get::<_, i64>(4)?,
                            "pinned": r.get::<_, bool>(5)?,
                            "source": r.get::<_, String>(6)?,
                            "created_by": r.get::<_, String>(7)?,
                            "session": r.get::<_, Option<i64>>(8)?.map(|s| format!("s{s}")),
                            "created_at": r.get::<_, String>(9)?,
                            "updated_by": r.get::<_, String>(10)?,
                            "updated_at": r.get::<_, String>(11)?,
                            "version": r.get::<_, i64>(12)?,
                            "deleted_at": r.get::<_, Option<String>>(13)?,
                            "deleted_by": r.get::<_, Option<String>>(14)?,
                            "deleted_reason": r.get::<_, Option<String>>(15)?,
                        }))
                    },
                )
                .optional()
                .map_err(db_err)?;
            let mut o = row.ok_or_else(|| not_found(&format!("e{n}")))?;
            let mut st = c
                .prepare_cached(
                    "SELECT id, kind, title, updated_at, count(*) OVER () FROM memories WHERE entity_id = ?1 AND deleted_at IS NULL
                     ORDER BY updated_at DESC LIMIT 20",
                )
                .map_err(db_err)?;
            let mut total = 0i64;
            let mems: Vec<Value> = st
                .query_map([n], |r| {
                    total = r.get(4)?;
                    Ok(json!({"id": format!("m{}", r.get::<_, i64>(0)?), "kind": r.get::<_, String>(1)?, "title": r.get::<_, String>(2)?, "updated_at": r.get::<_, String>(3)?}))
                })
                .map_err(db_err)?
                .collect::<rusqlite::Result<_>>()
                .map_err(db_err)?;
            o["memories"] = mems.into();
            o["memories_total"] = total.into();
            o["links"] = links(c, &format!("e{n}"))?;
            o["history"] = history(c, &format!("e{n}"))?;
            Ok(o)
        })
    }

    /// Changes an entity as the human: `{"id", "version"}`.
    pub fn human_patch_entity(&self, id: &str, p: EntityPatch) -> Result<Value> {
        let n = entity_id(id)?;
        let mut args = serde_json::to_value(&p)?;
        args["id"] = id.into();
        self.human("api.entity.patch", args, |who| {
            self.edit_entity(who, n, &p, "edited by the human", |kind, name| format!("updated {kind} e{n} \"{name}\""))
        })
    }

    /// Writes old version `version` of an entity back as a new version: `{"id", "version"}`.
    /// Name, summary, status, importance and pin come back; the kind stays.
    pub fn human_revert_entity(&self, id: &str, version: i64) -> Result<Value> {
        let n = entity_id(id)?;
        self.human("api.entity.revert", json!({"id": id, "version": version}), |who| {
            let data: Option<String> = self.0.store.read(|c| {
                c.query_row("SELECT data FROM memory_versions WHERE item_id = ?1 AND version = ?2", params![format!("e{n}"), version], |r| r.get(0))
                    .optional()
                    .map_err(db_err)
            })?;
            let Some(data) = data else {
                return Err(Error::not_found(format!("e{n} has no stored version {version}"))
                    .fix(format!("pick a version from the history of GET /api/entities/e{n}")));
            };
            let d: Map<String, Value> = serde_json::from_str(&data)?;
            let s = |k: &str| d.get(k).and_then(Value::as_str).map(String::from);
            let p = EntityPatch {
                name: s("name"),
                summary: s("summary"),
                status: Some(s("status").unwrap_or_default()),
                importance: d.get("importance").and_then(Value::as_u64).and_then(|i| u8::try_from(i).ok()),
                pinned: d.get("pinned").and_then(Value::as_i64).map(|p| p != 0),
            };
            let reason = format!("reverted to version {version}");
            self.edit_entity(who, n, &p, &reason, |kind, name| format!("reverted {kind} e{n} \"{name}\" to version {version}"))
        })
    }

    /// Applies `p` to live entity `n` as a new version (`reason` in its history) and records
    /// `entity.updated` with `summary(kind, name)`.
    fn edit_entity(&self, who: &Who, n: i64, p: &EntityPatch, reason: &str, summary: impl Fn(&str, &str) -> String) -> Result<Value> {
        let name = p.name.as_deref().map(|s| line(s, 1000));
        if name.as_ref().is_some_and(|s| !(1..=200).contains(&s.chars().count())) {
            return Err(Error::invalid("name must be 1-200 chars").fix("give the entity a name of at most 200 chars"));
        }
        let summary_text = p.summary.as_deref().map(str::trim);
        if summary_text.is_some_and(|s| s.chars().count() > 2000) {
            return Err(Error::invalid("summary is longer than 2000 chars").fix("shorten it; put details in memories"));
        }
        if p.status.as_ref().is_some_and(|s| s.chars().count() > 200) {
            return Err(Error::invalid("status is longer than 200 chars").fix("keep the status to one short line"));
        }
        let status = p.status.as_deref().map(|s| line(s, 200));
        let importance = p.importance.map(check_importance).transpose()?;
        if name.is_none() && summary_text.is_none() && status.is_none() && importance.is_none() && p.pinned.is_none() {
            return Err(Error::invalid("nothing to change").fix("send at least one of name, summary, status, importance, pinned"));
        }
        let (version, reembed) = self.write(|tx| {
            let old: Option<(String, String, String, bool)> = tx
                .query_row("SELECT kind, name, summary, deleted_at IS NOT NULL FROM entities WHERE id = ?1", [n], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                })
                .optional()
                .map_err(db_err)?;
            let Some((kind, old_name, old_summary, deleted)) = old else { return Err(not_found(&format!("e{n}"))) };
            if deleted {
                return Err(Error::new(ErrorCode::Conflict, format!("e{n} is forgotten")).fix("restore it before editing"));
            }
            if let Some(name) = name.as_deref().filter(|m| !m.eq_ignore_ascii_case(&old_name)) {
                let clash: Option<i64> = tx
                    .query_row(
                        "SELECT id FROM entities WHERE kind = ?1 AND name = ?2 COLLATE NOCASE AND deleted_at IS NULL AND id <> ?3",
                        params![kind, name, n],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(db_err)?;
                if let Some(other) = clash {
                    return Err(Error::new(ErrorCode::Conflict, format!("{kind} \"{name}\" already exists as e{other}"))
                        .fix(format!("edit e{other} instead, or choose another name")));
                }
            }
            util::version_entity(tx, n, who, reason)?;
            tx.execute(
                "UPDATE entities SET name = coalesce(?2, name), summary = coalesce(?3, summary),
                        status = CASE WHEN ?4 THEN nullif(?5, '') ELSE status END, importance = coalesce(?6, importance),
                        pinned = coalesce(?7, pinned), updated_by = ?8, updated_at = ?9, version = version + 1
                 WHERE id = ?1",
                params![n, name, summary_text, status.is_some(), status, importance, p.pinned, who.agent, now()],
            )
            .map_err(db_err)?;
            let (name, version): (String, i64) =
                tx.query_row("SELECT name, version FROM entities WHERE id = ?1", [n], |r| Ok((r.get(0)?, r.get(1)?))).map_err(db_err)?;
            util::event(tx, who, "entity.updated", Some(ItemId::Entity(n)), Some(n), &summary(&kind, &name), None)?;
            let reembed = name != old_name || summary_text.is_some_and(|s| s != old_summary);
            Ok((version, reembed))
        })?;
        if reembed {
            link::embed_entities(self, &[n]);
        }
        Ok(json!({"id": format!("e{n}"), "version": version}))
    }

    /// `{"events":[{id, ts, type, agent, session, item, summary, data}], "next_cursor"}`, newest
    /// first. Without `types`, `tool.called` and `note` only with `calls`.
    pub fn timeline(&self, q: TimelineList) -> Result<Value> {
        let limit = limit(q.limit, 100, 200);
        let mut sql = String::from("SELECT id, ts, type, agent_id, session_id, item_id, summary, data FROM events WHERE 1 = 1");
        let mut args: Vec<Sql> = Vec::new();
        if let Some(before) = cursor(q.cursor.as_deref(), 'b')? {
            sql += " AND id < ?";
            args.push(Sql::Integer(before));
        }
        let types: Vec<&str> = q.types.as_deref().unwrap_or_default().split(',').map(str::trim).filter(|t| !t.is_empty()).collect();
        if let Some(bad) = types.iter().find(|t| !EVENT_TYPES.contains(t)) {
            return Err(Error::invalid(format!("unknown event type '{bad}'")).fix(format!("use any of: {}", EVENT_TYPES.join(", "))));
        }
        if !types.is_empty() {
            sql += " AND type IN (SELECT value FROM json_each(?))";
            args.push(Sql::Text(Value::from(types).to_string()));
        } else if q.calls != Some(true) && q.tool.is_none() {
            sql += " AND type NOT IN ('tool.called', 'note')";
        }
        if let Some(a) = &q.agent {
            sql += " AND agent_id = ?";
            args.push(Sql::Text(agentsuite_core::slug(a)));
        }
        if let Some(t) = &q.tool {
            sql += " AND type = 'tool.called' AND json_extract(data, '$.tool') = ?";
            args.push(Sql::Text(t.trim().replace('.', "_")));
        }
        if let Some(s) = &q.session {
            let Ok(ItemId::Session(n)) = s.parse::<ItemId>() else {
                return Err(Error::invalid(format!("'{s}' is not a session id")).fix("pass a session id like s5"));
            };
            sql += " AND session_id = ?";
            args.push(Sql::Integer(n));
        }
        if let Some(e) = &q.entity {
            let (id, _) = self.0.store.read(|c| util::resolve_entity(c, e))?;
            sql += " AND entity_id = ?";
            args.push(Sql::Integer(id));
        }
        sql += " ORDER BY id DESC LIMIT ?";
        args.push(Sql::Integer(limit + 1));
        let events = self.0.store.read(|c| {
            let mut st = c.prepare_cached(&sql).map_err(db_err)?;
            let rows = st
                .query_map(params_from_iter(args), |r| {
                    let data: Option<String> = r.get(7)?;
                    Ok(json!({
                        "id": format!("t{}", r.get::<_, i64>(0)?),
                        "ts": r.get::<_, String>(1)?,
                        "type": r.get::<_, String>(2)?,
                        "agent": r.get::<_, Option<String>>(3)?,
                        "session": r.get::<_, Option<i64>>(4)?.map(|s| format!("s{s}")),
                        "item": r.get::<_, Option<String>>(5)?,
                        "summary": r.get::<_, String>(6)?,
                        "data": data.and_then(|d| serde_json::from_str::<Value>(&d).ok()),
                    }))
                })
                .map_err(db_err)?;
            rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db_err)
        })?;
        Ok(keyset("events", events, limit, 't'))
    }

    /// Re-embeds memory `id` (or leaves it to the backfill when no model is ready).
    fn store_vec(&self, c: &Connection, id: i64, vec: Option<&[f32]>) -> Result<()> {
        match vec {
            Some(v) if util::has_table(c, "memory_vec")? => self.put_vec(c, "memory_vec", id, v),
            _ => {
                self.drop_vec(c, "memory_vec", id)?;
                self.0.backfill_due.store(true, Ordering::SeqCst);
                Ok(())
            }
        }
    }

    /// Applies `ch` to live memory `n` as a new version (`reason` in its history) and records
    /// `memory.updated` with `summary(<quoted title>)`.
    fn edit_memory(&self, who: &Who, n: i64, ch: Change, reason: &str, summary: impl Fn(&str) -> String) -> Result<Value> {
        let cur: Option<(String, String, String, bool)> = self.0.store.read(|c| {
            c.query_row("SELECT title, text, tags, deleted_at IS NOT NULL FROM memories WHERE id = ?1", [n], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })
            .optional()
            .map_err(db_err)
        })?;
        let Some((title, text, tags, deleted)) = cur else { return Err(not_found(&format!("m{n}"))) };
        let forgotten = || {
            Error::new(ErrorCode::Conflict, format!("m{n} is forgotten; restore it before editing"))
                .fix(format!("POST /api/memories/m{n}/restore"))
        };
        if deleted {
            return Err(forgotten());
        }
        let reembed = ch.title.is_some() || ch.text.is_some() || ch.tags.is_some();
        let vec = reembed
            .then(|| {
                let tags: Vec<String> = serde_json::from_str(ch.tags.as_deref().unwrap_or(&tags)).unwrap_or_default();
                self.0.embed.embed_one(memory_embed_text(ch.title.as_deref().unwrap_or(&title), ch.text.as_deref().unwrap_or(&text), &tags))
            })
            .flatten();
        let version = self.write(|tx| {
            util::version_memory(tx, n, who, reason)?;
            let changed = tx
                .execute(
                    "UPDATE memories SET kind = coalesce(?2, kind), title = coalesce(?3, title), text = coalesce(?4, text),
                            tags = coalesce(?5, tags), importance = coalesce(?6, importance),
                            entity_id = CASE WHEN ?7 THEN ?8 ELSE entity_id END, pinned = coalesce(?9, pinned),
                            source = coalesce(?10, source), review = CASE WHEN ?11 THEN NULL ELSE review END,
                            updated_by = ?12, updated_at = ?13, version = version + 1
                     WHERE id = ?1 AND deleted_at IS NULL",
                    params![
                        n,
                        ch.kind,
                        ch.title,
                        ch.text,
                        ch.tags,
                        ch.importance,
                        ch.entity.is_some(),
                        ch.entity.flatten(),
                        ch.pinned,
                        ch.source,
                        ch.clear_review,
                        who.agent,
                        now()
                    ],
                )
                .map_err(db_err)?;
            if changed == 0 {
                return Err(forgotten());
            }
            let (title, source, entity, version): (String, String, Option<i64>, i64) = tx
                .query_row("SELECT title, source, entity_id, version FROM memories WHERE id = ?1", [n], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                })
                .map_err(db_err)?;
            let label = if source == "untrusted" { "[untrusted]".to_string() } else { format!("\"{}\"", line(&title, 60)) };
            util::event(tx, who, "memory.updated", Some(ItemId::Memory(n)), entity, &summary(&label), None)?;
            if reembed {
                self.store_vec(tx, n, vec.as_deref())?;
            }
            Ok(version)
        })?;
        Ok(json!({"id": format!("m{n}"), "version": version}))
    }
}

const MEMORY_COLS: &str = "m.id, m.kind, m.title, m.text, m.entity_id, e.name, m.tags, m.importance, m.pinned, m.source, m.review,
                           m.created_by, m.updated_by, m.updated_at, m.deleted_at";

/// One row of [`MEMORY_COLS`] as a list item, with a snippet around the first of `terms`.
fn list_item(r: &Row, terms: &[String]) -> rusqlite::Result<(i64, Value)> {
    let id: i64 = r.get(0)?;
    let v = json!({
        "id": format!("m{id}"),
        "kind": r.get::<_, String>(1)?,
        "title": r.get::<_, String>(2)?,
        "snippet": search::snippet(&r.get::<_, String>(3)?, terms),
        "entity": item_ref('e', r.get(4)?, r.get(5)?),
        "tags": tags(&r.get::<_, String>(6)?),
        "importance": r.get::<_, i64>(7)?,
        "pinned": r.get::<_, bool>(8)?,
        "source": r.get::<_, String>(9)?,
        "review": r.get::<_, Option<String>>(10)?,
        "created_by": r.get::<_, String>(11)?,
        "updated_by": r.get::<_, String>(12)?,
        "updated_at": r.get::<_, String>(13)?,
        "deleted_at": r.get::<_, Option<String>>(14)?,
    });
    Ok((id, v))
}

/// Live links touching `item`: `[{id, rel, dir: "out"|"in", other, other_title, note}]`.
fn links(c: &Connection, item: &str) -> Result<Value> {
    let mut st = c
        .prepare_cached(
            "SELECT id, rel, dir, other, note,
                    CASE substr(other, 1, 1)
                      WHEN 'm' THEN (SELECT title FROM memories WHERE id = CAST(substr(other, 2) AS INTEGER))
                      WHEN 'e' THEN (SELECT name FROM entities WHERE id = CAST(substr(other, 2) AS INTEGER)) END
             FROM (SELECT id, rel, 'out' AS dir, dst AS other, note FROM links WHERE src = ?1 AND deleted_at IS NULL
                   UNION ALL
                   SELECT id, rel, 'in', src, note FROM links WHERE dst = ?1 AND deleted_at IS NULL)
             ORDER BY id DESC LIMIT 200",
        )
        .map_err(db_err)?;
    let rows = st
        .query_map([item], |r| {
            Ok(json!({
                "id": format!("l{}", r.get::<_, i64>(0)?),
                "rel": r.get::<_, String>(1)?,
                "dir": r.get::<_, String>(2)?,
                "other": r.get::<_, String>(3)?,
                "other_title": r.get::<_, Option<String>>(5)?,
                "note": r.get::<_, Option<String>>(4)?,
            }))
        })
        .map_err(db_err)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db_err)?.into())
}

/// Replaced versions of `item`, newest first: `[{version, changed_by, changed_at, reason, data}]`.
pub(crate) fn history(c: &Connection, item: &str) -> Result<Value> {
    let mut st = c
        .prepare_cached(
            "SELECT version, changed_by, changed_at, reason, data FROM memory_versions WHERE item_id = ?1 ORDER BY version DESC LIMIT 200",
        )
        .map_err(db_err)?;
    let rows = st
        .query_map([item], |r| {
            Ok(json!({
                "version": r.get::<_, i64>(0)?,
                "changed_by": r.get::<_, String>(1)?,
                "changed_at": r.get::<_, String>(2)?,
                "reason": r.get::<_, Option<String>>(3)?,
                "data": serde_json::from_str::<Value>(&r.get::<_, String>(4)?).unwrap_or(Value::Null),
            }))
        })
        .map_err(db_err)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db_err)?.into())
}

/// `{"id":"e7","name":..}` (prefix `e`), or null.
pub(crate) fn item_ref(prefix: char, id: Option<i64>, name: Option<String>) -> Value {
    id.map_or(Value::Null, |id| json!({"id": format!("{prefix}{id}"), "name": name}))
}

fn tags(json: &str) -> Value {
    serde_json::from_str(json).unwrap_or_else(|_| json!([]))
}

/// `%text%` for `LIKE … ESCAPE '\'`, with the user's `%`, `_` and `\` taken literally.
pub(crate) fn like_pattern(s: &str) -> String {
    let escaped = s.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
    format!("%{escaped}%")
}

pub(crate) fn limit(l: Option<u32>, default: u32, max: u32) -> i64 {
    i64::from(l.unwrap_or(default).clamp(1, max))
}

/// The number in a cursor this API issued (`b42` before id 42, `o50` offset 50).
pub(crate) fn cursor(c: Option<&str>, prefix: char) -> Result<Option<i64>> {
    c.map(|c| {
        c.strip_prefix(prefix).and_then(|n| n.parse::<i64>().ok()).filter(|n| *n >= 0).ok_or_else(|| {
            Error::invalid(format!("cursor '{c}' was not issued by this list")).fix("pass next_cursor from the previous page, or no cursor")
        })
    })
    .transpose()
}

/// A page fetched with `limit + 1` rows newest first by id: `{key: [...], "next_cursor"}`.
pub(crate) fn keyset(key: &str, mut rows: Vec<Value>, limit: i64, prefix: char) -> Value {
    let more = rows.len() as i64 > limit;
    rows.truncate(limit as usize);
    let next = rows
        .last()
        .filter(|_| more)
        .and_then(|r| r["id"].as_str()?.strip_prefix(prefix).map(|n| format!("b{n}")));
    json!({key: rows, "next_cursor": next})
}

/// A page fetched with `limit + 1` rows at `offset`: `{key: [...], "next_cursor"}`.
// ponytail: offset paging skips or repeats a row when the list changes between pages; switch to
// keyset (updated_at, id) cursors if that shows in the app.
fn offset_page(key: &str, mut rows: Vec<Value>, limit: i64, offset: i64) -> Value {
    let more = rows.len() as i64 > limit;
    rows.truncate(limit as usize);
    json!({key: rows, "next_cursor": more.then(|| format!("o{}", offset + limit))})
}

fn memory_id(id: &str) -> Result<i64> {
    match id.parse::<ItemId>() {
        Ok(ItemId::Memory(n)) => Ok(n),
        _ => Err(Error::invalid(format!("'{id}' is not a memory id")).fix("pass a memory id like m42")),
    }
}

fn entity_id(id: &str) -> Result<i64> {
    match id.parse::<ItemId>() {
        Ok(ItemId::Entity(n)) => Ok(n),
        _ => Err(Error::invalid(format!("'{id}' is not an entity id")).fix("pass an entity id like e7")),
    }
}

fn not_found(id: &str) -> Error {
    Error::not_found(format!("{id} not found: it never existed, or was purged 30 days after being forgotten")).fix("reload the list")
}

fn check_text(text: &str) -> Result<()> {
    match text.chars().count() {
        0 => Err(Error::invalid("text is empty").fix("write the memory's text")),
        n if n > 16000 => Err(Error::invalid(format!("text is {n} chars; max 16000")).fix("split it into several memories")),
        _ => Ok(()),
    }
}

fn check_title(title: &str) -> Result<String> {
    match title.chars().count() {
        0 => Err(Error::invalid("title is empty").fix("write a title, or leave it out to use the first sentence")),
        n if n > 200 => Err(Error::invalid("title is longer than 200 chars").fix("shorten the title")),
        _ => Ok(line(title, 200)),
    }
}

fn check_kind(kind: MemoryKind) -> Result<()> {
    if kind == MemoryKind::Digest {
        return Err(Error::invalid("kind digest is reserved for digests the daemon writes").fix("use fact, decision, lesson, howto, profile, preference or focus"));
    }
    Ok(())
}

fn check_importance(i: u8) -> Result<i64> {
    if !(1..=5).contains(&i) {
        return Err(Error::invalid(format!("importance {i} is out of range")).fix("use 1 (low) to 5 (high)"));
    }
    Ok(i64::from(i))
}


/// Query of `GET /api/inbox`.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InboxList {
    /// Dismissed items (true) instead of the ones still news (default).
    pub dismissed: Option<bool>,
    /// 1-100, default 50.
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}

impl Brain {
    /// `{"items":[{id, kind, summary, data, project: {id, name} | null, created_at,
    /// dismissed_at}], "next_cursor"}`, newest first: what the watcher saw (`files_changed`,
    /// `download`, `note_edited`, `note_invalid`). Raw text (file names come from outside; the
    /// app shows them as text). The `approval` items that echo the human's own decisions to the
    /// agents are left out: they are the agents' news, not the human's.
    pub fn inbox(&self, q: InboxList) -> Result<Value> {
        let limit = limit(q.limit, 50, 100);
        let before = cursor(q.cursor.as_deref(), 'b')?;
        let rows = self.0.store.read(|c| {
            let mut st = c
                .prepare_cached(
                    "SELECT i.id, i.kind, i.summary, i.data, i.project_id, e.name, i.created_at, i.dismissed_at
                     FROM inbox i LEFT JOIN entities e ON e.id = i.project_id
                     WHERE (i.dismissed_at IS NOT NULL) = ?1 AND i.kind <> 'approval' AND (?2 IS NULL OR i.id < ?2)
                     ORDER BY i.id DESC LIMIT ?3",
                )
                .map_err(db_err)?;
            let rows = st.query_map(params![q.dismissed.unwrap_or(false), before, limit + 1], |r| {
                let data: Option<String> = r.get(3)?;
                Ok(json!({
                    "id": format!("i{}", r.get::<_, i64>(0)?),
                    "kind": r.get::<_, String>(1)?,
                    "summary": r.get::<_, String>(2)?,
                    "data": data.and_then(|d| serde_json::from_str::<Value>(&d).ok()),
                    "project": item_ref('e', r.get(4)?, r.get(5)?),
                    "created_at": r.get::<_, String>(6)?,
                    "dismissed_at": r.get::<_, Option<String>>(7)?,
                }))
            });
            rows.and_then(|r| r.collect::<rusqlite::Result<Vec<_>>>()).map_err(db_err)
        })?;
        Ok(keyset("items", rows, limit, 'i'))
    }

    /// Dismisses inbox item `id` (`i30`): it leaves the app's inbox and no briefing shows it
    /// again. `{"dismissed"}`. An `approval` item is refused: it is how the agents learn the
    /// human's decision and note.
    pub fn human_dismiss_inbox(&self, id: &str) -> Result<Value> {
        let Ok(ItemId::Inbox(n)) = id.parse::<ItemId>() else {
            return Err(Error::invalid(format!("'{id}' is not an inbox item id")).fix("pass an id like i30 from GET /api/inbox"));
        };
        self.human("api.inbox.dismiss", json!({"id": id}), |_| {
            let done = self.write(|tx| {
                tx.execute("UPDATE inbox SET dismissed_at = ?2 WHERE id = ?1 AND dismissed_at IS NULL AND kind <> 'approval'", params![n, now()]).map_err(db_err)
            })?;
            if done == 0 {
                let kind = self.0.store.read(|c| c.query_row("SELECT kind FROM inbox WHERE id = ?1", [n], |r| r.get::<_, String>(0)).optional().map_err(db_err))?;
                return Err(match kind.as_deref() {
                    None => not_found(&format!("i{n}")),
                    Some("approval") => Error::invalid(format!("i{n} tells the agents what you decided on an approval: it stays for their briefings"))
                        .fix("see your decisions with GET /api/approvals?status=approved (or denied)"),
                    Some(_) => Error::new(ErrorCode::Conflict, format!("i{n} is already dismissed")).fix("reload the inbox"),
                });
            }
            Ok(json!({"dismissed": format!("i{n}")}))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn like_patterns_and_cursors() {
        assert_eq!(like_pattern(r"50%_a\b"), r"%50\%\_a\\b%");
        assert_eq!(cursor(Some("o50"), 'o').unwrap(), Some(50));
        assert_eq!(cursor(None, 'b').unwrap(), None);
        assert!(cursor(Some("b5"), 'o').is_err() && cursor(Some("o-1"), 'o').is_err());
        let p: MemoryPatch = serde_json::from_str(r#"{"review":null,"title":"t"}"#).unwrap();
        assert_eq!((p.review, p.entity, p.title.as_deref()), (Some(None), None, Some("t")));
        assert!(serde_json::from_str::<MemoryPatch>(r#"{"nope":1}"#).is_err());
    }
}
