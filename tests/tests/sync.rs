//! Moving the brain between devices: `agentsuited export`/`import`, `sync` through a local bare
//! git repo with two temp homes as two devices, `stop`, and one daemon per home.

use std::ffi::OsString;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use agentsuite_core::paths;
use agentsuite_store::{Store, db_err};
use agentsuite_tests::{DaemonGuard, agentsuited, bins, copy_dir, ok, ok_json, temp_home};
use serde_json::{Value, json};
use tempfile::TempDir;

const TABLES: [&str; 10] = ["agents", "permissions", "entities", "sessions", "memories", "memory_versions", "links", "tasks", "events", "meta"];

/// Runs `agentsuited ARGS` for `home` with `env`; returns whether it succeeded and its output.
fn run(home: &Path, args: &[&str], env: &[(&str, OsString)]) -> (bool, String) {
    let out = agentsuited(home, args).envs(env.iter().map(|(k, v)| (k, v))).output().expect("run agentsuited");
    (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

fn manifest(dir: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(dir.join("brain/manifest.json")).unwrap()).unwrap()
}

fn snapshots(home: &Path, prefix: &str) -> usize {
    let dir = std::fs::read_dir(paths::snapshots(home)).map(|d| d.flatten().collect::<Vec<_>>()).unwrap_or_default();
    dir.iter().filter(|e| e.file_name().to_string_lossy().starts_with(prefix)).count()
}

/// A bare repo as the data remote, and git kept away from this machine's settings except
/// `core.autocrlf = true` (Git for Windows' default), which must not break exports. No git
/// identity, on purpose: sync commits without one. `None` (test skipped) without git.
struct Remote {
    _dir: TempDir,
    url: String,
    env: Vec<(&'static str, OsString)>,
}

fn remote() -> Option<Remote> {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("skipped: git is not on PATH");
        return None;
    }
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("gitconfig");
    std::fs::write(&cfg, "[core]\n\tautocrlf = true\n[init]\n\tdefaultBranch = main\n").unwrap();
    let env = vec![("GIT_CONFIG_GLOBAL", cfg.into_os_string()), ("GIT_CONFIG_NOSYSTEM", "1".into()), ("GIT_TERMINAL_PROMPT", "0".into())];
    let bare = dir.path().join("AgentSuite-brain.git");
    let made = Command::new("git").args(["init", "-q", "--bare"]).arg(&bare).envs(env.iter().map(|(k, v)| (k, v))).status().unwrap();
    assert!(made.success());
    Some(Remote { url: bare.to_str().unwrap().to_string(), _dir: dir, env })
}

/// Waits until every live memory in `db` has a vector (the daemon's backfill).
fn wait_embedded(db: &Path) {
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        let store = Store::open(db).unwrap();
        let (live, vectors): (i64, i64) = store
            .read(|c| {
                c.query_row(
                    "SELECT (SELECT count(*) FROM memories WHERE deleted_at IS NULL), (SELECT count(*) FROM memory_vec)",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .map_err(db_err)
            })
            .unwrap_or((1, 0));
        if live > 0 && live == vectors {
            return;
        }
        assert!(Instant::now() < until, "{vectors} of {live} memories embedded");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn sync_moves_the_brain_between_two_devices() {
    let Some(remote) = remote() else { return };
    let (repo, git) = (remote.url.as_str(), remote.env.as_slice());
    let daemon = &bins(false).daemon;

    // Device A remembers and pushes, its daemon running.
    let a_home = temp_home("hash");
    let a = DaemonGuard::start_in(daemon, a_home.path());
    let ca = a.http_client("device-a").await;
    ok(&ca, "session_start", json!({"agent_name": "device-a", "model": "m"})).await;
    let saved = ok_json(&ca, "brain_remember", json!({"text": "The staging database is backed up nightly at 02:00 to the cold bucket"})).await;
    let id = saved["id"].as_str().unwrap().to_string();
    ok(&ca, "session_end", json!({"summary": "noted the backups"})).await;
    let (pushed, out) = run(a_home.path(), &["sync", "--repo", repo], git);
    assert!(pushed && out.contains("pushed this brain (1 memories"), "{out}");
    let cfg = std::fs::read_to_string(paths::config(a_home.path())).unwrap();
    assert!(cfg.contains("[sync]") && cfg.contains("AgentSuite-brain.git"), "the repo is remembered:\n{cfg}");

    // Device B, fresh, imports it; its daemon re-embeds and finds A's memory under A's id.
    let b_home = temp_home("hash");
    let (imported, out) = run(b_home.path(), &["sync", "--repo", repo], git);
    assert!(imported && out.contains("imported 1 memories"), "{out}");
    let mut b = DaemonGuard::start_in(daemon, b_home.path());
    wait_embedded(&b.db());
    let cb = b.http_client("device-b").await;
    ok(&cb, "session_start", json!({"agent_name": "device-b", "model": "m"})).await;
    let found = ok_json(&cb, "brain_search", json!({"query": "when is staging backed up?"})).await;
    assert_eq!(found["results"][0]["id"], id.as_str(), "{found}");
    assert_eq!(found["mode"], "hybrid");

    // Both change: A pushes first, then B is refused until it says which side wins.
    ok(&ca, "session_start", json!({"agent_name": "device-a", "model": "m"})).await;
    ok(&ca, "brain_remember", json!({"text": "Release trains leave every second Thursday"})).await;
    ok(&ca, "session_end", json!({"summary": "noted the release trains"})).await;
    ok(&cb, "brain_remember", json!({"text": "Device B prefers tabs over spaces"})).await;
    let (pushed, out) = run(a_home.path(), &["sync"], git);
    assert!(pushed && out.contains("pushed this brain (2 memories"), "{out}");
    let (synced, out) = run(b_home.path(), &["sync"], git);
    assert!(!synced && out.contains("both changed") && out.contains("--prefer"), "{out}");

    // Importing needs B's daemon stopped; --prefer remote then replaces B after a snapshot.
    let (synced, out) = run(b_home.path(), &["sync", "--prefer", "remote"], git);
    assert!(!synced && out.contains("agentsuited stop, then agentsuited sync"), "{out}");
    cb.cancel().await.unwrap();
    let (stopped, out) = run(b_home.path(), &["stop"], &[]);
    assert!(stopped, "{out}");
    assert!(b.wait_exit(Duration::from_secs(10)).is_some_and(|s| s.success()));
    let (synced, out) = run(b_home.path(), &["sync", "--prefer", "remote"], git);
    assert!(synced && out.contains("imported 2 memories"), "{out}");
    assert_eq!(snapshots(b_home.path(), "pre-import-"), 1, "B's own brain was snapshotted first");
    let (synced, out) = run(b_home.path(), &["sync"], git);
    assert!(synced && out.contains("up to date"), "{out}");

    let log = Command::new("git").args(["--git-dir", repo, "log", "--format=%s"]).envs(git.iter().map(|(k, v)| (k, v))).output().unwrap();
    let log = String::from_utf8_lossy(&log.stdout);
    assert_eq!(log.lines().filter(|l| l.starts_with("sync: ")).count(), 2, "{log}");
    ca.cancel().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn export_is_deterministic_and_import_checks_what_it_replaces() {
    let home = temp_home("hash");
    let mut d = DaemonGuard::start_in(&bins(false).daemon, home.path());
    let c = d.http_client("exporter").await;
    ok(&c, "session_start", json!({"agent_name": "exporter", "model": "m"})).await;
    let saved = ok_json(&c, "brain_remember", json!({"text": "Ünïcode survives: “quotes”, a\ttab and \"escapes\"", "tags": ["export"]})).await;
    ok(&c, "brain_link", json!({"entities": [{"name": "AgentSuite", "kind": "project", "summary": "the shared brain"}]})).await;
    ok(&c, "session_end", json!({"summary": "seeded", "next": ["Check the export"]})).await;
    c.cancel().await.unwrap();

    // Twice while the daemon runs: the same table files, byte for byte.
    let out = tempfile::tempdir().unwrap();
    let dir = |name: &str| -> PathBuf { out.path().join(name) };
    for name in ["one", "two"] {
        let (exported, text) = run(home.path(), &["export", dir(name).to_str().unwrap()], &[]);
        assert!(exported && text.contains("exported 1 memories, 1 entities"), "{text}");
    }
    let file = |name: &str, table: &str| std::fs::read(dir(name).join(format!("brain/{table}.jsonl"))).unwrap();
    for table in TABLES {
        assert_eq!(file("one", table), file("two", table), "{table}.jsonl differs between two exports");
    }
    assert_eq!(manifest(&dir("one"))["content_hash"], manifest(&dir("two"))["content_hash"]);
    let memories = String::from_utf8(file("one", "memories")).unwrap();
    assert!(memories.starts_with("{\"id\":1,\"kind\":\"fact\",") && memories.contains("“quotes”"), "{memories}");
    assert!(!String::from_utf8(file("one", "meta")).unwrap().contains("embed_model"));
    assert!(String::from_utf8(file("one", "tasks")).unwrap().contains(r#""title":"Check the export""#), "tasks travel");

    // Import needs the daemon stopped.
    let one = dir("one");
    let one = one.to_str().unwrap();
    let (imported, text) = run(home.path(), &["import", one], &[]);
    assert!(!imported && text.contains("agentsuited stop, then agentsuited import"), "{text}");
    let (stopped, text) = run(home.path(), &["stop"], &[]);
    assert!(stopped, "{text}");
    assert!(d.wait_exit(Duration::from_secs(10)).is_some());

    // A brain with memories is replaced only with --yes, and only after a snapshot.
    let (imported, text) = run(home.path(), &["import", one], &[]);
    assert!(!imported && text.contains("has 1 memories and 1 entities") && text.contains("--yes"), "{text}");
    let (imported, text) = run(home.path(), &["import", one, "--yes"], &[]);
    assert!(imported && text.contains("imported 1 memories"), "{text}");
    assert_eq!(snapshots(home.path(), "pre-import-"), 1);
    let (exported, text) = run(home.path(), &["export", dir("three").to_str().unwrap()], &[]);
    assert!(exported, "{text}");
    for table in TABLES {
        assert_eq!(file("one", table), file("three", table), "{table}.jsonl changed in the round trip");
    }

    // The imported brain serves, ids intact, and gets its vectors back.
    let d = DaemonGuard::start_in(&bins(false).daemon, home.path());
    wait_embedded(&d.db());
    let c = d.http_client("reader").await;
    ok(&c, "session_start", json!({"agent_name": "reader", "model": "m"})).await;
    let got = ok_json(&c, "brain_get", json!({"id": saved["id"]})).await;
    assert!(got.to_string().contains("Ünïcode survives"), "{got}");
    c.cancel().await.unwrap();
    drop(d);

    // Tampered exports are refused before anything is replaced.
    let fresh = temp_home("hash");
    let bad_hash = dir("bad-hash");
    copy_dir(&dir("one"), &bad_hash);
    let mut m = manifest(&bad_hash);
    m["content_hash"] = "0".repeat(64).into();
    std::fs::write(bad_hash.join("brain/manifest.json"), m.to_string()).unwrap();
    let (imported, text) = run(fresh.path(), &["import", bad_hash.to_str().unwrap()], &[]);
    assert!(!imported && text.contains("does not match its manifest"), "{text}");
    let edited = dir("edited");
    copy_dir(&dir("one"), &edited);
    std::fs::write(edited.join("brain/memories.jsonl"), memories.replace("survives", "was edited")).unwrap();
    let (imported, text) = run(fresh.path(), &["import", edited.to_str().unwrap()], &[]);
    assert!(!imported && text.contains("does not match its manifest") && text.contains("fix:"), "{text}");
    assert!(!paths::db(fresh.path()).exists());
}

#[test]
fn stop_releases_the_lock_and_a_home_has_one_daemon() {
    let home = temp_home("hash");
    let mut d = DaemonGuard::start_in(&bins(false).daemon, home.path());
    // Same port too, so a broken lock shows as the port probe's message instead of a hang.
    let (exited, text) = run(home.path(), &["--bind", &d.addr], &[]);
    assert!(exited && text.contains(&format!("agentsuited is already running for this home ({})", d.addr)), "{text}");
    let lock = File::options().write(true).open(paths::lock(home.path())).unwrap();
    assert!(lock.try_lock().is_err(), "the daemon holds daemon.lock");

    let (stopped, text) = run(home.path(), &["stop"], &[]);
    assert!(stopped && text.contains(&format!("agentsuited stopped ({})", d.addr)), "{text}");
    assert!(d.wait_exit(Duration::from_secs(10)).is_some_and(|s| s.success()), "the daemon exits cleanly");
    lock.try_lock().expect("stop returns once the lock is free");
    drop(lock);
    assert!(!paths::daemon_addr(home.path()).exists());
    let (stopped, text) = run(home.path(), &["stop"], &[]);
    assert!(stopped && text.contains("not running"), "{text}");
}
