//! The Markdown mirror: every memory and entity as a note under `<home>/notes/` (an Obsidian
//! vault), rewritten from the brain's live events, and the human's edits to those notes read
//! back as human edits.
//!
//! Layout: entities at `<Name>.md` (`<Name> (<kind>).md` when an older entity of another kind
//! has the name), memories at `memories/<title, ≤ 60 chars> (m42).md`, forgotten items in
//! `.trash/`. A note's `# ` heading is its title (entity: name), the text below it the memory's
//! text (entity: summary), then generated `Entity:` and `Links:` lines. `mirror_state` holds
//! what the mirror last wrote per path, so its own writes are never read back as edits, and a
//! note the human changed is never overwritten before the change is read.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use agentsuite_brain::{Brain, EntityPatch, Error, ErrorCode, MemoryPatch, NewMemory, NoteItem, NoteRef, Result};
use agentsuite_core::{ItemId, MemoryKind, paths};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::frontmatter::{self, Val, quote};

const MEMORIES: &str = "memories";
const TRASH: &str = ".trash";
/// Which brain the notes show (the latest event id and time when last written): a brain that
/// was restored or imported since gets every note written again instead of the notes read back.
const MARKER: &str = ".agentsuite-mirror.json";
/// Suffix of the temp files writes are renamed from (hidden: they start with a dot).
pub(crate) const TMP: &str = ".agentsuite-tmp";
/// Most notes one batch may forget; more at once is taken for an accident (a folder moved,
/// a sync tool), so nothing is forgotten and the notes are written again.
const MASS_FORGET: usize = 10;
/// Longest file name part of a memory title (PHASE2) and of an entity name.
const TITLE_CHARS: usize = 60;
const NAME_CHARS: usize = 100;

pub(crate) struct Mirror {
    brain: Brain,
    root: PathBuf,
    state: State,
    dirty: HashSet<ItemId>,
    /// When the first and the latest of the pending changes came.
    dirty_since: Option<(Instant, Instant)>,
    /// The live stream lost events: write every note that changed.
    full_due: bool,
    /// The marker last written.
    marker: Option<(i64, String)>,
    /// Set by `Watcher::stop`: a pass ends at its next chunk, unmarked, so the daemon stops at
    /// once even while it writes a big brain's notes; the next start finishes the pass.
    pub(crate) stopping: Arc<AtomicBool>,
}

/// What the mirror wrote: each item's note path and the sha256 written there, also found by
/// path (lowercased: Windows and macOS ignore case). Kept compact (~280 bytes a note, measured):
/// a 100k brain keeps 100k of them for the daemon's life, inside the 80 MB idle budget.
#[derive(Default)]
struct State {
    /// Lowercased path → item and sha256.
    by_path: HashMap<Box<str>, (ItemId, [u8; 32])>,
    /// Item → its note's path as written.
    by_item: HashMap<ItemId, Box<str>>,
}

impl State {
    /// `(path, item, sha256)` of the note at `path`, in any case.
    fn at(&self, path: &str) -> Option<(&str, ItemId, [u8; 32])> {
        let (id, sha) = self.by_path.get(path.to_lowercase().as_str())?;
        Some((self.by_item.get(id)?, *id, *sha))
    }

    fn path_of(&self, id: ItemId) -> Option<&str> {
        self.by_item.get(&id).map(|p| &**p)
    }

    fn sha_at(&self, path: &str) -> Option<[u8; 32]> {
        self.at(path).map(|e| e.2)
    }

    /// Every note as `(lowercased path, path, item, sha256)`.
    fn entries(&self) -> impl Iterator<Item = (&str, &str, ItemId, [u8; 32])> {
        self.by_path.iter().filter_map(|(key, (id, sha))| Some((&**key, &**self.by_item.get(id)?, *id, *sha)))
    }

    fn set(&mut self, path: &str, id: ItemId, sha: [u8; 32]) {
        if let Some(old) = self.by_item.remove(&id) {
            self.by_path.remove(old.to_lowercase().as_str());
        }
        if let Some((other, _)) = self.by_path.remove(path.to_lowercase().as_str()) {
            self.by_item.remove(&other);
        }
        self.by_path.insert(path.to_lowercase().into(), (id, sha));
        self.by_item.insert(id, path.into());
    }

    fn remove(&mut self, path: &str) {
        if let Some((id, _)) = self.by_path.remove(path.to_lowercase().as_str()) {
            self.by_item.remove(&id);
        }
    }
}

/// What a note says.
#[derive(Debug, Default, PartialEq)]
struct Note {
    id: Option<ItemId>,
    /// `None`: the note has no frontmatter, so only its heading and text count.
    fields: Option<Fields>,
    /// The `# ` heading.
    title: Option<String>,
    text: String,
}

/// The frontmatter a human may edit. With a frontmatter, a missing `tags`, `entity` or
/// `status` means none; a missing `kind`, `importance` or `pinned` keeps the stored one.
#[derive(Debug, Default, PartialEq)]
struct Fields {
    kind: Option<String>,
    tags: Vec<String>,
    importance: Option<i64>,
    pinned: Option<bool>,
    entity: Option<String>,
    status: Option<String>,
    /// The version the note was written at (read-only): the base its changes are taken from.
    version: Option<i64>,
}

/// What one batch of note changes did, for the inbox.
#[derive(Default)]
struct Report {
    done: Vec<String>,
    errors: Vec<(String, String)>,
}

impl Mirror {
    pub fn new(brain: Brain, home: &Path) -> Self {
        Self { brain, root: paths::notes(home), state: State::default(), dirty: HashSet::new(), dirty_since: None, full_due: false, marker: None, stopping: Arc::default() }
    }

    fn load_state(&mut self) -> Result<()> {
        self.state = State::default();
        for (path, id, sha) in self.brain.mirror_state()? {
            self.state.set(&path, id, unhex(&sha));
        }
        Ok(())
    }

    /// At daemon start: writes every note when `notes/` is missing or shows another brain
    /// (restored, imported); otherwise reads back what the human changed while nothing watched,
    /// then writes what changed in the brain.
    pub fn start(&mut self) -> Result<()> {
        self.load_state()?;
        if !self.root.is_dir() || self.state.by_path.is_empty() || !self.marker_ok()? {
            tracing::info!("notes: writing every note to {}", self.root.display());
            return self.pass(true).map(drop);
        }
        let mut rels: Vec<String> = Vec::new();
        md_files(&self.root, "", &mut rels);
        rels.extend(self.state.by_item.values().map(|p| &**p).filter(|p| !p.starts_with(TRASH) && !self.root.join(p).exists()).map(String::from));
        self.changed(rels)?;
        self.pass(false).map(drop)
    }

    /// Writes every note again from the brain, over edits not read back yet (`agentsuited
    /// mirror --rebuild`): `{notes, written, moved_away, removed, ms}`.
    pub fn rebuild(&mut self) -> Result<Value> {
        self.load_state()?;
        self.dirty.clear();
        self.dirty_since = None;
        self.pass(true)
    }

    /// A live event named `item`: its note (and the notes naming it) are written soon.
    pub fn touch(&mut self, item: &str) {
        if let Ok(id @ (ItemId::Memory(_) | ItemId::Entity(_) | ItemId::Link(_))) = item.parse::<ItemId>() {
            self.dirty.insert(id);
            let now = Instant::now();
            self.dirty_since = Some((self.dirty_since.map_or(now, |d| d.0), now));
        }
    }

    /// The live stream dropped events: the next flush checks every note.
    pub fn lagged(&mut self) {
        self.full_due = true;
        self.dirty_since.get_or_insert((Instant::now(), Instant::now()));
    }

    /// Changes have been quiet for `delay` (or pending for 5 × `delay`).
    pub fn due(&self, delay: Duration) -> bool {
        self.dirty_since.is_some_and(|(first, last)| last.elapsed() >= delay || first.elapsed() >= delay * 5)
    }

    /// Writes the notes the pending changes touched. A note with file events not read yet
    /// (`unread`: lowercased paths) waits for them: it may have been moved or deleted.
    pub fn flush(&mut self, unread: &HashSet<String>) -> Result<()> {
        if !self.root.is_dir() {
            // The loop watches the folder again first, then writes every note.
            return Ok(());
        }
        self.dirty_since = None;
        if std::mem::take(&mut self.full_due) {
            self.dirty.clear();
            return self.pass(false).map(drop);
        }
        let ids: Vec<ItemId> = self.dirty.drain().collect();
        if ids.is_empty() {
            return Ok(());
        }
        let affected = self.brain.note_affected(&ids)?;
        let items = self.brain.note_items(&affected)?;
        for it in &items {
            if self.state.path_of(it.id).is_some_and(|p| unread.contains(&p.to_lowercase())) {
                self.touch(&it.id.to_string());
                continue;
            }
            if let Err(e) = self.write(it, false) {
                tracing::warn!("notes: {} not written: {e}", it.id);
            }
        }
        let found: HashSet<ItemId> = items.iter().map(|i| i.id).collect();
        let gone: HashSet<ItemId> = affected.into_iter().filter(|i| !found.contains(i)).collect();
        if !gone.is_empty() {
            self.drop_orphans(|id| gone.contains(&id))?;
        }
        self.mark()
    }

    /// Every note: written when the brain changed it (`force`: always; and notes carrying an
    /// id that are not their item's current note move to `.trash/`).
    fn pass(&mut self, force: bool) -> Result<Value> {
        let started = Instant::now();
        fs::create_dir_all(self.root.join(MEMORIES))?;
        let ids = self.brain.note_ids()?;
        let mut written = 0;
        for chunk in ids.chunks(500) {
            if self.stopping.load(Ordering::Relaxed) {
                tracing::info!("notes: stopping after {written} of {} notes; the next start finishes them", ids.len());
                return Ok(json!({"notes": ids.len(), "written": written, "stopped": true, "ms": started.elapsed().as_millis() as u64}));
            }
            for it in self.brain.note_items(chunk)? {
                match self.write(&it, force) {
                    Ok(w) => written += usize::from(w),
                    Err(e) => tracing::warn!("notes: {} not written: {e}", it.id),
                }
            }
        }
        let all: HashSet<ItemId> = ids.into_iter().collect();
        let removed = self.drop_orphans(|id| !all.contains(&id))?;
        let moved_away = if force { self.stale_away()? } else { 0 };
        self.mark()?;
        Ok(json!({"notes": all.len(), "written": written, "moved_away": moved_away, "removed": removed, "ms": started.elapsed().as_millis() as u64}))
    }

    /// Notes with an id that are not that item's current note (copies left by a restore or an
    /// import, items no longer in the brain) move to `.trash/`. Notes without an id are the
    /// human's and stay.
    fn stale_away(&mut self) -> Result<usize> {
        let mut rels = Vec::new();
        md_files(&self.root, "", &mut rels);
        let mut n = 0;
        for rel in rels {
            if self.state.at(&rel).is_some() {
                continue;
            }
            let Ok(text) = fs::read_to_string(self.root.join(&rel)) else { continue };
            if parse(&text).is_ok_and(|note| note.id.is_some()) {
                let to = free_name(&self.root, &format!("{TRASH}/{}", file_name(&rel)));
                fs::create_dir_all(self.root.join(TRASH))?;
                fs::rename(self.root.join(&rel), self.root.join(to))?;
                n += 1;
            }
        }
        Ok(n)
    }

    /// Removes the notes of items `gone` says no longer exist (purged), unless the human
    /// changed them since. Returns how many.
    fn drop_orphans(&mut self, gone: impl Fn(ItemId) -> bool) -> Result<usize> {
        let orphans: Vec<(String, [u8; 32])> = self.state.entries().filter(|e| gone(e.2)).map(|(_, p, _, s)| (p.to_string(), s)).collect();
        for (path, sha) in &orphans {
            let full = self.root.join(path);
            if fs::read(&full).is_ok_and(|b| sha256(&b) == *sha) {
                let _ = fs::remove_file(&full);
            }
            self.brain.mirror_unrecord(path)?;
            self.state.remove(path);
        }
        Ok(orphans.len())
    }

    fn marker_ok(&self) -> Result<bool> {
        let v: Value = match fs::read_to_string(self.root.join(MARKER)).map(|t| serde_json::from_str(&t)) {
            Ok(Ok(v)) => v,
            _ => return Ok(false),
        };
        Ok(match (v["event"].as_i64(), v["ts"].as_str()) {
            (Some(0), _) => self.brain.event_ts(None)?.is_none(),
            (Some(id), Some(ts)) => self.brain.event_ts(Some(id))?.is_some_and(|(_, t)| t == ts),
            _ => false,
        })
    }

    fn mark(&mut self) -> Result<()> {
        let now = self.brain.event_ts(None)?;
        if now != self.marker {
            let (id, ts) = now.clone().unwrap_or((0, String::new()));
            write_file(&self.root.join(MARKER), &json!({"event": id, "ts": ts}).to_string())?;
            self.marker = now;
        }
        Ok(())
    }

    /// Writes `it`'s note where it belongs, moving it there, unless it is unchanged or holds an
    /// edit the watcher has not read yet (`force` writes anyway). Returns whether it wrote.
    fn write(&mut self, it: &NoteItem, force: bool) -> Result<bool> {
        let cur = self.state.path_of(it.id).map(str::to_string);
        let target = self.place(it, cur.as_deref(), force);
        let content = self.render(it);
        let sha = sha256(content.as_bytes());
        if let Some(cur) = cur.as_deref().filter(|_| !force) {
            let (known, on_disk) = (self.state.sha_at(cur), self.root.join(cur));
            if same(cur, &target) && known == Some(sha) && on_disk.exists() {
                return Ok(false);
            }
            // The human's edit, not read yet: the watcher brings it in first.
            if fs::read(&on_disk).is_ok_and(|b| known != Some(sha256(&b))) {
                return Ok(false);
            }
        }
        write_file(&self.root.join(&target), &content)?;
        if let Some(cur) = cur.filter(|c| !same(c, &target)) {
            let _ = fs::remove_file(self.root.join(cur));
        }
        self.brain.mirror_record(&target, it.id, &hex(&sha))?;
        self.state.set(&target, it.id, sha);
        Ok(true)
    }

    /// Where `it`'s note goes: `.trash/` when forgotten; where the human put it (a new note, a
    /// note moved into a folder of theirs); else the mirror's own name for it. Never onto
    /// another item's note or a file of the human's.
    fn place(&self, it: &NoteItem, cur: Option<&str>, force: bool) -> String {
        let want = match cur {
            Some(c) if it.deleted && c.starts_with(TRASH) => c.to_string(),
            Some(c) if !it.deleted && !c.starts_with(TRASH) && !mirror_named(c, it.id) => c.to_string(),
            _ if it.deleted => format!("{TRASH}/{}", file_name(cur.filter(|c| !c.starts_with(TRASH)).unwrap_or(&self.canonical(it)))),
            _ => self.canonical(it),
        };
        if cur.is_some_and(|c| same(c, &want)) {
            return want;
        }
        let taken = self.state.at(&want).is_some_and(|e| e.1 != it.id);
        // A memory's own name carries its id, and .trash is the mirror's: only an entity's
        // name can meet a file of the human's.
        let foreign = matches!(it.id, ItemId::Entity(_))
            && !want.starts_with(TRASH)
            && self.state.at(&want).is_none()
            && self.root.join(&want).exists()
            && !(force && fs::read_to_string(self.root.join(&want)).is_ok_and(|t| parse(&t).is_ok_and(|n| n.id == Some(it.id))));
        if taken || foreign { with_id(&want, it.id) } else { want }
    }

    fn canonical(&self, it: &NoteItem) -> String {
        match it.id {
            ItemId::Memory(_) => format!("{MEMORIES}/{} ({}).md", file_part(&it.title, TITLE_CHARS), it.id),
            _ => format!("{}.md", entity_stem(&it.title, &it.kind, it.shared_name)),
        }
    }

    /// `[[stem]]` of the note `r` names (`[[stem|name]]` when an entity's file name differs).
    fn wikilink(&self, r: &NoteRef) -> String {
        let stem = match self.state.path_of(r.id).filter(|p| !p.starts_with(TRASH)) {
            Some(p) => file_stem(p).to_string(),
            None if matches!(r.id, ItemId::Memory(_)) => format!("{} ({})", file_part(&r.title, TITLE_CHARS), r.id),
            None => entity_stem(&r.title, &r.kind, r.shared_name),
        };
        let shown: String = r.title.chars().map(|c| if matches!(c, '[' | ']' | '|') || c.is_control() { ' ' } else { c }).collect();
        if matches!(r.id, ItemId::Entity(_)) && stem != shown { format!("[[{stem}|{shown}]]") } else { format!("[[{stem}]]") }
    }

    fn render(&self, it: &NoteItem) -> String {
        let mut s = format!("---\nid: {}\nkind: {}\n", it.id, quote(&it.kind));
        let opt = |v: Option<&str>| v.map(|v| format!(" {}", quote(v))).unwrap_or_default();
        if matches!(it.id, ItemId::Memory(_)) {
            if it.tags.is_empty() {
                s += "tags: []\n";
            } else {
                s += "tags:\n";
                it.tags.iter().for_each(|t| s += &format!("  - {}\n", quote(t)));
            }
        } else {
            s += &format!("status:{}\n", opt(it.status.as_deref()));
        }
        s += &format!("importance: {}\npinned: {}\n", it.importance, it.pinned);
        if matches!(it.id, ItemId::Memory(_)) {
            s += &format!("entity:{}\n", opt(it.entity.as_ref().map(|e| e.title.as_str())));
        }
        for (k, v) in [("source", &it.source), ("created_by", &it.created_by), ("created_at", &it.created_at), ("updated_by", &it.updated_by), ("updated_at", &it.updated_at)] {
            s += &format!("{k}: {}\n", quote(v));
        }
        s += &format!("version: {}\n---\n# {}\n", it.version, it.title);
        let text = it.text.replace("\r\n", "\n");
        if !text.trim().is_empty() {
            s += &format!("\n{}\n", text.trim());
        }
        let mut foot = Vec::new();
        if let Some(e) = &it.entity {
            foot.push(format!("Entity: {}", self.wikilink(e)));
        }
        if !it.links.is_empty() {
            foot.push(format!("Links: {}", it.links.iter().map(|(rel, r)| format!("{rel} {}", self.wikilink(r))).collect::<Vec<_>>().join(", ")));
        }
        if !foot.is_empty() {
            s += &format!("\n{}\n", foot.join("\n"));
        }
        s
    }

    /// Reads back notes the human changed (paths relative to `notes/`, folders walked): edits
    /// become human edits, a note without an id becomes a memory, a deleted note forgets its
    /// item. What cannot be applied changes nothing and becomes an inbox item.
    pub fn changed(&mut self, rels: Vec<String>) -> Result<()> {
        if !self.root.is_dir() {
            // The folder itself went: no reason to forget anything. The loop writes it again.
            return Ok(());
        }
        let mut files = BTreeSet::new();
        let mut gone: BTreeMap<String, ItemId> = BTreeMap::new();
        for rel in rels {
            let full = self.root.join(&rel);
            if full.is_dir() {
                let mut found = Vec::new();
                md_files(&self.root, &rel, &mut found);
                files.extend(found);
            } else if full.is_file() {
                if rel.ends_with(".md") {
                    files.insert(rel);
                }
            } else {
                let lower = rel.to_lowercase();
                let below = format!("{lower}/");
                for (key, path, id, _) in self.state.entries() {
                    if (key == lower || key.starts_with(&below)) && !path.starts_with(TRASH) && !self.root.join(path).exists() {
                        gone.insert(path.to_string(), id);
                    }
                }
            }
        }
        let mut report = Report::default();
        let mut claimed = HashSet::new();
        for rel in files {
            match self.read_back(&rel, &mut claimed) {
                Ok(Some(done)) => report.done.push(done),
                Ok(None) => {}
                Err(e) => report.errors.push((rel, e)),
            }
        }
        gone.retain(|_, id| !claimed.contains(id));
        self.forget_deleted(gone, &mut report)?;
        self.tell(report)?;
        self.mark()
    }

    /// Forgets the items of deleted notes, unless too many went at once.
    fn forget_deleted(&mut self, gone: BTreeMap<String, ItemId>, report: &mut Report) -> Result<()> {
        if gone.len() > MASS_FORGET {
            let names: Vec<&str> = gone.keys().take(3).map(String::as_str).collect();
            report.errors.push((
                format!("{} notes", gone.len()),
                format!(
                    "{} notes were deleted at once ({}, …), so nothing was forgotten and they are written again; forget them in the AgentSuite app, or delete at most {MASS_FORGET} notes at a time",
                    gone.len(),
                    names.join(", ")
                ),
            ));
            for id in gone.values() {
                self.touch(&id.to_string());
            }
            return Ok(());
        }
        let ids: Vec<ItemId> = gone.values().copied().collect();
        let titles: HashMap<ItemId, String> = self.brain.note_items(&ids)?.into_iter().map(|i| (i.id, i.title)).collect();
        for (path, id) in gone {
            match self.brain.human_forget(&id.to_string(), &format!("its note {path} was deleted")) {
                Ok(_) => report.done.push(format!("{id} \"{}\" forgotten", titles.get(&id).map_or("", String::as_str))),
                Err(e) if e.code == ErrorCode::NotFound => {
                    self.brain.mirror_unrecord(&path)?;
                    self.state.remove(&path);
                }
                Err(e) => report.errors.push((path, teach(e))),
            }
        }
        Ok(())
    }

    /// Inbox items for what one batch did: one `note_edited` listing the changes, one
    /// `note_invalid` per note that could not be applied (at most 5).
    fn tell(&self, r: Report) -> Result<()> {
        if !r.done.is_empty() {
            let n = r.done.len();
            let summary = format!("the human changed {n} note{}: {}", if n == 1 { "" } else { "s" }, r.done.join(", "));
            self.brain.inbox_add("note_edited", &summary, Some(&json!({"changes": r.done})), None)?;
        }
        for (path, error) in r.errors.into_iter().take(5) {
            let summary = format!("note {path} was not applied: {error}");
            let data = json!({"path": path, "error": error, "fix": "correct the note and save it again; nothing in the brain changed"});
            self.brain.inbox_add("note_invalid", &summary, Some(&data), None)?;
        }
        Ok(())
    }

    /// Applies one changed note. `Ok(Some(what))` when the brain changed, `Ok(None)` when the
    /// note holds nothing new (the mirror's own write, an empty new note), `Err` (a teaching
    /// message) when the note cannot be applied.
    fn read_back(&mut self, rel: &str, claimed: &mut HashSet<ItemId>) -> std::result::Result<Option<String>, String> {
        // Locked or gone since: its next change brings it back.
        let Ok(bytes) = fs::read(self.root.join(rel)) else { return Ok(None) };
        let sha = sha256(&bytes);
        let known = self.state.at(rel).map(|(_, id, sha)| (id, sha));
        if known.is_some_and(|k| k.1 == sha) {
            return Ok(None);
        }
        let text = String::from_utf8(bytes).map_err(|_| "it is not UTF-8 text".to_string())?;
        let note = parse(&text)?;
        let mut id = note.id.or(known.map(|k| k.0));
        // A copy of another note (its original is still there) is a new memory; a copy out of
        // .trash restores its item.
        if let Some(i) = note.id
            && self.state.path_of(i).is_some_and(|p| !same(p, rel) && !p.starts_with(TRASH) && self.root.join(p).is_file())
        {
            id = None;
        }
        let res = match id {
            None => self.create(rel, note),
            Some(id) => {
                claimed.insert(id);
                self.update(rel, id, note)
            }
        };
        let (id, done) = res?;
        if let Some(id) = id {
            self.brain.mirror_record(rel, id, &hex(&sha)).map_err(teach)?;
            self.state.set(rel, id, sha);
        }
        Ok(done)
    }

    fn create(&mut self, rel: &str, note: Note) -> std::result::Result<(Option<ItemId>, Option<String>), String> {
        if note.text.is_empty() {
            // Still being written (editors save an empty note first).
            return Ok((None, None));
        }
        let f = note.fields.unwrap_or_default();
        let title = note.title.unwrap_or_else(|| file_stem(rel).to_string());
        let kind = f.kind.map(|k| k.parse::<MemoryKind>()).transpose().map_err(teach)?;
        let entity = f.entity.map(|e| self.entity_arg(&e));
        let m = NewMemory {
            text: note.text,
            title: Some(title.clone()),
            kind,
            tags: Some(f.tags),
            importance: f.importance.map(|i| i as u8),
            entity,
            pinned: f.pinned,
        };
        let id = self.brain.human_create_memory(m).map_err(teach)?["id"].as_str().and_then(|s| s.parse().ok());
        let id: ItemId = id.ok_or("the brain returned no id")?;
        Ok((Some(id), Some(format!("{id} \"{title}\" new"))))
    }

    fn update(&mut self, rel: &str, id: ItemId, note: Note) -> std::result::Result<(Option<ItemId>, Option<String>), String> {
        let it = self.brain.note_items(&[id]).map_err(teach)?.pop().ok_or_else(|| {
            format!("{id} is not in the brain (purged, or the brain was restored or imported); remove the id line to save the note as a new memory")
        })?;
        let mut what = Vec::new();
        if it.deleted {
            self.brain.human_restore(&id.to_string()).map_err(teach)?;
            what.push("restored");
        }
        let base = self.base(&it, note.fields.as_ref().and_then(|f| f.version));
        let old = self.state.path_of(id).map(str::to_string);
        let moved = old.as_deref().is_some_and(|o| o != rel);
        // Renaming a note named after its title renames the item (Obsidian's inline title).
        let max = if matches!(id, ItemId::Memory(_)) { TITLE_CHARS } else { NAME_CHARS };
        let renamed = old
            .filter(|o| moved && name_title(o, &base) == file_part(&base.title, max) && name_title(rel, &it) != name_title(o, &it))
            .map(|_| name_title(rel, &it));
        let title = note.title.clone().filter(|t| t.trim() != base.title.trim()).or(renamed).filter(|t| t.trim() != it.title.trim());
        let changed = if matches!(id, ItemId::Memory(_)) { self.patch_memory(&it, &base, title, note)? } else { self.patch_entity(&it, &base, title, note)? };
        if changed {
            what.push("edited");
        }
        if moved {
            // Its note may belong under the mirror's name now, or keep the human's place.
            self.touch(&id.to_string());
        }
        let done = (!what.is_empty()).then(|| format!("{id} \"{}\" {}", it.title, what.join(" and ")));
        Ok((Some(id), done))
    }

    /// `it` as its note showed it at `version` (from the item's history): the base of a
    /// three-way merge, so a note written before an agent's change only changes what the human
    /// changed in it. `it` itself when the note is current or that version is no longer kept.
    fn base(&self, it: &NoteItem, version: Option<i64>) -> NoteItem {
        let Some(v) = version.filter(|v| *v < it.version) else { return it.clone() };
        let id = it.id.to_string();
        let full = if matches!(it.id, ItemId::Memory(_)) { self.brain.memory(&id) } else { self.brain.entity(&id) };
        let Some(d) = full.ok().and_then(|f| f["history"].as_array()?.iter().find(|h| h["version"] == v).map(|h| h["data"].clone())) else {
            return it.clone();
        };
        let s = |k: &str| d[k].as_str().map(String::from);
        let mut b = it.clone();
        b.title = s("title").or_else(|| s("name")).unwrap_or(b.title);
        b.text = s("text").or_else(|| s("summary")).unwrap_or(b.text);
        b.kind = s("kind").unwrap_or(b.kind);
        b.importance = d["importance"].as_i64().unwrap_or(b.importance);
        b.pinned = d["pinned"].as_i64().map_or(b.pinned, |p| p != 0);
        if let Some(tags) = d["tags"].as_array() {
            b.tags = tags.iter().filter_map(|t| t.as_str().map(String::from)).collect();
        }
        if matches!(it.id, ItemId::Entity(_)) {
            b.status = s("status");
        } else if d["entity_id"].as_i64() != it.entity.as_ref().map(|e| e.id.num()) {
            let e = d["entity_id"].as_i64().and_then(|e| self.brain.note_items(&[ItemId::Entity(e)]).ok()?.pop());
            b.entity = e.map(|e| NoteRef { id: e.id, title: e.title, kind: e.kind, shared_name: e.shared_name });
        }
        b
    }

    /// Applies what the note changed against `base` that the brain does not already say.
    fn patch_memory(&self, it: &NoteItem, base: &NoteItem, title: Option<String>, note: Note) -> std::result::Result<bool, String> {
        let mut p = MemoryPatch { title, ..MemoryPatch::default() };
        if norm(&note.text) != norm(&base.text) && norm(&note.text) != norm(&it.text) {
            if note.text.is_empty() {
                return Err("the note has no text below its heading, and a memory needs text; delete the note to forget it".into());
            }
            p.text = Some(note.text);
        }
        if let Some(f) = note.fields {
            if let Some(k) = f.kind.filter(|k| *k != base.kind && *k != it.kind) {
                p.kind = Some(k.parse().map_err(teach)?);
            }
            if f.tags != base.tags && f.tags != it.tags {
                p.tags = Some(f.tags);
            }
            p.importance = f.importance.filter(|i| *i != base.importance && *i != it.importance).map(|i| i as u8);
            p.pinned = f.pinned.filter(|p| *p != base.pinned && *p != it.pinned);
            if !same_entity(f.entity.as_deref(), base.entity.as_ref()) && !same_entity(f.entity.as_deref(), it.entity.as_ref()) {
                p.entity = Some(f.entity.map(|e| self.entity_arg(&e)));
            }
        }
        let any = p.title.is_some() || p.text.is_some() || p.kind.is_some() || p.tags.is_some() || p.importance.is_some() || p.pinned.is_some() || p.entity.is_some();
        if any {
            self.brain.human_patch_memory(&it.id.to_string(), p).map_err(teach)?;
        }
        Ok(any)
    }

    fn patch_entity(&self, it: &NoteItem, base: &NoteItem, name: Option<String>, note: Note) -> std::result::Result<bool, String> {
        let mut p = EntityPatch { name, ..EntityPatch::default() };
        if norm(&note.text) != norm(&base.text) && norm(&note.text) != norm(&it.text) {
            p.summary = Some(note.text);
        }
        if let Some(f) = note.fields {
            if f.kind.as_ref().is_some_and(|k| *k != it.kind) {
                return Err(format!("the kind of {} stays {}: an entity's kind cannot change from its note; put kind: {} back", it.id, it.kind, it.kind));
            }
            let status = f.status.unwrap_or_default();
            let differs = |s: &Option<String>| status.trim() != s.as_deref().unwrap_or("");
            if differs(&base.status) && differs(&it.status) {
                p.status = Some(status);
            }
            p.importance = f.importance.filter(|i| *i != base.importance && *i != it.importance).map(|i| i as u8);
            p.pinned = f.pinned.filter(|p| *p != base.pinned && *p != it.pinned);
        }
        let any = p.name.is_some() || p.summary.is_some() || p.status.is_some() || p.importance.is_some() || p.pinned.is_some();
        if any {
            self.brain.human_patch_entity(&it.id.to_string(), p).map_err(teach)?;
        }
        Ok(any)
    }

    /// An `entity:` value as the brain takes it: `[[stem|name]]` and `[[stem]]` become the id of
    /// the entity note with that stem, anything else stays a name or id.
    fn entity_arg(&self, value: &str) -> String {
        let target = link_target(value);
        let note = format!("{target}.md");
        match self.state.at(&note) {
            Some((_, id @ ItemId::Entity(_), _)) => id.to_string(),
            _ => target.to_string(),
        }
    }
}

/// Parses a note: frontmatter (strict; see `frontmatter`), `# ` heading, text, and the
/// generated `Entity:`/`Links:` footer, which is dropped.
fn parse(text: &str) -> std::result::Result<Note, String> {
    let text = text.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    let (fm, body) = frontmatter::split(&text)?;
    let mut note = Note::default();
    if let Some(fm) = fm {
        let mut f = Fields::default();
        for (key, val, n) in fm {
            let one = |v: &Val| match v {
                Val::Str(s) => Ok(Some(s.trim().to_string())),
                Val::Null => Ok(None),
                Val::List(_) => Err(format!("line {n}: {key} takes one value, not a list")),
            };
            match key.as_str() {
                "id" => {
                    note.id = one(&val)?
                        .map(|v| {
                            v.parse::<ItemId>().ok().filter(|i| matches!(i, ItemId::Memory(_) | ItemId::Entity(_))).ok_or_else(|| {
                                format!("line {n}: id '{v}' is not a memory (m42) or entity (e7) id; remove the line to save the note as a new memory")
                            })
                        })
                        .transpose()?;
                }
                "kind" => f.kind = one(&val)?,
                "tags" => {
                    let raw = match val {
                        Val::List(v) => v,
                        Val::Str(s) => vec![s],
                        Val::Null => Vec::new(),
                    };
                    // Normalized as the brain stores tags, so a note reads back exactly the tags it was written with.
                    for t in raw {
                        let t = agentsuite_brain::norm_tag(&t);
                        if !t.is_empty() && !f.tags.contains(&t) {
                            f.tags.push(t);
                        }
                    }
                }
                "importance" => {
                    f.importance = one(&val)?
                        .map(|v| v.parse::<i64>().ok().filter(|i| (1..=5).contains(i)).ok_or_else(|| format!("line {n}: importance must be a whole number from 1 to 5, not '{v}'")))
                        .transpose()?;
                }
                "pinned" => {
                    f.pinned = one(&val)?
                        .map(|v| match v.as_str() {
                            "true" => Ok(true),
                            "false" => Ok(false),
                            _ => Err(format!("line {n}: pinned must be true or false, not '{v}'")),
                        })
                        .transpose()?;
                }
                "entity" => f.entity = one(&val)?.filter(|v| !v.is_empty()),
                "status" => f.status = one(&val)?,
                "version" => f.version = one(&val)?.and_then(|v| v.parse().ok()),
                // Read-only (id-bound provenance) or the human's own properties.
                _ => {}
            }
        }
        note.fields = Some(f);
    }
    let mut lines: Vec<&str> = body.lines().collect();
    while lines.first().is_some_and(|l| l.trim().is_empty()) {
        lines.remove(0);
    }
    if let Some(h) = lines.first().and_then(|l| l.strip_prefix("# ")) {
        note.title = Some(h.trim().to_string()).filter(|t| !t.is_empty());
        lines.remove(0);
    }
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    // ponytail: a memory whose own last paragraph is "Entity: [[...]]"/"Links: ..." lines loses it on read-back.
    let foot = lines.iter().rev().take_while(|l| l.starts_with("Entity: [[") || l.starts_with("Links: ")).count();
    if foot > 0 && (foot == lines.len() || lines[lines.len() - foot - 1].trim().is_empty()) {
        lines.truncate(lines.len() - foot);
    }
    note.text = lines.join("\n").trim().to_string();
    Ok(note)
}

/// A file name part: characters Windows or wikilinks cannot hold become spaces, spaces
/// collapse, leading dots and trailing dots and spaces go (Windows drops them), device names
/// get a `_`, at most `max` chars, never empty.
pub(crate) fn file_part(s: &str, max: usize) -> String {
    let s: String = s.chars().map(|c| if c.is_control() || "<>:\"/\\|?*#^[]".contains(c) { ' ' } else { c }).collect();
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let cut: String = s.trim_start_matches(['.', ' ']).chars().take(max).collect();
    let mut out = cut.trim_end_matches(['.', ' ']).to_string();
    if out.is_empty() {
        out = "untitled".into();
    }
    let stem = out.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$")
        || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.as_bytes()[3].is_ascii_digit());
    if device {
        out.push('_');
    }
    out
}

fn entity_stem(name: &str, kind: &str, shared: bool) -> String {
    let s = file_part(name, NAME_CHARS);
    if shared { format!("{s} ({kind})") } else { s }
}

/// Whether `path` is the kind of name the mirror gives `id` (so the mirror may rename it).
fn mirror_named(path: &str, id: ItemId) -> bool {
    match id {
        ItemId::Memory(_) => path.strip_prefix(MEMORIES).and_then(|p| p.strip_prefix('/')).is_some_and(|n| !n.contains('/') && n.ends_with(&format!(" ({id}).md"))),
        _ => !path.contains('/'),
    }
}

/// The title a note's file name shows: its stem without the mirror's ` (m42)`/` (kind)`.
fn name_title(path: &str, it: &NoteItem) -> String {
    let stem = file_stem(path);
    let s = stem.strip_suffix(&format!(" ({})", it.id)).or_else(|| stem.strip_suffix(&format!(" ({})", it.kind))).unwrap_or(stem);
    s.to_string()
}

/// Whether an `entity:` value names `r` (by name, id or note name).
fn same_entity(value: Option<&str>, r: Option<&NoteRef>) -> bool {
    match (value.map(link_target), r) {
        (None, None) => true,
        (Some(e), Some(r)) => e.eq_ignore_ascii_case(&r.title) || e == r.id.to_string() || e.eq_ignore_ascii_case(&entity_stem(&r.title, &r.kind, r.shared_name)),
        _ => false,
    }
}

/// `webapp` from `[[webapp (project)|webapp]]`'s target `webapp (project)`, or the text itself.
fn link_target(s: &str) -> &str {
    let s = s.trim();
    let inner = s.strip_prefix("[[").and_then(|s| s.strip_suffix("]]")).unwrap_or(s);
    inner.split('|').next().unwrap_or(inner).trim()
}

/// `x.md` → `x (e7).md`.
fn with_id(path: &str, id: ItemId) -> String {
    let stem = path.strip_suffix(".md").unwrap_or(path);
    format!("{stem} ({id}).md")
}

/// `path`, or `path` with ` 2`, ` 3`... before `.md` when a file is there.
fn free_name(root: &Path, path: &str) -> String {
    let stem = path.strip_suffix(".md").unwrap_or(path);
    (1..).map(|i| if i == 1 { path.to_string() } else { format!("{stem} {i}.md") }).find(|p| !root.join(p).exists()).expect("some name is free")
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn file_stem(path: &str) -> &str {
    let n = file_name(path);
    n.strip_suffix(".md").unwrap_or(n)
}

/// Case-insensitive path equality (Windows and macOS file names).
fn same(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// Text as compared with the brain: `\n` line ends, trimmed.
fn norm(s: &str) -> String {
    s.replace("\r\n", "\n").trim().to_string()
}

fn teach(e: Error) -> String {
    match e.fix {
        Some(f) => format!("{} (fix: {f})", e.message),
        None => e.message,
    }
}

pub(crate) fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// `mirror_state.sha256` as the brain stores it.
fn hex(sha: &[u8; 32]) -> String {
    sha.iter().map(|b| format!("{b:02x}")).collect()
}

/// A stored `sha256` back as bytes (malformed: zeros, which no content hashes to, so the note
/// reads as changed).
fn unhex(s: &str) -> [u8; 32] {
    let mut out = [0; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = s.get(2 * i..2 * i + 2).and_then(|h| u8::from_str_radix(h, 16).ok()).unwrap_or(0);
    }
    out
}

/// `.md` files below `dir` (relative to `root`, `""` for all), skipping dot folders such as
/// `.trash` and `.obsidian`.
fn md_files(root: &Path, dir: &str, out: &mut Vec<String>) {
    let Ok(rd) = fs::read_dir(root.join(dir)) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let rel = if dir.is_empty() { name.clone() } else { format!("{dir}/{name}") };
        match e.file_type() {
            Ok(t) if t.is_dir() => md_files(root, &rel, out),
            Ok(t) if t.is_file() && name.ends_with(".md") => out.push(rel),
            _ => {}
        }
    }
}

/// Writes through a hidden temp file renamed into place, so Obsidian never reads half a note.
/// Retries briefly: on Windows a virus scanner or indexer may hold the file a moment.
fn write_file(path: &Path, content: &str) -> Result<()> {
    let fail = |e: std::io::Error| Error::internal(format!("cannot write {}: {e}", path.display())).fix("close the program holding the note; the next change writes it again");
    let dir = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    // A fresh, unguessable name opened with create_new: a link planted beside the note is never
    // written through. Dropped unpersisted, the temp file deletes itself.
    let prefix = format!(".{}.", path.file_name().unwrap_or_default().to_string_lossy());
    let mut tmp = tempfile::Builder::new().prefix(&prefix).suffix(TMP).tempfile_in(dir).map_err(fail)?;
    std::io::Write::write_all(&mut tmp, content.as_bytes()).map_err(fail)?;
    let mut tries = 0;
    loop {
        match tmp.persist(path) {
            Ok(_) => return Ok(()),
            Err(e) if tries < 3 => {
                tries += 1;
                tmp = e.file;
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => return Err(fail(e.error)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_names_are_safe_on_windows_and_for_wikilinks() {
        assert_eq!(file_part("Deploy: use blue/green [v2] #ops", 60), "Deploy use blue green v2 ops");
        assert_eq!(file_part("  ..hidden. ", 60), "hidden");
        assert_eq!(file_part("CON", 60), "CON_");
        assert_eq!(file_part("nul.txt", 60), "nul.txt_");
        assert_eq!(file_part("COM1", 60), "COM1_");
        assert_eq!(file_part("COM10", 60), "COM10");
        assert_eq!(file_part("???", 60), "untitled");
        assert_eq!(file_part(&"word ".repeat(30), 60).chars().count(), 59, "cut, then trailing space dropped");
        assert_eq!(file_part("ends with dot.", 60), "ends with dot");
        assert_eq!(entity_stem("webapp", "project", true), "webapp (project)");
        assert_eq!(with_id("webapp.md", ItemId::Entity(7)), "webapp (e7).md");
        assert_eq!(link_target("[[webapp (project)|webapp]]"), "webapp (project)");
        assert_eq!(link_target(" webapp "), "webapp");
        assert!(mirror_named("memories/x (m4).md", ItemId::Memory(4)) && !mirror_named("memories/x (m5).md", ItemId::Memory(4)));
        assert!(!mirror_named("mine/x (m4).md", ItemId::Memory(4)) && mirror_named("webapp.md", ItemId::Entity(1)) && !mirror_named("a/webapp.md", ItemId::Entity(1)));
    }

    #[test]
    fn a_stopped_pass_ends_unmarked_and_the_next_one_finishes() {
        let d = tempfile::tempdir().unwrap();
        let b = Brain::open(d.path(), agentsuite_brain::Config { embedding_model: "hash".into(), ..Default::default() }).unwrap();
        for t in ["Stop fast", "Finish later"] {
            let m = NewMemory { text: format!("{t}."), title: Some(t.into()), kind: None, tags: None, importance: None, entity: None, pinned: None };
            b.human_create_memory(m).unwrap();
        }
        let mut m = Mirror::new(b.clone(), d.path());
        m.stopping.store(true, Ordering::Relaxed);
        let r = m.pass(true).unwrap();
        assert_eq!((&r["written"], &r["stopped"]), (&json!(0), &json!(true)));
        assert!(!m.root.join(MARKER).exists(), "unmarked: the next start writes every note");
        m.stopping.store(false, Ordering::Relaxed);
        assert_eq!(m.pass(true).unwrap()["written"], 2);
        assert!(m.root.join(MARKER).exists() && m.root.join(MEMORIES).join("Stop fast (m1).md").exists());
    }

    #[test]
    fn a_planted_temp_name_is_never_written_through() {
        let d = tempfile::tempdir().unwrap();
        let outside = d.path().join("outside.txt");
        fs::write(&outside, "keep").unwrap();
        let note = d.path().join("notes").join("x.md");
        fs::create_dir_all(note.parent().unwrap()).unwrap();
        // A hard link needs no privileges; the old fixed temp name wrote through it.
        fs::hard_link(&outside, note.with_file_name(format!(".x.md{TMP}"))).unwrap();
        write_file(&note, "new").unwrap();
        assert_eq!((fs::read_to_string(&outside).unwrap(), fs::read_to_string(&note).unwrap()), ("keep".to_string(), "new".to_string()));
    }

    #[test]
    fn notes_parse_into_fields_heading_and_text() {
        let n = parse("\u{feff}---\r\nid: m42\r\nkind: decision\r\ntags:\r\n  - '#Rust'\r\n  - rust\r\nimportance: 4\r\npinned: true\r\nentity: \"[[webapp]]\"\r\nversion: 9\r\naliases: [x]\r\n---\r\n\r\n# Use cargo\r\n\r\nBuild with cargo.\r\n\r\nNot a footer: [[x]]\r\n\r\nEntity: [[webapp]]\r\nLinks: relates_to [[Other (m1)]]\r\n").unwrap();
        assert_eq!(n.id, Some(ItemId::Memory(42)));
        assert_eq!(n.title.as_deref(), Some("Use cargo"));
        assert_eq!(n.text, "Build with cargo.\n\nNot a footer: [[x]]");
        let f = n.fields.unwrap();
        assert_eq!((f.kind.as_deref(), f.tags, f.importance, f.pinned, f.entity.as_deref()), (Some("decision"), vec!["rust".to_string()], Some(4), Some(true), Some("[[webapp]]")));

        let plain = parse("Just a thought\non two lines").unwrap();
        assert_eq!((plain.id, plain.fields, plain.title, plain.text.as_str()), (None, None, None, "Just a thought\non two lines"));
        let only_footer = parse("# t\n\nLinks: x").unwrap();
        assert_eq!(only_footer.text, "");

        for (t, want) in [
            ("---\nid: k3\n---\n", "line 2: id 'k3'"),
            ("---\nimportance: high\n---\n", "line 2: importance must be a whole number"),
            ("---\nimportance: 9\n---\n", "from 1 to 5"),
            ("---\npinned: yes\n---\n", "pinned must be true or false"),
            ("---\nkind: [a]\n---\n", "kind takes one value"),
            ("---\nid: m1\n", "no closing"),
        ] {
            let e = parse(t).unwrap_err();
            assert!(e.contains(want), "{t:?}: {e}");
        }
    }
}
