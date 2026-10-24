//! Search latency at 100k memories. Slow to seed, so ignored by default:
//! `cargo test -p agentsuite-brain --release --test perf -- --ignored --nocapture`

use std::time::{Duration, Instant};

use agentsuite_brain::{Brain, Config, Ctx, hash_embed, memory_embed_text};
use agentsuite_store::{db_err, rusqlite, vec_blob};
use serde_json::json;

const N: usize = 100_000;

/// Deterministic pseudo-random words (no rand dependency): a 4000-word vocabulary with a
/// skewed distribution, so some words are common and most are rare, as in real notes.
struct Words(u64);

impl Words {
    fn next(&mut self) -> String {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let r = (self.0 >> 33) as f64 / (1u64 << 31) as f64;
        format!("w{}", (r * r * 4000.0) as u32)
    }

    fn sentence(&mut self, n: usize) -> String {
        (0..n).map(|_| self.next()).collect::<Vec<_>>().join(" ")
    }
}

#[test]
#[ignore]
fn search_p50_under_50ms_at_100k() {
    let dir = tempfile::tempdir().unwrap();
    let b = Brain::open(dir.path(), Config { embedding_model: "hash".into(), ..Config::default() }).unwrap();
    let mut w = Words(7);
    let t = Instant::now();
    let ts = agentsuite_core::now();
    b.store()
        .write(|tx| {
            let mut m = tx
                .prepare("INSERT INTO memories(kind, title, text, tags, importance, created_by, created_at, updated_by, updated_at) VALUES ('fact', ?1, ?2, ?5, ?3, 'bench', ?4, 'bench', ?4)")
                .map_err(db_err)?;
            let mut v = tx.prepare("INSERT INTO memory_vec(rowid, embedding) VALUES (?1, ?2)").map_err(db_err)?;
            for i in 0..N {
                let title = w.sentence(6);
                let text = w.sentence(40);
                let tags = if i % 100 == 0 { r#"["bench","rare"]"# } else { r#"["bench"]"# };
                m.execute(rusqlite::params![title, text, (i % 5 + 1) as i64, ts, tags]).map_err(db_err)?;
                let id = tx.last_insert_rowid();
                v.execute(rusqlite::params![id, vec_blob(&hash_embed(&memory_embed_text(&title, &text, &["bench".into()])))]).map_err(db_err)?;
            }
            Ok(())
        })
        .unwrap();
    eprintln!("seeded {N} memories in {:?}", t.elapsed());
    let mut ctx = Ctx::new(None);
    b.call(&mut ctx, "session_start", json!({"agent_name": "bench", "model": "m"})).unwrap();
    let t = Instant::now();
    b.call(&mut ctx, "brain_search", json!({"query": "warm up"})).unwrap();
    eprintln!("first search (builds the vector index): {:?}", t.elapsed());
    let mut run = |label: &str, extra: serde_json::Value| {
        let mut times: Vec<Duration> = Vec::new();
        for i in 0..60 {
            let mut args = json!({"query": w.sentence(2 + i % 5)});
            args.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            let t = Instant::now();
            let r = b.call(&mut ctx, "brain_search", args).unwrap();
            times.push(t.elapsed());
            assert!(r.render().contains("\"mode\":\"hybrid\""));
        }
        times.sort();
        let (p50, p95) = (times[times.len() / 2], times[times.len() * 95 / 100]);
        eprintln!("brain_search {label} at {N}: p50 {p50:?}, p95 {p95:?}");
        p50
    };
    let plain = run("plain", json!({}));
    run("kinds filter", json!({"kinds": ["fact"]}));
    let filtered = run("kinds+tags filter", json!({"kinds": ["fact"], "tags": ["bench"]}));
    let selective = run("1% tag filter", json!({"tags": ["rare"]}));
    if cfg!(not(debug_assertions)) {
        assert!(plain < Duration::from_millis(50), "p50 {plain:?}");
        assert!(filtered < Duration::from_millis(50), "filtered p50 {filtered:?}");
        assert!(selective < Duration::from_millis(150), "selective p50 {selective:?}");
    }
}

/// The brain map's one response at its cap: 50k entities and 50k links (plus 50k memories for
/// the memory counts and `memories=true`), timed with serialization as the daemon sends it.
/// `cargo test -p agentsuite-brain --release --test perf graph -- --ignored --nocapture`
#[test]
#[ignore]
fn graph_at_50k_entities_and_links() {
    const E: i64 = 50_000;
    let dir = tempfile::tempdir().unwrap();
    let b = Brain::open(dir.path(), Config { embedding_model: "none".into(), ..Config::default() }).unwrap();
    let mut w = Words(11);
    let ts = agentsuite_core::now();
    b.store()
        .write(|tx| {
            let mut e = tx
                .prepare("INSERT INTO entities(kind, name, importance, created_by, created_at, updated_by, updated_at) VALUES (?1, ?2, ?3, 'bench', ?4, 'bench', ?4)")
                .map_err(db_err)?;
            for i in 0..E {
                let kind = ["project", "person", "topic", "tool", "file"][(i % 5) as usize];
                e.execute(rusqlite::params![kind, format!("{} {i}", w.sentence(2)), i % 5 + 1, ts]).map_err(db_err)?;
            }
            let mut l = tx.prepare("INSERT OR IGNORE INTO links(src, dst, rel, created_by, created_at, updated_at) VALUES (?1, ?2, 'relates_to', 'bench', ?3, ?3)").map_err(db_err)?;
            let mut m = tx
                .prepare("INSERT INTO memories(kind, title, text, entity_id, created_by, created_at, updated_by, updated_at) VALUES ('fact', ?1, ?1, ?2, 'bench', ?3, 'bench', ?3)")
                .map_err(db_err)?;
            for i in 0..E {
                let (a, z) = (i % E + 1, (i * 7919 + 13) % E + 1);
                l.execute(rusqlite::params![format!("e{a}"), format!("e{z}"), ts]).map_err(db_err)?;
                m.execute(rusqlite::params![w.sentence(6), (i * 31) % E + 1, ts]).map_err(db_err)?;
            }
            Ok(())
        })
        .unwrap();
    let time = |q: serde_json::Value| {
        let mut best = Duration::MAX;
        let mut shape = (0, 0, 0);
        for _ in 0..3 {
            let t = Instant::now();
            let json = b.graph_json(serde_json::from_value(q.clone()).unwrap()).unwrap();
            best = best.min(t.elapsed());
            let (bytes, g): (usize, serde_json::Value) = (json.len(), serde_json::from_str(&json).unwrap());
            shape = (g["nodes"].as_array().unwrap().len(), g["edges"].as_array().unwrap().len(), bytes);
        }
        eprintln!("graph {q}: {best:?} for {} nodes, {} edges, {} KB", shape.0, shape.1, shape.2 / 1024);
        (best, shape)
    };
    let (default, (n, _, _)) = time(json!({}));
    assert_eq!(n, 5000);
    let (full, (n, edges, _)) = time(json!({"limit": 50000}));
    assert!(n == 50_000 && edges > 40_000, "{n} nodes, {edges} edges");
    let (mixed, _) = time(json!({"limit": 50000, "memories": true, "kinds": "project,person"}));
    if cfg!(not(debug_assertions)) {
        // Measured: ~95 ms, ~140 ms, ~135 ms (scanning 50k rows dominates; a few hundred
        // entities take a few ms).
        assert!(default < Duration::from_millis(250), "5k default {default:?}");
        assert!(full < Duration::from_millis(400), "50k {full:?}");
        assert!(mixed < Duration::from_millis(400), "50k mixed {mixed:?}");
    }
}

