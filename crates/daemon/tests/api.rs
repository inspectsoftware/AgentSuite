//! The viewer API (`/api`) on a real atomad: the guard on every route, each route's answer
//! and a bad input, live events over SSE after real MCP calls, sync that only pushes, and the
//! `restore` subcommand.

use std::ffi::OsString;
use std::fs;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use atoma_brain::{Brain, Config};
use reqwest::{Method, StatusCode};
use rmcp::model::CallToolRequestParams;
use rmcp::service::RunningService;
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::{RoleClient, ServiceExt};
use serde_json::{Value, json};
use tempfile::TempDir;

/// A running atomad, killed on drop.
struct Daemon {
    child: Child,
    addr: String,
    token: String,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn home(extra_config: &str) -> TempDir {
    let home = tempfile::tempdir().unwrap();
    let cfg = format!("[server]\nbind = \"127.0.0.1:0\"\n[embedding]\nmodel = \"hash\"\n{extra_config}");
    fs::write(home.path().join("config.toml"), cfg).unwrap();
    home
}

fn start(home: &Path, env: &[(&str, OsString)]) -> Daemon {
    let _ = fs::remove_file(home.join("daemon.addr"));
    let log = fs::File::create(home.join("daemon.log")).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_atomad"))
        .env("ATOMA_HOME", home)
        .env_remove("ATOMA_LOG")
        .env_remove("RUST_LOG")
        .envs(env.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::null())
        .stdout(log.try_clone().unwrap())
        .stderr(log)
        .spawn()
        .unwrap();
    let until = Instant::now() + Duration::from_secs(30);
    let addr = loop {
        if let Ok(a) = fs::read_to_string(home.join("daemon.addr"))
            && !a.is_empty()
        {
            break a;
        }
        if let Ok(Some(s)) = child.try_wait() {
            panic!("atomad exited ({s}): {}", fs::read_to_string(home.join("daemon.log")).unwrap());
        }
        assert!(Instant::now() < until, "no daemon.addr");
        std::thread::sleep(Duration::from_millis(20));
    };
    let token = fs::read_to_string(home.join("daemon.token")).unwrap();
    Daemon { child, addr, token }
}

impl Daemon {
    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }

    /// An authorized request; the status and the JSON body (null when not JSON).
    async fn req(&self, method: Method, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        let mut r = reqwest::Client::new().request(method, self.url(path)).bearer_auth(&self.token);
        if let Some(b) = body {
            r = r.json(&b);
        }
        let resp = r.send().await.unwrap();
        let status = resp.status();
        (status, resp.json().await.unwrap_or(Value::Null))
    }

    async fn ok(&self, method: Method, path: &str, body: Option<Value>) -> Value {
        let (status, v) = self.req(method.clone(), path, body).await;
        assert_eq!(status, StatusCode::OK, "{method} {path}: {v}");
        v
    }

    /// A refused request: its status, and the error must teach (`error` and `fix`).
    async fn refused(&self, method: Method, path: &str, body: Option<Value>) -> (StatusCode, String) {
        let (status, v) = self.req(method.clone(), path, body).await;
        assert!(status.is_client_error(), "{method} {path} answered {status}: {v}");
        assert!(v["error"].as_str().is_some_and(|e| !e.is_empty()) && v["fix"].is_string(), "{method} {path}: {v}");
        (status, v["error"].as_str().unwrap().to_string())
    }

    async fn mcp(&self) -> RunningService<RoleClient, ()> {
        let cfg = StreamableHttpClientTransportConfig::with_uri(self.url("/mcp")).auth_header(self.token.clone());
        ().serve(StreamableHttpClientTransport::from_config(cfg)).await.unwrap()
    }
}

async fn tool(client: &RunningService<RoleClient, ()>, name: &str, args: Value) -> String {
    let Value::Object(args) = args else { panic!("args must be an object") };
    let r = client.call_tool(CallToolRequestParams::new(name.to_string()).with_arguments(args)).await.unwrap();
    assert_eq!(r.is_error, Some(false), "{name}: {:?}", r.content);
    r.content[0].as_text().unwrap().text.clone()
}

const ROUTES: [(&str, &str); 54] = [
    ("GET", "/api/status"),
    ("GET", "/api/events"),
    ("GET", "/api/sessions"),
    ("POST", "/api/sessions/s1/end"),
    ("GET", "/api/memories"),
    ("POST", "/api/memories"),
    ("GET", "/api/memories/m1"),
    ("PATCH", "/api/memories/m1"),
    ("DELETE", "/api/memories/m1"),
    ("POST", "/api/memories/m1/restore"),
    ("POST", "/api/memories/m1/revert"),
    ("GET", "/api/entities"),
    ("GET", "/api/entities/e1"),
    ("PATCH", "/api/entities/e1"),
    ("GET", "/api/timeline"),
    ("GET", "/api/snapshots"),
    ("POST", "/api/snapshot"),
    ("POST", "/api/export"),
    ("POST", "/api/sync"),
    ("GET", "/api/config"),
    ("PUT", "/api/config"),
    ("GET", "/api/log"),
    ("POST", "/api/entities/e1/revert"),
    ("GET", "/api/graph"),
    ("GET", "/api/tasks"),
    ("POST", "/api/tasks"),
    ("GET", "/api/tasks/k1"),
    ("PATCH", "/api/tasks/k1"),
    ("POST", "/api/tasks/k1/release"),
    ("POST", "/api/ask"),
    ("GET", "/api/ask/k1"),
    ("GET", "/api/files"),
    ("GET", "/api/files/webapp"),
    ("GET", "/api/files/webapp/notes/a.md"),
    ("POST", "/api/files/webapp/notes/a.md/restore"),
    ("GET", "/api/agents"),
    ("GET", "/api/agents/codex"),
    ("POST", "/api/agents/codex/scopes"),
    ("GET", "/api/inbox"),
    ("POST", "/api/inbox/i1/dismiss"),
    ("GET", "/api/secrets"),
    ("PUT", "/api/secrets/OPENAI_API_KEY"),
    ("DELETE", "/api/secrets/OPENAI_API_KEY"),
    ("GET", "/api/envs"),
    ("POST", "/api/envs"),
    ("DELETE", "/api/envs/py"),
    ("GET", "/api/jobs"),
    ("GET", "/api/jobs/j1"),
    ("GET", "/api/jobs/j1/log"),
    ("POST", "/api/jobs/j1/stop"),
    ("GET", "/api/plugins"),
    ("GET", "/api/plugins/word-count"),
    ("POST", "/api/webhooks"),
    ("POST", "/api/webhooks/w1/deliveries/d1/retry"),
];

#[tokio::test]
async fn every_route_is_behind_the_guard() {
    let home = home("");
    let d = start(home.path(), &[]);
    let http = reqwest::Client::new();
    let port = d.addr.rsplit(':').next().unwrap();
    for (method, path) in ROUTES {
        let method: Method = method.parse().unwrap();
        let send = |r: reqwest::RequestBuilder| async move {
            let resp = r.send().await.unwrap();
            let (status, auth) = (resp.status(), resp.headers().get("www-authenticate").cloned());
            (status, auth, resp.json::<Value>().await.unwrap_or(Value::Null))
        };
        let (status, auth, body) = send(http.request(method.clone(), d.url(path))).await;
        assert_eq!((status, auth.as_ref().map(|a| a.to_str().unwrap())), (StatusCode::UNAUTHORIZED, Some("Bearer")), "{method} {path}");
        assert!(body["error"].as_str().unwrap().contains("missing bearer token") && body["fix"].as_str().unwrap().contains("daemon.token"), "{body}");
        let wrong = http.request(method.clone(), d.url(path)).bearer_auth("nope");
        assert_eq!(send(wrong).await.0, StatusCode::UNAUTHORIZED, "{method} {path}");
        let page = http.request(method.clone(), d.url(path)).bearer_auth(&d.token).header("origin", "http://evil.example");
        let (status, _, body) = send(page).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
        assert!(body["error"].as_str().unwrap().contains("cross-site"), "{body}");
        let rebound = http.request(method.clone(), d.url(path)).bearer_auth(&d.token).header("host", format!("evil.example:{port}"));
        let (status, _, body) = send(rebound).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
        assert!(body["error"].as_str().unwrap().contains("DNS-rebinding"), "{body}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn routes_answer_and_teach() {
    let home = home("");
    let d = start(home.path(), &[]);
    let client = d.mcp().await;
    tool(&client, "session_start", json!({"agent_name": "claude-code", "model": "test", "project": "webapp"})).await;
    tool(&client, "brain_remember", json!({"text": "The staging database resets on Sundays"})).await;

    let st = d.ok(Method::GET, "/api/status", None).await;
    assert_eq!((&st["pid"], &st["sessions_open"], &st["memories"], &st["entities"], &st["sync"]), (&json!(d.child.id()), &json!(1), &json!(1), &json!(1), &Value::Null));
    assert_eq!(st["home"], home.path().display().to_string());
    assert!(st["rss_bytes"].as_u64().unwrap() > 0 && st["db_bytes"].as_u64().unwrap() > 0 && st["uptime_secs"].is_u64());
    assert!(st["started_at"].is_string() && st["version"].is_string() && st["embedder"] == "ready");

    let s = d.ok(Method::GET, "/api/sessions", None).await;
    let s1 = &s["sessions"][0];
    assert_eq!((&s1["id"], &s1["agent"], &s1["project"], &s1["ended_at"]), (&json!("s1"), &json!("claude-code"), &json!({"id": "e1", "name": "webapp"}), &Value::Null));
    assert_eq!((&s1["calls"], &s1["writes"], &s1["last_tool"], &s["next_cursor"]), (&json!(1), &json!(2), &json!("brain_remember"), &Value::Null));
    d.refused(Method::GET, "/api/sessions?limit=abc", None).await;

    let m = d.ok(Method::GET, "/api/memories", None).await;
    assert_eq!((&m["items"][0]["id"], &m["items"][0]["source"], &m["items"][0]["entity"]["name"]), (&json!("m1"), &json!("agent"), &json!("webapp")));
    let hits = d.ok(Method::GET, "/api/memories?query=staging%20database&limit=5", None).await;
    assert_eq!((&hits["mode"], &hits["items"][0]["id"]), (&json!("hybrid"), &json!("m1")));
    assert!(hits["items"][0]["score"].as_f64().unwrap() > 0.0);
    d.refused(Method::GET, "/api/memories?kind=nope", None).await;
    d.refused(Method::GET, "/api/memories?bogus=1", None).await;

    let one = d.ok(Method::GET, "/api/memories/m1", None).await;
    assert_eq!((&one["text"], &one["history"], &one["links"]), (&json!("The staging database resets on Sundays"), &json!([]), &json!([])));
    assert_eq!(d.refused(Method::GET, "/api/memories/zz", None).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(d.refused(Method::GET, "/api/memories/m99", None).await.0, StatusCode::NOT_FOUND);

    let new = d.ok(Method::POST, "/api/memories", Some(json!({"text": "I deploy on Tuesdays", "tags": ["deploy"], "pinned": true}))).await;
    assert_eq!(new, json!({"id": "m2"}));
    d.refused(Method::POST, "/api/memories", Some(json!({"title": "no text"}))).await;
    d.refused(Method::POST, "/api/memories", Some(json!({"text": "x", "nope": 1}))).await;

    let p = d.ok(Method::PATCH, "/api/memories/m1", Some(json!({"text": "The staging database resets on Saturdays"}))).await;
    assert_eq!(p, json!({"id": "m1", "version": 2}));
    assert!(d.refused(Method::PATCH, "/api/memories/m1", Some(json!({"importance": 9}))).await.1.contains("out of range"));

    let r = d.ok(Method::POST, "/api/memories/m1/revert", Some(json!({"version": 1}))).await;
    assert_eq!(r, json!({"id": "m1", "version": 3}));
    let one = d.ok(Method::GET, "/api/memories/m1", None).await;
    assert_eq!((&one["text"], &one["updated_by"], &one["history"][0]["reason"]), (&json!("The staging database resets on Sundays"), &json!("human"), &json!("reverted to version 1")));
    assert_eq!(d.refused(Method::POST, "/api/memories/m1/revert", Some(json!({"version": 99}))).await.0, StatusCode::NOT_FOUND);
    d.refused(Method::POST, "/api/memories/m1/revert", Some(json!({}))).await;

    assert_eq!(d.ok(Method::DELETE, "/api/memories/m1?reason=wrong", None).await, json!({"forgotten": "m1"}));
    assert_eq!(d.refused(Method::DELETE, "/api/memories/m1", None).await.0, StatusCode::CONFLICT);
    assert_eq!(d.ok(Method::POST, "/api/memories/m1/restore", None).await, json!({"restored": "m1"}));
    assert_eq!(d.refused(Method::POST, "/api/memories/m1/restore", None).await.0, StatusCode::CONFLICT);

    let e = d.ok(Method::GET, "/api/entities", None).await;
    assert_eq!((&e["items"][0]["id"], &e["items"][0]["memories"]), (&json!("e1"), &json!(1)));
    d.refused(Method::GET, "/api/entities?kind=nope", None).await;
    assert_eq!(d.ok(Method::GET, "/api/entities/e1", None).await["name"], "webapp");
    d.refused(Method::GET, "/api/entities/m1", None).await;
    assert_eq!(d.ok(Method::PATCH, "/api/entities/e1", Some(json!({"status": "beta"}))).await, json!({"id": "e1", "version": 2}));
    d.refused(Method::PATCH, "/api/entities/e1", Some(json!({}))).await;

    let t = d.ok(Method::GET, "/api/timeline", None).await;
    let types: Vec<&str> = t["events"].as_array().unwrap().iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert!(types.contains(&"memory.updated") && !types.contains(&"tool.called"), "{types:?}");
    assert_eq!(t["events"][0]["agent"], "human");
    let t = d.ok(Method::GET, "/api/timeline?calls=true&limit=200", None).await;
    assert!(t["events"].as_array().unwrap().iter().any(|e| e["type"] == "tool.called"));
    d.refused(Method::GET, "/api/timeline?types=bogus", None).await;

    let name = d.ok(Method::POST, "/api/snapshot", None).await["name"].as_str().unwrap().to_string();
    let snaps = d.ok(Method::GET, "/api/snapshots", None).await;
    assert!(snaps["snapshots"].as_array().unwrap().iter().any(|s| s["name"] == name.as_str() && s["kind"] == "manual"), "{snaps}");

    let out = tempfile::tempdir().unwrap();
    let ex = d.ok(Method::POST, "/api/export", Some(json!({"dir": out.path()}))).await;
    assert_eq!((&ex["counts"]["memories"], &ex["dir"]), (&json!(2), &json!(out.path().join("brain"))));
    d.refused(Method::POST, "/api/export", Some(json!({"dir": "relative/dir"}))).await;

    assert!(d.refused(Method::POST, "/api/sync", None).await.1.contains("no data repo"));
    d.refused(Method::POST, "/api/sync", Some(json!({"prefer": "remote"}))).await;

    let cfg = d.ok(Method::GET, "/api/config", None).await;
    let text = cfg["text"].as_str().unwrap().to_string();
    assert!(text.contains("[server]") && cfg["path"].as_str().unwrap().ends_with("config.toml"));
    let (status, err) = d.refused(Method::PUT, "/api/config", Some(json!({"text": "[server\nbind = 1"}))).await;
    assert!(status == StatusCode::BAD_REQUEST && err.contains("line 1") && err.contains("column"), "{err}");
    assert!(d.refused(Method::PUT, "/api/config", Some(json!({"text": "[embedding]\nmodel = \"bogus\""}))).await.1.contains("bogus"));
    assert_eq!(fs::read_to_string(home.path().join("config.toml")).unwrap(), text, "nothing invalid was written");
    let saved = d.ok(Method::PUT, "/api/config", Some(json!({"text": format!("{text}\n[limits]\nwrites_per_minute = 30\n")}))).await;
    assert_eq!(saved, json!({"saved": true, "restart_required": true}));
    assert!(fs::read_to_string(home.path().join("config.toml")).unwrap().contains("writes_per_minute = 30"));

    assert_eq!(d.ok(Method::GET, "/api/log", None).await["lines"], json!([]));
    fs::create_dir_all(home.path().join("logs")).unwrap();
    fs::write(home.path().join("logs").join("atomad.log"), "a\nb\nc\n").unwrap();
    assert_eq!(d.ok(Method::GET, "/api/log?lines=2", None).await["lines"], json!(["b", "c"]));
    d.refused(Method::GET, "/api/log?lines=x", None).await;

    assert_eq!(d.ok(Method::POST, "/api/sessions/s1/end", None).await, json!({"ended": "s1"}));
    assert_eq!(d.refused(Method::POST, "/api/sessions/s1/end", None).await.0, StatusCode::CONFLICT);
    d.refused(Method::POST, "/api/sessions/m1/end", None).await;
    let s = d.ok(Method::GET, "/api/sessions?open=false", None).await;
    assert_eq!((&s["sessions"][0]["end_kind"], &s["sessions"][0]["summary"]), (&json!("human"), &json!("ended by the human")));
}

/// Polls `GET /api/jobs/{job}` until it is no longer running.
async fn ended(d: &Daemon, job: &str) -> Value {
    let until = Instant::now() + Duration::from_secs(120);
    loop {
        let j = d.ok(Method::GET, &format!("/api/jobs/{job}"), None).await;
        if j["state"] != "running" {
            return j;
        }
        assert!(Instant::now() < until, "{job} still runs: {j}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn phase4_routes_answer_and_teach() {
    let home = home("[envs]\nruntime = \"venv\"\ntimeout_secs = 60\n");
    let d = start(home.path(), &[]);

    // Plugins: the daemon runs the host; nothing made yet.
    assert_eq!(d.ok(Method::GET, "/api/plugins", None).await, json!({"plugins": []}));
    assert_eq!(d.refused(Method::GET, "/api/plugins/word-count", None).await.0, StatusCode::NOT_FOUND);

    // Webhooks: the human registers one for an API key; the secret is in that answer only.
    d.ok(Method::POST, "/api/credentials", Some(json!({"kind": "api_key", "name": "ci", "scopes": ["brain:read"]}))).await;
    let hook = d.ok(Method::POST, "/api/webhooks", Some(json!({"key": "key-ci", "url": "http://127.0.0.1:9/hook", "events": ["task.created"]}))).await;
    let secret = hook["secret"].as_str().unwrap();
    assert!(secret.starts_with("whsec_"), "{hook}");
    let list = d.ok(Method::GET, "/api/webhooks", None).await;
    assert!(list["webhooks"][0]["agent"] == "key-ci" && !list.to_string().contains(secret), "{list}");
    d.refused(Method::POST, "/api/webhooks", Some(json!({"key": "codex", "url": "http://127.0.0.1:9/hook", "events": ["*"]}))).await;
    let id = hook["id"].as_str().unwrap();
    assert_eq!(d.refused(Method::POST, &format!("/api/webhooks/{id}/deliveries/d1/retry"), None).await.0, StatusCode::NOT_FOUND);

    // Environments: the human makes one (no approval), an agent runs a job in it, the human
    // watches and stops it, reads the log, deletes the env.
    let envs = d.ok(Method::GET, "/api/envs", None).await;
    if envs["runtime"].as_str().unwrap().starts_with("none") {
        return eprintln!("skipped the env part: {} (needs Python 3 or uv on PATH)", envs["runtime"]);
    }
    let made = d.ok(Method::POST, "/api/envs", Some(json!({"name": "py"}))).await;
    assert_eq!((made["state"].as_str(), made["job"].as_str()), (Some("creating"), Some("j1")), "{made}");
    assert_eq!(ended(&d, "j1").await["state"], "done");
    let envs = d.ok(Method::GET, "/api/envs", None).await;
    assert_eq!((envs["envs"][0]["state"].as_str(), envs["envs"][0]["created_by"].as_str()), (Some("ready"), Some("human")), "{envs}");
    d.refused(Method::POST, "/api/envs", Some(json!({"nam": "py"}))).await;
    assert_eq!(d.refused(Method::GET, "/api/jobs/j1/log", None).await.0, StatusCode::NOT_FOUND);

    let client = d.mcp().await;
    tool(&client, "session_start", json!({"agent_name": "codex", "model": "test", "project": "webapp"})).await;
    d.ok(Method::POST, "/api/agents/codex/scopes", Some(json!({"grant": ["env:exec", "files:webapp"]}))).await;
    let run = json!({"name": "py", "cmd": ["python", "-c", "import time; print('hello from j2', flush=True); time.sleep(50)"], "wait_secs": 0});
    let r: Value = serde_json::from_str(&tool(&client, "env_exec", run).await).unwrap();
    assert_eq!((r["job"].as_str(), r["state"].as_str()), (Some("j2"), Some("running")), "{r}");
    let jobs = d.ok(Method::GET, "/api/jobs?env=py&limit=1", None).await;
    assert_eq!((jobs["jobs"][0]["id"].as_str(), jobs["next_cursor"].as_str()), (Some("j2"), Some("b2")), "{jobs}");
    assert_eq!(d.refused(Method::DELETE, "/api/envs/py", None).await.0, StatusCode::CONFLICT);
    let until = Instant::now() + Duration::from_secs(20);
    while !d.ok(Method::GET, "/api/jobs/j2", None).await["output"].as_str().unwrap().contains("hello from j2") {
        assert!(Instant::now() < until, "no output from j2");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(d.ok(Method::POST, "/api/jobs/j2/stop", None).await, json!({"job": "j2", "stopped": true}));
    let j = ended(&d, "j2").await;
    assert!(j["state"] == "failed" && j["error"].as_str().unwrap().contains("the human stopped it"), "{j}");
    assert_eq!(d.refused(Method::POST, "/api/jobs/j2/stop", None).await.0, StatusCode::CONFLICT);
    let log = d.ok(Method::GET, "/api/jobs/j2/log", None).await;
    assert!(log["text"].as_str().unwrap().contains("hello from j2") && log["path"] == ".atoma/logs/j2.log", "{log}");
    d.refused(Method::GET, "/api/jobs/x2", None).await;
    assert_eq!(d.refused(Method::GET, "/api/jobs/j99", None).await.0, StatusCode::NOT_FOUND);
    let calls = d.ok(Method::GET, "/api/timeline?tool=env_exec", None).await;
    assert_eq!(calls["events"].as_array().unwrap().len(), 1, "{calls}");
    assert_eq!(d.ok(Method::DELETE, "/api/envs/py", None).await, json!({"name": "py", "deleted": true}));
    assert_eq!(d.ok(Method::GET, "/api/envs", None).await["envs"], json!([]));
}

#[tokio::test(flavor = "multi_thread")]
async fn phase3_routes_answer_and_teach() {
    let home = home("");
    let d = start(home.path(), &[]);
    let client = d.mcp().await;
    tool(&client, "session_start", json!({"agent_name": "codex", "model": "test", "project": "webapp"})).await;
    let link = json!({"entities": [{"name": "api", "kind": "project"}], "links": [{"from": "webapp", "to": "api", "rel": "depends_on"}]});
    tool(&client, "brain_link", link).await;
    tool(&client, "brain_remember", json!({"text": "Staging runs behind the VPN", "kind": "decision"})).await;

    // The brain map, sent as the brain serialized it.
    let resp = reqwest::Client::new().get(d.url("/api/graph?memories=true&limit=10")).bearer_auth(&d.token).send().await.unwrap();
    assert_eq!(resp.headers()["content-type"], "application/json");
    let g: Value = resp.json().await.unwrap();
    assert_eq!((g["nodes"].as_array().unwrap().len(), &g["truncated"], &g["total"]), (3, &json!(false), &json!(3)), "{g}");
    assert!(g["edges"].as_array().unwrap().iter().any(|e| e["rel"] == "depends_on") && g["edges"].as_array().unwrap().iter().any(|e| e["rel"] == "about"));
    d.refused(Method::GET, "/api/graph?kinds=widget", None).await;
    d.refused(Method::GET, "/api/graph?limit=x", None).await;

    // Ask mode: HTTP in, an MCP reply carries it, the answer comes back live and by id.
    let a = d.ok(Method::POST, "/api/ask", Some(json!({"agent": "codex", "question": "Which port does staging use?"}))).await;
    assert_eq!(a, json!({"id": "k1", "agent": "codex", "status": "open"}));
    assert_eq!(d.refused(Method::POST, "/api/ask", Some(json!({"agent": "nobody", "question": "?"}))).await.0, StatusCode::NOT_FOUND);
    let reply: Value = serde_json::from_str(&tool(&client, "brain_search", json!({"query": "staging"})).await).unwrap();
    assert!(reply["human_asks"].as_str().unwrap().starts_with("The human asks (k1): Which port"), "{reply}");
    let mut sse = reqwest::Client::new().get(d.url("/api/events")).bearer_auth(&d.token).send().await.unwrap();
    tool(&client, "tasks_update", json!({"id": "k1", "body": "8443", "status": "done"})).await;
    let mut seen = String::new();
    let until = Instant::now() + Duration::from_secs(20);
    while !seen.contains("question.answered") {
        let left = until.saturating_duration_since(Instant::now());
        let chunk = tokio::time::timeout(left, sse.chunk()).await.unwrap_or_else(|_| panic!("events so far:\n{seen}"));
        seen += &String::from_utf8_lossy(&chunk.unwrap().expect("stream open"));
    }
    let answered = d.ok(Method::GET, "/api/ask/k1", None).await;
    assert_eq!((&answered["answered"], &answered["answer"], &answered["answered_by"]), (&json!(true), &json!("8443"), &json!("codex")));

    // The task board: the human wins over a claim and can release it.
    assert_eq!(d.ok(Method::POST, "/api/tasks", Some(json!({"title": "Write the docs", "project": "webapp"}))).await["id"], "k2");
    tool(&client, "tasks_claim", json!({"id": "k2"})).await;
    assert_eq!(d.ok(Method::PATCH, "/api/tasks/k2", Some(json!({"priority": 1, "labels": ["docs"]}))).await["version"], 3);
    let board = d.ok(Method::GET, "/api/tasks?project=webapp&label=docs", None).await;
    assert_eq!((&board["tasks"][0]["id"], &board["tasks"][0]["claim"]["by"], &board["tasks"][0]["priority"]), (&json!("k2"), &json!("codex"), &json!(1)));
    assert_eq!(d.ok(Method::POST, "/api/tasks/k2/release", None).await["released"], true);
    assert_eq!(d.refused(Method::POST, "/api/tasks/k2/release", None).await.0, StatusCode::CONFLICT);
    assert!(d.ok(Method::GET, "/api/tasks/k2", None).await["history"].as_array().unwrap().len() >= 2);
    d.refused(Method::PATCH, "/api/tasks/k2", Some(json!({"status": "later"}))).await;
    d.refused(Method::GET, "/api/tasks?status=later", None).await;
    assert_eq!(d.refused(Method::GET, "/api/tasks/k99", None).await.0, StatusCode::NOT_FOUND);

    // A scope request, previewed and approved, leaves an inbox item; scopes granted directly.
    let args = json!({"path": "x.md", "text": "x", "project": "api"});
    let Value::Object(args) = args else { unreachable!() };
    let r = client.call_tool(CallToolRequestParams::new("files_write").with_arguments(args)).await.unwrap();
    assert_eq!(r.is_error, Some(true));
    let pending = d.ok(Method::GET, "/api/approvals?status=pending", None).await;
    assert_eq!(pending["approvals"][0]["preview"]["grants"], "read and write the files of workspace api");
    assert_eq!(d.ok(Method::GET, "/api/status", None).await["approvals_pending"], 1);
    d.refused(Method::POST, "/api/approvals/a1/approve", Some(json!({"comment": "x"}))).await;
    assert_eq!(d.ok(Method::POST, "/api/approvals/a1/approve", Some(json!({"note": "for the API docs"}))).await["note"], "for the API docs");
    assert_eq!(d.ok(Method::GET, "/api/approvals?status=approved", None).await["approvals"][0]["note"], "for the API docs");
    // The decision is the agent's news (i1): the human's inbox leaves it out and keeps it.
    assert!(tool(&client, "brain_get", json!({"id": "i1"})).await.contains("(note: for the API docs)"));
    assert_eq!(d.ok(Method::GET, "/api/inbox", None).await["items"], json!([]));
    let (code, error) = d.refused(Method::POST, "/api/inbox/i1/dismiss", None).await;
    assert!(code == StatusCode::BAD_REQUEST && error.contains("what you decided"), "{error}");
    // An empty POST decides without a note, whatever its Content-Type (PowerShell's
    // Invoke-RestMethod sends a form type), as the agents' fix lines tell the human to do.
    let args = json!({"path": "y.md", "text": "y", "project": "other"});
    let Value::Object(args) = args else { unreachable!() };
    assert_eq!(client.call_tool(CallToolRequestParams::new("files_write").with_arguments(args)).await.unwrap().is_error, Some(true));
    let r = reqwest::Client::new()
        .post(d.url("/api/approvals/a2/deny"))
        .bearer_auth(&d.token)
        .header("content-type", "application/x-www-form-urlencoded")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.json::<Value>().await.unwrap()["status"], "denied");
    let s = d.ok(Method::POST, "/api/agents/codex/scopes", Some(json!({"grant": ["files:webapp"]}))).await;
    assert_eq!(s["scopes"], json!(["brain:read", "brain:write", "files:api", "files:webapp"]));
    d.refused(Method::POST, "/api/agents/codex/scopes", Some(json!({"grant": ["root"]}))).await;
    assert_eq!(d.refused(Method::GET, "/api/agents/nobody", None).await.0, StatusCode::NOT_FOUND);
    let agents = d.ok(Method::GET, "/api/agents", None).await;
    assert_eq!((&agents["agents"][0]["id"], &agents["agents"][0]["sessions_open"]), (&json!("codex"), &json!(1)));
    assert_eq!(d.ok(Method::GET, "/api/agents/codex", None).await["models"], json!(["test"]));

    // Workspace files: list, tree, content and versions, restore.
    let w: Value = serde_json::from_str(&tool(&client, "files_write", json!({"path": "notes/a.md", "text": "one"})).await).unwrap();
    tool(&client, "files_write", json!({"path": "notes/a.md", "text": "two", "if_match": w["etag"]})).await;
    let ws = d.ok(Method::GET, "/api/files", None).await;
    let names: Vec<&str> = ws["workspaces"].as_array().unwrap().iter().map(|w| w["project"].as_str().unwrap()).collect();
    assert_eq!(names, ["webapp"], "a folder exists once something is written");
    assert_eq!(d.ok(Method::GET, "/api/files?query=notes", None).await["files"][0]["path"], "notes/a.md");
    let tree = d.ok(Method::GET, "/api/files/webapp", None).await;
    assert_eq!(tree["entries"].as_array().unwrap().iter().map(|e| e["path"].as_str().unwrap()).collect::<Vec<_>>(), ["notes", "notes/a.md"]);
    let f = d.ok(Method::GET, "/api/files/webapp/notes/a.md", None).await;
    assert_eq!((&f["text"], &f["version"], &f["versions"][0]["version"]), (&json!("two"), &json!(2), &json!(1)));
    assert_eq!(d.ok(Method::GET, "/api/files/webapp/notes/a.md?version=1", None).await["text"], "one");
    assert_eq!(d.ok(Method::POST, "/api/files/webapp/notes/a.md/restore", Some(json!({"version": 1}))).await["version"], 3);
    assert_eq!(fs::read_to_string(home.path().join("workspaces").join("webapp").join("notes").join("a.md")).unwrap(), "one");
    assert_eq!(d.refused(Method::POST, "/api/files/webapp/notes/a.md", Some(json!({"version": 1}))).await.0, StatusCode::NOT_FOUND);
    assert_eq!(d.refused(Method::GET, "/api/files/webapp/..%2Fsecret", None).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(d.refused(Method::GET, "/api/files/nowhere", None).await.0, StatusCode::NOT_FOUND);

    // Entity history: revert; the timeline by entity.
    d.ok(Method::PATCH, "/api/entities/e1", Some(json!({"status": "beta"}))).await;
    assert_eq!(d.ok(Method::POST, "/api/entities/e1/revert", Some(json!({"version": 1}))).await, json!({"id": "e1", "version": 3}));
    assert_eq!(d.ok(Method::GET, "/api/entities/e1", None).await["status"], Value::Null);
    let t = d.ok(Method::GET, "/api/timeline?entity=e1&limit=1", None).await;
    assert!(t["events"][0]["summary"].as_str().unwrap().starts_with("reverted project e1"), "{t}");
    assert_eq!(d.ok(Method::GET, "/api/sessions?agent=codex", None).await["sessions"][0]["agent"], "codex");

    // Watched folders and limits through the config routes, with values the app can read.
    let cfg = d.ok(Method::GET, "/api/config", None).await;
    assert_eq!((&cfg["values"]["watcher"]["folders"], &cfg["values"]["limits"]["writes_per_minute"]), (&json!([]), &json!(60)));
    let with = |folder: &str| format!("{}[watcher]\nfolders = ['{folder}']\n", cfg["text"].as_str().unwrap());
    assert!(d.refused(Method::PUT, "/api/config", Some(json!({"text": with("relative/dir")}))).await.1.contains("absolute"));
    let downloads = home.path().join("downloads").display().to_string();
    let text = with(&downloads);
    d.ok(Method::PUT, "/api/config", Some(json!({"text": text}))).await;
    assert_eq!(d.ok(Method::GET, "/api/config", None).await["values"]["watcher"]["folders"], json!([downloads]));
}

#[tokio::test(flavor = "multi_thread")]
async fn live_events_stream_over_sse_and_end_on_shutdown() {
    let home = home("");
    let mut d = start(home.path(), &[]);
    let mut sse = reqwest::Client::new().get(d.url("/api/events")).bearer_auth(&d.token).send().await.unwrap();
    assert_eq!(sse.status(), StatusCode::OK);
    assert!(sse.headers()["content-type"].to_str().unwrap().starts_with("text/event-stream"));

    let client = d.mcp().await;
    tool(&client, "session_start", json!({"agent_name": "claude-code", "model": "test"})).await;
    tool(&client, "brain_search", json!({"query": "deploy steps"})).await;
    assert_eq!(tool(&client, "session_note", json!({"text": "Looking for the deploy steps"})).await, r#"{"ok":true}"#);
    d.ok(Method::POST, "/api/memories", Some(json!({"text": "Deploys need two approvals"}))).await;

    let mut seen = String::new();
    let until = Instant::now() + Duration::from_secs(20);
    let events = loop {
        let events: Vec<Value> = seen.lines().filter_map(|l| l.strip_prefix("data: ")).map(|j| serde_json::from_str(j).unwrap()).collect();
        if events.iter().any(|e| e["type"] == "note") && events.iter().any(|e| e["type"] == "event" && e["agent"] == "human") {
            break events;
        }
        let left = until.saturating_duration_since(Instant::now());
        let chunk = tokio::time::timeout(left, sse.chunk()).await.unwrap_or_else(|_| panic!("events so far:\n{seen}"));
        seen += &String::from_utf8_lossy(&chunk.unwrap().expect("stream open"));
    };
    let search = events.iter().find(|e| e["type"] == "call" && e["tool"] == "brain_search").expect("a call event for brain_search");
    assert_eq!((&search["agent"], &search["session"], &search["ok"], &search["args"]), (&json!("claude-code"), &json!("s1"), &json!(true), &json!({"query": "deploy steps"})));
    assert!(search["preview"].as_str().unwrap().contains("\"mode\":\"hybrid\"") && search["summary"].as_str().unwrap().contains("deploy steps"));
    let started = events.iter().find(|e| e["type"] == "session").unwrap();
    assert_eq!((&started["state"], &started["session"]), (&json!("started"), &json!("s1")));
    let note = events.iter().find(|e| e["type"] == "note").unwrap();
    assert_eq!((&note["text"], &note["agent"], &note["session"]), (&json!("Looking for the deploy steps"), &json!("claude-code"), &json!("s1")));
    let human = events.iter().find(|e| e["type"] == "event" && e["agent"] == "human").unwrap();
    assert_eq!((&human["event"], &human["item"]), (&json!("memory.created"), &json!("m1")));

    // atomad stop is not held up by the open stream.
    let resp = reqwest::Client::new().post(d.url("/shutdown")).bearer_auth(&d.token).send().await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let until = Instant::now() + Duration::from_secs(10);
    while d.child.try_wait().unwrap().is_none() {
        assert!(Instant::now() < until, "the daemon did not stop with an event stream open");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// `POST /shutdown`, then waits for the daemon to exit.
async fn stop(d: &mut Daemon) {
    let resp = reqwest::Client::new().post(d.url("/shutdown")).bearer_auth(&d.token).send().await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let until = Instant::now() + Duration::from_secs(15);
    while d.child.try_wait().unwrap().is_none() {
        assert!(Instant::now() < until, "the daemon did not stop");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn webhooks_get_the_sessions_closed_as_the_daemon_stops_and_starts() {
    let home = home("");
    let mut d = start(home.path(), &[]);
    d.ok(Method::POST, "/api/credentials", Some(json!({"kind": "api_key", "name": "ci", "scopes": ["brain:read"]}))).await;
    d.ok(Method::POST, "/api/webhooks", Some(json!({"key": "key-ci", "url": "http://127.0.0.1:9/hook", "events": ["session.ended"]}))).await;
    // A graceful stop with a session open: it is closed on the way out (s1).
    let client = d.mcp().await;
    tool(&client, "session_start", json!({"agent_name": "codex", "model": "test"})).await;
    stop(&mut d).await;
    drop(client);
    // A crash with a session open: the next start closes it before it serves (s2).
    let d = start(home.path(), &[]);
    let client = d.mcp().await;
    tool(&client, "session_start", json!({"agent_name": "codex", "model": "test"})).await;
    drop(d);
    drop(client);

    let d = start(home.path(), &[]);
    let ended = d.ok(Method::GET, "/api/timeline?types=session.ended", None).await;
    let mut want: Vec<String> = ended["events"].as_array().unwrap().iter().map(|e| e["id"].as_str().unwrap().to_string()).collect();
    assert_eq!(want.len(), 2, "{ended}");
    let queued = d.ok(Method::GET, "/api/webhooks/w1/deliveries", None).await;
    let mut have: Vec<String> = queued["deliveries"].as_array().unwrap().iter().map(|q| q["event"].as_str().unwrap().to_string()).collect();
    want.sort();
    have.sort();
    assert_eq!(have, want, "every session.ended is queued: {queued}");
}

/// Environment for git (and for the daemon running it) that keeps this machine's settings out.
type GitEnv = Vec<(&'static str, OsString)>;

/// A bare repo, its URL and the git environment; `None` (skipped) without git.
fn remote() -> Option<(TempDir, String, GitEnv)> {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("skipped: git is not on PATH");
        return None;
    }
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("gitconfig");
    fs::write(&cfg, "[init]\n\tdefaultBranch = main\n").unwrap();
    let env = vec![("GIT_CONFIG_GLOBAL", cfg.into_os_string()), ("GIT_CONFIG_NOSYSTEM", "1".into()), ("GIT_TERMINAL_PROMPT", "0".into())];
    let url = dir.path().join("brain.git").to_str().unwrap().to_string();
    let out = Command::new("git").args(["init", "-q", "--bare", &url]).envs(env.iter().map(|(k, v)| (k, v))).output().unwrap();
    assert!(out.status.success());
    Some((dir, url, env))
}

fn atomad(home: &Path, args: &[&str], env: &[(&str, OsString)]) -> (Option<i32>, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_atomad"))
        .args(args)
        .env("ATOMA_HOME", home)
        .env_remove("ATOMA_LOG")
        .env_remove("RUST_LOG")
        .envs(env.iter().map(|(k, v)| (k, v)))
        .output()
        .unwrap();
    (out.status.code(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

fn brain(home: &Path) -> Brain {
    Brain::open(home, Config { embedding_model: "hash".into(), ..Config::default() }).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn sync_from_the_api_only_pushes() {
    let Some((_remote, url, env)) = remote() else { return };
    let a = home(&format!("[sync]\nrepo = {}\n", toml_string(&url)));
    let d = start(a.path(), &env);
    d.ok(Method::POST, "/api/memories", Some(json!({"text": "Written on device A"}))).await;
    // An open session would leave how it ends on this device only.
    let client = d.mcp().await;
    tool(&client, "session_start", json!({"agent_name": "claude-code", "model": "test"})).await;
    let (status, err) = d.refused(Method::POST, "/api/sync", Some(json!({}))).await;
    assert!(status == StatusCode::CONFLICT && err.contains("open sessions"), "{err}");
    d.ok(Method::POST, "/api/sessions/s1/end", None).await;
    let pushed = d.ok(Method::POST, "/api/sync", None).await;
    assert_eq!(pushed["outcome"], "pushed", "{pushed}");
    let st = d.ok(Method::GET, "/api/status", None).await;
    assert_eq!(st["sync"]["repo"], url.as_str());
    assert!(st["sync"]["last_sync_at"].is_string());
    assert_eq!(d.ok(Method::POST, "/api/sync", Some(json!({"prefer": "local"}))).await["outcome"], "up_to_date");

    // Device B takes the brain, changes it and pushes; A would have to import.
    let b = home("");
    let (code, out) = atomad(b.path(), &["sync", "--repo", &url], &env);
    assert_eq!(code, Some(0), "{out}");
    brain(b.path()).human_create_memory(serde_json::from_value(json!({"text": "Written on device B"})).unwrap()).unwrap();
    let (code, out) = atomad(b.path(), &["sync"], &env);
    assert!(code == Some(0) && out.contains("pushed"), "{out}");
    let (status, v) = d.req(Method::POST, "/api/sync", None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{v}");
    assert!(v["fix"].as_str().unwrap().starts_with("stop the daemon, then atomad"), "{v}");
}

fn toml_string(s: &str) -> String {
    format!("'{s}'")
}

#[test]
fn restore_subcommand_swaps_in_a_snapshot() {
    let home = home("");
    let b = brain(home.path());
    b.human_create_memory(serde_json::from_value(json!({"text": "before the snapshot"})).unwrap()).unwrap();
    let name = b.snapshot_now().unwrap()["name"].as_str().unwrap().to_string();
    b.human_create_memory(serde_json::from_value(json!({"text": "after the snapshot"})).unwrap()).unwrap();
    drop(b);

    let (code, out) = atomad(home.path(), &["restore", &name], &[]);
    assert!(code == Some(1) && out.contains("--yes"), "{out}");
    for bad in ["../brain.db", "..\\brain.db", "sub/x.db", "nope.db", "brain.txt"] {
        let (code, out) = atomad(home.path(), &["restore", bad, "--yes"], &[]);
        assert!(code == Some(1) && out.contains("fix: "), "{bad}: {out}");
    }
    assert_eq!(atomad(home.path(), &["restore"], &[]).0, Some(2));

    let d = start(home.path(), &[]);
    let (code, out) = atomad(home.path(), &["restore", &name, "--yes"], &[]);
    assert!(code == Some(1) && out.contains("atomad is running"), "{out}");
    drop(d);

    let (code, out) = atomad(home.path(), &["restore", &name, "--yes"], &[]);
    assert!(code == Some(0) && out.contains(&format!("restored {name}")) && out.contains("previous brain is saved as"), "{out}");
    let b = brain(home.path());
    let texts: Vec<String> = b.memories(Default::default()).unwrap()["items"].as_array().unwrap().iter().map(|m| m["snippet"].as_str().unwrap().to_string()).collect();
    assert_eq!(texts, ["before the snapshot"]);
    let kinds: Vec<String> = b.snapshots().unwrap()["snapshots"].as_array().unwrap().iter().map(|s| s["kind"].as_str().unwrap().to_string()).collect();
    assert!(kinds.contains(&"pre-import".to_string()) && kinds.contains(&"manual".to_string()), "{kinds:?}");
}
