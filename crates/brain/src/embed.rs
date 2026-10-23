//! Text embeddings: fastembed (bge-small-en-v1.5, quantized) loaded lazily on a background
//! thread and unloaded when idle, or the deterministic `hash` embedder for tests and offline use.

use std::path::PathBuf;
use std::sync::{Condvar, LazyLock, Mutex};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use agentsuite_core::{Error, Result};
use agentsuite_store::{db_err, rusqlite};
use fastembed::{EmbeddingModel, TextEmbedding, TextInitOptions};
use rusqlite::params;

use crate::{Brain, util};

pub(crate) const BGE: &str = "bge-small-en-v1.5";
const BGE_DIMS: usize = 384;

/// Dimensions of [`hash_embed`] vectors.
pub const HASH_DIMS: usize = 384;

const RETRY_AFTER: Duration = Duration::from_secs(600);
/// Rows per embed call and per backfill page. Small on purpose: each call holds the embedder
/// lock, and with padding to the longest row a 64-row call took ~1.5 s (searches wait behind
/// it) and grew ONNX's arena to ~0.9 GB; 8 rows took ~150 ms, ~340 MB, and ran faster per row.
const BATCH: usize = 8;

enum Backend {
    Hash,
    Fast(Box<TextEmbedding>),
}

enum State {
    Disabled,
    Loading,
    Ready { model: Backend, last_used: Instant },
    /// Loaded once and dropped when idle; the next embed loads it synchronously.
    Unloaded,
    Failed { msg: String, at: Instant },
}

pub(crate) struct Embedder {
    cache_dir: PathBuf,
    // fastembed needs `&mut` to embed, so the model lives behind the lock.
    state: Mutex<State>,
    /// Signalled when the background load finishes (ready or failed).
    loaded: Condvar,
}

impl Embedder {
    pub fn new(model: &str, cache_dir: PathBuf) -> Result<Self> {
        let state = match model {
            BGE => State::Loading,
            "hash" => State::Ready { model: Backend::Hash, last_used: Instant::now() },
            "none" => State::Disabled,
            other => {
                return Err(Error::invalid(format!("unknown embedding_model '{other}'"))
                    .fix(format!("set embedding_model = \"{BGE}\" (or \"hash\" / \"none\") in config.toml")));
            }
        };
        Ok(Self { cache_dir, state: Mutex::new(state), loaded: Condvar::new() })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Ends a background load and wakes searches waiting for it.
    fn finish_load(&self, st: State) {
        *self.lock() = st;
        self.loaded.notify_all();
    }

    /// Waits up to `max` for a model that is loading from the local cache (~200 ms), so the first
    /// searches after the daemon starts are not keyword-only. A first-run download takes far
    /// longer, so then it does not wait at all.
    pub fn wait_if_loading(&self, max: Duration) {
        // fastembed's (hf-hub's) cache layout for BGESmallENV15Q.
        if !self.cache_dir.join("models--Qdrant--bge-small-en-v1.5-onnx-Q").exists() {
            return;
        }
        let st = self.lock();
        let _ = self.loaded.wait_timeout_while(st, max, |s| matches!(s, State::Loading));
    }

    /// Dimensions when the embedder is usable right after open (`hash`).
    pub fn inline_dims(&self) -> Option<usize> {
        matches!(*self.lock(), State::Ready { .. }).then_some(HASH_DIMS)
    }

    /// True when the ONNX model still has to be loaded by the background thread.
    pub fn needs_load(&self) -> bool {
        matches!(*self.lock(), State::Loading)
    }

    /// `ready`, `loading`, `unloaded`, `failed: ...` or `disabled`.
    pub fn status(&self) -> String {
        match &*self.lock() {
            State::Disabled => "disabled".into(),
            State::Loading => "loading".into(),
            State::Ready { .. } => "ready".into(),
            State::Unloaded => "unloaded".into(),
            State::Failed { msg, .. } => format!("failed: {msg}"),
        }
    }

    /// Why search is keyword-only right now, or `None` when vectors are available.
    pub fn keyword_reason(&self) -> Option<String> {
        match &*self.lock() {
            State::Ready { .. } | State::Unloaded => None,
            State::Disabled => Some("embedding_model = \"none\" in config.toml".into()),
            State::Loading => Some("embedding model still loading".into()),
            State::Failed { msg, .. } => Some(format!("embedding model failed to load: {msg}")),
        }
    }

    /// Embeds `texts`, loading the model first if it was unloaded. `None` while no model is
    /// usable (loading, disabled, failed); callers fall back to keyword mode or backfill later.
    pub fn embed(&self, texts: &[String]) -> Option<Vec<Vec<f32>>> {
        let mut st = self.lock();
        if matches!(*st, State::Unloaded) {
            *st = match load(&self.cache_dir) {
                Ok(m) => State::Ready { model: Backend::Fast(Box::new(m)), last_used: Instant::now() },
                Err(msg) => State::Failed { msg, at: Instant::now() },
            };
        }
        let State::Ready { model, last_used } = &mut *st else { return None };
        *last_used = Instant::now();
        match model {
            Backend::Hash => Some(texts.iter().map(|t| hash_embed(t)).collect()),
            Backend::Fast(m) => match m.embed(texts, Some(BATCH)) {
                Ok(v) => Some(v),
                Err(e) => {
                    tracing::warn!("embedding failed: {e}");
                    None
                }
            },
        }
    }

    pub fn embed_one(&self, text: String) -> Option<Vec<f32>> {
        self.embed(&[text]).and_then(|mut v| v.pop())
    }

    /// Drops the ONNX model after `idle` without use (the hash embedder costs nothing to keep).
    /// Returns true when it was dropped.
    fn unload_if_idle(&self, idle: Duration) -> bool {
        let mut st = self.lock();
        if let State::Ready { model: Backend::Fast(_), last_used } = &*st
            && last_used.elapsed() >= idle
        {
            *st = State::Unloaded;
            tracing::info!("embedding model unloaded after {}s idle", idle.as_secs());
            return true;
        }
        false
    }

    /// True when a failed load is old enough to retry (at most every 10 minutes).
    fn retry_due(&self) -> bool {
        matches!(&*self.lock(), State::Failed { at, .. } if at.elapsed() >= RETRY_AFTER)
    }
}

/// ONNX Runtime allows one environment per process, and once the first is dropped it cannot
/// create another; without this, every reload after an idle unload failed ("`environment`
/// must be specified"). The environment is small; the model sessions are what unloading frees.
static ORT_ENV: LazyLock<std::result::Result<ort::environment::Environment, String>> =
    LazyLock::new(|| ort::init().with_name("agentsuite").build().map_err(|e| e.to_string()));

fn load(cache_dir: &std::path::Path) -> std::result::Result<TextEmbedding, String> {
    let t = Instant::now();
    let opts = TextInitOptions::new(EmbeddingModel::BGESmallENV15Q)
        .with_environment(ORT_ENV.clone()?)
        .with_cache_dir(cache_dir.to_path_buf())
        .with_show_download_progress(false);
    let m = TextEmbedding::try_new(opts).map_err(|e| e.to_string())?;
    tracing::info!("embedding model loaded in {} ms", t.elapsed().as_millis());
    Ok(m)
}

impl Brain {
    /// Loads the ONNX model (background thread), makes sure the vector tables match it, marks
    /// it ready and backfills rows that lack vectors.
    pub(crate) fn load_embedder(&self) {
        match load(&self.0.embed.cache_dir) {
            Ok(m) => match self.0.store.ensure_vectors(BGE, BGE_DIMS) {
                Ok(_) => {
                    // Build the vector index now so the first search does not pay for it, and
                    // before the model counts as ready: once it does, an idle unload may drop
                    // model and index, and a build after that would hold ~40 MB per 100k rows
                    // with no model to use them.
                    self.0.vindex.clear();
                    let warm = self.0.store.read(|c| {
                        self.0.vindex.sync(c, "memory_vec")?;
                        self.0.vindex.sync(c, "entity_vec")
                    });
                    if let Err(e) = warm {
                        tracing::warn!("vector index: {e}");
                    }
                    self.0.embed.finish_load(State::Ready { model: Backend::Fast(Box::new(m)), last_used: Instant::now() });
                    self.0.backfill_due.store(true, Ordering::SeqCst);
                    if let Err(e) = self.backfill() {
                        tracing::warn!("embedding backfill: {e}");
                    }
                }
                Err(e) => self.0.embed.finish_load(State::Failed { msg: e.to_string(), at: Instant::now() }),
            },
            Err(msg) => {
                tracing::warn!("embedding model failed to load: {msg}");
                self.0.embed.finish_load(State::Failed { msg, at: Instant::now() });
            }
        }
    }

    /// Maintenance: retries a failed model load (at most every 10 min), unloads an idle model,
    /// and backfills vectors when due.
    pub(crate) fn embed_maintenance(&self) -> Result<()> {
        if self.0.embed.retry_due() {
            self.load_embedder();
        }
        self.unload_if_idle();
        self.backfill()
    }

    /// Frees the ONNX model and the vector index after `embed_idle_unload_secs` unused.
    pub(crate) fn unload_if_idle(&self) {
        if self.0.embed.unload_if_idle(Duration::from_secs(self.0.cfg.embed_idle_unload_secs)) {
            self.0.vindex.clear();
            release_freed_heap();
        }
    }

    /// Embeds live memories and entities that have no vector, `BATCH` at a time: embedding runs
    /// outside the writer lock, each batch is inserted in one short write.
    pub(crate) fn backfill(&self) -> Result<()> {
        if !self.0.backfill_due.swap(false, Ordering::SeqCst) {
            return Ok(());
        }
        let done: Result<bool> = (|| {
            Ok(self.backfill_table(
                "memory_vec",
                "SELECT id, title, text, tags FROM memories WHERE id > ?1 AND deleted_at IS NULL
                 AND NOT EXISTS (SELECT 1 FROM memory_vec WHERE rowid = memories.id) ORDER BY id LIMIT ?2",
            )? && self.backfill_table(
                "entity_vec",
                "SELECT id, name, summary, NULL FROM entities WHERE id > ?1 AND deleted_at IS NULL
                 AND NOT EXISTS (SELECT 1 FROM entity_vec WHERE rowid = entities.id) ORDER BY id LIMIT ?2",
            )?)
        })();
        if !matches!(done, Ok(true)) {
            self.0.backfill_due.store(true, Ordering::SeqCst);
        }
        done.map(drop)
    }

    /// Returns false when the embedder was not usable (the job stays due).
    fn backfill_table(&self, table: &str, sql: &str) -> Result<bool> {
        let store = &self.0.store;
        if !store.read(|c| util::has_table(c, table))? {
            return Ok(false);
        }
        let mut after = 0i64;
        loop {
            let rows: Vec<(i64, String)> = store.read(|c| {
                let mut st = c.prepare_cached(sql).map_err(db_err)?;
                let rows = st
                    .query_map(params![after, BATCH as i64], |r| {
                        let (a, b): (String, String) = (r.get(1)?, r.get(2)?);
                        let tags: Option<String> = r.get(3)?;
                        let text = match tags {
                            Some(t) => memory_embed_text(&a, &b, &serde_json::from_str::<Vec<String>>(&t).unwrap_or_default()),
                            None => entity_embed_text(&a, &b),
                        };
                        Ok((r.get(0)?, text))
                    })
                    .map_err(db_err)?;
                rows.collect::<std::result::Result<_, _>>().map_err(db_err)
            })?;
            let Some(&(last, _)) = rows.last() else { return Ok(true) };
            let texts: Vec<String> = rows.iter().map(|(_, t)| t.clone()).collect();
            let Some(vecs) = self.0.embed.embed(&texts) else { return Ok(false) };
            store.write(|tx| {
                for ((id, _), v) in rows.iter().zip(&vecs) {
                    self.put_vec(tx, table, *id, v)?;
                }
                Ok(())
            })?;
            after = last;
        }
    }
}

/// Returns the heap that an unload just freed to the OS. glibc and macOS malloc keep freed pages
/// for reuse, so on Linux an unloaded model still held ~110 MB of RSS (Windows' heap gave it back).
fn release_freed_heap() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        unsafe extern "C" {
            fn malloc_trim(pad: usize) -> std::ffi::c_int;
        }
        // SAFETY: glibc's malloc_trim takes no pointers and is thread-safe.
        unsafe { malloc_trim(0) };
    }
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
        }
        // SAFETY: a null zone means every zone, and goal 0 means as much as possible.
        unsafe { malloc_zone_pressure_relief(std::ptr::null_mut(), 0) };
    }
}

/// Deterministic feature-hashing embedder: lowercase alphanumeric word unigrams and bigrams,
/// signed-hashed into [`HASH_DIMS`] dimensions, L2-normalized. Texts without words map to a
/// fixed unit vector so the result is always a valid direction.
pub fn hash_embed(text: &str) -> Vec<f32> {
    let words: Vec<String> = text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_lowercase).collect();
    let mut v = vec![0f32; HASH_DIMS];
    let mut add = |feature: &str| {
        // FNV-1a: stable across platforms and releases, unlike std's hasher.
        let h = feature.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3));
        v[(h % HASH_DIMS as u64) as usize] += if h >> 63 == 0 { 1.0 } else { -1.0 };
    };
    for w in &words {
        add(w);
    }
    for pair in words.windows(2) {
        add(&format!("{} {}", pair[0], pair[1]));
    }
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm == 0.0 {
        v[0] = 1.0;
    } else {
        v.iter_mut().for_each(|x| *x /= norm);
    }
    v
}

/// The text embedded for a memory (the perf bench uses it to bulk-load identical vectors).
pub fn memory_embed_text(title: &str, text: &str, tags: &[String]) -> String {
    format!("{title}\n{text}\n{}", tags.join(" "))
}

/// The text embedded for an entity.
pub fn entity_embed_text(name: &str, summary: &str) -> String {
    format!("{name}\n{summary}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_embed_is_deterministic_and_normalized() {
        let a = hash_embed("The project builds with Cargo");
        assert_eq!(a, hash_embed("the project BUILDS with cargo!"));
        let norm: f32 = a.iter().map(|x| x * x).sum();
        assert!((norm - 1.0).abs() < 1e-5);
        let b = hash_embed("Completely unrelated sentence about gardening");
        let cos: f32 = a.iter().zip(&b).map(|(x, y)| x * y).sum();
        assert!(cos < 0.5, "{cos}");
        assert_eq!(hash_embed("!!!")[0], 1.0);
    }
}
