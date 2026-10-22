//! In-RAM int8 copy of the vec0 vectors, for KNN in a few milliseconds.
//!
//! vec0's brute-force KNN reads every stored float (150 MB at 100k memories) and computes
//! cosine in scalar C: ~110 ms per query. This index keeps one int8 code per vector (~40 MB at
//! 100k) and scans it in Rust. vec0 stays the durable store: the index is built from its
//! shadow tables, updated by the brain's own writes, rebuilt when rows appear that the brain
//! did not write (bulk loads), and dropped when the embedding model is unloaded for idleness.

use std::collections::HashMap;
use std::sync::Mutex;

use agentsuite_core::Result;
use agentsuite_store::{db_err, rusqlite};
use rusqlite::Connection;

use crate::util;

#[derive(Default)]
pub(crate) struct VecIndex(Mutex<HashMap<String, Codes>>);

#[derive(Default)]
struct Codes {
    dims: usize,
    ids: Vec<i64>,
    /// `dims` int8 values per row.
    codes: Vec<i8>,
    /// Per-row factor so that `dot(codes_a, codes_b) * scale_a * scale_b ≈ cosine`.
    scales: Vec<f32>,
    pos: HashMap<i64, usize>,
    /// Highest vec0 rowid seen when the index was last checked against the table.
    synced: i64,
}

impl Codes {
    fn put(&mut self, id: i64, v: &[f32]) {
        if self.dims == 0 {
            self.dims = v.len();
        }
        if v.len() != self.dims {
            return;
        }
        let (code, scale) = quantize(v);
        match self.pos.get(&id) {
            Some(&i) => {
                self.codes[i * self.dims..(i + 1) * self.dims].copy_from_slice(&code);
                self.scales[i] = scale;
            }
            None => {
                self.pos.insert(id, self.ids.len());
                self.ids.push(id);
                self.codes.extend_from_slice(&code);
                self.scales.push(scale);
            }
        }
    }

    fn remove(&mut self, id: i64) {
        let Some(i) = self.pos.remove(&id) else { return };
        let last = self.ids.len() - 1;
        if i != last {
            let moved = self.ids[last];
            self.ids[i] = moved;
            self.scales[i] = self.scales[last];
            self.codes.copy_within(last * self.dims..(last + 1) * self.dims, i * self.dims);
            self.pos.insert(moved, i);
        }
        self.ids.pop();
        self.scales.pop();
        self.codes.truncate(last * self.dims);
    }
}

impl VecIndex {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Codes>> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Records a vector the brain just wrote (no-op until the index is first built).
    pub fn put(&self, table: &str, id: i64, v: &[f32]) {
        if let Some(c) = self.lock().get_mut(table) {
            c.put(id, v);
        }
    }

    pub fn remove(&self, table: &str, id: i64) {
        if let Some(c) = self.lock().get_mut(table) {
            c.remove(id);
        }
    }

    /// Drops everything (model changed or unloaded); the next search rebuilds.
    pub fn clear(&self) {
        self.lock().clear();
    }

    /// Brings the index for `table` up to date with vec0 (building it on first use).
    pub fn sync(&self, c: &Connection, table: &str) -> Result<()> {
        let mut all = self.lock();
        sync(c, table, &mut all)
    }

    /// The `k` most similar rows with cosine similarity > 0, best first.
    pub fn knn(&self, c: &Connection, table: &str, q: &[f32], k: usize) -> Result<Vec<(i64, f32)>> {
        let mut all = self.lock();
        sync(c, table, &mut all)?;
        let Some(idx) = all.get(table).filter(|i| i.dims == q.len() && !i.ids.is_empty()) else { return Ok(Vec::new()) };
        let (qc, qs) = quantize(q);
        let mut hits: Vec<(f32, i64)> = idx
            .codes
            .chunks_exact(idx.dims)
            .zip(&idx.scales)
            .zip(&idx.ids)
            .filter_map(|((code, s), id)| {
                let dot: i32 = code.iter().zip(&qc).map(|(&a, &b)| a as i32 * b as i32).sum();
                let sim = dot as f32 * s * qs;
                (sim > 0.0).then_some((sim, *id))
            })
            .collect();
        let by_sim = |a: &(f32, i64), b: &(f32, i64)| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1));
        if hits.len() > k {
            hits.select_nth_unstable_by(k, by_sim);
            hits.truncate(k);
        }
        hits.sort_unstable_by(by_sim);
        Ok(hits.into_iter().map(|(s, id)| (id, s)).collect())
    }
}

fn sync(c: &Connection, table: &str, all: &mut HashMap<String, Codes>) -> Result<()> {
    if !util::has_table(c, table)? {
        all.remove(table);
        return Ok(());
    }
    let rowids = format!("{table}_rowids");
    // Without vec0's rowid table (another sqlite-vec layout) new rows cannot be detected: build
    // once and rely on the brain's own writes keeping the index current.
    let Ok(max) = c.query_row(&format!("SELECT coalesce(max(rowid), 0) FROM \"{rowids}\""), [], |r| r.get::<_, i64>(0)) else {
        if !all.contains_key(table) {
            let mut idx = build(c, table)?;
            idx.synced = i64::MAX;
            all.insert(table.to_string(), idx);
        }
        return Ok(());
    };
    if let Some(idx) = all.get_mut(table) {
        if max <= idx.synced {
            return Ok(());
        }
        // New rows: fine if the brain wrote them (already indexed), else rebuild.
        let unknown: Option<i64> = c
            .prepare_cached(&format!("SELECT rowid FROM \"{rowids}\" WHERE rowid > ?1"))
            .and_then(|mut st| {
                let mut rows = st.query([idx.synced])?;
                while let Some(r) = rows.next()? {
                    let id: i64 = r.get(0)?;
                    if !idx.pos.contains_key(&id) {
                        return Ok(Some(id));
                    }
                }
                Ok(None)
            })
            .map_err(db_err)?;
        if unknown.is_none() {
            idx.synced = max;
            return Ok(());
        }
    }
    let mut idx = build(c, table)?;
    idx.synced = max;
    all.insert(table.to_string(), idx);
    Ok(())
}

/// Reads every vector straight from vec0's chunk tables (one sequential pass), falling back to
/// row-by-row reads if their layout is not the one sqlite-vec 0.1 uses.
fn build(c: &Connection, table: &str) -> Result<Codes> {
    let t = std::time::Instant::now();
    let mut idx = Codes::default();
    let fast = (|| -> rusqlite::Result<bool> {
        let mut st = c.prepare(&format!(
            "SELECT c.validity, c.rowids, v.vectors FROM \"{table}_chunks\" c JOIN \"{table}_vector_chunks00\" v ON v.rowid = c.chunk_id"
        ))?;
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            let (validity, ids, vectors): (Vec<u8>, Vec<u8>, Vec<u8>) = (r.get(0)?, r.get(1)?, r.get(2)?);
            let n = ids.len() / 8;
            if n == 0 || validity.len() * 8 != n || vectors.len() % (n * 4) != 0 {
                return Ok(false);
            }
            let dims = vectors.len() / n / 4;
            let mut v = vec![0f32; dims];
            for i in (0..n).filter(|i| validity[i / 8] & (1 << (i % 8)) != 0) {
                let id = i64::from_le_bytes(ids[i * 8..i * 8 + 8].try_into().expect("8 bytes"));
                for (j, x) in v.iter_mut().enumerate() {
                    let o = (i * dims + j) * 4;
                    *x = f32::from_le_bytes(vectors[o..o + 4].try_into().expect("4 bytes"));
                }
                idx.put(id, &v);
            }
        }
        Ok(true)
    })()
    .unwrap_or(false);
    if !fast {
        idx = Codes::default();
        let mut st = c.prepare(&format!("SELECT rowid, embedding FROM \"{table}\"")).map_err(db_err)?;
        let mut rows = st.query([]).map_err(db_err)?;
        while let Some(r) = rows.next().map_err(db_err)? {
            let blob: Vec<u8> = r.get(1).map_err(db_err)?;
            let v: Vec<f32> = blob.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
            idx.put(r.get(0).map_err(db_err)?, &v);
        }
    }
    tracing::info!("vector index for {table}: {} rows in {} ms", idx.ids.len(), t.elapsed().as_millis());
    Ok(idx)
}

/// Symmetric int8 quantization with a per-vector scale that also folds in the norm.
fn quantize(v: &[f32]) -> (Vec<i8>, f32) {
    let max = v.iter().fold(0f32, |m, x| m.max(x.abs()));
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if max == 0.0 || !norm.is_finite() {
        return (vec![0; v.len()], 0.0);
    }
    let k = 127.0 / max;
    (v.iter().map(|x| (x * k).round() as i8).collect(), 1.0 / (k * norm))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hash_embed;
    use agentsuite_store::{Store, vec_blob};

    #[test]
    fn matches_exact_cosine_and_tracks_changes() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("brain.db")).unwrap();
        store.ensure_vectors("hash", 384).unwrap();
        let texts = ["deploy the api with cargo", "the cat sat on the mat", "cargo build release api", "gardening tips"];
        store
            .write(|tx| {
                for (i, t) in texts.iter().enumerate() {
                    tx.execute("INSERT INTO memory_vec(rowid, embedding) VALUES (?1, ?2)", rusqlite::params![i as i64 + 1, vec_blob(&hash_embed(t))])
                        .map_err(db_err)?;
                }
                Ok(())
            })
            .unwrap();
        let index = VecIndex::default();
        let q = hash_embed("cargo api deploy");
        let hits = store.read(|c| index.knn(c, "memory_vec", &q, 2)).unwrap();
        let mut exact: Vec<(i64, f32)> =
            texts.iter().enumerate().map(|(i, t)| (i as i64 + 1, hash_embed(t).iter().zip(&q).map(|(a, b)| a * b).sum())).collect();
        exact.sort_by(|a, b| b.1.total_cmp(&a.1));
        assert_eq!(hits.iter().map(|h| h.0).collect::<Vec<_>>(), [exact[0].0, exact[1].0]);
        assert!((hits[0].1 - exact[0].1).abs() < 0.02, "{} vs {}", hits[0].1, exact[0].1);
        // A row written behind the index's back triggers a rebuild.
        store
            .write(|tx| {
                tx.execute("INSERT INTO memory_vec(rowid, embedding) VALUES (9, ?1)", [vec_blob(&q)]).map_err(db_err)?;
                Ok(())
            })
            .unwrap();
        assert_eq!(store.read(|c| index.knn(c, "memory_vec", &q, 1)).unwrap()[0].0, 9);
        index.remove("memory_vec", 9);
        index.put("memory_vec", 4, &q);
        let hits = store.read(|c| index.knn(c, "memory_vec", &q, 1)).unwrap();
        assert_eq!(hits[0].0, 4);
    }
}
