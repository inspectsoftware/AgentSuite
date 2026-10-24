//! PHASE4's environment done check on a real daemon: a model creates a Python env over MCP (the
//! human approves env:exec and the workspace first), runs code in it, reads the full log with
//! files_read; a REST client runs and polls jobs (`POST /v1/envs/{name}/exec`, `GET
//! /v1/jobs/{id}`) and sees `job.ended` on `/v1/events`; the human's `/api/secrets` never
//! returns a value; stopping the daemon ends a running job at once. Venvs (`[envs] runtime =
//! "venv"`), so it runs without Docker; skipped (printed) without Python 3 or uv.

use std::time::{Duration, Instant};

use agentsuite_tests::{DaemonGuard, call_tool, ok, ok_json};
use reqwest::Method;
use serde_json::{Value, json};

async fn req(d: &DaemonGuard, method: Method, path: &str, session: Option<&str>, body: Option<Value>) -> (u16, Value) {
    let mut r = reqwest::Client::new().request(method, format!("http://{}{path}", d.addr)).bearer_auth(&d.token);
    if let Some(s) = session {
        r = r.header("AgentSuite-Session", s);
    }
    if let Some(b) = body {
        r = r.json(&b);
    }
    let resp = r.send().await.unwrap();
    let status = resp.status().as_u16();
    let text = resp.text().await.unwrap();
    (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

/// Approves the approval an error names (`Approval a3 waits ...`), as the human in the app.
async fn approve_named(d: &DaemonGuard, error: &str) {
    let id = error.split("Approval ").nth(1).and_then(|s| s.split(' ').next()).unwrap_or_else(|| panic!("no approval in: {error}"));
    let (status, body) = req(d, Method::POST, &format!("/api/approvals/{id}/approve"), None, Some(json!({}))).await;
    assert_eq!(status, 200, "{body}");
}

fn inner(v: &Value) -> String {
    let s = v.as_str().unwrap_or_default();
    let open = agentsuite_core::untrusted::OPEN;
    assert!(s.starts_with(open), "not wrapped: {s}");
    s[open.len()..s.len() - agentsuite_core::untrusted::CLOSE.len()].trim().replace('\r', "")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_model_runs_python_in_an_env_and_reads_the_full_log() {
    let home = agentsuite_tests::temp_home("hash");
    let service = format!("agentsuite-test-{}", std::process::id());
    let cfg = std::fs::read_to_string(agentsuite_core::paths::config(home.path())).unwrap();
    std::fs::write(agentsuite_core::paths::config(home.path()), format!("{cfg}[envs]\nruntime = \"venv\"\ntimeout_secs = 60\nkeyring_service = \"{service}\"\n")).unwrap();
    let mut d = DaemonGuard::start_in(&agentsuite_tests::bins(false).daemon, home.path());
    let c = d.http_client("envs-test").await;
    let brief = ok(&c, "session_start", json!({"agent_name": "codex", "model": "m", "project": "webapp"})).await;
    let envs_line = brief.lines().find(|l| l.starts_with("Environments: ")).unwrap_or_else(|| panic!("{brief}"));
    if envs_line.starts_with("Environments: none") {
        eprintln!("skipped: {envs_line} (needs Python 3 or uv on PATH)");
        return;
    }

    // The first env_create asks the human for env:exec; approved, the retry builds it.
    let (err, text) = call_tool(&c, "env_create", json!({"name": "py"})).await;
    assert!(err && text.contains("needs scope env:exec"), "{text}");
    approve_named(&d, &text).await;
    let made = ok_json(&c, "env_create", json!({"name": "py"})).await;
    assert_eq!(made["state"], "ready", "{made}");

    // Running needs the workspace too; then the output and the log are the model's to read.
    let run = json!({"name": "py", "cmd": ["python", "-c", "for i in range(3000): print('row', i)"]});
    let (err, text) = call_tool(&c, "env_exec", run.clone()).await;
    assert!(err && text.contains("needs scope files:webapp"), "{text}");
    approve_named(&d, &text).await;
    let r = ok_json(&c, "env_exec", run).await;
    assert_eq!((r["state"].as_str(), r["exit_code"].as_i64()), (Some("done"), Some(0)), "{r}");
    assert!(inner(&r["output"]).contains("row 2999") && r["note"].as_str().unwrap().contains("files_read"), "{r}");
    let log = ok_json(&c, "files_read", json!({"path": r["log"], "limit": 64000})).await;
    let text = inner(&log["text"]);
    assert!(text.contains("row 0\n") && text.contains("row 1500\n") && text.contains("[done: exit 0]"), "the whole log");

    // REST: a session as the same agent, a job through POST /v1/envs/{name}/exec, polled with
    // GET /v1/jobs/{id}, and its end on /v1/events.
    let (status, opened) = req(&d, Method::POST, "/v1/sessions", None, Some(json!({"agent_name": "codex", "model": "m", "project": "webapp"}))).await;
    assert_eq!(status, 201, "{opened}");
    let sid = opened["session"].as_str().unwrap().to_string();
    let mut events = reqwest::Client::new().get(format!("http://{}/v1/events?types=job.ended", d.addr)).bearer_auth(&d.token).send().await.unwrap();
    let body = json!({"cmd": ["python", "-c", "import time; time.sleep(2); print('slept')"], "wait_secs": 0});
    let (status, started) = req(&d, Method::POST, "/v1/envs/py/exec", Some(&sid), Some(body)).await;
    assert_eq!((status, started["state"].as_str()), (200, Some("running")), "{started}");
    let job = started["job"].as_str().unwrap().to_string();
    let (status, now) = req(&d, Method::GET, &format!("/v1/jobs/{job}?wait_secs=0"), Some(&sid), None).await;
    assert_eq!((status, now["state"].as_str()), (200, Some("running")), "{now}");
    let (status, done) = req(&d, Method::GET, &format!("/v1/jobs/{job}"), Some(&sid), None).await;
    assert_eq!((status, done["state"].as_str(), done["exit_code"].as_i64()), (200, Some("done"), Some(0)), "{done}");
    assert_eq!(inner(&done["output"]), "slept");
    let mut seen = String::new();
    let until = Instant::now() + Duration::from_secs(10);
    while !seen.contains(&job) && Instant::now() < until {
        if let Ok(Ok(Some(b))) = tokio::time::timeout(Duration::from_secs(1), events.chunk()).await {
            seen.push_str(&String::from_utf8_lossy(&b));
        }
    }
    assert!(seen.contains("event: job.ended") && seen.contains(&format!(r#""item":"{job}""#)) && !seen.contains("slept"), "{seen}");
    let (_, list) = req(&d, Method::GET, "/v1/envs", Some(&sid), None).await;
    assert_eq!((list["sandboxed"].as_bool(), list["envs"][0]["name"].as_str()), (Some(false), Some("py")), "{list}");
    let (status, problem) = req(&d, Method::GET, "/v1/jobs/k3", Some(&sid), None).await;
    assert_eq!(status, 400, "{problem}");

    // The human's secrets: names and whether set, never values.
    let (status, s) = req(&d, Method::GET, "/api/secrets", None, None).await;
    assert_eq!((status, s["secrets"].as_array().map(Vec::len)), (200, Some(0)), "{s}");
    let (status, set) = req(&d, Method::PUT, "/api/secrets/AS_REST_TOKEN", None, Some(json!({"value": "v-123"}))).await;
    if status == 200 {
        assert_eq!(set, json!({"name": "AS_REST_TOKEN", "set": true}));
        let (status, gone) = req(&d, Method::DELETE, "/api/secrets/AS_REST_TOKEN", None, None).await;
        assert_eq!((status, gone["removed"].as_bool()), (200, Some(true)), "{gone}");
    } else {
        eprintln!("secrets part skipped: no usable OS keychain here ({set})");
    }
    let audit = std::fs::read_to_string(home.path().join("audit.log")).unwrap();
    assert!(audit.contains("api.secret.set") && !audit.contains("v-123"), "the audit names the secret, never its value");

    // Stopping the daemon ends a running job at once.
    let r = ok_json(&c, "env_exec", json!({"name": "py", "cmd": ["python", "-c", "import time; time.sleep(120)"], "wait_secs": 0})).await;
    assert_eq!(r["state"], "running");
    let stopped = Instant::now();
    let out = agentsuite_tests::agentsuited(home.path(), &["stop"]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(d.wait_exit(Duration::from_secs(20)).is_some() && stopped.elapsed() < Duration::from_secs(20), "the daemon waited for the job");
}
