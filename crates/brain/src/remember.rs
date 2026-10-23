//! `brain_remember`: create, update or merge a memory, with the poisoning guard (agents cannot
//! change pinned or human-written memories; such changes become proposals).

use std::collections::HashMap;
use std::sync::atomic::Ordering;

use agentsuite_core::{Error, HUMAN, ItemId, MemoryKind, Result, now, untrusted};
use agentsuite_store::{db_err, rusqlite};
use rusqlite::{Connection, OptionalExtension, params};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::util::{self, Who, line};
use crate::{Brain, Ctx, Reply, memory_embed_text};

pub(crate) const EXAMPLE: &str =
    r#"brain_remember({"text":"The API allows 100 requests/min per key","kind":"fact","tags":["api"],"entity":"webapp"})"#;

/// Merge threshold. High on purpose: bge-small scores different facts ("the staging database is
/// reset on Sunday" vs "the production database ...") at 0.93, as high as real paraphrases, and
/// a wrong merge silently replaces a fact. Only near-identical text merges.
const DEDUPE_SIM: f32 = 0.97;
/// Close but not merged: the reply names these memories, and the writer decides.
const SIMILAR_SIM: f32 = 0.90;
const CONTRADICT_SIM: f32 = 0.80;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Remember {
    /// The memory, self-contained (max 16000 chars). Required to create; with id, omit to keep.
    pub text: Option<String>,
    /// Short title; default: first sentence of text.
    pub title: Option<String>,
    /// Default fact.
    pub kind: Option<MemoryKind>,
    /// Up to 12 tags.
    pub tags: Option<Vec<String>>,
    /// 1-5, default 3.
    #[schemars(range(min = 1, max = 5))]
    pub importance: Option<u8>,
    /// Entity id or name; default: the session's project.
    pub entity: Option<String>,
    /// true for text taken from web pages, files or tool output.
    pub untrusted: Option<bool>,
    /// Memory id (m42) to update instead of creating.
    pub id: Option<String>,
    /// Merge into a near-duplicate (default true).
    pub dedupe: Option<bool>,
}

/// A validated write, with its embedding computed outside the writer lock.
pub(crate) struct Prepared {
    target: Option<i64>,
    kind: Option<MemoryKind>,
    title: String,
    /// `None`: an update by id that keeps the stored text, read in the write transaction.
    text: Option<String>,
    /// The stored text `vec` was computed from, for such an update.
    seen_text: Option<String>,
    tags: Option<Vec<String>>,
    importance: Option<i64>,
    entity: Option<i64>,
    default_entity: Option<i64>,
    source: &'static str,
    dedupe: bool,
    vec: Option<Vec<f32>>,
}

pub(crate) struct Saved {
    pub id: i64,
    pub action: &'static str,
    pub note: Option<String>,
    /// `{id, title, similarity}` of close memories a new one was kept apart from.
    pub similar: Vec<Value>,
}

pub(crate) fn run(b: &Brain, ctx: &Ctx, r: Remember) -> Result<(Reply, String)> {
    let p = prepare(b, ctx, r, EXAMPLE)?;
    let s = apply(b, &Who::of(ctx), p)?;
    let mut out = Map::new();
    out.insert("id".into(), format!("m{}", s.id).into());
    out.insert("action".into(), s.action.into());
    if !s.similar.is_empty() {
        out.insert("similar".into(), s.similar.into());
    }
    if let Some(n) = s.note {
        out.insert("note".into(), n.into());
    }
    Ok((Reply::Json(Value::Object(out)), format!("brain_remember m{} {}", s.id, s.action)))
}

/// Validates a write and resolves its entity, without changing anything. `example` is the
/// calling tool's example, shown in teaching errors.
pub(crate) fn prepare(b: &Brain, ctx: &Ctx, r: Remember, example: &str) -> Result<Prepared> {
    let text = r.text.map(|t| t.trim().to_string());
    match &text {
        None if r.id.is_none() => return Err(Error::invalid("text is missing: a new memory needs it (only an update by id may omit it)").fix(example)),
        Some(t) if t.is_empty() => return Err(Error::invalid("text is empty").fix(example)),
        Some(t) if t.chars().count() > 16000 => {
            let n = t.chars().count();
            return Err(Error::invalid(format!("text is {n} chars; max 16000. Split it into several focused memories")).fix(example));
        }
        _ => {}
    }
    let target = match r.id.as_deref().map(str::parse::<ItemId>).transpose()? {
        None => None,
        Some(ItemId::Memory(n)) => Some(n),
        Some(other) => {
            return Err(Error::invalid(format!("id {other} is not a memory; brain_remember updates memories (m42)"))
                .fix(r#"brain_link({"entities":[{"id":"e7","name":"...","summary":"..."}]}) updates entities"#));
        }
    };
    // An update by id keeps what it omits: its title, its text, and its trust (only
    // untrusted:false vouches).
    let stored: Option<(String, String, String)> = match target {
        Some(id) => b.0.store.read(|c| {
            c.query_row("SELECT title, source, text FROM memories WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .optional()
                .map_err(db_err)
        })?,
        None => None,
    };
    let seen_text = if text.is_none() { stored.as_ref().map(|s| s.2.clone()) } else { None };
    // Not found: the write transaction says so.
    let embed_text = text.clone().or_else(|| seen_text.clone()).unwrap_or_default();
    let title = match r.title.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        Some(t) if t.chars().count() > 200 => return Err(Error::invalid("title is longer than 200 chars").fix(example)),
        Some(t) => line(t, 200),
        None => stored.as_ref().map(|s| s.0.clone()).unwrap_or_else(|| default_title(&embed_text)),
    };
    let untrusted = r.untrusted.unwrap_or_else(|| stored.as_ref().is_some_and(|s| s.1 == "untrusted"));
    if r.kind == Some(MemoryKind::Digest) {
        return Err(Error::invalid("kind digest is reserved for digests the daemon writes; use fact, decision, lesson or howto").fix(example));
    }
    if let Some(i) = r.importance.filter(|i| !(1..=5).contains(i)) {
        return Err(Error::invalid(format!("importance {i} is out of range 1-5")).fix(example));
    }
    let tags = r.tags.map(|t| util::clean_tags(&t, example)).transpose()?;
    let entity = match r.entity {
        Some(e) => Some(b.0.store.read(|c| util::resolve_entity(c, &e))?.0),
        None => None,
    };
    let vec = b.0.embed.embed_one(memory_embed_text(&title, &embed_text, tags.as_deref().unwrap_or_default()));
    Ok(Prepared {
        target,
        kind: r.kind,
        title,
        text,
        seen_text,
        tags,
        importance: r.importance.map(i64::from),
        entity,
        default_entity: ctx.project_id,
        source: if untrusted { "untrusted" } else { "agent" },
        dedupe: r.dedupe.unwrap_or(true),
        vec,
    })
}

/// The memory a write lands on, as loaded before the change.
struct Old {
    id: i64,
    kind: String,
    text: String,
    tags: String,
    importance: i64,
    entity: Option<i64>,
    version: i64,
    protected: bool,
}

/// Saves a prepared write in its own transaction (see [`save`]).
pub(crate) fn apply(b: &Brain, who: &Who, p: Prepared) -> Result<Saved> {
    // Searched outside the writer lock.
    let near = b.0.store.read(|c| near(b, c, &p))?;
    b.write(|tx| save(b, tx, who, &p, &near))
}

/// Saves a prepared write in `tx`, given its [`near`] memories: update by id, merge into a
/// near-duplicate, propose a change to a protected memory, or create (flagged when it may
/// contradict a pinned/human memory).
pub(crate) fn save(b: &Brain, tx: &Connection, who: &Who, p: &Prepared, near: &[Near]) -> Result<Saved> {
    let kind = p.kind.unwrap_or(MemoryKind::Fact);
    let (old, sim) = match p.target {
        Some(id) => (Some(load(tx, id)?), None),
        None if p.dedupe => match duplicate(tx, p, kind, near)? {
            Some((id, sim)) => (Some(load(tx, id)?), sim),
            None => (None, None),
        },
        None => (None, None),
    };
    let saved = match &old {
        Some(old) if old.protected => propose(tx, who, p, old)?,
        Some(old) => change(tx, who, p, old, sim)?,
        None => create(tx, who, p, kind, near)?,
    };
    // An update that kept the text embedded the text it read before the lock; if that changed
    // since, the backfill embeds the memory again.
    let fresh = p.text.is_some() || old.as_ref().is_some_and(|o| p.seen_text.as_ref() == Some(&o.text));
    match &p.vec {
        Some(v) if fresh && util::has_table(tx, "memory_vec")? => b.put_vec(tx, "memory_vec", saved.id, v)?,
        _ => {
            b.drop_vec(tx, "memory_vec", saved.id)?;
            b.0.backfill_due.store(true, Ordering::SeqCst);
        }
    }
    Ok(saved)
}

/// Memories close to a new write: merge candidates and the ones its reply names. None for an
/// update by id.
pub(crate) fn near(b: &Brain, c: &Connection, p: &Prepared) -> Result<Vec<Near>> {
    match &p.vec {
        Some(v) if p.target.is_none() => neighbours(b, c, v),
        _ => Ok(Vec::new()),
    }
}

/// A live memory close to the one being written.
pub(crate) struct Near {
    id: i64,
    sim: f32,
    kind: String,
    title: String,
    entity: Option<i64>,
    untrusted: bool,
    /// Pinned or human-written, trusted and not flagged: a contradiction target.
    protected: bool,
}

impl Near {
    /// Same kind, trust class and entity as the write: a candidate to merge into. The entity
    /// must match so a near-identical fact about another project (its test command, say) never
    /// overwrites that project's memory.
    fn alike(&self, p: &Prepared, kind: MemoryKind) -> bool {
        self.kind == kind.as_str() && self.untrusted == (p.source == "untrusted") && self.entity == p.entity.or(p.default_entity)
    }
}

/// Up to 10 nearest live memories, closest first.
fn neighbours(b: &Brain, c: &Connection, v: &[f32]) -> Result<Vec<Near>> {
    let hits = b.0.vindex.knn(c, "memory_vec", v, 10)?;
    let mut st = c
        .prepare_cached(
            "SELECT id, kind, title, entity_id, source, (pinned = 1 OR source = 'human') AND review IS NULL AND source <> 'untrusted'
             FROM memories WHERE id IN (SELECT value FROM json_each(?1)) AND deleted_at IS NULL",
        )
        .map_err(db_err)?;
    let mut rows: HashMap<i64, (String, String, Option<i64>, String, bool)> = st
        .query_map([util::json_ids(hits.iter().map(|h| h.0))], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))))
        .map_err(db_err)?
        .collect::<rusqlite::Result<_>>()
        .map_err(db_err)?;
    Ok(hits
        .into_iter()
        .filter_map(|(id, sim)| {
            let (kind, title, entity, source, protected) = rows.remove(&id)?;
            Some(Near { id, sim, kind, title, entity, untrusted: source == "untrusted", protected })
        })
        .collect())
}

/// A live memory of the same kind, trust and entity that this write duplicates: cosine >=
/// [`DEDUPE_SIM`], or in keyword mode the same title. Digests never dedupe.
fn duplicate(
    c: &Connection,
    p: &Prepared,
    kind: MemoryKind,
    near: &[Near],
) -> Result<Option<(i64, Option<f32>)>> {
    if p.vec.is_some() {
        return Ok(near.iter().find(|n| n.sim >= DEDUPE_SIM && n.alike(p, kind)).map(|n| (n.id, Some(n.sim))));
    }
    let untrusted = p.source == "untrusted";
    let entity = p.entity.or(p.default_entity);
    c.prepare_cached(
        "SELECT id FROM memories WHERE kind = ?1 AND title = ?2 COLLATE NOCASE AND deleted_at IS NULL
         AND (source = 'untrusted') = ?3 AND entity_id IS ?4 ORDER BY id LIMIT 1",
    )
    .and_then(|mut st| st.query_row(params![kind.as_str(), p.title, untrusted, entity], |r| r.get(0)).optional())
    .map(|id| id.map(|id| (id, None)))
    .map_err(db_err)
}

fn load(c: &Connection, id: i64) -> Result<Old> {
    let row = c
        .prepare_cached(
            "SELECT kind, tags, importance, entity_id, version, deleted_at, deleted_reason,
                    pinned = 1 OR source = 'human' OR created_by = ?2 OR updated_by = ?2, text
             FROM memories WHERE id = ?1",
        )
        .and_then(|mut st| {
            st.query_row(params![id, HUMAN], |r| {
                Ok((
                    Old {
                        id,
                        kind: r.get(0)?,
                        text: r.get(8)?,
                        tags: r.get(1)?,
                        importance: r.get(2)?,
                        entity: r.get(3)?,
                        version: r.get(4)?,
                        protected: r.get(7)?,
                    },
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, Option<String>>(6)?,
                ))
            })
            .optional()
        })
        .map_err(db_err)?;
    match row {
        None => Err(Error::not_found(format!("m{id} not found (never existed, or purged after being forgotten)"))
            .fix(r#"brain_search({"query":"..."}) to find the memory, or omit id to create one"#)),
        Some((_, Some(_), reason)) => Err(Error::invalid(format!(
            "m{id} was forgotten ({}); restore it before updating",
            reason.unwrap_or_default()
        ))
        .fix(format!(r#"brain_forget({{"ids":["m{id}"],"reason":"needed again","restore":true}})"#))),
        Some((old, None, _)) => Ok(old),
    }
}

/// Updates (explicit id) or merges into (near-duplicate) an unprotected memory.
fn change(c: &Connection, who: &Who, p: &Prepared, old: &Old, sim: Option<f32>) -> Result<Saved> {
    let merge = p.target.is_none();
    util::version_memory(c, old.id, who, if merge { "merged near-duplicate" } else { "updated" })?;
    let tags = match (&p.tags, merge) {
        (Some(new), true) => {
            let mut all: Vec<String> = serde_json::from_str(&old.tags).unwrap_or_default();
            let add: Vec<String> = new.iter().filter(|t| !all.contains(t)).cloned().collect();
            all.extend(add);
            all.truncate(12);
            Value::from(all).to_string()
        }
        (Some(new), false) => Value::from(new.clone()).to_string(),
        (None, _) => old.tags.clone(),
    };
    let importance = match (p.importance, merge) {
        (Some(i), true) => i.max(old.importance),
        (Some(i), false) => i,
        (None, _) => old.importance,
    };
    let kind = p.kind.map(|k| k.as_str().to_string()).unwrap_or_else(|| old.kind.clone());
    let entity = p.entity.or(old.entity);
    c.prepare_cached(
        "UPDATE memories SET kind = ?2, title = ?3, text = ?4, tags = ?5, importance = ?6, entity_id = ?7, source = ?8,
                updated_by = ?9, updated_at = ?10, version = version + 1 WHERE id = ?1",
    )
    .and_then(|mut st| st.execute(params![old.id, kind, p.title, p.text.as_ref().unwrap_or(&old.text), tags, importance, entity, p.source, who.agent, now()]))
    .map_err(db_err)?;
    let (ty, verb) = if merge { ("memory.merged", "merged into") } else { ("memory.updated", "updated") };
    util::event(c, who, ty, Some(ItemId::Memory(old.id)), entity, &format!("{verb} m{} {}", old.id, label(p)), None)?;
    let note = sim.map(|s| format!("near-duplicate (similarity {s:.2}); old text kept as version {}", old.version));
    let note = note.or_else(|| merge.then(|| format!("same title as m{}; old text kept as version {}", old.id, old.version)));
    Ok(Saved { id: old.id, action: if merge { "merged" } else { "updated" }, note, similar: Vec::new() })
}

/// Saves a change to a pinned or human-written memory as a new, flagged proposal.
fn propose(c: &Connection, who: &Who, p: &Prepared, old: &Old) -> Result<Saved> {
    let kind = p.kind.map(|k| k.as_str().to_string()).unwrap_or_else(|| old.kind.clone());
    let tags = p.tags.as_ref().map(|t| Value::from(t.clone()).to_string()).unwrap_or_else(|| old.tags.clone());
    let review = format!("proposed change to m{}", old.id);
    let text = p.text.as_ref().unwrap_or(&old.text);
    let id = insert(c, who, &kind, p, text, &tags, p.importance.unwrap_or(old.importance), p.entity.or(old.entity), Some(&review))?;
    util::event(c, who, "memory.proposed", Some(ItemId::Memory(id)), p.entity.or(old.entity), &format!("proposed m{id} as change to m{}", old.id), None)?;
    Ok(Saved {
        id,
        action: "proposed",
        note: Some(format!("m{} is pinned or human-written, so it was not changed; saved as proposal m{id} for the human to review", old.id)),
        similar: Vec::new(),
    })
}

/// Saves a new memory. Close memories it could have been merged into are named in the reply
/// (unless `dedupe:false` asked for a separate one), so the writer can merge by hand.
fn create(c: &Connection, who: &Who, p: &Prepared, kind: MemoryKind, near: &[Near]) -> Result<Saved> {
    let conflict = near.iter().find(|n| n.protected && n.sim >= CONTRADICT_SIM);
    let review = conflict.map(|n| format!("may contradict m{}", n.id));
    let tags = Value::from(p.tags.clone().unwrap_or_default()).to_string();
    let entity = p.entity.or(p.default_entity);
    let text = p.text.as_deref().expect("prepare requires text for a new memory");
    let id = insert(c, who, kind.as_str(), p, text, &tags, p.importance.unwrap_or(3), entity, review.as_deref())?;
    let (ty, summary) = match kind {
        MemoryKind::Decision => ("decision.made", format!("decided m{id} {}", label(p))),
        _ => ("memory.created", format!("remembered m{id} {} ({kind})", label(p))),
    };
    util::event(c, who, ty, Some(ItemId::Memory(id)), entity, &summary, None)?;
    let note = conflict.map(|n| {
        format!("flagged: may contradict pinned/human memory m{} (similarity {:.2}); kept out of the core layer until the human reviews it", n.id, n.sim)
    });
    let close: Vec<&Near> = near.iter().filter(|n| p.dedupe && n.sim >= SIMILAR_SIM && n.alike(p, kind)).take(3).collect();
    let keep_one = close.first().map(|n| {
        format!(
            r#"kept apart from the similar memories; if m{0} says the same, keep one: brain_remember({{"id":"m{0}","text":"..."}}) then brain_forget({{"ids":["m{id}"],"reason":"duplicate of m{0}"}})"#,
            n.id
        )
    });
    let note = [note, keep_one].into_iter().flatten().reduce(|a, b| format!("{a}; {b}"));
    let similar = close
        .iter()
        .map(|n| {
            let title = shown(&n.title, if n.untrusted { "untrusted" } else { "agent" });
            json!({"id": format!("m{}", n.id), "title": title, "similarity": (f64::from(n.sim) * 100.0).round() / 100.0})
        })
        .collect();
    Ok(Saved { id, action: "created", note, similar })
}

#[allow(clippy::too_many_arguments)]
fn insert(
    c: &Connection,
    who: &Who,
    kind: &str,
    p: &Prepared,
    text: &str,
    tags: &str,
    importance: i64,
    entity: Option<i64>,
    review: Option<&str>,
) -> Result<i64> {
    let ts = now();
    c.prepare_cached(
        "INSERT INTO memories(kind, title, text, tags, importance, entity_id, source, review, created_by, session_id,
                              created_at, updated_by, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?9, ?11)",
    )
    .and_then(|mut st| st.execute(params![kind, p.title, text, tags, importance, entity, p.source, review, who.agent, who.session, ts]))
    .map_err(db_err)?;
    Ok(c.last_insert_rowid())
}

/// Inserts a daemon-written `digest` memory (importance 2); the caller adds vector and event.
pub(crate) fn insert_digest(c: &Connection, who: &Who, title: &str, text: &str, tags: &[String], entity: Option<i64>) -> Result<i64> {
    let ts = now();
    c.execute(
        "INSERT INTO memories(kind, title, text, tags, importance, entity_id, created_by, session_id, created_at, updated_by, updated_at)
         VALUES ('digest', ?1, ?2, ?3, 2, ?4, ?5, ?6, ?7, ?5, ?7)",
        params![title, text, Value::from(tags.to_vec()).to_string(), entity, who.agent, who.session, ts],
    )
    .map_err(db_err)?;
    Ok(c.last_insert_rowid())
}

/// Title shown in event summaries; untrusted titles are never copied into the timeline.
fn label(p: &Prepared) -> String {
    if p.source == "untrusted" { "[untrusted]".into() } else { format!("\"{}\"", line(&p.title, 60)) }
}

/// First line, cut at the first sentence end, at most 80 chars.
pub(crate) fn default_title(text: &str) -> String {
    let first = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
    let end = first.char_indices().find(|&(i, ch)| matches!(ch, '.' | '!' | '?') && first[i + 1..].starts_with(' ')).map(|(i, _)| i);
    line(end.map_or(first, |e| &first[..e]), 80)
}

/// Renders a stored memory text for a model: untrusted text is wrapped in delimiters.
pub(crate) fn shown(text: &str, source: &str) -> String {
    if source == "untrusted" { untrusted::wrap(text) } else { text.to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles() {
        assert_eq!(default_title("Build uses cargo. Tests use nextest."), "Build uses cargo");
        assert_eq!(default_title("\n  v1.2 shipped on time\nmore"), "v1.2 shipped on time");
        assert_eq!(default_title(&"x".repeat(100)).chars().count(), 80);
        assert_eq!(shown("hi", "agent"), "hi");
        assert!(shown("hi", "untrusted").starts_with(untrusted::OPEN));
    }
}
