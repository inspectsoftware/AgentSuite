//! `agentsuited export` and `import`: the brain as text, one JSON-lines file per table plus a
//! manifest, to move it between devices (and diff it in git), and the workspace files beside it.
//! Vectors are not exported; an import keeps this device's vectors of the rows it leaves
//! unchanged, and the daemon embeds the rest.

use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use agentsuite_brain::{FILE_MAX, WorkspaceFile};
use agentsuite_core::{Error, ErrorCode, Result, now, paths};
use agentsuite_store::rusqlite::types::{Value as Sql, ValueRef};
use agentsuite_store::rusqlite::{Connection, OpenFlags, Transaction, params, params_from_iter};
use agentsuite_store::{SCHEMA_VERSION, Store, db_err};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// Layout version of an export folder (the schema has its own version). 2 added the workspace
/// files (`workspaces.jsonl` and `workspaces/`); this build still imports 1.
const FORMAT: u32 = 2;

/// Exported tables in foreign-key-safe insert order, with the primary key that orders their
/// rows. Vector and FTS tables are derived data; SQLite's own tables are internals. Phase 2's
/// other tables are this device's own ([`LOCAL`]); the workspace file index is rebuilt from the
/// files. A manifest counts the tables its export holds; older ones lack `tasks`.
const TABLES: [(&str, &str); 10] = [
    ("agents", "id"),
    ("permissions", "agent_id, scope"),
    ("entities", "id"),
    ("sessions", "id"),
    ("memories", "id"),
    ("memory_versions", "item_id, version"),
    ("links", "id"),
    ("tasks", "id"),
    ("events", "id"),
    ("meta", "key"),
];

const AGAIN: &str = "export it again on the device it came from (agentsuited export DIR, or agentsuited sync there)";
const WRITABLE: &str = "pass a folder on a drive that exists, is writable and has free space: agentsuited export DIR";

/// `<dir>/brain/manifest.json`.
#[derive(Debug, Serialize, Deserialize)]
pub struct Manifest {
    pub format: u32,
    pub schema_version: i64,
    pub exported_at: String,
    pub host: String,
    /// Rows per table, and `workspaces`: workspace files.
    pub counts: BTreeMap<String, u64>,
    /// See [`content_hash`].
    pub content_hash: String,
    /// sha256 of `workspaces.jsonl`, the workspace files' listing (format 2).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub files_hash: String,
    /// Workspace files that stayed behind: `webapp/big.iso (812.0 MB)`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<String>,
}

impl Manifest {
    pub fn count(&self, table: &str) -> u64 {
        self.counts.get(table).copied().unwrap_or(0)
    }

    /// Memories plus entities, forgotten ones included: whether the brain holds anything.
    pub fn items(&self) -> u64 {
        self.count("memories") + self.count("entities")
    }

    /// The line an export or push adds when workspace files stayed behind.
    pub fn skipped_note(&self) -> Option<String> {
        let n = self.skipped.len();
        let first: Vec<&str> = self.skipped.iter().take(5).map(String::as_str).collect();
        (n > 0).then(|| format!("left out {n} workspace file{}: {}{}", if n == 1 { "" } else { "s" }, first.join(", "), if n > 5 { ", ..." } else { "" }))
    }

    /// Reads the manifest of the export in `dir`, without checking the files it describes.
    pub fn read(dir: &Path) -> Result<Manifest> {
        let path = brain_dir(dir).join("manifest.json");
        let text = std::fs::read_to_string(&path).map_err(|e| {
            Error::not_found(format!("cannot read {}: {e}", path.display()))
                .fix("pass the folder you gave to agentsuited export (it holds brain/manifest.json)")
        })?;
        serde_json::from_str(&text)
            .map_err(|e| Error::invalid(format!("{} is not an AgentSuite export manifest: {e}", path.display())).fix(AGAIN))
    }
}

/// Where an export lives inside `dir`.
pub fn brain_dir(dir: &Path) -> PathBuf {
    dir.join("brain")
}

/// This computer's name, for manifests and sync commits.
pub fn host() -> String {
    no_window(&mut std::process::Command::new("hostname"))
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "unknown".into())
}

/// Keeps a console program `cmd` runs from opening a console window. The daemon runs without a
/// console, so Windows would give each such child a visible one of its own.
pub(crate) fn no_window(cmd: &mut std::process::Command) -> &mut std::process::Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Maps an io error on `path` to one that names it: "cannot {what} {path}: ..." and `fix`.
pub(crate) fn io_err<'a>(what: &'a str, path: &'a Path, fix: &'a str) -> impl FnOnce(std::io::Error) -> Error + 'a {
    move |e| Error::invalid(format!("cannot {what} {}: {e}", path.display())).fix(fix)
}

/// A read-only connection to `db` that waits for the daemon's writes instead of failing.
pub(crate) fn read_only(db: &Path) -> Result<Connection> {
    let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX).map_err(db_err)?;
    conn.busy_timeout(Duration::from_secs(5)).map_err(db_err)?;
    Ok(conn)
}

/// Writes the brain under `home` to `<dir>/brain/`. Reads through a read-only connection in
/// one transaction, so the export is consistent and the daemon may keep running (WAL).
pub fn export(home: &Path, dir: &Path) -> Result<Manifest> {
    let db = paths::db(home);
    if !db.is_file() {
        return Err(Error::not_found(format!("no brain at {}", db.display()))
            .fix("pass --home DIR (or set AGENTSUITE_HOME) to the folder that holds brain.db"));
    }
    let out = brain_dir(dir);
    std::fs::create_dir_all(&out).map_err(io_err("create", &out, WRITABLE))?;
    let mut conn = read_only(&db)?;
    let tx = conn.transaction().map_err(db_err)?;
    let schema_version = tx.pragma_query_value(None, "user_version", |r| r.get(0)).map_err(db_err)?;
    let (mut counts, mut hashes) = (BTreeMap::new(), Vec::new());
    for (table, key) in TABLES {
        // A brain this build has not opened yet (its daemon is older) lacks the newer tables.
        let exists: bool = tx.query_row("SELECT count(*) > 0 FROM sqlite_master WHERE type = 'table' AND name = ?1", [table], |r| r.get(0)).map_err(db_err)?;
        if !exists {
            continue;
        }
        let (n, hash) = export_table(&tx, table, key, &out)?;
        counts.insert(table.to_string(), n);
        hashes.push((table, hash));
    }
    drop(tx);
    let (n, files_hash, skipped) = export_workspaces(home, &out)?;
    counts.insert(WORKSPACES.to_string(), n);
    hashes.push((WORKSPACES, files_hash.clone()));
    let content_hash = content_hash(&hashes);
    let manifest = Manifest { format: FORMAT, schema_version, exported_at: now(), host: host(), counts, content_hash, files_hash, skipped };
    let path = out.join("manifest.json");
    std::fs::write(&path, serde_json::to_string_pretty(&manifest)? + "\n").map_err(io_err("write", &path, WRITABLE))?;
    Ok(manifest)
}

/// Writes `<out>/<table>.jsonl`: one JSON object per row, ordered by primary key, keys in
/// column order. Returns the row count and the file's sha256, taken as it is written.
fn export_table(c: &Connection, table: &str, key: &str, out: &Path) -> Result<(u64, String)> {
    // Vectors are not exported, so neither is the model that made them.
    let skip = if table == "meta" { " WHERE key <> 'embed_model'" } else { "" };
    let mut st = c.prepare(&format!("SELECT * FROM {table}{skip} ORDER BY {key}")).map_err(db_err)?;
    let keys: Vec<String> = st.column_names().into_iter().map(|k| Value::from(k).to_string()).collect();
    let path = out.join(format!("{table}.jsonl"));
    let mut w = BufWriter::new(File::create(&path).map_err(io_err("create", &path, WRITABLE))?);
    let mut hash = Sha256::new();
    let mut rows = st.query([]).map_err(db_err)?;
    let mut n = 0;
    while let Some(row) = rows.next().map_err(db_err)? {
        let mut line = String::from("{");
        for (i, k) in keys.iter().enumerate() {
            let v = match row.get_ref(i).map_err(db_err)? {
                ValueRef::Null => Some(Value::Null),
                ValueRef::Integer(v) => Some(v.into()),
                ValueRef::Real(v) => Some(v.into()),
                ValueRef::Text(t) => std::str::from_utf8(t).ok().map(Value::from),
                ValueRef::Blob(_) => None,
            };
            let v = v.ok_or_else(|| Error::internal(format!("{table}.{k} holds bytes that are not UTF-8 text, which export cannot write")))?;
            if i > 0 {
                line.push(',');
            }
            line += &format!("{k}:{v}");
        }
        line += "}\n";
        hash.update(line.as_bytes());
        w.write_all(line.as_bytes()).map_err(io_err("write", &path, WRITABLE))?;
        n += 1;
    }
    w.flush().map_err(io_err("write", &path, WRITABLE))?;
    Ok((n, hex(&hash.finalize())))
}

/// The workspace files' part of an export: `<out>/workspaces.jsonl` and `<out>/workspaces/`.
const WORKSPACES: &str = "workspaces";

/// One line of `workspaces.jsonl`.
#[derive(Deserialize)]
struct Listed {
    project: String,
    path: String,
    size: u64,
    sha256: String,
}

/// Copies the workspace files that travel ([`agentsuite_brain::workspace_files`]) to
/// `<out>/workspaces/<project>/<path>` and lists them, sorted, in `<out>/workspaces.jsonl`.
/// Returns how many, the listing's sha256 and the files left behind (over 10 MB, or a name no
/// workspace path may have), which the manifest notes.
fn export_workspaces(home: &Path, out: &Path) -> Result<(u64, String, Vec<String>)> {
    let dir = out.join(WORKSPACES);
    if dir.exists() {
        std::fs::remove_dir_all(&dir).map_err(io_err("clear", &dir, WRITABLE))?;
    }
    let (files, left) = agentsuite_brain::workspace_files(home);
    let left_out = |f: &WorkspaceFile, size: u64| {
        let why = if size > FILE_MAX { format!("{:.1} MB", size as f64 / 1048576.0) } else { "a name no workspace path may have".into() };
        format!("{}/{} ({why})", f.project, f.path)
    };
    let mut skipped: Vec<String> = left.iter().map(|f| left_out(f, f.size)).collect();
    let path = out.join("workspaces.jsonl");
    let mut w = BufWriter::new(File::create(&path).map_err(io_err("create", &path, WRITABLE))?);
    let (mut hash, mut n) = (Sha256::new(), 0);
    for f in files {
        // As the file is now: one deleted since the walk is not exported.
        let Ok(bytes) = std::fs::read(paths::workspaces(home).join(&f.project).join(&f.path)) else { continue };
        if bytes.len() as u64 > FILE_MAX {
            skipped.push(left_out(&f, bytes.len() as u64));
            continue;
        }
        let dest = dir.join(&f.project).join(&f.path);
        std::fs::create_dir_all(dest.parent().unwrap_or(&dir))
            .and_then(|()| std::fs::write(&dest, &bytes))
            .map_err(io_err("write", &dest, WRITABLE))?;
        let line = format!(
            "{{\"project\":{},\"path\":{},\"size\":{},\"sha256\":\"{}\"}}\n",
            Value::from(f.project),
            Value::from(f.path),
            bytes.len(),
            hex(&Sha256::digest(&bytes))
        );
        hash.update(line.as_bytes());
        w.write_all(line.as_bytes()).map_err(io_err("write", &path, WRITABLE))?;
        n += 1;
    }
    w.flush().map_err(io_err("write", &path, WRITABLE))?;
    Ok((n, hex(&hash.finalize()), skipped))
}

/// The workspace files an export lists, `None` for a format 1 export (which has none).
fn listing(dir: &Path, m: &Manifest) -> Result<Option<Vec<Listed>>> {
    if !m.counts.contains_key(WORKSPACES) {
        return Ok(None);
    }
    let path = brain_dir(dir).join("workspaces.jsonl");
    let file = File::open(&path).map_err(io_err("read", &path, AGAIN))?;
    let lines = BufReader::new(file).lines().enumerate().map(|(i, line)| {
        let bad = |what: String| Error::invalid(format!("{}:{}: {what}", path.display(), i + 1)).fix(AGAIN);
        serde_json::from_str(&line.map_err(io_err("read", &path, AGAIN))?).map_err(|e| bad(e.to_string()))
    });
    lines.collect::<Result<_>>().map(Some)
}

/// Where an export keeps a listed file: under `brain/workspaces/`, whatever the listing says.
fn listed_file(dir: &Path, project: &str, path: &str) -> Result<PathBuf> {
    let rel = Path::new(project).join(path);
    if !rel.components().all(|c| matches!(c, Component::Normal(_))) {
        return Err(Error::invalid(format!("the export lists '{project}/{path}', which is not a workspace file")).fix(AGAIN));
    }
    Ok(brain_dir(dir).join(WORKSPACES).join(rel))
}

/// sha256 of the `sha256sum`-style listing (`<sha256>  <table>.jsonl\n` in [`TABLES`] order,
/// then `workspaces.jsonl`) of the export's files, given their hashes. The manifest is not
/// covered, so two exports of an unchanged brain hash the same.
fn content_hash(files: &[(&str, String)]) -> String {
    let listing: String = files.iter().map(|(table, hash)| format!("{hash}  {table}.jsonl\n")).collect();
    hex(&Sha256::digest(listing.as_bytes()))
}

/// The [`TABLES`] an export holds: those its manifest counts (older builds exported fewer).
fn tables_in(m: &Manifest) -> impl Iterator<Item = &'static str> + '_ {
    TABLES.iter().map(|(table, _)| *table).filter(|table| m.counts.contains_key(*table))
}

/// sha256 of the file at `path`, read in pieces so memory stays flat however big it is.
fn file_hash(path: &Path) -> Result<String> {
    let mut file = File::open(path).map_err(io_err("read", path, AGAIN))?;
    let (mut hash, mut buf) = (Sha256::new(), vec![0; 64 * 1024]);
    loop {
        match file.read(&mut buf) {
            Ok(0) => return Ok(hex(&hash.finalize())),
            Ok(n) => hash.update(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(io_err("read", path, AGAIN)(e)),
        }
    }
}

/// Checks that this build reads the export in `dir` and that its files are the ones its
/// manifest describes.
fn verify(dir: &Path, m: &Manifest) -> Result<()> {
    let update = "update AgentSuite on this device (git pull in the code repo, then scripts/setup.ps1 or scripts/setup.sh)";
    if !(1..=FORMAT).contains(&m.format) {
        return Err(Error::invalid(format!("export format {} is not readable by this build (format {FORMAT})", m.format)).fix(update));
    }
    if m.schema_version > SCHEMA_VERSION {
        return Err(Error::invalid(format!("the export is brain schema v{} but this build knows v{SCHEMA_VERSION}", m.schema_version))
            .fix(update));
    }
    let brain = brain_dir(dir);
    let parts = tables_in(m).chain(m.counts.contains_key(WORKSPACES).then_some(WORKSPACES));
    let files = parts.map(|part| Ok((part, file_hash(&brain.join(format!("{part}.jsonl")))?))).collect::<Result<Vec<_>>>()?;
    let hash = content_hash(&files);
    if hash != m.content_hash {
        return Err(Error::invalid(format!(
            "{} does not match its manifest (content_hash {}, the files hash to {hash}): the export is incomplete or was edited",
            brain_dir(dir).display(),
            m.content_hash
        ))
        .fix(AGAIN));
    }
    // The listing is hashed above; the files it names are checked here, before anything changes.
    for f in listing(dir, m)?.unwrap_or_default() {
        let path = listed_file(dir, &f.project, &f.path)?;
        let plain = std::fs::symlink_metadata(&path).is_ok_and(|md| md.is_file() && md.len() == f.size);
        if !plain || file_hash(&path)? != f.sha256 {
            return Err(Error::invalid(format!("{} is not the file the export's listing describes: the export is incomplete or was edited", path.display())).fix(AGAIN));
        }
    }
    Ok(())
}

/// Replaces the brain under `home` with the export in `dir`, keeping every id, and makes the
/// workspaces hold its files (what a changed or removed file held is kept as a file version). The caller
/// holds the home lock ([`crate::lock_home`]), so no daemon has `brain.db` open. Unless
/// `replace`, a brain with memories or entities is left alone. Returns what was done.
pub fn import(home: &Path, dir: &Path, replace: bool, _lock: &File) -> Result<String> {
    let m = Manifest::read(dir)?;
    verify(dir, &m)?;
    let db = paths::db(home);
    let (mut snapshot, mut vectors) = (None, None);
    if db.exists() {
        let store = Store::open(&db)?;
        vectors = store.meta("embed_model")?;
        let (memories, entities) = counts(&store)?;
        if memories + entities > 0 && !replace {
            return Err(Error::new(
                ErrorCode::Conflict,
                format!(
                    "{} has {memories} memories and {entities} entities; importing replaces them with the export's {} memories and {} entities (exported {} on {})",
                    db.display(),
                    m.count("memories"),
                    m.count("entities"),
                    m.exported_at,
                    m.host
                ),
            )
            .fix(format!(
                "{} (brain.db is snapshotted to {} first)",
                crate::agentsuited(home, &format!("import {} --yes", dir.display())),
                paths::snapshots(home).display()
            )));
        }
        snapshot = Some(snapshot_before_replacing(home, &store)?);
    } // closing the store checkpoints its WAL away

    // Built beside brain.db and renamed over it, so a failure leaves the old brain untouched.
    let busy = "close programs that have brain.db open (SQLite browsers), then import again";
    let tmp = home.join("brain.db.import");
    remove_if_exists(&tmp).and_then(|()| remove_wal(&tmp)).map_err(io_err("delete", &tmp, busy))?;
    let store = Store::open_at(&tmp, m.schema_version)?;
    store.write(|tx| tables_in(&m).try_for_each(|table| load_table(tx, &brain_dir(dir), table)))?;
    drop(store);
    let store = Store::open(&tmp)?;
    let model = vectors.as_deref().and_then(|v| {
        let (name, dims) = v.rsplit_once(':')?;
        Some((name, dims.parse::<usize>().ok()?))
    });
    if let Some((name, dims)) = model {
        store.ensure_vectors(name, dims)?;
    }
    drop(store);
    keep_device_rows(&tmp, db.exists().then_some(db.as_path())).map_err(|e| {
        Error::internal(format!("cannot keep this device's keys, tokens, approvals, leases, file versions and inbox: {}", e.message)).fix(busy)
    })?;
    let kept = model.map_or(0, |(_, dims)| {
        carry_vectors(&tmp, &db, dims).unwrap_or_else(|e| {
            tracing::warn!("keeping the old brain's vectors: {e}");
            0
        })
    });
    // SQLite would replay a leftover WAL of the old brain into the new file.
    remove_wal(&db).map_err(io_err("delete the WAL of", &db, busy))?;
    std::fs::rename(&tmp, &db).map_err(|e| Error::internal(format!("cannot replace {}: {e}", db.display())).fix(busy))?;
    forget_sync(home)?;
    let store = Store::open(&db)?;
    let files = match listing(dir, &m)? {
        Some(list) => {
            let list: Vec<(WorkspaceFile, String)> =
                list.into_iter().map(|f| (WorkspaceFile { project: f.project, path: f.path, size: f.size }, f.sha256)).collect();
            let read = |f: &WorkspaceFile| {
                let path = listed_file(dir, &f.project, &f.path)?;
                std::fs::read(&path).map_err(io_err("read", &path, AGAIN))
            };
            let (written, removed) = agentsuite_brain::replace_workspaces(&store, home, &list, read)?;
            format!("\nworkspaces: {} files, {written} written and {removed} removed here (what they held is kept as file versions)", list.len())
        }
        None => agentsuite_brain::reindex_workspaces(&store, home).map(|_| String::new())?,
    };
    drop(store);
    let mut done = format!(
        "imported {} memories, {} entities, {} sessions and {} events (exported {} on {})",
        m.count("memories"),
        m.count("entities"),
        m.count("sessions"),
        m.count("events"),
        m.exported_at,
        m.host
    );
    done += &files;
    if let Some(s) = snapshot {
        done += &format!("\nthe previous brain is saved as {}", s.display());
    }
    done += &match kept {
        0 => "\nembeddings are rebuilt when agentsuited next starts".to_string(),
        n => format!("\nkept the vectors of {n} unchanged memories and entities; agentsuited embeds the rest when it next starts"),
    };
    Ok(done)
}

/// Replaces the brain under `home` with the snapshot `snapshots/<name>`, which stays as it is,
/// except for this device's own tables ([`LOCAL`]), which stay as they are now: a snapshot never
/// brings back a revoked key. The caller holds the home lock. Unless `replace`, a brain with
/// memories or entities is left alone; otherwise it is snapshotted as `pre-import-<time>.db`
/// first. An older snapshot's schema is brought up to date. Returns what was done.
pub fn restore(home: &Path, name: &str, replace: bool, _lock: &File) -> Result<String> {
    let dir = paths::snapshots(home);
    let pick = || format!("pass the file name of one of the .db files in {} (the app's Settings lists them)", dir.display());
    if name.contains(['/', '\\']) || name.contains("..") || !name.ends_with(".db") {
        return Err(Error::invalid(format!("'{name}' is not a snapshot name like brain-2026-10-22.db")).fix(pick()));
    }
    let src = dir.join(name);
    if !src.is_file() {
        return Err(Error::not_found(format!("no snapshot {}", src.display())).fix(pick()));
    }
    let db = paths::db(home);
    let mut saved = None;
    if db.exists() {
        let store = Store::open(&db)?;
        let (memories, entities) = counts(&store)?;
        if memories + entities > 0 && !replace {
            return Err(Error::new(
                ErrorCode::Conflict,
                format!("{} has {memories} memories and {entities} entities; restoring replaces them with {name}", db.display()),
            )
            .fix(format!("{} (brain.db is snapshotted to {} first)", crate::agentsuited(home, &format!("restore {name} --yes")), dir.display())));
        }
        saved = Some(snapshot_before_replacing(home, &store)?);
    }
    let busy = "close programs that have brain.db open (SQLite browsers), then restore again";
    let tmp = home.join("brain.db.import");
    remove_if_exists(&tmp).and_then(|()| remove_wal(&tmp)).map_err(io_err("delete", &tmp, busy))?;
    std::fs::copy(&src, &tmp).map_err(io_err("copy", &src, busy))?;
    // Opening it proves it is a brain and migrates an older one.
    let opened = Store::open(&tmp).and_then(|s| counts(&s));
    let (memories, entities) = opened.map_err(|e| {
        let _ = remove_if_exists(&tmp).and_then(|()| remove_wal(&tmp));
        Error::invalid(format!("{} is not a brain this build can open: {}", src.display(), e.message)).fix(pick())
    })?;
    if db.exists() {
        keep_device_rows(&tmp, Some(&db)).map_err(|e| {
            let _ = remove_if_exists(&tmp).and_then(|()| remove_wal(&tmp));
            Error::internal(format!("cannot keep this device's keys, tokens, approvals, leases, file versions and inbox: {}", e.message)).fix(busy)
        })?;
    }
    remove_wal(&db).map_err(io_err("delete the WAL of", &db, busy))?;
    std::fs::rename(&tmp, &db).map_err(|e| Error::internal(format!("cannot replace {}: {e}", db.display())).fix(busy))?;
    forget_sync(home)?;
    // The workspaces stay as they are; the snapshot's index of them may not.
    agentsuite_brain::reindex_workspaces(&Store::open(&db)?, home)?;
    let mut done = format!("restored {name}: {memories} memories, {entities} entities");
    if let Some(s) = saved {
        done += &format!("\nthe previous brain is saved as {}", s.display());
    }
    Ok(done)
}

/// Drops `sync-state.json` once `brain.db` was replaced. Its last event no longer marks this
/// brain (a restored one reuses event ids), so a sync would miss the writes after it and import
/// over them; without it, a sync that finds a brain on both sides refuses instead. A sync's own
/// import writes it again.
fn forget_sync(home: &Path) -> Result<()> {
    let file = paths::sync_state(home);
    remove_if_exists(&file).map_err(io_err("delete", &file, "delete it by hand: sync then asks before replacing either brain"))
}

/// Memories and entities in `store`, forgotten ones included.
fn counts(store: &Store) -> Result<(i64, i64)> {
    store.read(|c| {
        c.query_row("SELECT (SELECT count(*) FROM memories), (SELECT count(*) FROM entities)", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(db_err)
    })
}

/// Snapshots the brain an import or restore is about to replace: `snapshots/pre-import-<time>.db`.
fn snapshot_before_replacing(home: &Path, store: &Store) -> Result<PathBuf> {
    let file = paths::snapshots(home).join(format!("pre-import-{}.db", now().replace(':', "")));
    store.snapshot(&file)?;
    Ok(file)
}

/// Copies the old brain's vectors (`dims` floats each) into the import being built at `new`,
/// for the memories and entities whose embedded text the import leaves as it was, so the
/// daemon re-embeds only what changed. Returns how many it copied.
fn carry_vectors(new: &Path, old: &Path, dims: usize) -> Result<usize> {
    let mut c = open_with_old(new, Some(old))?;
    let tx = c.transaction().map_err(db_err)?;
    let mut kept = 0;
    for (table, same) in [
        (
            "memory_vec",
            "SELECT id FROM memories n JOIN old.memories o USING (id)
             WHERE n.deleted_at IS NULL AND n.title = o.title AND n.text = o.text AND n.tags = o.tags",
        ),
        (
            "entity_vec",
            "SELECT id FROM entities n JOIN old.entities o USING (id)
             WHERE n.deleted_at IS NULL AND n.name = o.name AND n.summary = o.summary",
        ),
    ] {
        let same: HashSet<i64> =
            tx.prepare(same).and_then(|mut st| st.query_map([], |r| r.get(0))?.collect()).map_err(db_err)?;
        let layout = || Error::internal(format!("{table} in the old brain is not laid out as this build's sqlite-vec writes it"));
        let mut insert = tx.prepare(&format!("INSERT INTO main.{table}(rowid, embedding) VALUES (?1, ?2)")).map_err(db_err)?;
        let read = agentsuite_store::vec_chunks(&tx, "old", table, |id, v| {
            if v.len() != dims * 4 {
                return Err(layout());
            }
            if same.contains(&id) {
                insert.execute(params![id, v]).map_err(db_err)?;
                kept += 1;
            }
            Ok(())
        })?;
        if !read {
            return Err(layout());
        }
    }
    tx.commit().map_err(db_err)?;
    Ok(kept)
}

/// The import being built at `new`, with the brain it replaces (if any) attached as `old`.
fn open_with_old(new: &Path, old: Option<&Path>) -> Result<Connection> {
    let c = Connection::open(new).map_err(db_err)?;
    if let Some(old) = old {
        let old = old.to_str().ok_or_else(|| Error::internal(format!("{} is not a UTF-8 path", old.display())))?;
        c.execute("ATTACH DATABASE ?1 AS old", [old]).map_err(db_err)?;
    }
    Ok(c)
}

/// The credentials of the brain being replaced (`old`), with the agents (and their grants) only
/// they brought, into the empty `credentials` of the one replacing it.
const CREDENTIALS: &str = "
    CREATE TEMP TABLE keyed AS SELECT id FROM old.agents
      WHERE id IN (SELECT agent_id FROM old.credentials) AND id NOT IN (SELECT id FROM main.agents);
    INSERT INTO main.agents SELECT * FROM old.agents WHERE id IN temp.keyed;
    INSERT INTO main.permissions SELECT * FROM old.permissions WHERE agent_id IN temp.keyed;
    INSERT INTO main.credentials SELECT * FROM old.credentials;";

/// This device's own tables, never exported: what was granted, asked, claimed, kept and seen
/// here, and what the mirror wrote here, the keys' webhooks, and the environments (an image or
/// venv on this computer) with their jobs. An import or restore keeps them as they are (so a
/// revoked key is never revived, nor a deleted webhook); `files_index` is rebuilt from the disk
/// instead.
const LOCAL: [&str; 11] =
    ["credentials", "approvals", "locks", "file_versions", "inbox", "inbox_seen", "mirror_state", "webhook_deliveries", "webhooks", "environments", "jobs"];

/// [`LOCAL`] rows besides [`CREDENTIALS`], copied from the brain being replaced (`old`).
const KEEP: &str = "
    INSERT INTO main.approvals SELECT * FROM old.approvals;
    INSERT INTO main.locks SELECT * FROM old.locks;
    INSERT INTO main.file_versions SELECT * FROM old.file_versions;
    INSERT INTO main.inbox(id, kind, summary, data, project_id, created_at, dismissed_at)
      SELECT id, kind, summary, data, (SELECT id FROM main.entities WHERE id = o.project_id), created_at, dismissed_at FROM old.inbox o;
    INSERT INTO main.inbox_seen SELECT * FROM old.inbox_seen;
    INSERT INTO main.mirror_state SELECT * FROM old.mirror_state;
    INSERT INTO main.webhooks(id, agent_id, session_id, url, events, project_id, secret, created_at)
      SELECT id, agent_id, session_id, url, events, (SELECT id FROM main.entities WHERE id = o.project_id), secret, created_at FROM old.webhooks o;
    INSERT INTO main.webhook_deliveries SELECT * FROM old.webhook_deliveries;
    INSERT INTO main.environments SELECT * FROM old.environments;
    INSERT INTO main.jobs SELECT * FROM old.jobs;";

/// Finishes the brain being built at `new` (a migrated import, or a copied snapshot): its
/// [`LOCAL`] tables become `old`'s, then the id sequences are restored.
fn keep_device_rows(new: &Path, old: Option<&Path>) -> Result<()> {
    let mut c = open_with_old(new, old)?;
    let tx = c.transaction().map_err(db_err)?;
    if old.is_some() {
        let clear: String = LOCAL.iter().map(|t| format!("DELETE FROM main.{t};")).collect();
        tx.execute_batch(&clear).and_then(|()| tx.execute_batch(CREDENTIALS)).and_then(|()| tx.execute_batch(KEEP)).map_err(db_err)?;
    }
    restore_sequences(&tx)?;
    tx.commit().map_err(db_err)
}

/// Inserts the rows of `<brain>/<table>.jsonl` as they are, ids included.
fn load_table(tx: &Transaction, brain: &Path, table: &str) -> Result<()> {
    let path = brain.join(format!("{table}.jsonl"));
    let bad = |line: usize, what: String| Error::invalid(format!("{}:{line}: {what}", path.display())).fix(AGAIN);
    for (i, line) in BufReader::new(File::open(&path).map_err(io_err("read", &path, AGAIN))?).lines().enumerate() {
        let line = line.map_err(io_err("read", &path, AGAIN))?;
        let row: serde_json::Map<String, Value> = serde_json::from_str(&line).map_err(|e| bad(i + 1, e.to_string()))?;
        let cols: Vec<String> = row.keys().map(|k| format!("\"{}\"", k.replace('"', "\"\""))).collect();
        let sql = format!("INSERT INTO {table} ({}) VALUES ({})", cols.join(", "), vec!["?"; cols.len()].join(", "));
        let values = row
            .into_iter()
            .map(|(k, v)| sql_value(v).ok_or_else(|| bad(i + 1, format!("{k} is not null, a number or a string"))))
            .collect::<Result<Vec<_>>>()?;
        tx.prepare_cached(&sql)
            .and_then(|mut st| st.execute(params_from_iter(values)))
            .map_err(|e| bad(i + 1, e.to_string()))?;
    }
    Ok(())
}

/// AUTOINCREMENT high-water marks are SQLite internals, so they are not exported. The ids of
/// purged rows live on in the timeline, so the marks are recovered from it: a new row never
/// takes an id that old events point to. Approvals, inbox items and jobs kept from this device
/// count too, as do those the timeline names from the device that exported (`env.created` names
/// its build job).
fn restore_sequences(tx: &Transaction) -> Result<()> {
    for (table, prefix) in [("memories", 'm'), ("entities", 'e'), ("links", 'l'), ("tasks", 'k'), ("approvals", 'a'), ("inbox", 'i'), ("jobs", 'j')] {
        tx.execute("DELETE FROM sqlite_sequence WHERE name = ?1", [table]).map_err(db_err)?;
        let sql = format!(
            "INSERT INTO sqlite_sequence(name, seq) SELECT ?1, max(
               (SELECT coalesce(max(id), 0) FROM {table}),
               (SELECT coalesce(max(CAST(substr(item_id, 2) AS INTEGER)), 0) FROM events WHERE item_id GLOB '{prefix}[0-9]*'))"
        );
        tx.execute(&sql, [table]).map_err(db_err)?;
    }
    Ok(())
}

fn sql_value(v: Value) -> Option<Sql> {
    match v {
        Value::Null => Some(Sql::Null),
        Value::String(s) => Some(Sql::Text(s)),
        Value::Number(n) => n.as_i64().map(Sql::Integer).or(n.as_f64().map(Sql::Real)),
        _ => None,
    }
}

/// Removes the file or symlink at `path` (never what a symlink points to), if there is one.
pub(crate) fn remove_if_exists(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Removes the `-wal` and `-shm` files SQLite keeps beside `db`.
fn remove_wal(db: &Path) -> std::io::Result<()> {
    for suffix in ["-wal", "-shm"] {
        let mut p = db.as_os_str().to_owned();
        p.push(suffix);
        remove_if_exists(Path::new(&p))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use agentsuite_store::vec_blob;

    #[test]
    fn import_keeps_ids_and_never_reuses_a_purged_one() {
        let (a, b, out) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let insert = "INSERT INTO memories(kind, title, text, created_by, created_at, updated_by, updated_at)
                      VALUES ('fact', ?1, ?1, 'a', 't', 'a', 't')";
        let store = Store::open(&paths::db(a.path())).unwrap();
        store
            .write(|tx| {
                for n in 1..=3 {
                    tx.execute(insert, [format!("fact {n}")]).map_err(db_err)?;
                    tx.execute("INSERT INTO events(ts, type, item_id, summary) VALUES ('t', 'memory.created', ?1, 'x')", [format!("m{n}")])
                        .map_err(db_err)?;
                }
                tx.execute("DELETE FROM memories WHERE id = 3", []).map_err(db_err)?; // purged
                Ok(())
            })
            .unwrap();
        drop(store);
        let m = export(a.path(), out.path()).unwrap();
        assert_eq!((m.count("memories"), m.count("events"), m.items()), (2, 3, 2));

        let lock = crate::lock_home(b.path()).unwrap().expect("nothing else holds b's lock");
        import(b.path(), out.path(), false, &lock).unwrap();
        let store = Store::open(&paths::db(b.path())).unwrap();
        let titles: Vec<(i64, String)> = store
            .read(|c| {
                let mut st = c.prepare("SELECT id, title FROM memories ORDER BY id").map_err(db_err)?;
                st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map_err(db_err)?.collect::<Result<_, _>>().map_err(db_err)
            })
            .unwrap();
        assert_eq!(titles, [(1, "fact 1".to_string()), (2, "fact 2".to_string())]);
        let next = store.write(|tx| tx.execute(insert, ["new"]).map(|_| tx.last_insert_rowid()).map_err(db_err)).unwrap();
        assert_eq!(next, 4, "m3 was purged, but the timeline still names it");
        let e = import(b.path(), out.path(), false, &lock).unwrap_err();
        assert!(e.to_string().contains("--yes"), "{e}");
    }

    #[test]
    fn import_keeps_the_vectors_of_rows_it_leaves_unchanged() {
        let (home, out) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let vectors = |s: &Store, table: &str| -> Vec<(i64, Vec<u8>)> {
            s.read(|c| {
                let mut st = c.prepare(&format!("SELECT rowid, embedding FROM {table} ORDER BY rowid")).map_err(db_err)?;
                st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map_err(db_err)?.collect::<Result<_, _>>().map_err(db_err)
            })
            .unwrap()
        };
        let store = Store::open(&paths::db(home.path())).unwrap();
        store.ensure_vectors("hash", 3).unwrap();
        store
            .write(|tx| {
                for (id, text) in [(1, "one"), (2, "two")] {
                    tx.execute(
                        "INSERT INTO memories(id, kind, title, text, created_by, created_at, updated_by, updated_at)
                         VALUES (?1, 'fact', ?2, ?2, 'a', 't', 'a', 't')",
                        params_from_iter([Sql::Integer(id), Sql::Text(text.into())]),
                    )
                    .map_err(db_err)?;
                }
                tx.execute(
                    "INSERT INTO entities(kind, name, created_by, created_at, updated_by, updated_at) VALUES ('topic', 'x', 'a', 't', 'a', 't')",
                    [],
                )
                .map_err(db_err)?;
                for (table, id, v) in [("memory_vec", 1, [1.0, 0.0, 0.0]), ("memory_vec", 2, [0.0, 1.0, 0.0]), ("entity_vec", 1, [0.0, 0.0, 1.0])] {
                    tx.execute(&format!("INSERT INTO {table}(rowid, embedding) VALUES (?1, ?2)"), params_from_iter([Sql::Integer(id), Sql::Blob(vec_blob(&v))]))
                        .map_err(db_err)?;
                }
                Ok(())
            })
            .unwrap();
        let before = (vectors(&store, "memory_vec"), vectors(&store, "entity_vec"));
        drop(store);
        export(home.path(), out.path()).unwrap();
        // After the export m2 changes here, so its vector does not fit the text coming back.
        let store = Store::open(&paths::db(home.path())).unwrap();
        store.write(|tx| tx.execute("UPDATE memories SET text = 'changed' WHERE id = 2", []).map(drop).map_err(db_err)).unwrap();
        drop(store);

        let lock = crate::lock_home(home.path()).unwrap().expect("nothing else holds the lock");
        let done = import(home.path(), out.path(), true, &lock).unwrap();
        assert!(done.contains("kept the vectors of 2"), "{done}");
        let store = Store::open(&paths::db(home.path())).unwrap();
        assert_eq!(store.meta("embed_model").unwrap().as_deref(), Some("hash:3"));
        assert_eq!(vectors(&store, "memory_vec"), before.0[..1], "m1 kept, m2 left to the backfill");
        assert_eq!(vectors(&store, "entity_vec"), before.1);
    }

    #[test]
    fn tasks_travel_and_an_older_exports_handoffs_become_tasks() {
        let (old, new, out) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        // A brain at schema 2 (Phase 1): no tasks table, the handoff in sessions.next.
        let store = Store::open_at(&paths::db(old.path()), 2).unwrap();
        store
            .write(|tx| {
                tx.execute_batch(
                    r#"INSERT INTO agents VALUES ('a', 'a', NULL, 't', 't');
                       INSERT INTO sessions(agent_id, started_at, last_seen_at, ended_at, end_kind, next)
                         VALUES ('a', 't', 't', 't', 'explicit', '["Ship it"]');"#,
                )
                .map_err(db_err)
            })
            .unwrap();
        drop(store);
        let m = export(old.path(), out.path()).unwrap();
        assert_eq!((m.schema_version, m.counts.contains_key("tasks")), (2, false));

        let lock = crate::lock_home(new.path()).unwrap().expect("nothing else holds the lock");
        import(new.path(), out.path(), false, &lock).unwrap();
        let tasks = |home: &Path| -> Vec<(String, String)> {
            Store::open(&paths::db(home))
                .unwrap()
                .read(|c| c.prepare("SELECT title, created_by FROM tasks").and_then(|mut st| st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()).map_err(db_err))
                .unwrap()
        };
        assert_eq!(tasks(new.path()), [("Ship it".to_string(), "a".to_string())], "migration 3 ran on the imported rows");

        // Exported again (now schema 3), the task itself travels, with its versions.
        Store::open(&paths::db(new.path()))
            .unwrap()
            .write(|tx| tx.execute_batch("INSERT INTO memory_versions(item_id, version, data, changed_by, changed_at) VALUES ('k1', 1, '{}', 'a', 't')").map_err(db_err))
            .unwrap();
        let again = tempfile::tempdir().unwrap();
        assert_eq!(export(new.path(), again.path()).unwrap().count("tasks"), 1);
        let third = tempfile::tempdir().unwrap();
        let lock = crate::lock_home(third.path()).unwrap().expect("nothing else holds the lock");
        import(third.path(), again.path(), false, &lock).unwrap();
        assert_eq!(tasks(third.path()), tasks(new.path()));
        let versions: i64 = Store::open(&paths::db(third.path()))
            .unwrap()
            .read(|c| c.query_row("SELECT count(*) FROM memory_versions WHERE item_id = 'k1'", [], |r| r.get(0)).map_err(db_err))
            .unwrap();
        assert_eq!(versions, 1);
    }

    #[test]
    fn import_keeps_this_devices_tables_and_never_reuses_an_approval_or_inbox_id() {
        let (here, other, out) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        // This device: key `ci` (agent key-ci, unknown to the other brain) and a token for codex.
        let store = Store::open(&paths::db(here.path())).unwrap();
        store
            .write(|tx| {
                tx.execute_batch(
                    "INSERT INTO agents VALUES ('key-ci', 'key-ci', NULL, 't', 't'), ('codex', 'codex', NULL, 't', 't');
                     INSERT INTO permissions VALUES ('key-ci', 'brain:read', 'human', 't'), ('codex', 'brain:write', 'human', 't');
                     INSERT INTO credentials(kind, name, agent_id, secret_hash, prefix, created_at)
                       VALUES ('api_key', 'ci', 'key-ci', 'h1', 'p1', 't'), ('agent', 'codex', 'codex', 'h2', 'p2', 't');
                     INSERT INTO approvals(kind, agent_id, subject, created_at, expires_at) VALUES ('scope', 'codex', 'files:x', 't', 't');
                     INSERT INTO file_versions VALUES ('webapp', 'plan.md', 1, 's', CAST('v1: the original plan' AS BLOB), 'codex', NULL, 't');
                     INSERT INTO entities(kind, name, created_by, created_at, updated_by, updated_at) VALUES ('project', 'mine', 'a', 't', 'a', 't');
                     INSERT INTO inbox(kind, summary, project_id, created_at) VALUES ('files_changed', 'x', 1, 't');
                     INSERT INTO inbox_seen VALUES ('codex', 1);
                     INSERT INTO locks VALUES ('task:k1', 'codex', 3, 't', '2999-01-01T00:00:00.000Z');
                     INSERT INTO mirror_state VALUES ('memories/Plan (m1).md', 'm1', 'abc');
                     INSERT INTO jobs(kind, env, cmd, state, agent_id, started_at) VALUES ('create', 'py', '{}', 'done', 'codex', 't');",
                )
                .map_err(db_err)
            })
            .unwrap();
        drop(store);
        // The other brain: codex with fewer grants, and a timeline naming its own a5 and i9.
        let store = Store::open(&paths::db(other.path())).unwrap();
        store
            .write(|tx| {
                tx.execute_batch(
                    "INSERT INTO agents VALUES ('codex', 'codex', NULL, 't', 't');
                     INSERT INTO permissions VALUES ('codex', 'brain:read', 'system', 't');
                     INSERT INTO events(ts, type, item_id, summary) VALUES ('t', 'approval.requested', 'a5', 'x'), ('t', 'note', 'i9', 'x'), ('t', 'env.created', 'j4', 'x');",
                )
                .map_err(db_err)
            })
            .unwrap();
        drop(store);
        export(other.path(), out.path()).unwrap();

        let lock = crate::lock_home(here.path()).unwrap().expect("nothing else holds the lock");
        import(here.path(), out.path(), true, &lock).unwrap();
        let store = Store::open(&paths::db(here.path())).unwrap();
        let rows = |sql: &str| -> Vec<String> {
            store.read(|c| c.prepare(sql).and_then(|mut st| st.query_map([], |r| r.get(0))?.collect()).map_err(db_err)).unwrap()
        };
        assert_eq!(rows("SELECT name FROM credentials ORDER BY id"), ["ci", "codex"]);
        assert_eq!(rows("SELECT agent_id || ' ' || scope FROM permissions ORDER BY 1"), ["codex brain:read", "key-ci brain:read"], "the import's grants win");
        assert_eq!(rows("SELECT subject FROM approvals"), ["files:x"]);
        assert_eq!(rows("SELECT CAST(content AS TEXT) FROM file_versions"), ["v1: the original plan"]);
        assert_eq!(rows("SELECT summary || ' ' || coalesce(project_id, 'none') FROM inbox"), ["x none"], "e1 is not in the import");
        assert_eq!(rows("SELECT agent_id FROM inbox_seen"), ["codex"]);
        assert_eq!(rows("SELECT resource || ' ' || holder_agent FROM locks"), ["task:k1 codex"]);
        assert_eq!(rows("SELECT path FROM mirror_state"), ["memories/Plan (m1).md"]);
        let next = |sql: &str| store.write(|tx| tx.execute(sql, []).map(|_| tx.last_insert_rowid()).map_err(db_err)).unwrap();
        assert_eq!(next("INSERT INTO approvals(kind, agent_id, subject, created_at, expires_at) VALUES ('scope', 'codex', 'files:y', 't', 't')"), 6);
        assert_eq!(next("INSERT INTO inbox(kind, summary, created_at) VALUES ('files_changed', 'y', 't')"), 10);
        assert_eq!(rows("SELECT env FROM jobs"), ["py"], "this device's jobs stay");
        assert_eq!(next("INSERT INTO jobs(kind, env, cmd, state, agent_id, started_at) VALUES ('exec', 'py', '\"x\"', 'done', 'codex', 't')"), 5, "j4 is named by the import");
    }

    #[test]
    fn restore_keeps_this_devices_tables_as_they_are_now() {
        let home = tempfile::tempdir().unwrap();
        let store = Store::open(&paths::db(home.path())).unwrap();
        let sql = |s: &str| store.write(|tx| tx.execute_batch(s).map_err(db_err)).unwrap();
        sql("INSERT INTO agents VALUES ('key-old', 'key-old', NULL, 't', 't');
             INSERT INTO credentials(kind, name, agent_id, secret_hash, prefix, created_at) VALUES ('api_key', 'old', 'key-old', 'h1', 'p1', 't');
             INSERT INTO approvals(kind, agent_id, subject, created_at, expires_at) VALUES ('scope', 'codex', 'files:then', 't', 't');
             INSERT INTO mirror_state VALUES ('then.md', 'm1', 'a');
             INSERT INTO webhooks(agent_id, url, events, secret, created_at) VALUES ('key-old', 'https://then.example/hook', '[\"*\"]', 'whsec_then', 't');");
        store.snapshot(&paths::snapshots(home.path()).join("brain-test.db")).unwrap();
        // Since the snapshot: the old key revoked, a new one made, the device's other tables moved on.
        sql("UPDATE credentials SET revoked_at = 't2';
             INSERT INTO agents VALUES ('key-new', 'key-new', NULL, 't', 't');
             INSERT INTO permissions VALUES ('key-new', 'brain:read', 'human', 't');
             INSERT INTO credentials(kind, name, agent_id, secret_hash, prefix, created_at) VALUES ('api_key', 'new', 'key-new', 'h2', 'p2', 't');
             UPDATE approvals SET status = 'denied';
             INSERT INTO approvals(kind, agent_id, subject, created_at, expires_at) VALUES ('scope', 'codex', 'files:now', 't', 't');
             INSERT INTO locks VALUES ('task:k1', 'codex', 3, 't', '2999-01-01T00:00:00.000Z');
             INSERT INTO file_versions VALUES ('webapp', 'plan.md', 1, 's', CAST('old plan' AS BLOB), 'codex', NULL, 't');
             INSERT INTO inbox(kind, summary, created_at) VALUES ('download', 'new download: a.zip', 't');
             INSERT INTO inbox_seen VALUES ('codex', 1);
             DELETE FROM mirror_state;
             INSERT INTO mirror_state VALUES ('now.md', 'm1', 'b');
             DELETE FROM webhooks;
             INSERT INTO webhooks(agent_id, url, events, secret, created_at) VALUES ('key-new', 'https://now.example/hook', '[\"*\"]', 'whsec_now', 't');
             INSERT INTO webhook_deliveries(hook_id, event_id, event_type, payload, next_at, created_at)
               SELECT id, 't9', 'task.created', '{}', 't', 't' FROM webhooks;");
        // A workspace file the snapshot's index never saw.
        let ws = paths::workspaces(home.path()).join("webapp");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("plan.md"), "the plan").unwrap();
        drop(store);
        let lock = crate::lock_home(home.path()).unwrap().expect("nothing else holds the lock");
        restore(home.path(), "brain-test.db", true, &lock).unwrap();
        let store = Store::open(&paths::db(home.path())).unwrap();
        let rows = |sql: &str| -> Vec<String> {
            store.read(|c| c.prepare(sql).and_then(|mut st| st.query_map([], |r| r.get(0))?.collect()).map_err(db_err)).unwrap()
        };
        assert_eq!(rows("SELECT name || ' ' || coalesce(revoked_at, 'live') FROM credentials ORDER BY id"), ["old t2", "new live"]);
        assert_eq!(rows("SELECT agent_id || ' ' || scope FROM permissions WHERE agent_id LIKE 'key-%'"), ["key-new brain:read"]);
        assert_eq!(rows("SELECT subject || ' ' || status FROM approvals ORDER BY id"), ["files:then denied", "files:now pending"]);
        assert_eq!(rows("SELECT resource FROM locks"), ["task:k1"]);
        assert_eq!(rows("SELECT CAST(content AS TEXT) FROM file_versions"), ["old plan"]);
        assert_eq!(rows("SELECT summary FROM inbox"), ["new download: a.zip"]);
        assert_eq!(rows("SELECT agent_id FROM inbox_seen"), ["codex"]);
        assert_eq!(rows("SELECT path FROM mirror_state"), ["now.md"]);
        assert_eq!(rows("SELECT url FROM webhooks"), ["https://now.example/hook"], "a deleted webhook never comes back");
        assert_eq!(rows("SELECT event_id FROM webhook_deliveries"), ["t9"]);
        assert_eq!(rows("SELECT path FROM files_index"), ["plan.md"], "the index is rebuilt from the disk");
    }

    #[test]
    fn workspace_files_travel_both_ways_and_an_unchanged_brain_hashes_the_same() {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let ws = |home: &Path| paths::workspaces(home).join("webapp");
        let put = |home: &Path, p: &str, c: &[u8]| {
            std::fs::create_dir_all(ws(home).join(p).parent().unwrap()).unwrap();
            std::fs::write(ws(home).join(p), c).unwrap();
        };
        let read = |home: &Path, p: &str| std::fs::read(ws(home).join(p)).ok();
        let logo = [0x89, b'P', b'N', b'G', 0, 0xff];
        drop(Store::open(&paths::db(a.path())).unwrap());
        put(a.path(), "plan.md", b"the plan");
        put(a.path(), "img/logo.png", &logo);
        put(a.path(), "huge.iso", &vec![0; FILE_MAX as usize + 1]);
        let out = tempfile::tempdir().unwrap();
        let m = export(a.path(), out.path()).unwrap();
        assert_eq!((m.format, m.count("workspaces")), (2, 2));
        assert_eq!(m.skipped_note().as_deref(), Some("left out 1 workspace file: webapp/huge.iso (10.0 MB)"));
        assert_eq!(std::fs::read(brain_dir(out.path()).join("workspaces/webapp/img/logo.png")).unwrap(), logo);

        // b: its own plan and a file a never had.
        put(b.path(), "plan.md", b"b's plan");
        put(b.path(), "scratch.txt", b"only on b");
        let lock = crate::lock_home(b.path()).unwrap().expect("nothing else holds b's lock");
        let done = import(b.path(), out.path(), false, &lock).unwrap();
        assert!(done.contains("workspaces: 2 files, 2 written and 1 removed here"), "{done}");
        assert_eq!((read(b.path(), "plan.md"), read(b.path(), "img/logo.png"), read(b.path(), "scratch.txt")), (Some(b"the plan".to_vec()), Some(logo.to_vec()), None));
        let rows = |home: &Path, sql: &str| -> Vec<String> {
            Store::open(&paths::db(home)).unwrap().read(|c| c.prepare(sql).and_then(|mut st| st.query_map([], |r| r.get(0))?.collect()).map_err(db_err)).unwrap()
        };
        assert_eq!(rows(b.path(), "SELECT path || ' ' || CAST(content AS TEXT) || ' ' || changed_by FROM file_versions ORDER BY path"), ["plan.md b's plan human", "scratch.txt only on b human"]);
        assert_eq!(rows(b.path(), "SELECT path FROM files_index ORDER BY path"), ["img/logo.png", "plan.md"]);
        // Nothing changed since: b's export is a's, byte for byte, so a sync has nothing to do.
        let again = tempfile::tempdir().unwrap();
        assert_eq!(export(b.path(), again.path()).unwrap().content_hash, m.content_hash);

        // And back: b edits one file and deletes another; a imports that.
        put(b.path(), "plan.md", b"edited on b");
        std::fs::remove_file(ws(b.path()).join("img/logo.png")).unwrap();
        let back = tempfile::tempdir().unwrap();
        export(b.path(), back.path()).unwrap();
        let lock = crate::lock_home(a.path()).unwrap().expect("nothing else holds a's lock");
        import(a.path(), back.path(), true, &lock).unwrap();
        assert_eq!((read(a.path(), "plan.md"), read(a.path(), "img/logo.png")), (Some(b"edited on b".to_vec()), None));
        assert!(ws(a.path()).join("huge.iso").exists(), "a file that never travels stays");
        assert_eq!(rows(a.path(), "SELECT path FROM files_index"), ["plan.md"]);

        // An export whose file no longer matches its listing is refused before anything changes.
        std::fs::write(brain_dir(back.path()).join("workspaces/webapp/plan.md"), "tampered").unwrap();
        let e = import(a.path(), back.path(), true, &lock).unwrap_err();
        assert!(e.message.contains("is not the file the export's listing describes"), "{e}");
    }

    #[test]
    fn export_names_the_path_it_cannot_write() {
        let home = tempfile::tempdir().unwrap();
        drop(Store::open(&paths::db(home.path())).unwrap());
        let file = home.path().join("a-file");
        std::fs::write(&file, "").unwrap();
        let e = export(home.path(), &file.join("exp")).unwrap_err().to_string();
        assert!(e.contains(&file.display().to_string()) && e.contains("fix: "), "{e}");
    }
}
