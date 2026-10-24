//! The watcher: file system events (`notify`) on the workspaces, the Markdown mirror
//! (`<home>/notes`) and the folders from `[watcher] folders`, batched per folder until it has
//! been quiet for 5 s, turned into inbox items for the next agents' briefings; and the mirror
//! itself (`mirror.rs`), kept current from the brain's live events. One thread does all of it,
//! so the mirror's writes and the human's edits to the same notes never race.
//!
//! - Workspaces: files changed outside AgentSuite are re-indexed and recorded (`file.changed`
//!   by `human`, a `files_changed` inbox item); AgentSuite's own writes match the index and
//!   drop out.
//! - Notes: edits come back as human edits; see `mirror.rs`.
//! - Other folders: new files become a `download` inbox item, changes a `files_changed` one.

mod frontmatter;
mod mirror;

use std::collections::{BTreeMap, HashMap};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use agentsuite_brain::{Brain, Error, LiveEvent, Result};
use agentsuite_core::paths;
use notify::event::{EventKind, ModifyKind, RenameMode};
use notify::{RecursiveMode, Watcher as _};
use serde_json::{Value, json};
use tokio::sync::broadcast::error::TryRecvError;

use crate::mirror::Mirror;

/// How the watcher runs. `Default` is what the daemon uses.
#[derive(Debug, Clone)]
pub struct Options {
    /// Folders to watch besides the workspaces and the notes (`[watcher] folders`).
    pub folders: Vec<PathBuf>,
    /// A folder's changes become one batch once it has been quiet this long (at the latest
    /// after 12×); the mirror writes after a fifth of it. 5 s; tests use less.
    pub quiet: Duration,
}

impl Default for Options {
    fn default() -> Self {
        Self { folders: Vec::new(), quiet: Duration::from_secs(5) }
    }
}

/// The running watcher thread. Dropping it stops the thread.
pub struct Watcher {
    tx: Sender<Msg>,
    thread: Mutex<Option<JoinHandle<()>>>,
    /// Ends a long mirror pass early (see [`Watcher::stop`]).
    stopping: Arc<AtomicBool>,
}

enum Msg {
    Fs(notify::Result<notify::Event>),
    Rebuild(Sender<Result<Value>>),
    Stop,
}

impl Watcher {
    /// Starts watching for `brain`, whose home is `home`. Returns at once: writing or checking
    /// every note at start happens on the watcher's thread.
    pub fn start(brain: Brain, home: &Path, opts: Options) -> Result<Watcher> {
        let (tx, rx) = mpsc::channel();
        let events = tx.clone();
        let home = home.to_path_buf();
        let stopping = Arc::new(AtomicBool::new(false));
        let stop = stopping.clone();
        let thread = std::thread::Builder::new()
            .name("agentsuite-watcher".into())
            .spawn(move || Loop::new(brain, &home, opts, events, stop).run(rx))
            .map_err(|e| Error::internal(format!("cannot start the watcher thread: {e}")))?;
        Ok(Watcher { tx, thread: Mutex::new(Some(thread)), stopping })
    }

    /// Writes every note again from the brain (`agentsuited mirror --rebuild` while the daemon
    /// runs): `{notes, written, moved_away, removed, ms}`.
    pub fn rebuild(&self) -> Result<Value> {
        let (tx, rx) = mpsc::channel();
        self.tx.send(Msg::Rebuild(tx)).map_err(|_| Error::internal("the watcher has stopped"))?;
        rx.recv().map_err(|_| Error::internal("the watcher stopped during the rebuild"))?
    }

    /// Stops the thread and waits for it (pending batches are dropped). A mirror pass under way
    /// (a big brain's first start writes every note for minutes) ends at its next 500 notes.
    pub fn stop(&self) {
        self.stopping.store(true, Ordering::Relaxed);
        let _ = self.tx.send(Msg::Stop);
        if let Some(t) = self.thread.lock().unwrap_or_else(|p| p.into_inner()).take() {
            let _ = t.join();
        }
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Writes every note from the brain, for `agentsuited mirror --rebuild` while no daemon runs
/// (the caller holds the home lock).
pub fn rebuild(brain: &Brain, home: &Path) -> Result<Value> {
    Mirror::new(brain.clone(), home).rebuild()
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Workspaces,
    Notes,
    Folder,
}

struct Root {
    path: PathBuf,
    kind: Kind,
    /// Its own notify watcher: dropping it unwatches. When a watched folder is deleted, notify
    /// unwatches it by path later on its own; on a shared watcher that would remove the watch
    /// of a folder made again under the same path.
    watch: Option<notify::RecommendedWatcher>,
    /// Relative path (`/`-separated) → whether it was created in this batch.
    batch: BTreeMap<String, bool>,
    /// First and latest change of the batch.
    since: Option<(Instant, Instant)>,
}

struct Loop {
    brain: Brain,
    home: PathBuf,
    quiet: Duration,
    /// Where file events go (the loop's own channel).
    events: Sender<Msg>,
    roots: Vec<Root>,
    mirror: Mirror,
}

const TICK: Duration = Duration::from_millis(200);
/// Where `Loop::new` puts the two fixed roots.
const WORKSPACES: usize = 0;
const NOTES: usize = 1;
const CHECK_ROOTS: Duration = Duration::from_secs(5);

impl Loop {
    fn new(brain: Brain, home: &Path, opts: Options, events: Sender<Msg>, stopping: Arc<AtomicBool>) -> Self {
        let root = |path: PathBuf, kind| Root { path, kind, watch: None, batch: BTreeMap::new(), since: None };
        let mut roots = vec![root(paths::workspaces(home), Kind::Workspaces), root(paths::notes(home), Kind::Notes)];
        roots.extend(opts.folders.into_iter().map(|f| root(f, Kind::Folder)));
        let mut mirror = Mirror::new(brain.clone(), home);
        mirror.stopping = stopping;
        Self { mirror, brain, home: home.to_path_buf(), quiet: opts.quiet, events, roots }
    }

    fn run(mut self, rx: mpsc::Receiver<Msg>) {
        // Subscribed before the first pass, so no change made meanwhile is missed.
        let mut live = self.brain.subscribe();
        if let Err(e) = self.mirror.start() {
            tracing::warn!("notes: {e}");
        }
        self.brain.release_memory();
        if let Err(e) = std::fs::create_dir_all(&self.roots[WORKSPACES].path) {
            tracing::warn!("cannot create {}: {e}", self.roots[WORKSPACES].path.display());
        }
        for r in self.roots.iter().filter(|r| r.kind == Kind::Folder && !r.path.is_dir()) {
            tracing::warn!("[watcher] folder {} does not exist; watching it once it does", r.path.display());
        }
        self.check_roots();
        let mut checked = Instant::now();
        loop {
            match rx.recv_timeout(TICK) {
                Ok(Msg::Fs(Ok(e))) => self.add(e),
                Ok(Msg::Fs(Err(e))) => tracing::debug!("watcher: {e}"),
                Ok(Msg::Rebuild(reply)) => {
                    self.check_roots();
                    let _ = reply.send(self.mirror.rebuild());
                    self.brain.release_memory();
                }
                Ok(Msg::Stop) | Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) => {}
            }
            loop {
                match live.try_recv() {
                    Ok(LiveEvent::Event { item: Some(item), .. }) => self.mirror.touch(&item),
                    Ok(_) => {}
                    Err(TryRecvError::Lagged(_)) => self.mirror.lagged(),
                    Err(TryRecvError::Empty | TryRecvError::Closed) => break,
                }
            }
            if checked.elapsed() >= CHECK_ROOTS || !self.roots[NOTES].path.is_dir() {
                self.check_roots();
                checked = Instant::now();
            }
            for i in 0..self.roots.len() {
                let due = self.roots[i].since.is_some_and(|(first, last)| last.elapsed() >= self.quiet || first.elapsed() >= self.quiet * 12);
                if due {
                    self.flush(i);
                }
            }
            if self.mirror.due(self.quiet / 5) {
                let unread = self.roots[NOTES].batch.keys().map(|k| k.to_lowercase()).collect();
                if let Err(e) = self.mirror.flush(&unread) {
                    tracing::warn!("notes: {e}");
                }
            }
        }
    }

    /// Watches roots that exist (again) and drops the watches of those that went. A notes folder
    /// that went is made again, watched first (so an edit made right away is seen), then every
    /// note is written into it; nothing is forgotten.
    // ponytail: a workspaces or [watcher] folder deleted and made again between two checks (5 s) stays unwatched.
    fn check_roots(&mut self) {
        for r in &mut self.roots {
            let notes_gone = r.kind == Kind::Notes && !r.path.is_dir();
            if !r.path.is_dir() {
                r.watch = None;
            }
            if notes_gone {
                tracing::info!("notes: {} is gone; writing every note again", r.path.display());
                if let Err(e) = std::fs::create_dir_all(&r.path) {
                    tracing::warn!("cannot create {}: {e}", r.path.display());
                }
            }
            if r.watch.is_none() && r.path.is_dir() {
                let events = self.events.clone();
                // Links are not followed (inotify would watch `aws -> ~/.aws` as part of the
                // workspace and index its files), as Windows never follows junctions here.
                let config = notify::Config::default().with_follow_symlinks(false);
                let watch = notify::RecommendedWatcher::new(move |e| drop(events.send(Msg::Fs(e))), config)
                    .and_then(|mut w| w.watch(&r.path, RecursiveMode::Recursive).map(|()| w));
                match watch {
                    Ok(w) => r.watch = Some(w),
                    Err(e) => tracing::warn!("cannot watch {}: {e}", r.path.display()),
                }
            }
            if notes_gone && let Err(e) = self.mirror.rebuild() {
                tracing::warn!("notes: {e}");
            }
        }
    }

    /// Adds an event's paths to their roots' batches.
    fn add(&mut self, e: notify::Event) {
        let created = matches!(e.kind, EventKind::Create(_) | EventKind::Modify(ModifyKind::Name(RenameMode::To)));
        for path in &e.paths {
            // The most specific root: a configured folder may contain the home or sit inside it.
            let Some(i) = (0..self.roots.len()).filter(|&i| path.starts_with(&self.roots[i].path)).max_by_key(|&i| self.roots[i].path.as_os_str().len()) else {
                continue;
            };
            let r = &mut self.roots[i];
            // A folder holding the home must not report brain.db and friends.
            if r.kind == Kind::Folder && path.starts_with(&self.home) && !r.path.starts_with(&self.home) {
                continue;
            }
            let Ok(rel) = path.strip_prefix(&r.path) else { continue };
            let parts: Vec<String> = rel.components().filter_map(|c| if let Component::Normal(s) = c { Some(s.to_string_lossy().into_owned()) } else { None }).collect();
            if parts.is_empty() || ignored(r.kind, &parts) {
                continue;
            }
            *r.batch.entry(parts.join("/")).or_default() |= created;
            let now = Instant::now();
            r.since = Some((r.since.map_or(now, |s| s.0), now));
        }
    }

    fn flush(&mut self, i: usize) {
        let r = &mut self.roots[i];
        let batch = std::mem::take(&mut r.batch);
        r.since = None;
        let (kind, root) = (r.kind, r.path.clone());
        let res = match kind {
            Kind::Notes => self.mirror.changed(batch.into_keys().collect()),
            Kind::Workspaces => {
                let mut by_project: HashMap<String, Vec<String>> = HashMap::new();
                for rel in batch.into_keys() {
                    // A bare name is a project folder that came or went: all of it ("").
                    let (project, path) = rel.split_once('/').unwrap_or((&rel, ""));
                    by_project.entry(project.to_string()).or_default().push(path.to_string());
                }
                by_project.into_iter().try_for_each(|(p, rels)| self.brain.workspace_changed(&p, &rels).map(drop))
            }
            Kind::Folder => folder_changed(&self.brain, &root, batch),
        };
        if let Err(e) = res {
            tracing::warn!("watcher ({}): {e}", root.display());
        }
    }
}

/// Paths nobody needs told about: the mirror's and editors' own folders and temp files, and in
/// workspaces `.git`-like folders and `node_modules`.
fn ignored(kind: Kind, parts: &[String]) -> bool {
    let (name, dirs) = parts.split_last().expect("not empty");
    let lower = name.to_lowercase();
    if dirs.iter().any(|d| d.starts_with('.')) || lower.ends_with(mirror::TMP) {
        return true;
    }
    match kind {
        // Notes are .md files and folders of them; everything hidden is the mirror's or Obsidian's.
        Kind::Notes => name.starts_with('.'),
        Kind::Workspaces => dirs.iter().any(|d| d == "node_modules"),
        Kind::Folder => {
            name.starts_with('.')
                || name.starts_with("~$")
                || matches!(lower.as_str(), "desktop.ini" | "thumbs.db")
                || [".crdownload", ".part", ".partial", ".download", ".tmp"].iter().any(|s| lower.ends_with(s))
        }
    }
}

/// One inbox item for a batch of a configured folder: `download` when it only brought new
/// files ("new in Downloads: foo.zip"), else `files_changed`. Removals are not news.
fn folder_changed(brain: &Brain, root: &Path, batch: BTreeMap<String, bool>) -> Result<()> {
    let (mut new, mut changed) = (Vec::new(), Vec::new());
    for (rel, created) in batch {
        match root.join(&rel).metadata() {
            Ok(m) if m.is_dir() && created => new.push(format!("{rel}/")),
            Ok(m) if m.is_dir() => {}
            Ok(_) if created => new.push(rel),
            Ok(_) => changed.push(rel),
            Err(_) => {}
        }
    }
    let n = new.len() + changed.len();
    if n == 0 {
        return Ok(());
    }
    let name = root.file_name().map_or_else(|| root.display().to_string(), |n| n.to_string_lossy().into_owned());
    let (kind, summary) = if changed.is_empty() {
        ("download", format!("{}new in {name}: {}", if n == 1 { String::new() } else { format!("{n} ") }, listing(&new)))
    } else {
        let all: Vec<String> = new.iter().map(|p| format!("{p} (new)")).chain(changed.iter().cloned()).collect();
        ("files_changed", format!("{n} file{} changed in {name}: {}", if n == 1 { "" } else { "s" }, listing(&all)))
    };
    let take = |v: Vec<String>| v.into_iter().take(50).collect::<Vec<_>>();
    let data = json!({"folder": root.display().to_string(), "new": take(new), "changed": take(changed), "total": n});
    brain.inbox_add(kind, &summary, Some(&data), None).map(drop)
}

/// `a, b, c, …` within about 120 chars.
fn listing(items: &[String]) -> String {
    let mut out = String::new();
    for (i, it) in items.iter().enumerate() {
        if i > 0 && out.len() + it.len() > 120 {
            return format!("{out}, …");
        }
        if i > 0 {
            out += ", ";
        }
        out += it;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noise_is_ignored() {
        let p = |s: &str| s.split('/').map(String::from).collect::<Vec<_>>();
        assert!(ignored(Kind::Notes, &p(".obsidian/workspace.json")) && ignored(Kind::Notes, &p("memories/.x (m1).md.agentsuite-tmp")));
        assert!(ignored(Kind::Notes, &p(".agentsuite-mirror.json")) && ignored(Kind::Notes, &p(".trash/x.md")));
        assert!(!ignored(Kind::Notes, &p("memories/x (m1).md")));
        assert!(ignored(Kind::Workspaces, &p("webapp/.git/index")) && ignored(Kind::Workspaces, &p("webapp/node_modules/x/y.js")));
        assert!(ignored(Kind::Workspaces, &p("webapp/.plan.md.agentsuite-tmp")) && !ignored(Kind::Workspaces, &p("webapp/.gitignore")));
        for f in ["foo.zip.crdownload", "foo.part", "~$report.docx", "desktop.ini", ".DS_Store", "x.TMP"] {
            assert!(ignored(Kind::Folder, &p(f)), "{f}");
        }
        assert!(!ignored(Kind::Folder, &p("foo.zip")));
    }
}
