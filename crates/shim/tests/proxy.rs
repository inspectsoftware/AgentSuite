//! Drives the real `agentsuite-mcp` binary against a mock `/mcp` server, and with no daemon at all.

use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};

#[derive(Clone, Default)]
struct Mock {
    log: Arc<Mutex<Vec<String>>>,
    gets: Arc<AtomicUsize>,
    /// Like a restarted daemon: sess-1 is unknown and `initialize` opens sess-2.
    restarted: Arc<AtomicBool>,
    stop: Arc<Notify>,
    server: Arc<Mutex<Option<JoinHandle<()>>>>,
}

impl Mock {
    fn session(&self) -> &'static str {
        if self.restarted.load(SeqCst) { "sess-2" } else { "sess-1" }
    }

    /// Like rmcp: 400 without a session id, 404 for one it does not know.
    fn refuse_session(&self, headers: &HeaderMap) -> Option<Response> {
        match header(headers, "mcp-session-id") {
            "" => Some((StatusCode::BAD_REQUEST, "Bad Request: Session ID is required").into_response()),
            sid if sid != self.session() => Some((StatusCode::NOT_FOUND, "Not Found: Session not found").into_response()),
            _ => None,
        }
    }

    /// Shuts the server down like `agentsuited stop`: the port is closed once this returns.
    async fn stop(&self) {
        self.stop.notify_one();
        let server = self.server.lock().unwrap().take().unwrap();
        server.await.unwrap();
    }
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or("")
}

fn authed(headers: &HeaderMap) -> bool {
    header(headers, "authorization") == "Bearer test-token"
}

async fn on_post(State(mock): State<Mock>, headers: HeaderMap, body: String) -> Response {
    if !authed(&headers) {
        return (StatusCode::UNAUTHORIZED, "bad token").into_response();
    }
    let msg: Value = serde_json::from_str(&body).unwrap();
    let method = msg["method"].as_str().unwrap_or("");
    let (sid, version) = (header(&headers, "mcp-session-id"), header(&headers, "mcp-protocol-version"));
    mock.log.lock().unwrap().push(format!("POST {method} sid={sid} v={version}"));
    let id = &msg["id"];
    if method != "initialize"
        && let Some(refused) = mock.refuse_session(&headers)
    {
        return refused;
    }
    match method {
        "initialize" => {
            let result = json!({"protocolVersion": "2025-06-18", "capabilities": {}, "serverInfo": {"name": "mock", "version": "0"}});
            let reply = json!({"jsonrpc": "2.0", "id": id, "result": result});
            // A priming event without data, a comment and a retry field come first: all skipped.
            let body = format!("id: 0\nretry: 3000\ndata:\n\n: keep-alive\n\nevent: message\ndata: {reply}\n\n");
            ([("content-type", "text/event-stream"), ("mcp-session-id", mock.session())], body).into_response()
        }
        m if m.starts_with("notifications/") => StatusCode::ACCEPTED.into_response(),
        "tools/list" => {
            // CRLF endings and one payload split over two data lines.
            let body = format!("data: {{\"jsonrpc\":\"2.0\",\"id\":{id},\r\ndata: \"result\":{{\"tools\":[]}}}}\r\n\r\n");
            ([("content-type", "text/event-stream")], body).into_response()
        }
        // Like rmcp: an unknown method is a 404 carrying a JSON-RPC error.
        _ => {
            let reply = json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "Method not found"}});
            (StatusCode::NOT_FOUND, [("content-type", "application/json")], reply.to_string()).into_response()
        }
    }
}

async fn on_get(State(mock): State<Mock>, headers: HeaderMap) -> Response {
    if !authed(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    mock.log.lock().unwrap().push(format!("GET sid={}", header(&headers, "mcp-session-id")));
    if let Some(refused) = mock.refuse_session(&headers) {
        return refused;
    }
    if mock.gets.fetch_add(1, SeqCst) > 0 {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let note = json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"});
    ([("content-type", "text/event-stream")], format!("data: {note}\n\n")).into_response()
}

async fn on_delete(State(mock): State<Mock>, headers: HeaderMap) -> StatusCode {
    if !authed(&headers) {
        return StatusCode::UNAUTHORIZED;
    }
    mock.log.lock().unwrap().push(format!("DELETE sid={}", header(&headers, "mcp-session-id")));
    StatusCode::OK
}

async fn start_mock() -> (Mock, String) {
    let mock = Mock::default();
    let app = Router::new()
        .route("/mcp", post(on_post).get(on_get).delete(on_delete))
        .with_state(mock.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let stop = mock.stop.clone();
    let server = axum::serve(listener, app).with_graceful_shutdown(async move { stop.notified().await });
    *mock.server.lock().unwrap() = Some(tokio::spawn(async move { server.await.unwrap() }));
    (mock, url)
}

/// The shim with an isolated home and a daemon binary that does not exist, so no test ever
/// starts a real daemon.
fn shim(args: &[&str], home: &Path) -> (Child, ChildStdin, Lines<BufReader<ChildStdout>>) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_agentsuite-mcp"))
        .args(args)
        .env("AGENTSUITE_HOME", home)
        .env("AGENTSUITE_DAEMON_BIN", home.join("no-such-agentsuited"))
        .env_remove("AGENTSUITE_TOKEN")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let stdin = child.stdin.take().unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap()).lines();
    (child, stdin, stdout)
}

async fn send(stdin: &mut ChildStdin, msg: Value) {
    stdin.write_all(format!("{msg}\r\n").as_bytes()).await.unwrap();
    stdin.flush().await.unwrap();
}

async fn next(stdout: &mut Lines<BufReader<ChildStdout>>) -> Value {
    let line = timeout(Duration::from_secs(10), stdout.next_line())
        .await
        .expect("no stdout line within 10 s")
        .unwrap()
        .expect("stdout closed");
    serde_json::from_str(&line).unwrap_or_else(|e| panic!("stdout line is not JSON ({e}): {line}"))
}

async fn exit_ok(mut child: Child, stdin: ChildStdin) {
    drop(stdin);
    let status = timeout(Duration::from_secs(10), child.wait()).await.expect("shim did not exit").unwrap();
    assert!(status.success(), "{status}");
}

fn initialize(id: u64) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "initialize", "params": {
        "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "test", "version": "0"}}})
}

#[tokio::test]
async fn proxies_a_session() {
    let (mock, url) = start_mock().await;
    let home = tempfile::tempdir().unwrap();
    let (child, mut stdin, mut stdout) = shim(&["--url", &url, "--token", "test-token"], home.path());

    send(&mut stdin, initialize(1)).await;
    let init = next(&mut stdout).await;
    assert_eq!((&init["id"], &init["result"]["protocolVersion"]), (&json!(1), &json!("2025-06-18")));

    send(&mut stdin, json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).await;
    send(&mut stdin, json!({"jsonrpc": "2.0", "id": 2, "method": "no/such/method"})).await;
    // The 404 JSON-RPC answer and the GET stream's notification, in either order.
    let mut got = [next(&mut stdout).await, next(&mut stdout).await];
    got.sort_by_key(|v| v["id"].is_null());
    assert_eq!((&got[0]["id"], &got[0]["error"]["code"]), (&json!(2), &json!(-32601)));
    assert_eq!(got[1], json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"}));

    send(&mut stdin, json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list"})).await;
    assert_eq!(next(&mut stdout).await, json!({"jsonrpc": "2.0", "id": 3, "result": {"tools": []}}));

    exit_ok(child, stdin).await;
    assert!(stdout.next_line().await.unwrap().is_none(), "nothing else on stdout");
    let log = mock.log.lock().unwrap().clone();
    assert_eq!(log[0], "POST initialize sid= v=");
    for want in [
        "POST notifications/initialized sid=sess-1 v=2025-06-18",
        "POST no/such/method sid=sess-1 v=2025-06-18",
        "POST tools/list sid=sess-1 v=2025-06-18", // the 404 above did not drop the session
        "GET sid=sess-1",
        "DELETE sid=sess-1",
    ] {
        assert!(log.iter().any(|l| l == want), "missing {want:?} in {log:#?}");
    }
}

#[tokio::test]
async fn wrong_token_gets_a_teaching_error() {
    let (_mock, url) = start_mock().await;
    let home = tempfile::tempdir().unwrap();
    let (child, mut stdin, mut stdout) = shim(&["--url", &url, "--token", "wrong"], home.path());
    send(&mut stdin, initialize(1)).await;
    let reply = next(&mut stdout).await;
    assert_eq!((&reply["id"], &reply["error"]["code"]), (&json!(1), &json!(-32000)));
    let msg = reply["error"]["message"].as_str().unwrap();
    assert!(msg.contains("(401)") && msg.contains("daemon.token") && msg.contains("\nfix: "), "{msg}");
    exit_ok(child, stdin).await;
}

#[tokio::test]
async fn missing_daemon_is_an_error_not_a_hang() {
    let home = tempfile::tempdir().unwrap();
    // Point the default address at a closed port so a daemon running on this machine is not found.
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    std::fs::write(home.path().join("config.toml"), format!("[server]\nbind = \"127.0.0.1:{port}\"\n")).unwrap();
    let (child, mut stdin, mut stdout) = shim(&[], home.path());
    for (id, msg) in [(1, initialize(1)), (2, json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}))] {
        let started = Instant::now();
        send(&mut stdin, msg).await;
        let reply = next(&mut stdout).await;
        assert!(started.elapsed() < Duration::from_secs(5), "took {:?}", started.elapsed());
        assert_eq!((&reply["id"], &reply["error"]["code"]), (&json!(id), &json!(-32000)));
        let msg = reply["error"]["message"].as_str().unwrap();
        assert!(msg.contains("AGENTSUITE_DAEMON_BIN") && msg.contains("\nfix: "), "{msg}");
    }
    exit_ok(child, stdin).await;
}

fn tools_list(id: u64) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "tools/list"})
}

/// The error every request gets once the daemon lost the session.
async fn assert_session_ended(stdout: &mut Lines<BufReader<ChildStdout>>, id: u64) {
    let reply = next(stdout).await;
    assert_eq!((&reply["id"], &reply["error"]["code"]), (&json!(id), &json!(-32000)), "{reply}");
    let msg = reply["error"]["message"].as_str().unwrap();
    assert!(msg.starts_with("the MCP session ended") && msg.contains("
fix: restart this MCP client"), "{msg}");
}

#[tokio::test]
async fn stopped_daemon_ends_the_session_without_starting_one() {
    let (mock, url) = start_mock().await;
    let home = tempfile::tempdir().unwrap();
    let (child, mut stdin, mut stdout) = shim(&["--url", &url, "--token", "test-token"], home.path());
    send(&mut stdin, initialize(1)).await;
    next(&mut stdout).await;
    send(&mut stdin, tools_list(2)).await;
    assert_eq!(next(&mut stdout).await["result"], json!({"tools": []}));

    mock.stop().await;
    // Refused with a session: no autostart (which would fail on the missing AGENTSUITE_DAEMON_BIN),
    // and every later request gets the same answer.
    for id in [3, 4] {
        send(&mut stdin, tools_list(id)).await;
        assert_session_ended(&mut stdout, id).await;
    }
    exit_ok(child, stdin).await;
}

#[tokio::test]
async fn restarted_daemon_ends_the_session_until_initialize() {
    let (mock, url) = start_mock().await;
    let home = tempfile::tempdir().unwrap();
    let (child, mut stdin, mut stdout) = shim(&["--url", &url, "--token", "test-token"], home.path());
    send(&mut stdin, initialize(1)).await;
    next(&mut stdout).await;
    send(&mut stdin, json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).await;
    // The first GET stream delivers one notification and ends; the shim reconnects after 1 s.
    assert_eq!(next(&mut stdout).await["method"], "notifications/tools/list_changed");

    mock.restarted.store(true, SeqCst);
    for id in [2, 3] {
        send(&mut stdin, tools_list(id)).await;
        assert_session_ended(&mut stdout, id).await;
    }
    sleep(Duration::from_millis(1500)).await; // past the GET reconnect, which must not happen
    send(&mut stdin, initialize(4)).await;
    assert_eq!(next(&mut stdout).await["id"], 4);
    send(&mut stdin, tools_list(5)).await;
    assert_eq!(next(&mut stdout).await, json!({"jsonrpc": "2.0", "id": 5, "result": {"tools": []}}));

    exit_ok(child, stdin).await;
    let log = mock.log.lock().unwrap().clone();
    let without_session = |l: &&String| l.ends_with("sid=") || (l.contains(" sid= ") && !l.starts_with("POST initialize"));
    assert!(!log.iter().any(|l| without_session(&l)), "sent without a session: {log:#?}");
    // Request 3 was answered by the shim; request 5 went out on the new session.
    assert_eq!(log.iter().filter(|l| l.starts_with("POST tools/list")).collect::<Vec<_>>(), [
        "POST tools/list sid=sess-1 v=2025-06-18",
        "POST tools/list sid=sess-2 v=2025-06-18"
    ]);
    assert!(log.iter().any(|l| l == "DELETE sid=sess-2"), "{log:#?}");
}
