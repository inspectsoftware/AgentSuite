//! `env_create`, `env_exec`, `env_list` through `Brain::call`. The venv tests run wherever a
//! Python with `venv` (or uv) is on PATH; the container tests only where a Docker or Podman
//! engine answers (CI's Linux job sets AGENTSUITE_REQUIRE_CONTAINERS=1 so they cannot skip
//! there). Each prints why when it skips.

use std::time::{Duration, Instant};

use agentsuite_brain::{Brain, Config, Ctx, EnvsConfig, Error, ErrorCode, LiveEvent, Reply};
use agentsuite_core::untrusted;
use agentsuite_store::db_err;
use serde_json::{Value, json};
use tempfile::TempDir;

fn open(runtime: &str) -> (TempDir, Brain) {
    let dir = tempfile::tempdir().unwrap();
    let envs = EnvsConfig { runtime: runtime.into(), timeout_secs: 120, keyring_service: format!("agentsuite-test-{}", std::process::id()), ..EnvsConfig::default() };
    let cfg = Config { embedding_model: "hash".into(), writes_per_minute: 10_000, envs, ..Config::default() };
    let b = Brain::open(dir.path(), cfg).unwrap();
    (dir, b)
}

fn call(b: &Brain, ctx: &mut Ctx, tool: &str, args: Value) -> Value {
    match b.call(ctx, tool, args.clone()).unwrap_or_else(|e| panic!("{tool}({args}): {e}")) {
        Reply::Json(v) => v,
        Reply::Text(t) => Value::String(t),
    }
}

fn err(b: &Brain, ctx: &mut Ctx, tool: &str, args: Value) -> Error {
    b.call(ctx, tool, args).expect_err("expected an error")
}

fn sql(b: &Brain, s: &str) {
    b.store().write(|tx| tx.execute_batch(s).map_err(db_err)).unwrap();
}

fn grant(b: &Brain, agent: &str, scope: &str) {
    sql(b, &format!("INSERT OR IGNORE INTO permissions(agent_id, scope, granted_by, granted_at) VALUES ('{agent}', '{scope}', 'human', 't')"));
}

/// A session of `agent` on project `webapp`, with env:exec and files:webapp.
fn agent(b: &Brain, agent: &str) -> Ctx {
    let mut ctx = Ctx::new(Some("test/1".into()));
    call(b, &mut ctx, "session_start", json!({"agent_name": agent, "model": "m", "project": "webapp"}));
    grant(b, agent, "env:exec");
    grant(b, agent, "files:webapp");
    ctx
}

/// The text inside an untrusted block.
fn inner(v: &Value) -> String {
    let s = v.as_str().unwrap_or_default();
    assert!(s.starts_with(untrusted::OPEN) && s.ends_with(untrusted::CLOSE), "output is not wrapped: {s}");
    s[untrusted::OPEN.len()..s.len() - untrusted::CLOSE.len()].trim().to_string()
}

/// `env_create(args)`, called again while the build runs (a busy machine builds venvs for longer
/// than one call waits).
fn create(b: &Brain, ctx: &mut Ctx, args: Value) -> Value {
    let mut made = call(b, ctx, "env_create", args.clone());
    for _ in 0..6 {
        if made["state"] != "creating" {
            break;
        }
        made = call(b, ctx, "env_create", args.clone());
    }
    made
}

/// A venv brain whose `py` env is ready, or `None` (printed) where no Python with venv is found.
fn venv_ready() -> Option<(TempDir, Brain, Ctx)> {
    let (d, b) = open("venv");
    let mut ctx = agent(&b, "codex");
    let list = call(&b, &mut ctx, "env_list", json!({}));
    if list["runtime"].as_str().unwrap_or_default().starts_with("none") {
        eprintln!("skipped: {} (venv tests need Python 3 or uv on PATH)", list["runtime"]);
        return None;
    }
    let made = create(&b, &mut ctx, json!({"name": "py"}));
    assert_eq!(made["state"], "ready", "{made}");
    Some((d, b, ctx))
}

fn python(code: &str) -> Value {
    json!(["python", "-c", code])
}

#[test]
fn a_venv_runs_python_and_keeps_the_full_log() {
    let Some((d, b, mut ctx)) = venv_ready() else { return };
    let list = call(&b, &mut ctx, "env_list", json!({}));
    assert_eq!(list["sandboxed"], false, "{list}");
    assert!(list["runtime"].as_str().unwrap().contains("not sandboxed"), "{list}");
    let env = &list["envs"][0];
    assert_eq!((env["name"].as_str(), env["state"].as_str()), (Some("py"), Some("ready")), "{list}");
    assert!(["venv", "uv"].contains(&env["runtime"].as_str().unwrap()) && env["size"].as_i64().unwrap() > 0, "{env}");
    // The briefing says what environments are here.
    let brief = call(&b, &mut Ctx::new(None), "session_start", json!({"agent_name": "other", "model": "m"}));
    let line = brief.as_str().unwrap().lines().nth(2).unwrap().to_string();
    assert!(line.starts_with("Environments: ") && line.contains("not sandboxed"), "{brief}");

    // Exit code, stdout and stderr, wrapped as untrusted; the log under the workspace.
    let r = call(&b, &mut ctx, "env_exec", json!({"name": "py", "cmd": python("import sys; print('hello from the venv'); print('to stderr', file=sys.stderr); sys.exit(3)")}));
    assert_eq!((r["state"].as_str(), r["exit_code"].as_i64()), (Some("done"), Some(3)), "{r}");
    let out = inner(&r["output"]);
    assert!(out.contains("hello from the venv") && out.contains("to stderr"), "{out}");
    let log = r["log"].as_str().unwrap();
    assert!(log.starts_with(".agentsuite/logs/j") && log.ends_with(".log"), "{log}");
    let read = call(&b, &mut ctx, "files_read", json!({"path": log}));
    let text = inner(&read["text"]);
    assert!(text.contains("hello from the venv") && text.contains("[done: exit 3]"), "{text}");
    assert!(d.path().join("workspaces/webapp").join(log).is_file());
    // brain_get reads the job too.
    let got = call(&b, &mut ctx, "brain_get", json!({"id": r["job"]}));
    assert_eq!((got["state"].as_str(), got["exit_code"].as_i64()), (Some("done"), Some(3)), "{got}");

    // A shell string, stdin and a folder of the workspace.
    let r = call(&b, &mut ctx, "env_exec", json!({"name": "py", "cmd": "python -c \"print(6*7)\""}));
    assert_eq!(inner(&r["output"]), "42", "{r}");
    let r = call(&b, &mut ctx, "env_exec", json!({"name": "py", "cmd": python("import sys; print(sys.stdin.read().upper())"), "stdin": "piped in"}));
    assert_eq!(inner(&r["output"]), "PIPED IN", "{r}");
    call(&b, &mut ctx, "files_write", json!({"path": "src/data.txt", "text": "x"}));
    let r = call(&b, &mut ctx, "env_exec", json!({"name": "py", "cmd": python("import os, sys; print(sorted(os.listdir('.'))); print(sys.prefix != sys.base_prefix)"), "cwd": "src"}));
    assert_eq!(inner(&r["output"]).replace('\r', ""), "['data.txt']\nTrue", "runs in src, with the venv's python: {r}");
    // The daemon's environment is not the job's: only what programs need.
    let r = call(&b, &mut ctx, "env_exec", json!({"name": "py", "cmd": python("import os; print(sorted(k for k in os.environ if k.startswith('CARGO')))")}));
    assert_eq!(inner(&r["output"]), "[]", "{r}");
    let env = &call(&b, &mut ctx, "env_list", json!({}))["envs"][0];
    assert!(env["last_used"].is_string(), "{env}");
}

#[test]
fn long_output_is_cut_to_head_and_tail_and_the_log_has_it_all() {
    let Some((d, b, mut ctx)) = venv_ready() else { return };
    let r = call(&b, &mut ctx, "env_exec", json!({"name": "py", "cmd": python("for i in range(20000): print('line', i)")}));
    let out = inner(&r["output"]).replace('\r', "");
    assert!(out.starts_with("line 0\n") && out.trim_end().ends_with("line 19999") && out.contains("bytes left out"), "{out}");
    assert!(inner(&r["output"]).len() < 4300 && r.to_string().len() < 6000, "the reply stays near 4 KB: {}", r.to_string().len());
    assert!(r["bytes"].as_i64().unwrap() > 200_000, "{r}");
    assert!(r["note"].as_str().unwrap().contains(r#"files_read({"path":".agentsuite/logs/"#), "{r}");
    let log = std::fs::read_to_string(d.path().join("workspaces/webapp").join(r["log"].as_str().unwrap())).unwrap().replace('\r', "");
    assert!((0..20000).step_by(997).all(|i| log.contains(&format!("line {i}\n"))) && log.contains("line 19999"), "the log has every line");
}

#[test]
fn a_timeout_kills_the_job_and_what_it_started() {
    let Some((d, b, mut ctx)) = venv_ready() else { return };
    // The child starts a grandchild that would write a file after 4 s; both must die at 2 s.
    let code = "import subprocess, sys, time; subprocess.Popen([sys.executable, '-c', \"import time; time.sleep(4); open('late.txt', 'w').write('x')\"]); print('started', flush=True); time.sleep(60)";
    let started = Instant::now();
    let r = call(&b, &mut ctx, "env_exec", json!({"name": "py", "cmd": python(code), "timeout_secs": 2}));
    assert_eq!(r["state"], "timeout", "{r}");
    assert!(started.elapsed() < Duration::from_secs(15), "{:?}", started.elapsed());
    assert!(inner(&r["output"]).contains("started") && r["note"].as_str().unwrap().contains("time limit"), "{r}");
    std::thread::sleep(Duration::from_secs(5));
    assert!(!d.path().join("workspaces/webapp/late.txt").exists(), "the grandchild outlived the timeout");
    // Over the configured limit is refused, naming it.
    let e = err(&b, &mut ctx, "env_exec", json!({"name": "py", "cmd": "python -V", "timeout_secs": 121}));
    assert!(e.message.contains("1-120") && e.fix.unwrap().contains(r#""timeout_secs":120"#), "{}", e.message);
}

#[test]
fn long_jobs_return_running_and_are_polled_until_done() {
    let Some((_d, b, mut ctx)) = venv_ready() else { return };
    let mut events = b.subscribe();
    let r = call(&b, &mut ctx, "env_exec", json!({"name": "py", "cmd": python("import time; print('tick', flush=True); time.sleep(3); print('tock')"), "wait_secs": 0}));
    assert_eq!(r["state"], "running", "{r}");
    let job = r["job"].as_str().unwrap().to_string();
    assert!(r["note"].as_str().unwrap().contains(&format!(r#"env_exec({{"job":"{job}"}})"#)), "{r}");
    // env_list names it while it runs; a poll waits for its end.
    let list = call(&b, &mut ctx, "env_list", json!({}));
    assert_eq!(list["envs"][0]["running"], json!([job]), "{list}");
    let done = call(&b, &mut ctx, "env_exec", json!({"job": job}));
    assert_eq!((done["state"].as_str(), done["exit_code"].as_i64()), (Some("done"), Some(0)), "{done}");
    assert_eq!(inner(&done["output"]).replace('\r', ""), "tick\ntock", "{done}");
    assert!(done["ms"].as_i64().unwrap() >= 3000, "{done}");
    // Its output streamed live, then its end.
    let (mut text, mut ended) = (String::new(), None);
    while let Ok(e) = events.try_recv() {
        match e {
            LiveEvent::JobOutput { job: j, text: t, .. } if j == job => text += &t,
            LiveEvent::JobEnded { job: j, state, exit_code, .. } if j == job => ended = Some((state, exit_code)),
            _ => {}
        }
    }
    assert!(text.contains("tick") && text.contains("tock"), "{text}");
    assert_eq!(ended, Some(("done".to_string(), Some(0))));
    // Polls name only the job; unknown ones are not found.
    assert_eq!(err(&b, &mut ctx, "env_exec", json!({"job": job, "name": "py"})).code, ErrorCode::InvalidInput);
    assert_eq!(err(&b, &mut ctx, "env_exec", json!({"job": "j999"})).code, ErrorCode::NotFound);
    assert_eq!(err(&b, &mut ctx, "env_exec", json!({"job": "k1"})).code, ErrorCode::InvalidInput);
    // A job left running by a daemon that went away reads as lost.
    sql(&b, "INSERT INTO jobs(kind, env, cmd, project, state, agent_id, started_at) VALUES ('exec', 'py', '\"x\"', 'webapp', 'running', 'codex', '2026-01-01T00:00:00.000Z')");
    let id: i64 = b.store().read(|c| c.query_row("SELECT max(id) FROM jobs", [], |r| r.get(0)).map_err(db_err)).unwrap();
    let lost = call(&b, &mut ctx, "env_exec", json!({"job": format!("j{id}"), "wait_secs": 0}));
    assert_eq!(lost["state"], "lost", "{lost}");
}

#[test]
fn a_venv_that_is_gone_is_built_again() {
    let Some((d, b, mut ctx)) = venv_ready() else { return };
    let dir = d.path().join("envs").join("py");
    // Deleted by hand: the next job fails saying which call builds it again, and that call does.
    std::fs::remove_dir_all(&dir).unwrap();
    let r = call(&b, &mut ctx, "env_exec", json!({"name": "py", "cmd": python("print(1)")}));
    assert!(r["state"] == "failed" && r["error"].as_str().unwrap().contains(r#"is gone; env_create({"name":"py"}) builds it again"#), "{r}");
    let e = err(&b, &mut ctx, "env_exec", json!({"name": "py", "cmd": python("print(1)")}));
    assert!(e.message.contains("is gone") && e.fix.as_deref().unwrap_or_default().starts_with(r#"env_create({"name":"py"})"#), "{} / {:?}", e.message, e.fix);
    let made = create(&b, &mut ctx, json!({"name": "py"}));
    assert!(made["state"] == "ready" && made["action"].is_null() && made["error"].is_null(), "{made}");
    assert_eq!(inner(&call(&b, &mut ctx, "env_exec", json!({"name": "py", "cmd": python("print(6*7)")}))["output"]), "42");
    // env_create notices on its own too, rather than answering "exists".
    std::fs::remove_dir_all(&dir).unwrap();
    let made = create(&b, &mut ctx, json!({"name": "py"}));
    assert!(made["state"] == "ready" && made["action"].is_null() && dir.is_dir(), "{made}");
    assert_eq!(call(&b, &mut ctx, "env_create", json!({"name": "py"}))["action"], "exists");
}

#[test]
fn a_poll_never_takes_a_starting_job_for_a_lost_one() {
    let Some((_d, b, mut ctx)) = venv_ready() else { return };
    let done = std::sync::atomic::AtomicBool::new(false);
    let replies: Vec<Value> = std::thread::scope(|s| {
        // The app polls GET /api/jobs while agents start jobs.
        s.spawn(|| {
            let until = Instant::now() + Duration::from_secs(120);
            while !done.load(std::sync::atomic::Ordering::Relaxed) && Instant::now() < until {
                b.jobs(Default::default()).unwrap();
            }
        });
        let run = json!({"name": "py", "cmd": python("pass"), "wait_secs": 0});
        let replies = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (0..30).map(|_| call(&b, &mut ctx, "env_exec", run.clone())).collect()));
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        replies.unwrap_or_else(|p| std::panic::resume_unwind(p))
    });
    for r in &replies {
        assert_ne!(r["state"], "lost", "{r}");
        let end = call(&b, &mut ctx, "env_exec", json!({"job": r["job"]}));
        assert_eq!((end["state"].as_str(), end["exit_code"].as_i64()), (Some("done"), Some(0)), "{end}");
    }
}

#[test]
fn creating_needs_env_exec_and_bad_input_teaches() {
    let (_d, b) = open("venv");
    let mut ctx = Ctx::new(None);
    call(&b, &mut ctx, "session_start", json!({"agent_name": "fresh", "model": "m", "project": "webapp"}));
    let e = err(&b, &mut ctx, "env_create", json!({"name": "py"}));
    assert_eq!(e.code, ErrorCode::Forbidden);
    assert!(e.message.contains("env_create needs scope env:exec"), "{}", e.message);
    let mut ctx = agent(&b, "codex");
    for (args, what) in [
        (json!({"name": "My Env"}), "lowercase"),
        (json!({"name": "py", "packages": ["--index-url=http://x"]}), "pip requirement"),
        (json!({"name": "py", "packages": ["numpy pandas"]}), "pip requirement"),
        (json!({"name": "py", "image": "python:3.12", "python_version": "3.12"}), "not both"),
        (json!({"name": "py", "python_version": "three"}), "version like"),
        (json!({"name": "py", "secrets": ["PATH"]}), "environment variable name"),
        (json!({"name": "py", "wait_secs": 30}), "over 20"),
    ] {
        let e = err(&b, &mut ctx, "env_create", args.clone());
        assert!(e.code == ErrorCode::InvalidInput && e.message.contains(what) && e.fix.is_some(), "{args}: {}", e.message);
    }
    let e = err(&b, &mut ctx, "env_exec", json!({"name": "nope", "cmd": "ls"}));
    assert!(e.code == ErrorCode::NotFound && e.fix.unwrap().contains("env_list"), "{}", e.message);
    assert_eq!(err(&b, &mut ctx, "env_exec", json!({"name": "nope"})).code, ErrorCode::InvalidInput);
    assert_eq!(err(&b, &mut ctx, "env_exec", json!({"name": "py", "cmd": ""})).code, ErrorCode::InvalidInput);
    assert_eq!(err(&b, &mut ctx, "env_exec", json!({"name": "py", "cmd": "ls", "bogus": 1})).code, ErrorCode::InvalidInput);
    let list = call(&b, &mut ctx, "env_list", json!({}));
    assert!(list["note"].as_str().unwrap().contains("env_create"), "{list}");
}

#[test]
fn a_network_env_needs_the_humans_approval() {
    let (_d, b) = open("venv");
    let mut ctx = agent(&b, "codex");
    if call(&b, &mut ctx, "env_list", json!({}))["runtime"].as_str().unwrap_or_default().starts_with("none") {
        eprintln!("skipped: no Python with venv or uv on PATH");
        return;
    }
    let e = err(&b, &mut ctx, "env_create", json!({"name": "net", "network": true}));
    assert_eq!(e.code, ErrorCode::Forbidden);
    assert!(e.message.contains("network access") && e.message.contains("Approval a1 waits for them"), "{}", e.message);
    assert!(e.fix.unwrap().contains("retry this call once a1 is approved"));
    // The human sees what is asked for; asking again files nothing new.
    let pending = b.approvals(Default::default()).unwrap();
    let a = &pending["approvals"][0];
    assert_eq!((a["kind"].as_str(), a["subject"].as_str(), a["details"]["network"].as_bool()), (Some("env_network"), Some("net"), Some(true)), "{a}");
    err(&b, &mut ctx, "env_create", json!({"name": "net", "network": true}));
    assert_eq!(b.approvals(Default::default()).unwrap()["approvals"].as_array().unwrap().len(), 1);
    // Approved: the same call builds it, with network.
    b.human_decide_approval("a1", true, None).unwrap();
    let made = create(&b, &mut ctx, json!({"name": "net", "network": true}));
    assert_eq!((made["state"].as_str(), made["network"].as_bool()), (Some("ready"), Some(true)), "{made}");
    // A denied request is not asked again today.
    err(&b, &mut ctx, "env_create", json!({"name": "net2", "network": true}));
    b.human_decide_approval("a2", false, None).unwrap();
    let e = err(&b, &mut ctx, "env_create", json!({"name": "net2", "network": true}));
    assert!(e.code == ErrorCode::Forbidden && e.message.contains("denied"), "{}", e.message);
    // An agent the human trusts with env:network needs no approval per env.
    grant(&b, "codex", "env:network");
    let made = create(&b, &mut ctx, json!({"name": "net3", "network": true}));
    assert_eq!(made["network"], true, "{made}");
    // The same request again returns the env; another one under its name is a conflict.
    assert_eq!(call(&b, &mut ctx, "env_create", json!({"name": "net3", "network": true}))["action"], "exists");
    let e = err(&b, &mut ctx, "env_create", json!({"name": "net3", "packages": ["six"]}));
    assert!(e.code == ErrorCode::Conflict && e.fix.unwrap().contains("net3-2"), "{}", e.message);
    // The timeline names the envs made.
    let t = call(&b, &mut ctx, "timeline_query", json!({"types": ["env.created"]}));
    assert_eq!(t["events"].as_array().unwrap().len(), 2, "{t}");
}

#[test]
fn secrets_reach_only_an_approved_env_and_never_its_output() {
    let Some((d, b, mut ctx)) = venv_ready() else { return };
    let name = "AS_TEST_TOKEN";
    let value = format!("tok-{}-s3cr3t", std::process::id());
    if let Err(e) = b.human_set_secret(name, &value) {
        eprintln!("skipped: no usable OS keychain here: {e}");
        return;
    }
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let e = err(&b, &mut ctx, "env_create", json!({"name": "sec", "secrets": [name]}));
        assert!(e.code == ErrorCode::Forbidden && e.message.contains("the secrets AS_TEST_TOKEN"), "{}", e.message);
        let id = e.message.split("Approval ").nth(1).unwrap().split(' ').next().unwrap().to_string();
        b.human_decide_approval(&id, true, None).unwrap();
        let made = create(&b, &mut ctx, json!({"name": "sec", "secrets": [name]}));
        assert_eq!(made["secrets"], json!([name]), "{made}");
        let s = b.secrets().unwrap();
        assert_eq!(s["secrets"][0], json!({"name": name, "envs": ["sec"], "set": true}), "{s}");
        // Injected into the env that asked for it, redacted wherever its output goes.
        let code = format!("import os; v = os.environ['{name}']; print('value=' + v); print('split=' + v[:4], v[4:], sep='')");
        let r = call(&b, &mut ctx, "env_exec", json!({"name": "sec", "cmd": python(&code)}));
        let out = inner(&r["output"]);
        assert!(out.contains("value=[secret AS_TEST_TOKEN]") && out.contains("split=[secret AS_TEST_TOKEN]"), "{out}");
        let log = std::fs::read_to_string(d.path().join("workspaces/webapp").join(r["log"].as_str().unwrap())).unwrap();
        let audit = std::fs::read_to_string(d.path().join("audit.log")).unwrap();
        let rows: String = b.store().read(|c| c.query_row("SELECT group_concat(output) FROM jobs", [], |r| r.get(0)).map_err(db_err)).unwrap();
        for (what, text) in [("reply", r.to_string()), ("log", log), ("audit", audit), ("jobs", rows)] {
            assert!(!text.contains(&value), "the secret is in the {what}");
        }
        // Not in an env that never asked for it.
        let r = call(&b, &mut ctx, "env_exec", json!({"name": "py", "cmd": python(&format!("import os; print(os.environ.get('{name}', 'absent'))"))}));
        assert_eq!(inner(&r["output"]), "absent", "{r}");
        // A secret the keychain lacks stops the job before it starts, saying who adds it.
        b.human_delete_secret(name).unwrap();
        let e = err(&b, &mut ctx, "env_exec", json!({"name": "sec", "cmd": "python -V"}));
        assert!(e.code == ErrorCode::Forbidden && e.fix.unwrap().contains("Settings › Secrets"), "{}", e.message);
    }));
    let _ = b.human_delete_secret(name);
    if let Err(p) = res {
        std::panic::resume_unwind(p);
    }
}

#[test]
fn stopping_the_daemon_ends_running_jobs() {
    let Some((_d, b, mut ctx)) = venv_ready() else { return };
    let r = call(&b, &mut ctx, "env_exec", json!({"name": "py", "cmd": python("import time; time.sleep(60)"), "wait_secs": 0}));
    let started = Instant::now();
    b.stop_jobs();
    assert!(started.elapsed() < Duration::from_secs(6));
    let done = call(&b, &mut ctx, "env_exec", json!({"job": r["job"], "wait_secs": 5}));
    assert!(done["state"] == "failed" && done["error"].as_str().unwrap().contains("daemon shut down"), "{done}");
}

#[test]
fn the_human_creates_watches_stops_and_deletes_envs() {
    let (d, b) = open("venv");
    let mut ctx = agent(&b, "codex");
    if b.env_overview().unwrap()["runtime"].as_str().unwrap_or_default().starts_with("none") {
        eprintln!("skipped: no Python with venv or uv on PATH");
        return;
    }
    // The human is the approver: a network env files no approval, and the call returns at once.
    let made = b.human_create_env(json!({"name": "web", "network": true})).unwrap();
    assert_eq!((made["state"].as_str(), made["network"].as_bool()), (Some("creating"), Some(true)), "{made}");
    let build = made["job"].as_str().unwrap().to_string();
    let until = Instant::now() + Duration::from_secs(120);
    while b.job(&build).unwrap()["state"] == "running" {
        assert!(Instant::now() < until, "the build did not end");
        std::thread::sleep(Duration::from_millis(100));
    }
    let list = b.env_overview().unwrap();
    let env = &list["envs"][0];
    assert_eq!((env["state"].as_str(), env["created_by"].as_str(), env["job"].as_str()), (Some("ready"), Some("human"), Some(build.as_str())), "{list}");
    assert_eq!(b.approvals(Default::default()).unwrap()["approvals"], json!([]), "no approval for the human's own env");
    assert_eq!(b.job_log(&build).unwrap_err().code, ErrorCode::NotFound, "a build has no log file");

    // An agent's job runs; the app sees it with its output so far, and Stop ends it.
    let r = call(&b, &mut ctx, "env_exec", json!({"name": "web", "cmd": python("import time; print('started', flush=True); time.sleep(60)"), "wait_secs": 0}));
    let job = r["job"].as_str().unwrap().to_string();
    let jobs = b.jobs(Default::default()).unwrap();
    let first = &jobs["jobs"][0];
    assert_eq!((first["id"].as_str(), first["state"].as_str(), first["agent"].as_str()), (Some(job.as_str()), Some("running"), Some("codex")), "{jobs}");
    assert!(first["cmd"].as_str().unwrap().starts_with("python -c \"import time;"), "{jobs}");
    assert_eq!(b.jobs(agentsuite_brain::JobList { env: Some("other".into()), ..Default::default() }).unwrap()["jobs"], json!([]));
    let e = b.human_delete_env("web").unwrap_err();
    assert!(e.code == ErrorCode::Conflict && e.message.contains(&job), "{e}");
    let until = Instant::now() + Duration::from_secs(10);
    while !b.job(&job).unwrap()["output"].as_str().unwrap().contains("started") {
        assert!(Instant::now() < until, "no output yet");
        std::thread::sleep(Duration::from_millis(50));
    }
    let stopped = Instant::now();
    assert_eq!(b.human_stop_job(&job).unwrap()["stopped"], true);
    let done = call(&b, &mut ctx, "env_exec", json!({"job": job, "wait_secs": 10}));
    assert!(stopped.elapsed() < Duration::from_secs(8), "stopped at once");
    assert!(done["state"] == "failed" && done["error"].as_str().unwrap().contains("the human stopped it"), "{done}");
    assert_eq!(b.human_stop_job(&job).unwrap_err().code, ErrorCode::Conflict);
    assert_eq!(b.human_stop_job("j999").unwrap_err().code, ErrorCode::NotFound);
    let log = b.job_log(&job).unwrap();
    let text = log["text"].as_str().unwrap();
    assert!(text.starts_with("$ [\"python\"") && text.contains("started") && text.contains("[failed: stopped: the human stopped it"), "{log}");
    assert_eq!(log["truncated"], false);

    // The app follows one tool's calls.
    let calls = b.timeline(agentsuite_brain::TimelineList { tool: Some("env_exec".into()), ..Default::default() }).unwrap();
    let events = calls["events"].as_array().unwrap();
    assert!(events.len() == 2 && events.iter().all(|e| e["type"] == "tool.called"), "{calls}");

    // Deleting removes the venv folder and the row; its jobs stay listed.
    assert!(d.path().join("envs").join("web").is_dir());
    let gone = b.human_delete_env("web").unwrap();
    assert_eq!(gone, json!({"name": "web", "deleted": true}));
    assert!(!d.path().join("envs").join("web").exists());
    assert_eq!(b.env_overview().unwrap()["envs"], json!([]));
    assert_eq!(b.jobs(Default::default()).unwrap()["jobs"].as_array().unwrap().len(), 2);
    let t = b.timeline(agentsuite_brain::TimelineList { types: Some("env.deleted".into()), ..Default::default() }).unwrap();
    assert_eq!((t["events"][0]["agent"].as_str(), t["events"][0]["summary"].as_str()), (Some("human"), Some("deleted env web (venv)")), "{t}");
    assert_eq!(b.human_delete_env("web").unwrap_err().code, ErrorCode::NotFound);
    assert_eq!(b.human_create_env(json!({"name": "x", "bogus": 1})).unwrap_err().code, ErrorCode::InvalidInput);
}

// ---- Containers: only where an engine answers. ----

/// A container brain, or `None` (printed) without an engine, unless the CI job requires one.
fn containers() -> Option<(TempDir, Brain, Ctx)> {
    let (d, b) = open("container");
    let mut ctx = agent(&b, "codex");
    let list = call(&b, &mut ctx, "env_list", json!({}));
    if list["sandboxed"] != true {
        let why = format!("no Docker or Podman engine answers ({})", list["runtime"]);
        assert!(std::env::var_os("AGENTSUITE_REQUIRE_CONTAINERS").is_none(), "AGENTSUITE_REQUIRE_CONTAINERS is set but {why}");
        eprintln!("skipped: {why}");
        return None;
    }
    Some((d, b, ctx))
}

/// `made` (an env_create reply) once its build ended: polls its job (a pull can take minutes).
fn built(b: &Brain, ctx: &mut Ctx, made: Value) -> Value {
    let mut job = made.clone();
    for _ in 0..30 {
        if job["state"] != "creating" && job["state"] != "running" {
            break;
        }
        job = call(b, ctx, "env_exec", json!({"job": made["job"]}));
    }
    assert!(job["state"] == "ready" || job["state"] == "done", "the build did not finish: {job}");
    job
}

/// `docker ps` of this test's containers with `label`.
fn labelled(label: &str) -> usize {
    let o = std::process::Command::new("docker").args(["ps", "-aq", "--filter", &format!("label={label}")]).output();
    o.map(|o| String::from_utf8_lossy(&o.stdout).lines().count()).unwrap_or(0)
}

#[test]
fn containers_are_sandboxed_and_limited() {
    let Some((d, b, mut ctx)) = containers() else { return };
    let made = call(&b, &mut ctx, "env_create", json!({"name": "box", "packages": ["six"], "wait_secs": 20}));
    let made = built(&b, &mut ctx, made);
    let list = call(&b, &mut ctx, "env_list", json!({}));
    assert_eq!(list["envs"][0]["state"], "ready", "{made} {list}");
    assert_eq!(list["envs"][0]["image"], "python:3.12-slim", "{list}");
    call(&b, &mut ctx, "files_write", json!({"path": "hello.txt", "text": "from the host"}));

    // /work is the workspace, read-write; the packages are there; not root; no network.
    let code = "import os, socket, six; print(open('/work/hello.txt').read()); print('uid', os.getuid()); print('cwd', os.getcwd());\n\
                open('/work/out.txt', 'w').write('from the container')\n\
                try:\n    socket.create_connection(('1.1.1.1', 53), timeout=3); print('online')\nexcept OSError:\n    print('offline')";
    let r = call(&b, &mut ctx, "env_exec", json!({"name": "box", "cmd": ["python", "-c", code]}));
    let out = inner(&r["output"]);
    assert_eq!(r["exit_code"], 0, "{r}");
    assert!(out.contains("from the host") && out.contains("cwd /work") && out.contains("offline") && !out.contains("uid 0\n"), "{out}");
    assert_eq!(std::fs::read_to_string(d.path().join("workspaces/webapp/out.txt")).unwrap(), "from the container");
    // Nothing else of the host is mounted; limits are set.
    let r = call(&b, &mut ctx, "env_exec", json!({"name": "box", "cmd": "grep -c ' /work ' /proc/mounts; cat /sys/fs/cgroup/memory.max 2>/dev/null || cat /sys/fs/cgroup/memory/memory.limit_in_bytes"}));
    let out = inner(&r["output"]);
    assert!(out.starts_with("1\n") && out.contains(&(2048u64 << 20).to_string()), "{out}");

    // A timeout kills the container; each job's container is gone afterwards.
    let r = call(&b, &mut ctx, "env_exec", json!({"name": "box", "cmd": "sleep 60", "timeout_secs": 2}));
    assert_eq!(r["state"], "timeout", "{r}");
    let r = call(&b, &mut ctx, "env_exec", json!({"name": "box", "cmd": "sleep 5", "wait_secs": 0}));
    assert_eq!(labelled("agentsuite.env=box"), 1, "one container while it runs: {r}");
    call(&b, &mut ctx, "env_exec", json!({"job": r["job"]}));
    assert_eq!(labelled("agentsuite.env=box"), 0, "removed when done");
    // stdin reaches it.
    let r = call(&b, &mut ctx, "env_exec", json!({"name": "box", "cmd": "tr a-z A-Z", "stdin": "shout\n"}));
    assert_eq!(inner(&r["output"]), "SHOUT", "{r}");
    // `docker image prune -a` removes env images no container uses (job containers are removed
    // after each run): the next job fails saying which call builds it again, and that call does.
    let tags = std::process::Command::new("docker").args(["images", "--format", "{{.Repository}}:{{.Tag}}", "agentsuite/box"]).output().unwrap();
    let tag = String::from_utf8_lossy(&tags.stdout).trim().to_string();
    assert!(std::process::Command::new("docker").args(["rmi", "-f", &tag]).status().unwrap().success(), "docker rmi {tag}");
    let r = call(&b, &mut ctx, "env_exec", json!({"name": "box", "cmd": ["python", "-c", "print(1)"]}));
    assert!(r["state"] == "failed" && r["error"].as_str().unwrap().contains(r#"is gone from docker; env_create({"name":"box","packages":["six"]}) builds it again"#), "{r}");
    let again = call(&b, &mut ctx, "env_create", json!({"name": "box", "packages": ["six"], "wait_secs": 20}));
    built(&b, &mut ctx, again);
    let r = call(&b, &mut ctx, "env_exec", json!({"name": "box", "cmd": ["python", "-c", "import six; print('back')"]}));
    assert_eq!(inner(&r["output"]), "back", "{r}");
    // The human deletes it: the image the suite committed goes (the base image stays).
    assert_eq!(b.human_delete_env("box").unwrap(), json!({"name": "box", "deleted": true}));
    let images = std::process::Command::new("docker").args(["images", "-q", "agentsuite/box"]).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&images.stdout).trim(), "", "its image is removed");
}

#[test]
fn containers_reach_the_network_once_approved() {
    let Some((_d, b, mut ctx)) = containers() else { return };
    grant(&b, "codex", "env:network");
    let made = call(&b, &mut ctx, "env_create", json!({"name": "online", "network": true}));
    let made = built(&b, &mut ctx, made);
    assert_ne!(made["state"], "failed", "{made}");
    let code = "import socket; socket.create_connection(('pypi.org', 443), timeout=10); print('online')";
    let r = call(&b, &mut ctx, "env_exec", json!({"name": "online", "cmd": ["python", "-c", code]}));
    assert_eq!(inner(&r["output"]), "online", "{r}");
}
