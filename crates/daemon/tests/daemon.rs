//! agentsuited as a real process: startup files, /health, the /mcp guards and a real MCP client.

use std::fs;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use rmcp::model::{CallToolRequestParams, CallToolResult};
use rmcp::service::RunningService;
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::{RoleClient, ServiceExt};
use serde_json::{Value, json};
use tempfile::TempDir;

/// A child process killed on drop, so a failed assertion never leaks a daemon.
struct Proc(Child);

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A running agentsuited in a temp home (the process dies before the home is deleted).
struct Daemon {
    proc: Proc,
    home: TempDir,
    addr: String,
    token: String,
}

fn spawn(home: &Path, args: &[&str], log: &str) -> Proc {
    let out = fs::File::create(home.join(log)).unwrap();
    Command::new(env!("CARGO_BIN_EXE_agentsuited"))
        .args(args)
        .env("AGENTSUITE_HOME", home)
        .env_remove("AGENTSUITE_LOG")
        .env_remove("RUST_LOG")
        .stdin(Stdio::null())
        .stdout(out.try_clone().unwrap())
        .stderr(out)
        .spawn()
        .map(Proc)
        .unwrap()
}

fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(20);
    while !f() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn start() -> Daemon {
    let home = tempfile::tempdir().unwrap();
    fs::write(home.path().join("config.toml"), "[server]\nbind = \"127.0.0.1:0\"\n[embedding]\nmodel = \"hash\"\n").unwrap();
    let mut child = spawn(home.path(), &[], "daemon.log");
    let addr_file = home.path().join("daemon.addr");
    wait_for("daemon.addr", || {
        if let Ok(Some(status)) = child.0.try_wait() {
            panic!("agentsuited exited ({status}): {}", fs::read_to_string(home.path().join("daemon.log")).unwrap());
        }
        fs::read_to_string(&addr_file).is_ok_and(|a| !a.is_empty())
    });
    let addr = fs::read_to_string(&addr_file).unwrap();
    let token = fs::read_to_string(home.path().join("daemon.token")).unwrap();
    Daemon { proc: child, home, addr, token }
}

async fn post_mcp(d: &Daemon, headers: &[(&str, String)]) -> reqwest::Response {
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "curl", "version": "1"}}});
    let mut req = reqwest::Client::new()
        .post(format!("http://{}/mcp", d.addr))
        .header("accept", "application/json, text/event-stream")
        .json(&body);
    for (k, v) in headers {
        req = req.header(*k, v);
    }
    req.send().await.unwrap()
}

#[tokio::test]
async fn startup_files_health_and_mcp_guards() {
    let d = start();
    assert_eq!(d.token.len(), 64);
    assert!(d.token.bytes().all(|b| b.is_ascii_hexdigit()));
    let log = d.home.path().join("daemon.log");
    wait_for("the startup log line", || fs::read_to_string(&log).unwrap().contains("startup: ready in"));

    let health: Value = reqwest::get(format!("http://{}/health", d.addr)).await.unwrap().json().await.unwrap();
    assert_eq!(health["service"], "agentsuited");
    assert_eq!(health["addr"], d.addr.as_str());
    assert_eq!(health["pid"], d.proc.0.id());
    assert_eq!(health["model"], "hash");

    let bearer = format!("Bearer {}", d.token);
    let no_token = post_mcp(&d, &[]).await;
    assert_eq!(no_token.status(), 401);
    let body = no_token.text().await.unwrap();
    assert!(body.contains("daemon.token") && body.contains("Authorization: Bearer"), "{body}");
    assert_eq!(post_mcp(&d, &[("authorization", "Bearer nope".into())]).await.status(), 401);

    let bad_origin = post_mcp(&d, &[("authorization", bearer.clone()), ("origin", "http://evil.example".into())]).await;
    assert_eq!(bad_origin.status(), 403);
    let port = d.addr.rsplit(':').next().unwrap();
    let bad_host = post_mcp(&d, &[("authorization", bearer.clone()), ("host", format!("evil.example:{port}"))]).await;
    assert_eq!(bad_host.status(), 403);
    assert!(bad_host.text().await.unwrap().contains("DNS-rebinding"));

    let ok = post_mcp(&d, &[("authorization", bearer.clone()), ("origin", format!("http://localhost:{port}"))]).await;
    assert_eq!(ok.status(), 200);
    assert!(ok.headers().contains_key("mcp-session-id"));

    // /shutdown (agentsuited stop) sits behind the same guard.
    let shutdown = format!("http://{}/shutdown", d.addr);
    let http = reqwest::Client::new();
    let no_token = http.post(&shutdown).send().await.unwrap();
    assert_eq!(no_token.status(), 401);
    assert!(no_token.text().await.unwrap().contains("bearer token for /shutdown"));
    let from_page = http.post(&shutdown).header("authorization", &bearer).header("origin", "http://evil.example").send().await.unwrap();
    assert_eq!(from_page.status(), 403);
    assert!(reqwest::get(format!("http://{}/health", d.addr)).await.unwrap().status().is_success(), "still running");
}

async fn call(client: &RunningService<RoleClient, ()>, tool: &str, args: Value) -> CallToolResult {
    let Value::Object(args) = args else { panic!("args must be an object") };
    let r = client.call_tool(CallToolRequestParams::new(tool.to_string()).with_arguments(args)).await.unwrap();
    assert_eq!(r.is_error, Some(false), "{tool}: {:?}", r.content);
    r
}

fn text(r: &CallToolResult) -> &str {
    &r.content[0].as_text().unwrap().text
}

#[tokio::test(flavor = "multi_thread")]
async fn real_mcp_client_round_trip() {
    let d = start();
    let config = StreamableHttpClientTransportConfig::with_uri(format!("http://{}/mcp", d.addr)).auth_header(d.token.clone());
    let client = ().serve(StreamableHttpClientTransport::from_config(config)).await.unwrap();
    assert_eq!(client.peer_info().unwrap().server_info.as_ref().unwrap().name, "agentsuite");

    let briefing = call(&client, "session_start", json!({"agent_name": "claude-code", "model": "test"})).await;
    assert!(text(&briefing).contains("# AgentSuite briefing"));
    let saved = call(&client, "brain_remember", json!({"text": "The staging database is backed up nightly at 02:00"})).await;
    let id = serde_json::from_str::<Value>(text(&saved)).unwrap()["id"].as_str().unwrap().to_string();
    let found = call(&client, "brain_search", json!({"query": "staging backups"})).await;
    let found: Value = serde_json::from_str(text(&found)).unwrap();
    assert_eq!(found["results"][0]["id"], id.as_str());

    // Closing the client sends DELETE; the daemon then auto-ends the brain session.
    client.cancel().await.unwrap();
    let health = format!("http://{}/health", d.addr);
    let mut open = 1;
    for _ in 0..250 {
        let h: Value = reqwest::get(&health).await.unwrap().json().await.unwrap();
        open = h["sessions_open"].as_i64().unwrap();
        if open == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(open, 0, "session still open after the client disconnected");
}

#[test]
fn a_daemon_waits_while_an_import_holds_the_home_lock() {
    let home = tempfile::tempdir().unwrap();
    fs::write(home.path().join("config.toml"), "[server]\nbind = \"127.0.0.1:0\"\n[embedding]\nmodel = \"hash\"\n").unwrap();
    let lock = fs::File::options().create(true).truncate(false).write(true).open(home.path().join("daemon.lock")).unwrap();
    lock.lock().unwrap();
    let mut child = spawn(home.path(), &[], "daemon.log");
    std::thread::sleep(Duration::from_millis(1500));
    let log = || fs::read_to_string(home.path().join("daemon.log")).unwrap();
    assert!(child.0.try_wait().unwrap().is_none(), "gave up while the lock was held: {}", log());
    drop(lock);
    wait_for("daemon.addr", || fs::read_to_string(home.path().join("daemon.addr")).is_ok_and(|a| !a.is_empty()));
    assert!(child.0.try_wait().unwrap().is_none(), "{}", log());
}

#[test]
fn second_daemon_on_same_addr_exits_zero_and_bad_config_fails() {
    let d = start();
    // Another home's daemon on the same port: the port probe answers (same home: tests/sync.rs).
    let other = tempfile::tempdir().unwrap();
    let mut second = spawn(other.path(), &["--bind", &d.addr], "second.log");
    let mut status = None;
    wait_for("the second daemon to exit", || {
        status = second.0.try_wait().unwrap();
        status.is_some()
    });
    let out = fs::read_to_string(other.path().join("second.log")).unwrap();
    assert!(status.unwrap().success(), "{out}");
    assert!(out.contains(&format!("agentsuited is already running on {}", d.addr)), "{out}");

    let bad = tempfile::tempdir().unwrap();
    fs::write(bad.path().join("config.toml"), "[server\nbind = 1\n").unwrap();
    let mut child = spawn(bad.path(), &[], "daemon.log");
    let mut status = None;
    wait_for("the misconfigured daemon to exit", || {
        status = child.0.try_wait().unwrap();
        status.is_some()
    });
    let out = fs::read_to_string(bad.path().join("daemon.log")).unwrap();
    assert!(!status.unwrap().success());
    assert!(out.contains("config.toml") && out.contains("fix:"), "{out}");
}
