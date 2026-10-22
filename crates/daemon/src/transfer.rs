//! `agentsuited export` and `import`: the brain as text, one JSON-lines file per table plus a
//! manifest, to move it between devices (and diff it in git). Vectors are not exported; an import
//! keeps this device's vectors of the rows it leaves unchanged, and the daemon embeds the rest.

use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use agentsuite_core::{Error, ErrorCode, Result, now, paths};
use agentsuite_store::rusqlite::types::{Value as Sql, ValueRef};
use agentsuite_store::rusqlite::{Connection, OpenFlags, Transaction, params, params_from_iter};
use agentsuite_store::{SCHEMA_VERSION, Store, db_err};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// Layout version of an export folder (the schema has its own version).
const FORMAT: u32 = 1;

/// Exported tables in foreign-key-safe insert order, with the primary key that orders their
/// rows. Vector and FTS tables are derived data; SQLite's own tables are internals.
const TABLES: [(&str, &str); 9] = [
    ("agents", "id"),
    ("permissions", "agent_id, scope"),
    ("entities", "id"),
    ("sessions", "id"),
    ("memories", "id"),
    ("memory_versions", "item_id, version"),
    ("links", "id"),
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
    /// Rows per table.
    pub counts: BTreeMap<String, u64>,
    /// See [`content_hash`].
    pub content_hash: String,
}

impl Manifest {
    pub fn count(&self, table: &str) -> u64 {
        self.counts.get(table).copied().unwrap_or(0)
    }

    /// Memories plus entities, forgotten ones included: whether the brain holds anything.
    pub fn items(&self) -> u64 {
        self.count("memories") + self.count("entities")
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
        let (n, hash) = export_table(&tx, table, key, &out)?;
        counts.insert(table.to_string(), n);
        hashes.push(hash);
    }
    drop(tx);
    let manifest =
        Manifest { format: FORMAT, schema_version, exported_at: now(), host: host(), counts, content_hash: content_hash(&hashes) };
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

/// sha256 of the `sha256sum`-style listing (`<sha256>  <table>.jsonl\n` in [`TABLES`] order)
/// of the table files, given their hashes. The manifest is not covered, so two exports of an
/// unchanged brain hash the same.
fn content_hash(files: &[String]) -> String {
    let listing: String = TABLES.iter().zip(files).map(|((table, _), hash)| format!("{hash}  {table}.jsonl\n")).collect();
    hex(&Sha256::digest(listing.as_bytes()))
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
    if m.format != FORMAT {
        return Err(Error::invalid(format!("export format {} is not readable by this build (format {FORMAT})", m.format)).fix(update));
    }
    if m.schema_version > SCHEMA_VERSION {
        return Err(Error::invalid(format!("the export is brain schema v{} but this build knows v{SCHEMA_VERSION}", m.schema_version))
            .fix(update));
    }
    let brain = brain_dir(dir);
    let files = TABLES.iter().map(|(table, _)| file_hash(&brain.join(format!("{table}.jsonl")))).collect::<Result<Vec<_>>>()?;
    let hash = content_hash(&files);
    if hash != m.content_hash {
        return Err(Error::invalid(format!(
            "{} does not match its manifest (content_hash {}, the files hash to {hash}): the export is incomplete or was edited",
            brain_dir(dir).display(),
            m.content_hash
        ))
        .fix(AGAIN));
    }
    Ok(())
}

/// Replaces the brain under `home` with the export in `dir`, keeping every id. The caller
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
    let store = Store::open(&tmp)?;
    store.write(|tx| {
        TABLES.iter().try_for_each(|(table, _)| load_table(tx, &brain_dir(dir), table))?;
        restore_sequences(tx)
    })?;
    let model = vectors.as_deref().and_then(|v| {
        let (name, dims) = v.rsplit_once(':')?;
        Some((name, dims.parse::<usize>().ok()?))
    });
    if let Some((name, dims)) = model {
        store.ensure_vectors(name, dims)?;
    }
    drop(store);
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
    let mut done = format!(
        "imported {} memories, {} entities, {} sessions and {} events (exported {} on {})",
        m.count("memories"),
        m.count("entities"),
        m.count("sessions"),
        m.count("events"),
        m.exported_at,
        m.host
    );
    if let Some(s) = snapshot {
        done += &format!("\nthe previous brain is saved as {}", s.display());
    }
    done += &match kept {
        0 => "\nembeddings are rebuilt when agentsuited next starts".to_string(),
        n => format!("\nkept the vectors of {n} unchanged memories and entities; agentsuited embeds the rest when it next starts"),
    };
    Ok(done)
}

/// Replaces the brain under `home` with the snapshot `snapshots/<name>`, which stays as it is.
/// The caller holds the home lock. Unless `replace`, a brain with memories or entities is left
/// alone; otherwise it is snapshotted as `pre-import-<time>.db` first. An older snapshot's
/// schema is brought up to date. Returns what was done.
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
    remove_wal(&db).map_err(io_err("delete the WAL of", &db, busy))?;
    std::fs::rename(&tmp, &db).map_err(|e| Error::internal(format!("cannot replace {}: {e}", db.display())).fix(busy))?;
    forget_sync(home)?;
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
    let old = old.to_str().ok_or_else(|| Error::internal(format!("{} is not a UTF-8 path", old.display())))?;
    let mut c = Connection::open(new).map_err(db_err)?;
    c.execute("ATTACH DATABASE ?1 AS old", [old]).map_err(db_err)?;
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
/// takes an id that old events point to.
fn restore_sequences(tx: &Transaction) -> Result<()> {
    for (table, prefix) in [("memories", 'm'), ("entities", 'e'), ("links", 'l')] {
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
    fn export_names_the_path_it_cannot_write() {
        let home = tempfile::tempdir().unwrap();
        drop(Store::open(&paths::db(home.path())).unwrap());
        let file = home.path().join("a-file");
        std::fs::write(&file, "").unwrap();
        let e = export(home.path(), &file.join("exp")).unwrap_err().to_string();
        assert!(e.contains(&file.display().to_string()) && e.contains("fix: "), "{e}");
    }
}
