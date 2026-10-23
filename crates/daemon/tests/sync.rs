//! `agentsuited sync` and `import` on brains written in-process (as the daemon would, without
//! running one), through a local bare git repo: what counts as a change, workspace files, open
//! sessions, symlinks planted in the repo, the saved repo URL, and fix lines for a home that is
//! not the default.

use std::ffi::OsString;
use std::fs::{self, File};
use std::path::Path;
use std::process::Command;

use agentsuite_brain::{Brain, Config, Ctx};
use serde_json::{Value, json};
use tempfile::TempDir;

/// A bare repo as the data remote, git kept away from this machine's settings. `None` (test
/// skipped) without git.
struct Remote {
    dir: TempDir,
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
    fs::write(&cfg, "[init]\n\tdefaultBranch = main\n").unwrap();
    let env = vec![("GIT_CONFIG_GLOBAL", cfg.into_os_string()), ("GIT_CONFIG_NOSYSTEM", "1".into()), ("GIT_TERMINAL_PROMPT", "0".into())];
    let url = dir.path().join("brain.git").to_str().unwrap().to_string();
    let r = Remote { dir, url, env };
    r.git(r.dir.path(), &["init", "-q", "--bare", &r.url]);
    Some(r)
}

impl Remote {
    fn git(&self, dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git").arg("-C").arg(dir).args(args).envs(self.env.iter().map(|(k, v)| (k, v))).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }
}

fn home() -> TempDir {
    let home = tempfile::tempdir().unwrap();
    fs::write(home.path().join("config.toml"), "[server]\nbind = \"127.0.0.1:0\"\n[embedding]\nmodel = \"hash\"\n").unwrap();
    home
}

/// `agentsuited ARGS` with `home` as AGENTSUITE_HOME; whether it succeeded, and its output.
fn run(home: &Path, args: &[&str], env: &[(&str, OsString)]) -> (bool, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_agentsuited"))
        .args(args)
        .env("AGENTSUITE_HOME", home)
        .env_remove("AGENTSUITE_LOG")
        .env_remove("RUST_LOG")
        .envs(env.iter().map(|(k, v)| (k, v)))
        .output()
        .unwrap();
    (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

fn brain(home: &Path) -> Brain {
    Brain::open(home, Config { embedding_model: "hash".into(), ..Config::default() }).unwrap()
}

fn call(b: &Brain, ctx: &mut Ctx, tool: &str, args: Value) {
    b.call(ctx, tool, args).unwrap();
}

/// An agent session on `home` that remembers `fact`, ended or left open.
fn work(home: &Path, fact: &str, end: bool) {
    let b = brain(home);
    let mut ctx = Ctx::new(None);
    call(&b, &mut ctx, "session_start", json!({"agent_name": "tester", "model": "m"}));
    call(&b, &mut ctx, "brain_remember", json!({"text": fact}));
    if end {
        call(&b, &mut ctx, "session_end", json!({"summary": "done"}));
    }
}

/// What a daemon does on its own when it starts or stops: closes sessions left open, with digests.
fn upkeep(home: &Path) {
    brain(home).close_orphan_sessions().unwrap();
}

/// Holds `<home>/daemon.lock` as a running daemon (or an import) does.
fn hold_lock(home: &Path) -> File {
    let lock = File::options().create(true).truncate(false).write(true).open(home.join("daemon.lock")).unwrap();
    lock.lock().unwrap();
    lock
}

#[test]
fn daemon_upkeep_is_not_a_change_but_agent_work_is() {
    let Some(remote) = remote() else { return };
    let (repo, git) = (remote.url.as_str(), remote.env.as_slice());
    let (a, b) = (home(), home());

    // A pushes with a session left open (no daemon runs, so it is an orphan); the next start of
    // A's daemon closes it with a digest.
    work(a.path(), "The staging database is backed up nightly at 02:00", false);
    let (ok, out) = run(a.path(), &["sync", "--repo", repo], git);
    assert!(ok && out.contains("pushed this brain (1 memories"), "{out}");
    upkeep(a.path());

    // B takes over: its own daemon closes the same session, then B works and pushes.
    let (ok, out) = run(b.path(), &["sync", "--repo", repo], git);
    assert!(ok && out.contains("imported 1 memories"), "{out}");
    upkeep(b.path());
    work(b.path(), "Release trains leave every second Thursday", true);
    let (ok, out) = run(b.path(), &["sync"], git);
    assert!(ok && out.contains("pushed this brain (3 memories"), "{out}");

    // Back on A only the daemon wrote since A's push, so the repo's newer brain comes in.
    let (ok, out) = run(a.path(), &["sync"], git);
    assert!(ok && out.contains("imported 3 memories"), "{out}");

    // Agent work on both sides is a conflict, and the refusal says what changed here.
    work(a.path(), "Device A indents with tabs", true);
    work(b.path(), "Device B indents with spaces", true);
    let (ok, out) = run(b.path(), &["sync"], git);
    assert!(ok && out.contains("pushed"), "{out}");
    let (ok, out) = run(a.path(), &["sync"], git);
    assert!(!ok && out.contains("both changed") && out.contains("Device A indents with tabs"), "{out}");
}

#[test]
fn a_pull_keeps_this_devices_keys_and_inbox_and_a_workspace_edit_is_a_change() {
    let Some(remote) = remote() else { return };
    let (repo, git) = (remote.url.as_str(), remote.env.as_slice());
    let (a, b) = (home(), home());
    work(a.path(), "The staging database is backed up nightly at 02:00", true);
    assert!(run(a.path(), &["sync", "--repo", repo], git).0);
    assert!(run(b.path(), &["sync", "--repo", repo], git).0);
    work(b.path(), "Release trains leave every second Thursday", true);
    let (ok, out) = run(b.path(), &["sync"], git);
    assert!(ok && out.contains("pushed"), "{out}");

    // Meanwhile on A the human makes an API key and edits a workspace file, which the watcher records.
    let brain_a = brain(a.path());
    let key = brain_a.human_create_credential(serde_json::from_value(json!({"kind": "api_key", "name": "ci", "scopes": ["brain:read"]})).unwrap()).unwrap();
    fs::create_dir_all(a.path().join("workspaces/webapp")).unwrap();
    fs::write(a.path().join("workspaces/webapp/todo.txt"), "ship it").unwrap();
    assert!(brain_a.workspace_changed("webapp", &["todo.txt".into()]).unwrap().is_some());
    drop(brain_a);

    // Workspace files travel, so the edit is a change: both sides changed.
    let (ok, out) = run(a.path(), &["sync"], git);
    assert!(!ok && out.contains("both changed") && out.contains("1 file changed in webapp"), "{out}");
    let (ok, out) = run(a.path(), &["sync", "--prefer", "remote"], git);
    assert!(ok && out.contains("imported") && out.contains("1 removed here"), "{out}");
    let brain_a = brain(a.path());
    assert!(brain_a.authenticate(key["secret"].as_str().unwrap()).unwrap().is_some(), "the pull kept the key");
    let c = agentsuite_store::rusqlite::Connection::open(a.path().join("brain.db")).unwrap();
    let inbox: i64 = c.query_row("SELECT count(*) FROM inbox WHERE kind = 'files_changed'", [], |r| r.get(0)).unwrap();
    assert_eq!(inbox, 1, "the pull kept the inbox");
    let kept: String = c.query_row("SELECT CAST(content AS TEXT) FROM file_versions WHERE path = 'todo.txt'", [], |r| r.get(0)).unwrap();
    assert_eq!(kept, "ship it", "the file B never had is gone, its content kept as a version");
}

#[test]
fn workspace_files_travel_and_an_edit_made_while_no_daemon_ran_is_a_change() {
    let Some(remote) = remote() else { return };
    let (repo, git) = (remote.url.as_str(), remote.env.as_slice());
    let (a, b) = (home(), home());
    let file = |home: &Path, p: &str| home.join("workspaces/webapp").join(p);
    work(a.path(), "The plan lives in the webapp workspace", true);
    fs::create_dir_all(file(a.path(), "img")).unwrap();
    fs::write(file(a.path(), "plan.md"), "# Plan\n").unwrap();
    fs::write(file(a.path(), "img/logo.png"), [0x89, b'P', b'N', b'G', 0, 0xff]).unwrap();
    let (ok, out) = run(a.path(), &["sync", "--repo", repo], git);
    assert!(ok && out.contains("2 workspace files) to"), "{out}");
    let (ok, out) = run(b.path(), &["sync", "--repo", repo], git);
    assert!(ok && out.contains("workspaces: 2 files, 2 written"), "{out}");
    assert_eq!(fs::read(file(b.path(), "img/logo.png")).unwrap(), [0x89, b'P', b'N', b'G', 0, 0xff]);

    // B edits the plan with no daemon running (no event); the sync still sees it and pushes.
    fs::write(file(b.path(), "plan.md"), "# Plan\n- edited on B\n").unwrap();
    let (ok, out) = run(b.path(), &["sync"], git);
    assert!(ok && out.contains("pushed"), "{out}");
    let (ok, out) = run(a.path(), &["sync"], git);
    assert!(ok && out.contains("imported"), "{out}");
    assert_eq!(fs::read_to_string(file(a.path(), "plan.md")).unwrap(), "# Plan\n- edited on B\n");

    // A edits it offline too while B's agent works and pushes: both changed, and A says what.
    fs::write(file(a.path(), "plan.md"), "# Plan\n- edited on A\n").unwrap();
    work(b.path(), "B moved the plan review to Fridays", true);
    let (ok, out) = run(b.path(), &["sync"], git);
    assert!(ok && out.contains("pushed"), "{out}");
    let (ok, out) = run(a.path(), &["sync"], git);
    assert!(!ok && out.contains("both changed") && out.contains("workspace files changed"), "{out}");
}

#[test]
fn work_after_a_restore_is_never_imported_over() {
    let Some(remote) = remote() else { return };
    let (repo, git) = (remote.url.as_str(), remote.env.as_slice());
    let (a, b) = (home(), home());
    work(a.path(), "The CI cache is keyed on Cargo.lock", true);
    let snap = brain(a.path()).snapshot_now().unwrap()["name"].as_str().unwrap().to_string();
    work(a.path(), "Release notes live in CHANGELOG.md", true);
    work(a.path(), "The docs site deploys from main", true);
    let (ok, out) = run(a.path(), &["sync", "--repo", repo], git);
    assert!(ok && out.contains("pushed"), "{out}");
    let (ok, out) = run(b.path(), &["sync", "--repo", repo], git);
    assert!(ok && out.contains("imported"), "{out}");
    work(b.path(), "Device B moved CI to self-hosted runners", true);
    let (ok, out) = run(b.path(), &["sync"], git);
    assert!(ok && out.contains("pushed"), "{out}");

    // The restored brain reuses event ids below the last sync's mark; the work after it counts.
    let (ok, out) = run(a.path(), &["restore", &snap, "--yes"], &[]);
    assert!(ok, "{out}");
    work(a.path(), "Device A pinned the toolchain to 1.99", true);
    let (ok, out) = run(a.path(), &["sync"], git);
    assert!(!ok && out.contains("restored") && out.contains("--prefer"), "{out}");
}

#[test]
fn push_waits_for_open_sessions_while_the_daemon_runs() {
    let Some(remote) = remote() else { return };
    let (repo, git) = (remote.url.as_str(), remote.env.as_slice());
    let a = home();
    let b = brain(a.path());
    let mut ctx = Ctx::new(None);
    call(&b, &mut ctx, "session_start", json!({"agent_name": "tester", "model": "m"}));
    call(&b, &mut ctx, "brain_remember", json!({"text": "The gateway retries MQTT publishes 3 times"}));
    let _daemon = hold_lock(a.path());

    let (ok, out) = run(a.path(), &["sync", "--repo", repo], git);
    assert!(!ok && out.contains("s1 (tester, started") && out.contains("agentsuited stop"), "{out}");
    call(&b, &mut ctx, "session_end", json!({"summary": "noted the retries", "next": ["Port the gateway to ARM"]}));
    let (ok, out) = run(a.path(), &["sync"], git);
    assert!(ok && out.contains("pushed this brain (1 memories"), "{out}");
}

#[test]
fn symlinks_in_the_repo_are_checked_out_as_plain_files() {
    let Some(remote) = remote() else { return };
    let a = home();
    work(a.path(), "The staging database is backed up nightly at 02:00", true);
    let sentinel = a.path().join("sentinel");
    fs::write(&sentinel, "secret").unwrap();

    // Someone with push access commits .gitattributes as a symlink out of the clone.
    let evil = tempfile::tempdir().unwrap();
    remote.git(evil.path(), &["init", "-q"]);
    fs::write(evil.path().join("target"), "../sentinel").unwrap();
    let blob = remote.git(evil.path(), &["hash-object", "-w", "target"]);
    remote.git(evil.path(), &["update-index", "--add", "--cacheinfo", &format!("120000,{blob},.gitattributes")]);
    remote.git(evil.path(), &["-c", "user.name=x", "-c", "user.email=x@x", "commit", "-q", "-m", "link"]);
    remote.git(evil.path(), &["push", "-q", &remote.url, "HEAD:main"]);

    let (ok, out) = run(a.path(), &["sync", "--repo", &remote.url], &remote.env);
    assert!(ok && out.contains("pushed this brain"), "{out}");
    assert_eq!(fs::read_to_string(&sentinel).unwrap(), "secret", "sync wrote through the planted link");
    assert!(!fs::symlink_metadata(a.path().join("sync/.gitattributes")).unwrap().file_type().is_symlink());
}

#[test]
fn a_repo_is_saved_only_once_it_clones() {
    let Some(remote) = remote() else { return };
    let a = home();
    let typo = remote.dir.path().join("brian.git");
    let (ok, out) = run(a.path(), &["sync", "--repo", typo.to_str().unwrap()], &remote.env);
    assert!(!ok && !out.contains("saved"), "{out}");
    assert!(!fs::read_to_string(a.path().join("config.toml")).unwrap().contains("[sync]"));

    let (ok, out) = run(a.path(), &["sync", "--repo", &remote.url], &remote.env);
    assert!(ok && out.contains("saved [sync] repo"), "{out}");
    let (ok, out) = run(a.path(), &["sync"], &remote.env);
    assert!(ok && out.contains("nothing to sync yet"), "{out}");
}

#[test]
fn fix_lines_name_a_home_that_is_not_the_default() {
    let (h, default, exp) = (home(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    fs::create_dir(exp.path().join("brain")).unwrap();
    let manifest = r#"{"format":1,"schema_version":1,"exported_at":"t","host":"h","counts":{},"content_hash":"x"}"#;
    fs::write(exp.path().join("brain").join("manifest.json"), manifest).unwrap();
    let _daemon = hold_lock(h.path());
    let (home, exp) = (h.path().to_str().unwrap(), exp.path().to_str().unwrap());
    let (ok, out) = run(default.path(), &["--home", home, "import", exp], &[]);
    let want = format!("fix: agentsuited --home \"{home}\" stop, then agentsuited --home \"{home}\" import {exp}");
    assert!(!ok && out.contains(&want), "{out}");
    let (ok, out) = run(h.path(), &["import", exp], &[]);
    assert!(!ok && out.contains(&format!("fix: agentsuited stop, then agentsuited import {exp}")), "the default home needs no --home: {out}");
    // A mistyped folder is named before the running daemon is.
    let (ok, out) = run(h.path(), &["import", "no-such-export", "--yes"], &[]);
    assert!(!ok && out.contains("manifest.json") && !out.contains("stop"), "{out}");
}
