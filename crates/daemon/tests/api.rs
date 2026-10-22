//! The viewer API (`/api`) on a real agentsuited: the guard on every route, each route's answer
//! and a bad input, live events over SSE after real MCP calls, sync that only pushes, and the
//! `restore` subcommand.

use std::ffi::OsString;
use std::fs;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use agentsuite_brain::{Brain, Config};
use reqwest::{Method, StatusCode};
use rmcp::model::CallToolRequestParams;
use rmcp::service::RunningService;
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::{RoleClient, ServiceExt};
use serde_json::{Value, json};
use tempfile::TempDir;

/// A running agentsuited, killed on drop.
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
    let mut child = Command::new(env!("CARGO_BIN_EXE_agentsuited"))
        .env("AGENTSUITE_HOME", home)
        .env_remove("AGENTSUITE_LOG")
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
            panic!("agentsuited exited ({s}): {}", fs::read_to_string(home.join("daemon.log")).unwrap());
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

const ROUTES: [(&str, &str); 22] = [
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
    fs::write(home.path().join("logs").join("agentsuited.log"), "a\nb\nc\n").unwrap();
    assert_eq!(d.ok(Method::GET, "/api/log?lines=2", None).await["lines"], json!(["b", "c"]));
    d.refused(Method::GET, "/api/log?lines=x", None).await;

    assert_eq!(d.ok(Method::POST, "/api/sessions/s1/end", None).await, json!({"ended": "s1"}));
    assert_eq!(d.refused(Method::POST, "/api/sessions/s1/end", None).await.0, StatusCode::CONFLICT);
    d.refused(Method::POST, "/api/sessions/m1/end", None).await;
    let s = d.ok(Method::GET, "/api/sessions?open=false", None).await;
    assert_eq!((&s["sessions"][0]["end_kind"], &s["sessions"][0]["summary"]), (&json!("human"), &json!("ended by the human")));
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

    // agentsuited stop is not held up by the open stream.
    let resp = reqwest::Client::new().post(d.url("/shutdown")).bearer_auth(&d.token).send().await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let until = Instant::now() + Duration::from_secs(10);
    while d.child.try_wait().unwrap().is_none() {
        assert!(Instant::now() < until, "the daemon did not stop with an event stream open");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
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

fn agentsuited(home: &Path, args: &[&str], env: &[(&str, OsString)]) -> (Option<i32>, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_agentsuited"))
        .args(args)
        .env("AGENTSUITE_HOME", home)
        .env_remove("AGENTSUITE_LOG")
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
    let (code, out) = agentsuited(b.path(), &["sync", "--repo", &url], &env);
    assert_eq!(code, Some(0), "{out}");
    brain(b.path()).human_create_memory(serde_json::from_value(json!({"text": "Written on device B"})).unwrap()).unwrap();
    let (code, out) = agentsuited(b.path(), &["sync"], &env);
    assert!(code == Some(0) && out.contains("pushed"), "{out}");
    let (status, v) = d.req(Method::POST, "/api/sync", None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{v}");
    assert!(v["fix"].as_str().unwrap().starts_with("stop the daemon, then agentsuited"), "{v}");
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

    let (code, out) = agentsuited(home.path(), &["restore", &name], &[]);
    assert!(code == Some(1) && out.contains("--yes"), "{out}");
    for bad in ["../brain.db", "..\\brain.db", "sub/x.db", "nope.db", "brain.txt"] {
        let (code, out) = agentsuited(home.path(), &["restore", bad, "--yes"], &[]);
        assert!(code == Some(1) && out.contains("fix: "), "{bad}: {out}");
    }
    assert_eq!(agentsuited(home.path(), &["restore"], &[]).0, Some(2));

    let d = start(home.path(), &[]);
    let (code, out) = agentsuited(home.path(), &["restore", &name, "--yes"], &[]);
    assert!(code == Some(1) && out.contains("agentsuited is running"), "{out}");
    drop(d);

    let (code, out) = agentsuited(home.path(), &["restore", &name, "--yes"], &[]);
    assert!(code == Some(0) && out.contains(&format!("restored {name}")) && out.contains("previous brain is saved as"), "{out}");
    let b = brain(home.path());
    let texts: Vec<String> = b.memories(Default::default()).unwrap()["items"].as_array().unwrap().iter().map(|m| m["snippet"].as_str().unwrap().to_string()).collect();
    assert_eq!(texts, ["before the snapshot"]);
    let kinds: Vec<String> = b.snapshots().unwrap()["snapshots"].as_array().unwrap().iter().map(|s| s["kind"].as_str().unwrap().to_string()).collect();
    assert!(kinds.contains(&"pre-import".to_string()) && kinds.contains(&"manual".to_string()), "{kinds:?}");
}
