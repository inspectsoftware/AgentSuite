//! `brain_link`: upsert entities and typed links in one transaction.

use std::sync::atomic::Ordering;

use agentsuite_core::{EntityKind, Error, ErrorCode, ItemId, LinkRel, Result, now};
use agentsuite_store::{db_err, rusqlite};
use rusqlite::{Connection, OptionalExtension, params};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::util::{self, Who, line};
use crate::{Brain, Ctx, Reply, entity_embed_text};

pub(crate) const EXAMPLE: &str = r#"brain_link({"entities":[{"name":"webapp","kind":"project","status":"beta"},{"name":"postgres","kind":"tool"}],"links":[{"from":"webapp","to":"postgres","rel":"depends_on"}]})"#;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Link {
    /// Entities to create or update (matched by id, else kind + name).
    #[serde(default)]
    pub entities: Vec<EntityIn>,
    /// Links to create or update (matched by from + to + rel).
    #[serde(default)]
    pub links: Vec<LinkIn>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct EntityIn {
    /// Entity id (e7) to update.
    pub id: Option<String>,
    /// Name, unique per kind (case-insensitive).
    pub name: String,
    /// Needed to create.
    pub kind: Option<EntityKind>,
    /// What it is (max 2000 chars).
    pub summary: Option<String>,
    /// One-line status, e.g. "beta, blocked on auth".
    pub status: Option<String>,
    /// 1-5, default 3.
    #[schemars(range(min = 1, max = 5))]
    pub importance: Option<u8>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct LinkIn {
    /// Id (e7, m42) or entity name.
    pub from: String,
    /// Id (e7, m42) or entity name.
    pub to: String,
    pub rel: LinkRel,
    /// Optional note (max 500 chars).
    pub note: Option<String>,
}

struct EntityRow {
    id: i64,
    kind: String,
    name: String,
    summary: String,
    status: Option<String>,
    importance: i64,
    updated_by: String,
    updated_at: String,
}

pub(crate) fn run(b: &Brain, ctx: &Ctx, r: Link) -> Result<(Reply, String)> {
    if r.entities.is_empty() && r.links.is_empty() {
        return Err(Error::invalid("nothing to do: pass entities and/or links").fix(EXAMPLE));
    }
    if r.entities.len() > 25 || r.links.len() > 50 {
        return Err(Error::invalid("at most 25 entities and 50 links per call").fix(EXAMPLE));
    }
    for e in &r.entities {
        let n = e.name.trim().chars().count();
        if n == 0 || n > 200 {
            return Err(Error::invalid("entity name must be 1-200 chars").fix(EXAMPLE));
        }
        if e.summary.as_ref().is_some_and(|s| s.chars().count() > 2000) {
            return Err(Error::invalid(format!("summary of '{}' is longer than 2000 chars; put details in memories", e.name.trim())).fix(EXAMPLE));
        }
        if e.status.as_ref().is_some_and(|s| s.chars().count() > 200) {
            return Err(Error::invalid(format!("status of '{}' is longer than 200 chars", e.name.trim())).fix(EXAMPLE));
        }
        if e.importance.is_some_and(|i| !(1..=5).contains(&i)) {
            return Err(Error::invalid("importance must be 1-5").fix(EXAMPLE));
        }
    }
    if r.links.iter().any(|l| l.note.as_ref().is_some_and(|n| n.chars().count() > 500)) {
        return Err(Error::invalid("link note is longer than 500 chars").fix(EXAMPLE));
    }
    let who = Who::of(ctx);
    let (ents, links, reembed) = b.write(|tx| {
        let mut ents = Vec::new();
        let mut reembed = Vec::new();
        for e in &r.entities {
            let (id, action, text_changed) = upsert_entity(tx, &who, e)?;
            if text_changed {
                reembed.push(id);
            }
            let mut j = json!({"id": format!("e{id}"), "action": action});
            if action == "kept" {
                j["note"] = format!("the human edited e{id} less than a minute ago, so their version stands; brain_get({{\"id\":\"e{id}\"}}) shows it").into();
            }
            ents.push(j);
        }
        let mut links = Vec::new();
        for l in &r.links {
            let (id, action) = upsert_link(tx, &who, l)?;
            links.push(json!({"id": format!("l{id}"), "action": action}));
        }
        Ok((ents, links, reembed))
    })?;
    embed_entities(b, &reembed);
    let s = |n: usize| if n == 1 { "" } else { "s" };
    let summary = format!("brain_link {} entit{}, {} link{}", ents.len(), if ents.len() == 1 { "y" } else { "ies" }, links.len(), s(links.len()));
    let mut out = serde_json::Map::new();
    if !ents.is_empty() {
        out.insert("entities".into(), ents.into());
    }
    if !links.is_empty() {
        out.insert("links".into(), links.into());
    }
    Ok((Reply::Json(Value::Object(out)), summary))
}

fn upsert_entity(c: &Connection, who: &Who, e: &EntityIn) -> Result<(i64, &'static str, bool)> {
    let name = line(&e.name, 200);
    let existing = match (&e.id, e.kind) {
        (Some(id), _) => entity_row(c, util::resolve_entity(c, id)?.0, None)?,
        (None, Some(k)) => entity_row(c, 0, Some((k.as_str(), &name)))?,
        (None, None) => match util::find_entity(c, &name)? {
            Some((id, _)) => entity_row(c, id, None)?,
            None => None,
        },
    };
    let ts = now();
    let Some(old) = existing else {
        let Some(kind) = e.kind else {
            return Err(Error::invalid(format!("no entity named '{name}'; kind is needed to create it")).fix(format!(
                r#"brain_link({{"entities":[{{"name":"{name}","kind":"project"}}]}}) (kinds: project, person, topic, file, tool, environment)"#
            )));
        };
        c.prepare_cached(
            "INSERT INTO entities(kind, name, summary, status, importance, created_by, session_id, created_at, updated_by, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?6, ?8)",
        )
        .and_then(|mut st| {
            st.execute(params![
                kind.as_str(),
                name,
                e.summary.as_deref().map(str::trim).unwrap_or_default(),
                e.status.as_deref().map(|s| line(s, 200)),
                e.importance.unwrap_or(3),
                who.agent,
                who.session,
                ts
            ])
        })
        .map_err(db_err)?;
        let id = c.last_insert_rowid();
        util::event(c, who, "entity.created", Some(ItemId::Entity(id)), Some(id), &format!("created {kind} e{id} \"{name}\""), None)?;
        return Ok((id, "created", true));
    };
    if util::human_wins(&old.updated_by, &old.updated_at) {
        return Ok((old.id, "kept", false));
    }
    // Matched by name: keep the stored spelling; only an explicit id renames.
    let name = if e.id.is_some() { name } else { old.name.clone() };
    let kind = e.kind.map(|k| k.as_str().to_string()).unwrap_or_else(|| old.kind.clone());
    let summary = e.summary.as_deref().map(|s| s.trim().to_string()).unwrap_or_else(|| old.summary.clone());
    let status = e.status.as_deref().map(|s| line(s, 200)).or_else(|| old.status.clone());
    let importance = e.importance.map(i64::from).unwrap_or(old.importance);
    let text_changed = name != old.name || summary != old.summary;
    if !text_changed && kind == old.kind && status == old.status && importance == old.importance {
        return Ok((old.id, "unchanged", false));
    }
    if name != old.name || kind != old.kind {
        let clash: Option<i64> = c
            .query_row(
                "SELECT id FROM entities WHERE kind = ?1 AND name = ?2 COLLATE NOCASE AND deleted_at IS NULL AND id <> ?3",
                params![kind, name, old.id],
                |r| r.get(0),
            )
            .optional()
            .map_err(db_err)?;
        if let Some(other) = clash {
            return Err(Error::new(ErrorCode::Conflict, format!("{kind} \"{name}\" already exists as e{other}"))
                .fix(format!(r#"brain_link({{"entities":[{{"id":"e{other}","name":"{name}","summary":"..."}}]}}) updates that one instead"#)));
        }
    }
    util::version_entity(c, old.id, who, "updated")?;
    c.prepare_cached(
        "UPDATE entities SET kind = ?2, name = ?3, summary = ?4, status = ?5, importance = ?6, updated_by = ?7, updated_at = ?8,
                version = version + 1 WHERE id = ?1",
    )
    .and_then(|mut st| st.execute(params![old.id, kind, name, summary, status, importance, who.agent, ts]))
    .map_err(db_err)?;
    let what = status.as_deref().filter(|_| status != old.status).map(|s| format!(": {s}")).unwrap_or_default();
    util::event(c, who, "entity.updated", Some(ItemId::Entity(old.id)), Some(old.id), &format!("updated {kind} e{} \"{name}\"{what}", old.id), None)?;
    Ok((old.id, "updated", text_changed))
}

/// A live entity by id, or by kind + name (case-insensitive) when `kind` is given.
fn entity_row(c: &Connection, id: i64, kind_name: Option<(&str, &str)>) -> Result<Option<EntityRow>> {
    let (kind, name) = kind_name.unwrap_or_default();
    c.prepare_cached(
        "SELECT id, kind, name, summary, status, importance, updated_by, updated_at FROM entities WHERE deleted_at IS NULL
         AND (id = ?1 OR (?1 = 0 AND kind = ?2 AND name = ?3 COLLATE NOCASE))",
    )
    .and_then(|mut st| {
        st.query_row(params![id, kind, name], |r| {
            Ok(EntityRow {
                id: r.get(0)?,
                kind: r.get(1)?,
                name: r.get(2)?,
                summary: r.get(3)?,
                status: r.get(4)?,
                importance: r.get(5)?,
                updated_by: r.get(6)?,
                updated_at: r.get(7)?,
            })
        })
        .optional()
    })
    .map_err(db_err)
}

fn upsert_link(c: &Connection, who: &Who, l: &LinkIn) -> Result<(i64, &'static str)> {
    let (src, src_label) = endpoint(c, &l.from)?;
    let (dst, dst_label) = endpoint(c, &l.to)?;
    if src == dst {
        return Err(Error::invalid(format!("a link needs two different items; from and to are both {src}")).fix(EXAMPLE));
    }
    let note = l.note.as_deref().map(|n| line(n, 500)).filter(|n| !n.is_empty());
    let rel = l.rel.as_str();
    let entity = [src, dst].into_iter().find_map(|i| match i {
        ItemId::Entity(n) => Some(n),
        _ => None,
    });
    let existing: Option<(i64, Option<String>)> = c
        .prepare_cached("SELECT id, note FROM links WHERE src = ?1 AND dst = ?2 AND rel = ?3 AND deleted_at IS NULL")
        .and_then(|mut st| st.query_row(params![src.to_string(), dst.to_string(), rel], |r| Ok((r.get(0)?, r.get(1)?))).optional())
        .map_err(db_err)?;
    let ts = now();
    let desc = format!("{src_label} {rel} {dst_label}");
    match existing {
        None => {
            c.prepare_cached(
                "INSERT INTO links(src, dst, rel, note, created_by, session_id, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
            )
            .and_then(|mut st| st.execute(params![src.to_string(), dst.to_string(), rel, note, who.agent, who.session, ts]))
            .map_err(db_err)?;
            let id = c.last_insert_rowid();
            util::event(c, who, "link.created", Some(ItemId::Link(id)), entity, &format!("linked l{id}: {desc}"), None)?;
            Ok((id, "created"))
        }
        Some((id, old_note)) if note.is_some() && note != old_note => {
            c.execute("UPDATE links SET note = ?2, updated_at = ?3, version = version + 1 WHERE id = ?1", params![id, note, ts])
                .map_err(db_err)?;
            util::event(c, who, "link.updated", Some(ItemId::Link(id)), entity, &format!("updated l{id}: {desc}"), None)?;
            Ok((id, "updated"))
        }
        Some((id, _)) => Ok((id, "unchanged")),
    }
}

/// A link end: a live memory or entity id, or an entity name. Returns the id and a label.
fn endpoint(c: &Connection, s: &str) -> Result<(ItemId, String)> {
    let s = s.trim();
    let missing = |what: String| {
        Error::not_found(format!("{what} does not exist or was forgotten")).fix(r#"brain_search({"query":"..."}) to find the right id"#)
    };
    match s.parse::<ItemId>() {
        Ok(ItemId::Entity(n)) => {
            let (_, name) = util::resolve_entity(c, s)?;
            Ok((ItemId::Entity(n), format!("e{n} \"{}\"", line(&name, 40))))
        }
        Ok(ItemId::Memory(n)) => {
            let title: Option<(String, String)> = c
                .prepare_cached("SELECT title, source FROM memories WHERE id = ?1 AND deleted_at IS NULL")
                .and_then(|mut st| st.query_row([n], |r| Ok((r.get(0)?, r.get(1)?))).optional())
                .map_err(db_err)?;
            let (title, source) = title.ok_or_else(|| missing(format!("m{n}")))?;
            let title = if source == "untrusted" { "[untrusted]".to_string() } else { format!("\"{}\"", line(&title, 40)) };
            Ok((ItemId::Memory(n), format!("m{n} {title}")))
        }
        Ok(other) => Err(Error::invalid(format!("links connect entities (e7) and memories (m42), not {other}")).fix(EXAMPLE)),
        Err(_) => match util::find_entity(c, s)? {
            Some((n, name)) => Ok((ItemId::Entity(n), format!("e{n} \"{}\"", line(&name, 40)))),
            None => Err(Error::not_found(format!("no entity named '{s}'"))
                .fix(format!(r#"brain_link({{"entities":[{{"name":"{s}","kind":"topic"}}]}}) creates it (or add it to this call's entities); then retry the link"#))),
        },
    }
}

/// Embeds entities whose name or summary changed (outside the writer lock); when no model is
/// ready the backfill job picks them up later.
pub(crate) fn embed_entities(b: &Brain, ids: &[i64]) {
    if ids.is_empty() {
        return;
    }
    let res = (|| {
        let rows: Vec<(i64, String)> = b.0.store.read(|c| {
            let mut st = c.prepare_cached("SELECT id, name, summary FROM entities WHERE id IN (SELECT value FROM json_each(?1))").map_err(db_err)?;
            let rows = st
                .query_map([util::json_ids(ids.iter().copied())], |r| Ok((r.get(0)?, entity_embed_text(&r.get::<_, String>(1)?, &r.get::<_, String>(2)?))))
                .map_err(db_err)?;
            rows.collect::<rusqlite::Result<_>>().map_err(db_err)
        })?;
        let texts: Vec<String> = rows.iter().map(|(_, t)| t.clone()).collect();
        let Some(vecs) = b.0.embed.embed(&texts) else {
            b.0.backfill_due.store(true, Ordering::SeqCst);
            return Ok(());
        };
        b.write(|tx| {
            for ((id, _), v) in rows.iter().zip(&vecs) {
                b.put_vec(tx, "entity_vec", *id, v)?;
            }
            Ok(())
        })
    })();
    if let Err(e) = res {
        tracing::warn!("embedding entities: {e}");
        b.0.backfill_due.store(true, Ordering::SeqCst);
    }
}
