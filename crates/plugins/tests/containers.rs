//! The container build path of plugins_create: a plugin built in Docker or Podman, not with a
//! local toolchain. Skips (printing why) when no engine answers, unless
//! AGENTSUITE_REQUIRE_CONTAINERS is set (CI's Linux job), where a missing engine is a failure.
//! The image is built once per language on the first run (minutes), then cached by the engine.

mod common;

use std::path::PathBuf;
use std::sync::Arc;

use agentsuite_brain::{Brain, Config as BrainConfig, Ctx, Reply, ScopeChange};
use agentsuite_plugins::{Config, Plugins};
use serde_json::json;

fn require() -> bool {
    std::env::var_os("AGENTSUITE_REQUIRE_CONTAINERS").is_some()
}

/// A brain with the plugin host forced to the container build mode.
fn setup_container() -> (tempfile::TempDir, Brain, Arc<Plugins>, Ctx) {
    let home = tempfile::tempdir().unwrap();
    let brain = Brain::open(home.path(), BrainConfig { embedding_model: "hash".into(), writes_per_minute: 1000, ..Default::default() }).unwrap();
    let plugins = Plugins::start(&brain, home.path(), &Config { build: "container".into(), toolchains: String::new() }).unwrap();
    let mut ctx = Ctx::new(Some("plugin-containers/1".into()));
    brain.call(&mut ctx, "session_start", json!({"agent_name": "tester", "model": "test", "project": "demo"})).unwrap();
    brain.human_set_scopes("tester", ScopeChange { grant: Some(vec!["plugins:create".into()]), revoke: None }).unwrap();
    (home, brain, plugins, ctx)
}

#[test]
fn a_plugin_builds_in_a_container_and_runs() {
    if agentsuite_plugins_container_engine().is_none() {
        let msg = "no container engine answers (docker or podman)";
        assert!(!require(), "AGENTSUITE_REQUIRE_CONTAINERS is set but {msg}");
        return eprintln!("skipped: {msg}");
    }
    let (home, brain, _plugins, mut ctx) = setup_container();
    let _keep = home;
    // A Python plugin (no local toolchain needed; the image carries componentize-py).
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../plugins/examples/summarize-folder");
    let source = std::fs::read_to_string(base.join("app.py")).unwrap();
    let create = brain
        .call(&mut ctx, "plugins_create", json!({"name": "in-a-box", "language": "python", "source": source, "manifest": {"capabilities": ["files-read"]}}))
        .unwrap_or_else(|e| panic!("plugins_create: {e}"));
    let Reply::Json(mut v) = create else { panic!("not json") };
    // A first container build (pulling the image, fetching nothing for Python) can take minutes.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1800);
    while v["state"] == "building" {
        assert!(std::time::Instant::now() < deadline, "the container build did not finish");
        std::thread::sleep(std::time::Duration::from_secs(2));
        let Reply::Json(row) = brain.call(&mut ctx, "plugins_list", json!({"name": "in-a-box"})).unwrap() else { panic!() };
        v = row["plugins"][0].get("latest").cloned().unwrap_or_else(|| row["plugins"][0].clone());
    }
    assert_eq!(v["state"], "pending", "built with a container, waiting for approval: {v}");
    let decided = brain.human_decide_approval(v["approval"].as_str().unwrap(), true, None).unwrap();
    assert_eq!(decided["plugin"]["state"], "active", "{decided}");
    // It runs (empty workspace: zero files).
    let out = brain.call(&mut ctx, "plugin_summarize_folder", json!({})).unwrap().render();
    let inner: serde_json::Value = serde_json::from_str(common::unwrap(&out).as_str()).unwrap();
    assert_eq!(inner["files"], 0, "{inner}");
}

// The crate's engine probe is private; re-detect the same way (docker/podman `version`).
fn agentsuite_plugins_container_engine() -> Option<()> {
    for cli in ["docker", "podman"] {
        let ok = std::process::Command::new(cli)
            .args(["version", "--format", "{{.Server.Version}}"])
            .output()
            .map(|o| o.status.success() && !o.stdout.is_empty())
            .unwrap_or(false);
        if ok {
            return Some(());
        }
    }
    None
}
