//! The real embedding model. Ignored by default because it downloads bge-small-en-v1.5
//! (~35 MB) unless the bench already cached it:
//! `cargo test -p agentsuite-tests --test model -- --ignored`.

use std::time::{Duration, Instant};

use agentsuite_brain::{Brain, Config, Ctx, Reply};
use agentsuite_core::paths;
use agentsuite_tests::copy_dir;
use serde_json::json;

/// After an idle unload the next search loads the model again in the same process. ONNX
/// Runtime allows one environment per process and cannot create another once the first is
/// dropped, so this reload used to fail and leave search in keyword mode until a restart.
#[test]
#[ignore = "downloads bge-small-en-v1.5 unless <target>/agentsuite-bench/models has it"]
fn model_reloads_after_idle_unload() {
    let home = tempfile::tempdir().unwrap();
    let exe = std::env::current_exe().unwrap();
    let cached = exe.ancestors().nth(3).unwrap().join("agentsuite-bench").join("models");
    if cached.is_dir() {
        copy_dir(&cached, &paths::models(home.path()));
    }
    let b = Brain::open(home.path(), Config { embed_idle_unload_secs: 0, ..Config::default() }).unwrap();
    b.start_background();
    let until = Instant::now() + Duration::from_secs(120);
    while b.status()["embedder"] == "loading" {
        assert!(Instant::now() < until, "model still loading after 120 s");
        std::thread::sleep(Duration::from_millis(100));
    }
    let mut ctx = Ctx::new(None);
    b.call(&mut ctx, "session_start", json!({"agent_name": "reload-test", "model": "m"})).unwrap();
    b.call(&mut ctx, "brain_remember", json!({"text": "The billing service deploys to Fly.io every Tuesday"})).unwrap();

    b.run_maintenance().unwrap(); // idle limit 0: unloads the model
    assert_eq!(b.status()["embedder"], "unloaded");
    let Reply::Json(found) = b.call(&mut ctx, "brain_search", json!({"query": "when do we ship billing"})).unwrap() else { panic!("not JSON") };
    assert_eq!(found["mode"], "hybrid", "reload failed: {}", b.status());
    assert_eq!(found["results"][0]["id"], "m1", "{found}");
}
