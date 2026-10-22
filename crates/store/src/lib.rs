//! SQLite storage for the brain: one WAL-mode file, versioned migrations, FTS5 and sqlite-vec.
//!
//! The store owns connections and schema only; all domain SQL lives in `agentsuite-brain`.
//! Writes go through one serialized writer connection; reads use a small pool of reader
//! connections, which WAL lets run alongside the writer.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, Once};

use agentsuite_core::{Error, Result};
pub use rusqlite;
use rusqlite::{Connection, OptionalExtension, Transaction};

/// Migrations by `PRAGMA user_version`. Append only; never edit a shipped entry.
const MIGRATIONS: &[&str] = &[include_str!("schema.sql")];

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
        register_vec();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut writer = connect(path)?;
        writer.pragma_update(None, "journal_mode", "WAL").map_err(db_err)?;
        migrate(&mut writer)?;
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

    /// Writes a consistent copy of the database to `dest` (used for daily snapshots).
    pub fn snapshot(&self, dest: &Path) -> Result<()> {
        if let Some(dir) = dest.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let _ = std::fs::remove_file(dest);
        let dest = dest.to_str().ok_or_else(|| Error::internal("snapshot path is not UTF-8"))?;
        self.read(|c| c.execute("VACUUM INTO ?1", [dest]).map(|_| ()).map_err(db_err))
    }
}

/// Packs an embedding for sqlite-vec (little-endian f32 blob).
pub fn vec_blob(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|f| f.to_le_bytes()).collect()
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

fn migrate(conn: &mut Connection) -> Result<()> {
    let current: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0)).map_err(db_err)?;
    if current as usize > MIGRATIONS.len() {
        return Err(Error::internal(format!(
            "brain.db is schema v{current} but this build knows v{}. Update AgentSuite.",
            MIGRATIONS.len()
        )));
    }
    for (i, sql) in MIGRATIONS.iter().enumerate().skip(current as usize) {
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
    fn fts_tracks_inserts_updates_and_deletes() {
        let (_d, s) = temp_store();
        let now = agentsuite_core::now();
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
        s.snapshot(&snap).unwrap();
        let copy = Store::open(&snap).unwrap();
        assert_eq!(copy.meta("k").unwrap().as_deref(), Some("v"));
    }
}
