//! Versions of one plugin: a newer version supersedes an older one still waiting (its approval
//! leaves the human's queue), so older code never comes back; a waiting version survives
//! pruning; a new source sent while a build runs is refused, not silently dropped. Rust plugins;
//! skips without Rust.

mod common;

use std::time::{Duration, Instant};

use agentsuite_brain::{Ctx, Reply};
use common::{missing, plugin, setup};
use serde_json::{Value, json};

fn none() -> Value {
    json!({"capabilities": []})
}

fn approve(t: &common::T, v: &Value) -> Value {
    t.brain.human_decide_approval(v["approval"].as_str().unwrap_or_else(|| panic!("no approval: {v}")), true, None).unwrap()
}

#[test]
fn approving_a_stale_version_never_puts_older_code_back() {
    if let Some(why) = missing("rust") {
        return eprintln!("{why}");
    }
    let mut t = setup();
    let v1 = t.create("wc", "rust", &plugin("wc", &[], r#"Ok("A".into())"#), none()).unwrap();
    let v2 = t.create("wc", "rust", &plugin("wc", &[], r#"Ok("B".into())"#), none()).unwrap();
    assert_eq!((v1["state"].as_str(), v2["state"].as_str()), (Some("pending"), Some("pending")), "{v1} {v2}");
    // v2 took v1's approval out of the human's queue, saying why.
    let a1: i64 = v1["approval"].as_str().unwrap()[1..].parse().unwrap();
    let (status, note) = t.brain.approval_status(a1).unwrap().unwrap();
    assert_eq!(status, "expired");
    assert!(note.as_deref().unwrap_or_default().contains("superseded by v2"), "{note:?}");
    assert!(t.brain.human_decide_approval(&format!("a{a1}"), true, None).unwrap_err().to_string().contains("already expired"));
    assert_eq!(approve(&t, &v2)["plugin"]["state"], "active");
    let row = t.json("plugins_list", json!({"name": "wc"}))["plugins"][0].clone();
    assert_eq!((row["state"].as_str(), row["version"].as_u64()), (Some("active"), Some(2)), "{row}");
    assert_eq!(t.plugin("plugin_wc", json!({})).unwrap(), "B");
}

#[test]
fn a_waiting_version_outlives_pruning() {
    if let Some(why) = missing("rust") {
        return eprintln!("{why}");
    }
    let mut t = setup();
    let v1 = t.create("keep-me", "rust", &plugin("keep-me", &[], r#"Ok("1".into())"#), none()).unwrap();
    let v2 = t.create("keep-me", "rust", &plugin("keep-me", &[], r#"Ok("2".into())"#), none()).unwrap();
    // Five failed builds: v1 (superseded) falls out of the newest five, v2 (pending) stays.
    for i in 3..=7 {
        let e = t.create("keep-me", "rust", &plugin("keep-me", &[], &format!("this is not rust {i}")), none()).unwrap_err();
        assert!(e.contains("cargo build failed"), "{e}");
    }
    assert_eq!(approve(&t, &v2)["plugin"]["state"], "active");
    assert_eq!(t.plugin("plugin_keep_me", json!({})).unwrap(), "2");
    // v1's approval left the queue when v2 superseded it, so its pruned files are never asked for.
    let e = t.brain.human_decide_approval(v1["approval"].as_str().unwrap(), true, None).unwrap_err().to_string();
    assert!(e.contains("already expired"), "{e}");
}

#[test]
fn a_new_source_while_building_is_refused_and_the_same_one_waits() {
    if let Some(why) = missing("rust") {
        return eprintln!("{why}");
    }
    let mut t = setup();
    let first = plugin("busy", &[], r#"Ok("C".into())"#);
    let args = |source: &str| json!({"name": "busy", "language": "rust", "source": source, "manifest": none()});
    // A first build in a fresh home compiles the plugin's dependencies: seconds at least.
    let brain = t.brain.clone();
    let a = args(&first);
    let other = std::thread::spawn(move || {
        let mut ctx = Ctx::new(Some("plugin-tests/2".into()));
        brain.call(&mut ctx, "session_start", json!({"agent_name": "tester", "model": "test", "project": "demo"})).unwrap();
        brain.call(&mut ctx, "plugins_create", a).map(|r| r.render()).map_err(|e| e.to_string())
    });
    let deadline = Instant::now() + Duration::from_secs(60);
    while t.json("plugins_list", json!({}))["plugins"][0]["state"] != "building" {
        assert!(Instant::now() < deadline, "v1 never showed as building");
        std::thread::sleep(Duration::from_millis(50));
    }
    let e = t.call("plugins_create", args(&plugin("busy", &[], r#"Ok("D".into())"#))).unwrap_err().to_string();
    assert!(e.contains("v1 is still building") && e.contains("not stored"), "{e}");
    // The same source waits on that build instead of starting another.
    let Reply::Json(same) = t.call("plugins_create", args(&first)).unwrap() else { panic!("not json") };
    assert_eq!((same["version"].as_u64(), same["unchanged"].as_bool()), (Some(1), Some(true)), "{same}");
    other.join().unwrap().unwrap();
    // Under load the build outlasts both 20 s waits; let it end before its home is deleted.
    while t.json("plugins_list", json!({"name": "busy", "wait_secs": 20}))["plugins"][0]["state"] == "building" {}
}

#[test]
fn plugins_list_wait_secs_is_checked_and_waits_only_for_a_build() {
    let mut t = setup();
    for (args, why) in [(json!({"name": "wc", "wait_secs": 21}), "over 20"), (json!({"wait_secs": 5}), "pass its name")] {
        let e = t.call("plugins_list", args).unwrap_err().to_string();
        assert!(e.contains(why) && e.contains(r#""wait_secs":20"#), "{e}");
    }
    let asked = Instant::now();
    let e = t.call("plugins_list", json!({"name": "nothing-here", "wait_secs": 20})).unwrap_err().to_string();
    assert!(e.contains("no plugin named") && asked.elapsed() < Duration::from_secs(2), "{e} after {:?}", asked.elapsed());
}
