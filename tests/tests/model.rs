//! The real embedding model. Ignored by default because it downloads bge-small-en-v1.5
//! (~35 MB) unless the bench already cached it:
//! `cargo test -p agentsuite-tests --test model -- --ignored`.

use std::time::{Duration, Instant};

use agentsuite_brain::{Brain, Config, Ctx, Reply};
use agentsuite_core::paths;
use agentsuite_tests::copy_dir;
use serde_json::{Value, json};
use tempfile::TempDir;

/// A brain in a temp home with the model loaded and a session open.
fn ready(config: Config) -> (TempDir, Brain, Ctx) {
    let home = tempfile::tempdir().unwrap();
    let exe = std::env::current_exe().unwrap();
    let cached = exe.ancestors().nth(3).unwrap().join("agentsuite-bench").join("models");
    if cached.is_dir() {
        copy_dir(&cached, &paths::models(home.path()));
    }
    let b = Brain::open(home.path(), config).unwrap();
    b.start_background();
    let until = Instant::now() + Duration::from_secs(120);
    while b.status()["embedder"] == "loading" {
        assert!(Instant::now() < until, "model still loading after 120 s");
        std::thread::sleep(Duration::from_millis(100));
    }
    let mut ctx = Ctx::new(None);
    b.call(&mut ctx, "session_start", json!({"agent_name": "model-test", "model": "m"})).unwrap();
    (home, b, ctx)
}

fn json(b: &Brain, ctx: &mut Ctx, tool: &str, args: Value) -> Value {
    let Reply::Json(v) = b.call(ctx, tool, args).unwrap() else { panic!("{tool}: not JSON") };
    v
}

/// After an idle unload the next search loads the model again in the same process. ONNX
/// Runtime allows one environment per process and cannot create another once the first is
/// dropped, so this reload used to fail and leave search in keyword mode until a restart.
#[test]
#[ignore = "downloads bge-small-en-v1.5 unless <target>/agentsuite-bench/models has it"]
fn model_reloads_after_idle_unload() {
    let (_home, b, mut ctx) = ready(Config { embed_idle_unload_secs: 0, ..Config::default() });
    json(&b, &mut ctx, "brain_remember", json!({"text": "The billing service deploys to Fly.io every Tuesday"}));

    b.run_maintenance().unwrap(); // idle limit 0: unloads the model
    assert_eq!(b.status()["embedder"], "unloaded");
    let found = json(&b, &mut ctx, "brain_search", json!({"query": "when do we ship billing"}));
    assert_eq!(found["mode"], "hybrid", "reload failed: {}", b.status());
    assert_eq!(found["results"][0]["id"], "m1", "{found}");
}

/// Different facts that bge-small scores at 0.93, as high as real paraphrases, used to be merged
/// silently: the first fact vanished from search and the writer only saw `merged`. They must
/// stay separate memories, and the reply must point at the similar one so the model can decide.
#[test]
#[ignore = "downloads bge-small-en-v1.5 unless <target>/agentsuite-bench/models has it"]
fn distinct_facts_are_not_merged() {
    let (_home, b, mut ctx) = ready(Config::default());
    for (first, second) in [
        ("The staging database is reset every Sunday at 02:00 UTC.", "The production database is reset every Sunday at 02:00 UTC."),
        ("Alice prefers tabs for indentation.", "Bob prefers tabs for indentation."),
    ] {
        let old = json(&b, &mut ctx, "brain_remember", json!({"text": first}));
        let new = json(&b, &mut ctx, "brain_remember", json!({"text": second}));
        assert_eq!(new["action"], "created", "{second:?} replaced {first:?}: {new}");
        assert!(new.to_string().contains(&format!("\"{}\"", old["id"].as_str().unwrap())), "reply does not name the similar {}: {new}", old["id"]);
        let kept = json(&b, &mut ctx, "brain_get", json!({"id": old["id"]}));
        assert!(kept.to_string().contains(first), "{first:?} is gone: {kept}");
    }
}
