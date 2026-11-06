//! SQLite storage for the brain: one WAL-mode file, versioned migrations, FTS5 and sqlite-vec.
//!
//! The store owns connections and schema only; all domain SQL lives in `atoma-brain`.
//! Writes go through one serialized writer connection; reads use a small pool of reader
//! connections, which WAL lets run alongside the writer.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, Once};

use atoma_core::{Error, Result};
pub use rusqlite;
use rusqlite::{Connection, OptionalExtension, Transaction};

/// Migrations by `PRAGMA user_version`. Append only; never edit a shipped entry.
const MIGRATIONS: &[&str] = &[
    include_str!("schema.sql"),
    include_str!("migration2.sql"),
    include_str!("migration3.sql"),
    include_str!("migration4.sql"),
    include_str!("migration5.sql"),
    include_str!("migration6.sql"),
    include_str!("migration7.sql"),
];

/// Schema version (`PRAGMA user_version`) this build migrates databases to.
pub const SCHEMA_VERSION: i64 = MIGRATIONS.len() as i64;

/// Readers kept idle in the pool; extra connections are opened on demand and dropped after use.
const MAX_IDLE_READERS: usize = 4;

pub struct Store {
    path: PathBuf,
    writer: Mutex<Connection>,
    readers: Mutex<Vec<Connection>>,
}

pub fn db_err(e: rusqlite::Error) -> Error {
    Error::internal(format!("database: {e}"))
}

impl Store {
    /// Opens (creating if needed) the brain database and brings its schema up to date.
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_at(path, SCHEMA_VERSION)
    }

    /// [`Store::open`], but migrating only up to schema `version`: an import loads an older
    /// export into the schema it was made with, and the next `open` converts it as an upgrade in
    /// place would have (migration 3 turns handoffs into tasks).
    pub fn open_at(path: &Path, version: i64) -> Result<Self> {
        register_vec();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut writer = connect(path)?;
        writer.pragma_update(None, "journal_mode", "WAL").map_err(db_err)?;
        migrate(&mut writer, version)?;
        Ok(Self { path: path.to_path_buf(), writer: Mutex::new(writer), readers: Mutex::new(Vec::new()) })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Runs `f` in a write transaction, committed when `f` returns `Ok`.
    pub fn write<T>(&self, f: impl FnOnce(&Transaction) -> Result<T>) -> Result<T> {
        let mut conn = self.writer.lock().unwrap_or_else(|p| p.into_inner());
        let tx = conn.transaction().map_err(db_err)?;
        let out = f(&tx)?;
        tx.commit().map_err(db_err)?;
        Ok(out)
    }

    /// Runs `f` on a reader connection. It sees the last committed state.
    pub fn read<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let conn = match self.readers.lock().unwrap_or_else(|p| p.into_inner()).pop() {
            Some(c) => c,
            None => connect(&self.path)?,
        };
        let out = f(&conn);
        let mut idle = self.readers.lock().unwrap_or_else(|p| p.into_inner());
        if idle.len() < MAX_IDLE_READERS {
            idle.push(conn);
        }
        out
    }

    /// Frees the page caches of the writer and the idle readers (`PRAGMA shrink_memory`): after
    /// a pass over the whole brain they hold up to 8 MB each that an idle daemon does not need.
    pub fn release_memory(&self) {
        let shrink = |c: &Connection| {
            let _ = c.execute_batch("PRAGMA shrink_memory");
        };
        shrink(&self.writer.lock().unwrap_or_else(|p| p.into_inner()));
        self.readers.lock().unwrap_or_else(|p| p.into_inner()).iter().for_each(shrink);
    }

    pub fn meta(&self, key: &str) -> Result<Option<String>> {
        self.read(|c| {
            c.query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0)).optional().map_err(db_err)
        })
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.write(|tx| {
            tx.execute(
                "INSERT INTO meta(key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                [key, value],
            )
            .map_err(db_err)?;
            Ok(())
        })
    }

    /// Makes sure `memory_vec` and `entity_vec` exist for embeddings from `model` with `dims`
    /// dimensions. If the model or size changed, the old vectors are dropped and `true` is
    /// returned so the caller re-embeds everything.
    pub fn ensure_vectors(&self, model: &str, dims: usize) -> Result<bool> {
        let want = format!("{model}:{dims}");
        let have = self.meta("embed_model")?;
        if have.as_deref() == Some(want.as_str()) {
            return Ok(false);
        }
        self.write(|tx| {
            tx.execute_batch(&format!(
                "DROP TABLE IF EXISTS memory_vec;
                 DROP TABLE IF EXISTS entity_vec;
                 CREATE VIRTUAL TABLE memory_vec USING vec0(embedding float[{dims}] distance_metric=cosine);
                 CREATE VIRTUAL TABLE entity_vec USING vec0(embedding float[{dims}] distance_metric=cosine);"
            ))
            .map_err(db_err)?;
            tx.execute(
                "INSERT INTO meta(key, value) VALUES ('embed_model', ?1) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                [&want],
            )
            .map_err(db_err)?;
            Ok(())
        })?;
        Ok(true)
    }

    /// Writes a consistent copy of the database to `dest` (daily and pre-import snapshots). It is
    /// built as `<dest>.tmp` and renamed into place, so a kill or crash mid-copy never leaves a
    /// partial file under the final name.
    pub fn snapshot(&self, dest: &Path) -> Result<()> {
        if let Some(dir) = dest.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let dest_str = dest.to_str().ok_or_else(|| Error::internal("snapshot path is not UTF-8"))?;
        let tmp = format!("{dest_str}.tmp");
        // A copy killed earlier leaves the file and its hot journal; VACUUM INTO needs neither.
        let _ = std::fs::remove_file(&tmp);
        let _ = std::fs::remove_file(format!("{tmp}-journal"));
        self.read(|c| c.execute("VACUUM INTO ?1", [&tmp]).map(|_| ()).map_err(db_err))?;
        std::fs::rename(&tmp, dest)?;
        Ok(())
    }
}

/// Packs an embedding for sqlite-vec (little-endian f32 blob).
pub fn vec_blob(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|f| f.to_le_bytes()).collect()
}

/// Calls `f(rowid, vector as a vec_blob)` for every row of the vec0 table `schema.table`,
/// reading sqlite-vec 0.1's chunk tables in one sequential pass: selecting through vec0 itself
/// goes row by row, about a minute at 100k vectors. `Ok(false)` when the tables are not laid out
/// that way (another sqlite-vec version), possibly after some calls to `f`.
pub fn vec_chunks(c: &Connection, schema: &str, table: &str, mut f: impl FnMut(i64, &[u8]) -> Result<()>) -> Result<bool> {
    let Ok(mut st) = c.prepare(&format!(
        "SELECT c.validity, c.rowids, v.vectors FROM \"{schema}\".\"{table}_chunks\" c
         JOIN \"{schema}\".\"{table}_vector_chunks00\" v ON v.rowid = c.chunk_id"
    )) else {
        return Ok(false);
    };
    let mut rows = st.query([]).map_err(db_err)?;
    while let Some(r) = rows.next().map_err(db_err)? {
        let (Ok(validity), Ok(ids), Ok(vectors)) = (r.get::<_, Vec<u8>>(0), r.get::<_, Vec<u8>>(1), r.get::<_, Vec<u8>>(2)) else {
            return Ok(false);
        };
        let n = ids.len() / 8;
        if n == 0 || validity.len() * 8 != n || vectors.len() % (n * 4) != 0 {
            return Ok(false);
        }
        let size = vectors.len() / n;
        for i in (0..n).filter(|i| validity[i / 8] & (1 << (i % 8)) != 0) {
            f(i64::from_le_bytes(ids[i * 8..i * 8 + 8].try_into().expect("8 bytes")), &vectors[i * size..(i + 1) * size])?;
        }
    }
    Ok(true)
}

fn connect(path: &Path) -> Result<Connection> {
    let conn = Connection::open(path).map_err(db_err)?;
    conn.execute_batch(
        "PRAGMA busy_timeout = 5000;
         PRAGMA foreign_keys = ON;
         PRAGMA synchronous = NORMAL;
         PRAGMA temp_store = MEMORY;
         PRAGMA cache_size = -8000;",
    )
    .map_err(db_err)?;
    Ok(conn)
}

fn migrate(conn: &mut Connection, version: i64) -> Result<()> {
    let current: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0)).map_err(db_err)?;
    if current as usize > MIGRATIONS.len() {
        return Err(Error::internal(format!(
            "brain.db is schema v{current} but this build knows v{}. Update Atoma.",
            MIGRATIONS.len()
        )));
    }
    for (i, sql) in MIGRATIONS.iter().enumerate().take(version as usize).skip(current as usize) {
        let tx = conn.transaction().map_err(db_err)?;
        tx.execute_batch(sql).map_err(db_err)?;
        tx.pragma_update(None, "user_version", (i + 1) as i64).map_err(db_err)?;
        tx.commit().map_err(db_err)?;
    }
    Ok(())
}

fn register_vec() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        // SAFETY: sqlite3_vec_init has the extension entry-point signature sqlite expects;
        // auto_extension makes every connection opened afterwards load it.
        #[allow(clippy::missing_transmute_annotations)]
        rusqlite::ffi::sqlite3_auto_extension(Some(std::mem::transmute(sqlite_vec::sqlite3_vec_init as *const ())));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("brain.db")).unwrap();
        (dir, store)
    }

    #[test]
    fn migrates_once_and_reopens() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("brain.db");
        drop(Store::open(&path).unwrap());
        let store = Store::open(&path).unwrap();
        let v: i64 = store.read(|c| c.pragma_query_value(None, "user_version", |r| r.get(0)).map_err(db_err)).unwrap();
        assert_eq!(v as usize, MIGRATIONS.len());
    }

    #[test]
    fn migration_2_keeps_sessions_and_allows_human_ends() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("brain.db");
        let mut v1 = connect(&path).unwrap();
        let tx = v1.transaction().unwrap();
        tx.execute_batch(MIGRATIONS[0]).unwrap();
        tx.pragma_update(None, "user_version", 1).unwrap();
        tx.execute_batch(
            "INSERT INTO agents VALUES ('a', 'a', NULL, 't', 't');
             INSERT INTO sessions(agent_id, started_at, last_seen_at, ended_at, end_kind) VALUES ('a', 't', 't', 't', 'auto');
             INSERT INTO sessions(agent_id, started_at, last_seen_at) VALUES ('a', 't', 't');",
        )
        .unwrap();
        assert!(tx.execute("UPDATE sessions SET end_kind = 'human' WHERE id = 2", []).is_err(), "v1 rejects it");
        tx.commit().unwrap();
        drop(v1);

        let s = Store::open(&path).unwrap();
        let next = s
            .write(|tx| {
                tx.execute("UPDATE sessions SET end_kind = 'human', ended_at = 't' WHERE id = 2", []).map_err(db_err)?;
                tx.execute("INSERT INTO sessions(agent_id, started_at, last_seen_at) VALUES ('a', 't', 't')", []).map_err(db_err)?;
                Ok(tx.last_insert_rowid())
            })
            .unwrap();
        assert_eq!(next, 3);
        let kinds: Vec<Option<String>> = s
            .read(|c| {
                let mut st = c.prepare("SELECT end_kind FROM sessions ORDER BY id").map_err(db_err)?;
                st.query_map([], |r| r.get(0)).map_err(db_err)?.collect::<Result<_, _>>().map_err(db_err)
            })
            .unwrap();
        assert_eq!(kinds, [Some("auto".to_string()), Some("human".to_string()), None]);
        assert!(s.write(|tx| tx.execute("UPDATE sessions SET end_kind = 'bogus'", []).map(drop).map_err(db_err)).is_err());
    }

    #[test]
    fn fts_tracks_inserts_updates_and_deletes() {
        let (_d, s) = temp_store();
        let now = atoma_core::now();
        s.write(|tx| {
            tx.execute(
                "INSERT INTO memories(kind, title, text, created_by, created_at, updated_by, updated_at)
                 VALUES ('fact', 'Build tool', 'The project builds with cargo', 'a', ?1, 'a', ?1)",
                [&now],
            )
            .map_err(db_err)?;
            Ok(())
        })
        .unwrap();
        let hits = |q: &str| -> i64 {
            s.read(|c| {
                c.query_row("SELECT count(*) FROM memories_fts WHERE memories_fts MATCH ?1", [q], |r| r.get(0)).map_err(db_err)
            })
            .unwrap()
        };
        assert_eq!(hits("cargo"), 1);
        assert_eq!(hits("building"), 1, "porter stemming");
        s.write(|tx| tx.execute("UPDATE memories SET text = 'Now it uses bazel'", []).map(|_| ()).map_err(db_err)).unwrap();
        assert_eq!(hits("cargo"), 0);
        assert_eq!(hits("bazel"), 1);
        s.write(|tx| tx.execute("DELETE FROM memories", []).map(|_| ()).map_err(db_err)).unwrap();
        assert_eq!(hits("bazel"), 0);
    }

    #[test]
    fn events_are_append_only() {
        let (_d, s) = temp_store();
        s.write(|tx| {
            tx.execute("INSERT INTO events(ts, type, summary) VALUES ('t', 'x', 'y')", []).map_err(db_err)?;
            Ok(())
        })
        .unwrap();
        let upd = s.write(|tx| tx.execute("UPDATE events SET summary = 'z'", []).map(|_| ()).map_err(db_err));
        assert!(upd.unwrap_err().message.contains("append-only"));
        let del = s.write(|tx| tx.execute("DELETE FROM events", []).map(|_| ()).map_err(db_err));
        assert!(del.is_err());
    }

    #[test]
    fn vectors_knn_and_model_change() {
        let (_d, s) = temp_store();
        assert!(s.ensure_vectors("test", 3).unwrap());
        assert!(!s.ensure_vectors("test", 3).unwrap());
        s.write(|tx| {
            for (id, v) in [(1i64, [1.0f32, 0.0, 0.0]), (2, [0.0, 1.0, 0.0]), (3, [0.9, 0.1, 0.0])] {
                tx.execute("INSERT INTO memory_vec(rowid, embedding) VALUES (?1, ?2)", rusqlite::params![id, vec_blob(&v)])
                    .map_err(db_err)?;
            }
            Ok(())
        })
        .unwrap();
        let ids: Vec<i64> = s
            .read(|c| {
                let mut st = c
                    .prepare("SELECT rowid FROM memory_vec WHERE embedding MATCH ?1 AND k = 2 ORDER BY distance")
                    .map_err(db_err)?;
                let rows = st.query_map([vec_blob(&[1.0, 0.0, 0.0])], |r| r.get(0)).map_err(db_err)?;
                rows.collect::<Result<_, _>>().map_err(db_err)
            })
            .unwrap();
        assert_eq!(ids, vec![1, 3]);
        assert!(s.ensure_vectors("bigger", 4).unwrap(), "dims change resets vectors");
        let n: i64 = s.read(|c| c.query_row("SELECT count(*) FROM memory_vec", [], |r| r.get(0)).map_err(db_err)).unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn snapshot_is_a_valid_db() {
        let (d, s) = temp_store();
        s.set_meta("k", "v").unwrap();
        let snap = d.path().join("snapshots").join("brain-2026-10-22.db");
        // Leftovers of a copy killed mid-way, which must not survive or block the next one.
        std::fs::create_dir_all(snap.parent().unwrap()).unwrap();
        let tmp = d.path().join("snapshots").join("brain-2026-10-22.db.tmp");
        std::fs::write(&tmp, b"partial").unwrap();
        std::fs::write(d.path().join("snapshots").join("brain-2026-10-22.db.tmp-journal"), b"hot").unwrap();
        s.snapshot(&snap).unwrap();
        let left: Vec<_> = std::fs::read_dir(snap.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(left, ["brain-2026-10-22.db"], "only the finished copy remains");
        let copy = Store::open(&snap).unwrap();
        assert_eq!(copy.meta("k").unwrap().as_deref(), Some("v"));
        drop(copy);
        // Snapshotting again replaces the file in place.
        s.set_meta("k", "v2").unwrap();
        s.snapshot(&snap).unwrap();
        assert_eq!(Store::open(&snap).unwrap().meta("k").unwrap().as_deref(), Some("v2"));
    }

    #[test]
    fn migration_3_turns_each_projects_latest_handoff_into_tasks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("brain.db");
        let mut v2 = connect(&path).unwrap();
        let tx = v2.transaction().unwrap();
        tx.execute_batch(MIGRATIONS[0]).unwrap();
        tx.execute_batch(MIGRATIONS[1]).unwrap();
        tx.pragma_update(None, "user_version", 2).unwrap();
        tx.execute_batch(
            r#"INSERT INTO agents VALUES ('a', 'a', NULL, 't', 't');
               INSERT INTO entities(kind, name, created_by, created_at, updated_by, updated_at) VALUES ('project', 'p', 'a', 't', 'a', 't');
               INSERT INTO sessions(agent_id, project_id, started_at, last_seen_at, ended_at, end_kind, next) VALUES
                 ('a', 1, 't1', 't1', 't1', 'explicit', '["done long ago"]'),
                 ('a', 1, 't2', 't2', 't2', 'explicit', '["step one", "step two"]'),
                 ('a', NULL, 't3', 't3', 't3', 'explicit', '["loose end"]'),
                 ('a', 1, 't4', 't4', NULL, NULL, NULL);"#,
        )
        .unwrap();
        tx.commit().unwrap();
        drop(v2);
        let s = Store::open(&path).unwrap();
        let tasks: Vec<(Option<i64>, String, String, i64)> = s
            .read(|c| {
                let mut st = c.prepare("SELECT project_id, title, status, session_id FROM tasks ORDER BY id").map_err(db_err)?;
                st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).map_err(db_err)?.collect::<Result<_, _>>().map_err(db_err)
            })
            .unwrap();
        let want = [(Some(1), "step one", "open", 2), (Some(1), "step two", "open", 2), (None, "loose end", "open", 3)];
        assert_eq!(tasks, want.map(|(p, t, s, id)| (p, t.to_string(), s.to_string(), id)));
    }
}
