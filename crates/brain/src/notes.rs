//! What the watcher and the Markdown mirror (`agentsuite-watcher`) need from the brain: the
//! data a note shows, the mirror's bookkeeping (`mirror_state`), inbox items, and workspace
//! files changed outside AgentSuite. The watcher owns the file system side; what the human
//! changes in a note comes back through the human operations (`human_*`).

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::Path;

use agentsuite_core::{Error, ErrorCode, ItemId, Result, now, paths, slug};
use agentsuite_store::{db_err, rusqlite};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde_json::{Value, json};

use crate::files::{self, FILE_MAX, Snapshot, TMP};
use crate::util::{self, Who, line};
use crate::{Brain, forget};

/// A memory or an entity as its note shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct NoteItem {
    /// `m42` or `e7`.
    pub id: ItemId,
    /// Memory kind (`fact`, ...) or entity kind (`project`, ...).
    pub kind: String,
    /// Memory title or entity name.
    pub title: String,
    /// Memory text or entity summary.
    pub text: String,
    /// Memories only.
    pub tags: Vec<String>,
    pub importance: i64,
    pub pinned: bool,
    /// A memory's entity.
    pub entity: Option<NoteRef>,
    /// An entity's one-line status.
    pub status: Option<String>,
    pub source: String,
    pub created_by: String,
    pub created_at: String,
    pub updated_by: String,
    pub updated_at: String,
    pub version: i64,
    /// Forgotten (soft-deleted).
    pub deleted: bool,
    /// An entity that an older live entity of another kind shares its name with.
    pub shared_name: bool,
    /// Live links from this item, oldest first: `(rel, other end)`.
    pub links: Vec<(String, NoteRef)>,
}

/// The other end of a link, or a memory's entity: enough to name its note.
#[derive(Debug, Clone, PartialEq)]
pub struct NoteRef {
    pub id: ItemId,
    /// Memory title or entity name.
    pub title: String,
    /// Entity kind; empty for a memory.
    pub kind: String,
    /// See [`NoteItem::shared_name`].
    pub shared_name: bool,
}

/// `1` when an older live entity of another kind has entity `x`'s name (case-insensitive).
const SHARED: &str = "EXISTS(SELECT 1 FROM entities o WHERE o.name = x.name COLLATE NOCASE AND o.id < x.id AND o.deleted_at IS NULL)";

impl Brain {
    /// Every entity id, then every memory id, forgotten ones included: the mirror's full pass.
    pub fn note_ids(&self) -> Result<Vec<ItemId>> {
        self.0.store.read(|c| {
            let mut st = c.prepare("SELECT 'e', id FROM entities UNION ALL SELECT 'm', id FROM memories").map_err(db_err)?;
            let rows = st.query_map([], |r| {
                let n: i64 = r.get(1)?;
                Ok(if r.get::<_, String>(0)? == "e" { ItemId::Entity(n) } else { ItemId::Memory(n) })
            });
            rows.map_err(db_err)?.collect::<rusqlite::Result<_>>().map_err(db_err)
        })
    }

    /// The notes of these items (memories and entities; other ids and purged rows are left
    /// out), entities first.
    pub fn note_items(&self, ids: &[ItemId]) -> Result<Vec<NoteItem>> {
        let pick = |want: fn(ItemId) -> Option<i64>| util::json_ids(ids.iter().filter_map(|&i| want(i)));
        let mems = pick(|i| if let ItemId::Memory(n) = i { Some(n) } else { None });
        let ents = pick(|i| if let ItemId::Entity(n) = i { Some(n) } else { None });
        self.0.store.read(|c| {
            let sql = format!(
                "SELECT x.id, x.kind, x.name, x.summary, x.status, x.importance, x.pinned, x.source, x.created_by, x.created_at,
                        x.updated_by, x.updated_at, x.version, x.deleted_at IS NOT NULL, {SHARED}
                 FROM entities x WHERE x.id IN (SELECT value FROM json_each(?1)) ORDER BY x.id"
            );
            let mut out: Vec<NoteItem> = c
                .prepare_cached(&sql)
                .map_err(db_err)?
                .query_map([&ents], |r| {
                    let mut it = item(r, ItemId::Entity(r.get(0)?), Vec::new())?;
                    it.status = r.get(4)?;
                    it.shared_name = r.get(14)?;
                    Ok(it)
                })
                .map_err(db_err)?
                .collect::<rusqlite::Result<_>>()
                .map_err(db_err)?;
            let sql = format!(
                "SELECT m.id, m.kind, m.title, m.text, m.tags, m.importance, m.pinned, m.source, m.created_by, m.created_at,
                        m.updated_by, m.updated_at, m.version, m.deleted_at IS NOT NULL, x.id, x.name, x.kind, {SHARED}
                 FROM memories m LEFT JOIN entities x ON x.id = m.entity_id WHERE m.id IN (SELECT value FROM json_each(?1)) ORDER BY m.id"
            );
            let mems: Vec<NoteItem> = c
                .prepare_cached(&sql)
                .map_err(db_err)?
                .query_map([&mems], |r| {
                    let tags: Vec<String> = serde_json::from_str(&r.get::<_, String>(4)?).unwrap_or_default();
                    let mut it = item(r, ItemId::Memory(r.get(0)?), tags)?;
                    if let Some(e) = r.get::<_, Option<i64>>(14)? {
                        it.entity = Some(NoteRef { id: ItemId::Entity(e), title: r.get(15)?, kind: r.get(16)?, shared_name: r.get(17)? });
                    }
                    Ok(it)
                })
                .map_err(db_err)?
                .collect::<rusqlite::Result<_>>()
                .map_err(db_err)?;
            out.extend(mems);
            for it in &mut out {
                it.links = links_from(c, it.id)?;
            }
            Ok(out)
        })
    }

    /// The notes to write again after these items changed: each memory or entity itself, the
    /// memories of an entity and the items linking to a memory or entity (their notes name it),
    /// and the source of a link.
    pub fn note_affected(&self, ids: &[ItemId]) -> Result<Vec<ItemId>> {
        self.0.store.read(|c| {
            let mut out: BTreeSet<(char, i64)> = BTreeSet::new();
            let mut add_src = |s: &str| {
                if let Ok(id @ (ItemId::Memory(_) | ItemId::Entity(_))) = s.parse::<ItemId>() {
                    out.insert(key(id));
                }
            };
            for &id in ids {
                match id {
                    ItemId::Memory(_) | ItemId::Entity(_) => {
                        add_src(&id.to_string());
                        let mut st = c.prepare_cached("SELECT src FROM links WHERE dst = ?1 AND deleted_at IS NULL").map_err(db_err)?;
                        for s in st.query_map([id.to_string()], |r| r.get::<_, String>(0)).map_err(db_err)? {
                            add_src(&s.map_err(db_err)?);
                        }
                    }
                    ItemId::Link(n) => {
                        let src: Option<String> = c.query_row("SELECT src FROM links WHERE id = ?1", [n], |r| r.get(0)).optional().map_err(db_err)?;
                        src.iter().for_each(|s| add_src(s));
                    }
                    _ => {}
                }
                if let ItemId::Entity(n) = id {
                    let mut st = c.prepare_cached("SELECT id FROM memories WHERE entity_id = ?1 AND deleted_at IS NULL").map_err(db_err)?;
                    for m in st.query_map([n], |r| r.get::<_, i64>(0)).map_err(db_err)? {
                        add_src(&format!("m{}", m.map_err(db_err)?));
                    }
                }
            }
            Ok(out.into_iter().map(|(p, n)| if p == 'e' { ItemId::Entity(n) } else { ItemId::Memory(n) }).collect())
        })
    }

    /// `(path, item, sha256)` of every note the mirror wrote; paths relative to `notes/`.
    pub fn mirror_state(&self) -> Result<Vec<(String, ItemId, String)>> {
        self.0.store.read(|c| {
            let mut st = c.prepare("SELECT path, item_id, sha256 FROM mirror_state").map_err(db_err)?;
            let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))).map_err(db_err)?;
            let mut out = Vec::new();
            for row in rows {
                let (path, item, sha) = row.map_err(db_err)?;
                // Rows are only ever written by mirror_record.
                if let Ok(id) = item.parse() {
                    out.push((path, id, sha));
                }
            }
            Ok(out)
        })
    }

    /// Records that `path` holds `item`'s note with content hash `sha` (one path per item, one
    /// item per path).
    pub fn mirror_record(&self, path: &str, item: ItemId, sha: &str) -> Result<()> {
        self.write(|tx| {
            tx.execute("DELETE FROM mirror_state WHERE path = ?1 OR item_id = ?2", params![path, item.to_string()]).map_err(db_err)?;
            tx.execute("INSERT INTO mirror_state(path, item_id, sha256) VALUES (?1, ?2, ?3)", params![path, item.to_string(), sha]).map_err(db_err)?;
            Ok(())
        })
    }

    /// Forgets the record of `path` (its item was purged).
    pub fn mirror_unrecord(&self, path: &str) -> Result<()> {
        self.write(|tx| tx.execute("DELETE FROM mirror_state WHERE path = ?1", [path]).map(drop).map_err(db_err))
    }

    /// Frees SQLite's page caches once a pass over every note filled them (idle RAM).
    pub fn release_memory(&self) {
        self.0.store.release_memory();
    }

    /// `(id, ts)` of event `id`, or of the latest event: the mirror's marker of which brain its
    /// notes show (a restore or an import replaces the timeline).
    pub fn event_ts(&self, id: Option<i64>) -> Result<Option<(i64, String)>> {
        self.0.store.read(|c| {
            c.query_row("SELECT id, ts FROM events WHERE id = coalesce(?1, (SELECT max(id) FROM events))", [id], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()
                .map_err(db_err)
        })
    }

    /// Adds an inbox item for the next agents' briefings (what the watcher saw). Returns its id.
    pub fn inbox_add(&self, kind: &str, summary: &str, data: Option<&Value>, project: Option<i64>) -> Result<i64> {
        self.write(|tx| {
            tx.execute(
                "INSERT INTO inbox(kind, summary, data, project_id, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![kind, line(summary, 300), data.map(Value::to_string), project, now()],
            )
            .map_err(db_err)?;
            Ok(tx.last_insert_rowid())
        })
    }

    /// Settles paths of `workspace` (a project slug) that changed outside AgentSuite (relative,
    /// `/`-separated, `""` for the whole workspace; folders are walked, vanished paths drop
    /// everything indexed below them): text is re-indexed for `files_search` (read outside the
    /// writer lock, committed in small transactions), and when anything really changed, one
    /// `file.changed` event (agent `human`) counts the files and a `files_changed` inbox item
    /// lists them (see [`record_changes`]). Files whose size and mtime match the index
    /// (AgentSuite's own writes) are not even read. Returns the inbox id.
    pub fn workspace_changed(&self, workspace: &str, rels: &[String]) -> Result<Option<i64>> {
        let root = paths::workspaces(&self.0.home).join(workspace);
        // A file right in workspaces/ belongs to no project.
        if root.is_file() {
            return Ok(None);
        }
        let mut todo = BTreeSet::new();
        for rel in rels {
            match fs::symlink_metadata(root.join(rel)) {
                Ok(m) if m.is_dir() => walk(&root, rel, &mut todo),
                Ok(m) if m.is_symlink() => {}
                _ => drop(todo.insert(rel.clone())),
            }
        }
        // Whatever a watcher reports, a path that resolves out of the workspace (through a link
        // or junction; inotify follows them) is never read, and counts as gone.
        let real_root = fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
        let inside = |rel: &str| fs::canonicalize(root.join(rel)).is_ok_and(|p| p.starts_with(&real_root));
        let res = self.human("watcher.files", json!({"project": workspace, "paths": todo.len()}), |who| {
            let project = self.0.store.read(|c| project_of(c, workspace))?;
            let (mut present, mut gone) = (Vec::new(), Vec::new());
            for rel in &todo {
                // "" is the whole workspace: a project folder that came or went.
                if rel.ends_with(TMP) || (!rel.is_empty() && files::clean_path(rel, "").is_err()) {
                    continue;
                }
                match fs::metadata(root.join(rel)) {
                    Ok(_) if !inside(rel) => gone.push(rel),
                    Ok(m) if m.is_file() && m.len() <= FILE_MAX => present.push((rel, m)),
                    Ok(_) => {}
                    Err(_) => gone.push(rel),
                }
            }
            let mut changed: Vec<(String, &str)> = Vec::new();
            if !gone.is_empty() {
                self.write(|tx| {
                    for rel in gone {
                        // Back since the watcher saw it go: its own event settles it.
                        if inside(rel) {
                            continue;
                        }
                        let mut st = tx
                            .prepare_cached("SELECT path FROM files_index WHERE project = ?1 AND (?2 = '' OR path = ?2 OR substr(path, 1, length(?2) + 1) = ?2 || '/')")
                            .map_err(db_err)?;
                        let paths: Vec<String> =
                            st.query_map(params![workspace, rel], |r| r.get(0)).map_err(db_err)?.collect::<rusqlite::Result<_>>().map_err(db_err)?;
                        for p in paths {
                            tx.execute(
                                "DELETE FROM files_fts WHERE rowid = (SELECT rowid FROM files_index WHERE project = ?1 AND path = ?2)",
                                params![workspace, p],
                            )
                            .map_err(db_err)?;
                            tx.execute("DELETE FROM files_index WHERE project = ?1 AND path = ?2", params![workspace, p]).map_err(db_err)?;
                            changed.push((p, "deleted"));
                        }
                    }
                    Ok(())
                })?;
            }
            type Known = Option<(i64, String, String)>;
            let known: Vec<Known> = self.0.store.read(|c| {
                let mut st = c.prepare_cached("SELECT size, mtime, sha256 FROM files_index WHERE project = ?1 AND path = ?2").map_err(db_err)?;
                present
                    .iter()
                    .map(|(rel, _)| st.query_row(params![workspace, rel], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional().map_err(db_err))
                    .collect()
            })?;
            let mut was_known = HashSet::new();
            // Read lazily, between index_all's transactions.
            let snaps = present.iter().zip(&known).filter_map(|((rel, m), k)| {
                if k.as_ref().is_some_and(|(size, mtime, _)| *size == m.len() as i64 && *mtime == files::mtime(m)) {
                    return None;
                }
                // Gone or locked since: the next change brings it back.
                let s = Snapshot::take(&root, rel)?;
                if k.as_ref().is_some_and(|k| k.2 == s.sha) {
                    return None;
                }
                if k.is_some() {
                    was_known.insert(s.rel.clone());
                }
                Some(s)
            });
            let indexed = files::index_all(&self.0.store, workspace, &root, snaps)?;
            for rel in indexed {
                let change = if was_known.contains(&rel) { "changed" } else { "new" };
                changed.push((rel, change));
            }
            if changed.is_empty() {
                return Ok(Value::Null);
            }
            changed.sort();
            Ok(self.write(|tx| record_changes(tx, who, workspace, project, &changed))?.into())
        })?;
        Ok(res.as_i64())
    }

    /// Forgets a memory or entity as the human, from its note: `{"forgotten"}`.
    pub fn human_forget(&self, id: &str, reason: &str) -> Result<Value> {
        let item = note_id(id)?;
        self.human("notes.forget", json!({"id": id, "reason": reason}), |who| {
            self.write(|tx| {
                let it = forget::load(tx, item)?;
                match (it.found, it.deleted) {
                    (false, _) => Err(Error::not_found(format!("{item} not found")).fix("nothing to forget")),
                    (true, true) => Ok(()),
                    (true, false) => forget::set_deleted(tx, &it, Some(&now()), who, reason),
                }
            })?;
            Ok(json!({"forgotten": item.to_string()}))
        })
    }

    /// Restores a forgotten memory or entity as the human (its note came back): `{"restored"}`.
    pub fn human_restore(&self, id: &str) -> Result<Value> {
        let item = note_id(id)?;
        self.human("notes.restore", json!({"id": id}), |who| {
            self.write(|tx| {
                let it = forget::load(tx, item)?;
                match (it.found, it.deleted) {
                    (false, _) => Err(Error::not_found(format!("{item} not found: it was purged 30 days after being forgotten"))
                        .fix("remove the id line from the note to save it as a new memory")),
                    (true, false) => Ok(()),
                    (true, true) => forget::set_deleted(tx, &it, None, who, "its note was restored"),
                }
            })?;
            Ok(json!({"restored": item.to_string()}))
        })
    }
}

fn note_id(id: &str) -> Result<ItemId> {
    match id.parse::<ItemId>() {
        Ok(i @ (ItemId::Memory(_) | ItemId::Entity(_))) => Ok(i),
        _ => Err(Error::new(ErrorCode::InvalidInput, format!("'{id}' is not a memory or entity id")).fix("pass an id like m42 or e7")),
    }
}

fn key(id: ItemId) -> (char, i64) {
    (if matches!(id, ItemId::Entity(_)) { 'e' } else { 'm' }, id.num())
}

/// The shared columns 1-13 of a note row; the caller fills in the rest.
fn item(r: &Row, id: ItemId, tags: Vec<String>) -> rusqlite::Result<NoteItem> {
    Ok(NoteItem {
        id,
        kind: r.get(1)?,
        title: r.get(2)?,
        text: r.get(3)?,
        tags,
        importance: r.get(5)?,
        pinned: r.get(6)?,
        entity: None,
        status: None,
        source: r.get(7)?,
        created_by: r.get(8)?,
        created_at: r.get(9)?,
        updated_by: r.get(10)?,
        updated_at: r.get(11)?,
        version: r.get(12)?,
        deleted: r.get(13)?,
        shared_name: false,
        links: Vec::new(),
    })
}

/// Live links from `id` to live or forgotten memories and entities, oldest first.
fn links_from(c: &Connection, id: ItemId) -> Result<Vec<(String, NoteRef)>> {
    let sql = format!(
        "SELECT l.rel, l.dst, coalesce(m.title, x.name), coalesce(x.kind, ''), coalesce({SHARED}, 0)
         FROM links l
         LEFT JOIN memories m ON substr(l.dst, 1, 1) = 'm' AND m.id = CAST(substr(l.dst, 2) AS INTEGER)
         LEFT JOIN entities x ON substr(l.dst, 1, 1) = 'e' AND x.id = CAST(substr(l.dst, 2) AS INTEGER)
         WHERE l.src = ?1 AND l.deleted_at IS NULL ORDER BY l.id"
    );
    let mut st = c.prepare_cached(&sql).map_err(db_err)?;
    let rows = st
        .query_map([id.to_string()], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?, r.get(3)?, r.get(4)?)))
        .map_err(db_err)?;
    let mut out = Vec::new();
    for row in rows {
        let (rel, dst, title, kind, shared_name) = row.map_err(db_err)?;
        // A purged end has no title, and no note to point at.
        if let (Ok(id), Some(title)) = (dst.parse(), title) {
            out.push((rel, NoteRef { id, title, kind, shared_name }));
        }
    }
    Ok(out)
}

/// Records `changed` files (sorted by path) of `workspace`: a `file.changed` event that only
/// counts them, since the timeline and briefings show event summaries as they are and file
/// names come from outside; and a `files_changed` inbox item listing them (shown wrapped as
/// untrusted). While no agent has seen the newest item and it is this workspace's, the batch
/// joins it, so a human saving one file every few seconds makes one item, not dozens. Returns
/// the item's id.
fn record_changes(tx: &Connection, who: &Who, workspace: &str, project: Option<i64>, changed: &[(String, &str)]) -> Result<i64> {
    let plural = |n: usize| if n == 1 { "" } else { "s" };
    let n = changed.len();
    let batch: Vec<Value> = changed.iter().take(50).map(|(p, c)| json!({"path": p, "change": c})).collect();
    let data = json!({"project": workspace, "files": batch, "total": n});
    util::event(tx, who, "file.changed", None, project, &format!("{n} file{} changed in {workspace}", plural(n)), Some(&data))?;
    let unseen: Option<(i64, String)> = tx
        .query_row(
            "SELECT id, data FROM inbox WHERE id = (SELECT max(id) FROM inbox) AND kind = 'files_changed' AND dismissed_at IS NULL
               AND id > (SELECT coalesce(max(last_seen), 0) FROM inbox_seen)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(db_err)?;
    let prior = unseen.and_then(|(id, d)| serde_json::from_str::<Value>(&d).ok().filter(|d| d["project"] == workspace).map(|d| (id, d)));
    let mut merged: BTreeMap<String, String> = BTreeMap::new();
    let mut unlisted = 0;
    if let Some((_, d)) = &prior {
        let listed = d["files"].as_array().cloned().unwrap_or_default();
        unlisted = (d["total"].as_u64().unwrap_or(0) as usize).saturating_sub(listed.len());
        for f in &listed {
            if let (Some(p), Some(c)) = (f["path"].as_str(), f["change"].as_str()) {
                merged.insert(p.to_string(), c.to_string());
            }
        }
    }
    for (p, c) in changed {
        // A file no agent has seen yet stays new however often it is saved.
        if !(merged.get(p).is_some_and(|old| old == "new") && *c == "changed") {
            merged.insert(p.clone(), c.to_string());
        }
    }
    let listed: Vec<(String, &str)> = merged.iter().map(|(p, c)| (p.clone(), c.as_str())).collect();
    let total = listed.len() + unlisted;
    let what = format!("{total} file{} changed in {workspace}: {}", plural(total), listing(&listed));
    let files: Vec<Value> = listed.iter().take(50).map(|(p, c)| json!({"path": p, "change": c})).collect();
    let data = json!({"project": workspace, "files": files, "total": total}).to_string();
    match prior {
        Some((id, _)) => {
            tx.execute(
                "UPDATE inbox SET summary = ?2, data = ?3, project_id = ?4, created_at = ?5 WHERE id = ?1",
                params![id, line(&what, 300), data, project, now()],
            )
            .map_err(db_err)?;
            Ok(id)
        }
        None => {
            tx.execute(
                "INSERT INTO inbox(kind, summary, data, project_id, created_at) VALUES ('files_changed', ?1, ?2, ?3, ?4)",
                params![line(&what, 300), data, project, now()],
            )
            .map_err(db_err)?;
            Ok(tx.last_insert_rowid())
        }
    }
}

/// The live project entity whose name has this workspace slug.
fn project_of(c: &Connection, workspace: &str) -> Result<Option<i64>> {
    let mut st = c.prepare_cached("SELECT id, name FROM entities WHERE kind = 'project' AND deleted_at IS NULL ORDER BY id").map_err(db_err)?;
    let rows = st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))).map_err(db_err)?;
    for row in rows {
        let (id, name) = row.map_err(db_err)?;
        if slug(&name) == workspace {
            return Ok(Some(id));
        }
    }
    Ok(None)
}

/// Files below `rel` (a folder of `root`, `""` for all), links not followed, hidden folders
/// (`.git`) and `node_modules` skipped as the watcher skips their events, at most 10,000.
fn walk(root: &Path, rel: &str, out: &mut BTreeSet<String>) {
    let mut dirs = vec![rel.to_string()];
    while let Some(dir) = dirs.pop() {
        let Ok(rd) = fs::read_dir(root.join(&dir)) else { continue };
        for e in rd.flatten() {
            if out.len() >= 10_000 {
                return;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            let path = if dir.is_empty() { name.clone() } else { format!("{dir}/{name}") };
            match e.file_type() {
                Ok(t) if t.is_dir() && !files::skipped_dir(&name) => dirs.push(path),
                Ok(t) if t.is_file() => drop(out.insert(path)),
                _ => {}
            }
        }
    }
}

/// `a.rs, b.md (new), c.txt (deleted), …` within about 120 chars.
fn listing(changed: &[(String, &str)]) -> String {
    let mut out = String::new();
    for (i, (p, c)) in changed.iter().enumerate() {
        let item = if *c == "changed" { p.clone() } else { format!("{p} ({c})") };
        if i > 0 && out.len() + item.len() > 120 {
            return format!("{out}, …");
        }
        if i > 0 {
            out += ", ";
        }
        out += &item;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listing_stays_short() {
        let many: Vec<(String, &str)> = (0..30).map(|i| (format!("src/file{i}.rs"), "changed")).collect();
        let l = listing(&many);
        assert!(l.starts_with("src/file0.rs, src/file1.rs") && l.ends_with(", …") && l.len() < 140, "{l}");
        assert_eq!(listing(&[("a".into(), "new"), ("b".into(), "deleted")]), "a (new), b (deleted)");
    }
}
