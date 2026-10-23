//! Credentials against a real daemon: an agent token acts only as its agent, revoked and expired
//! credentials get 401, API key scopes hold over MCP (and `/v1`, when it is served), `/api` is
//! the owner's alone, keys are rate limited, a scope request goes through the human's approval,
//! and refusals say the same thing whatever the server knows about the token.

use agentsuite_store::rusqlite::Connection;
use agentsuite_tests::{Client, DaemonGuard, call_tool, ok, ok_json};
use reqwest::{Method, StatusCode};
use rmcp::ServiceExt;
use rmcp::model::{ClientCapabilities, ClientConfig, GetPromptRequestParams, Implementation, ReadResourceRequestParams};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use serde_json::{Value, json};

/// A request with `token` as bearer: `(status, Retry-After, body)` (the body is JSON when it can
/// be, else a string; `/mcp` streams that answer 200 are not read).
async fn send(d: &DaemonGuard, method: Method, path: &str, token: &str, body: Option<Value>) -> (StatusCode, Option<String>, Value) {
    let mut r = reqwest::Client::new().request(method, format!("http://{}{path}", d.addr)).bearer_auth(token);
    if path == "/mcp" {
        r = r.header("accept", "application/json, text/event-stream");
    }
    if let Some(b) = body {
        r = r.json(&b);
    }
    let resp = r.send().await.unwrap();
    let (status, retry) = (resp.status(), resp.headers().get("retry-after").map(|v| v.to_str().unwrap().to_string()));
    if path == "/mcp" && status == StatusCode::OK {
        return (status, retry, Value::Null);
    }
    let text = resp.text().await.unwrap();
    (status, retry, serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

/// An MCP `initialize` with `token`: just the status and the error body.
async fn init(d: &DaemonGuard, token: &str) -> (StatusCode, Value) {
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "probe", "version": "1"}}});
    let (s, _, b) = send(d, Method::POST, "/mcp", token, Some(body)).await;
    (s, b)
}

/// Creates a credential as the owner and returns its row with the secret.
async fn create(d: &DaemonGuard, body: Value) -> Value {
    let (s, _, row) = send(d, Method::POST, "/api/credentials", &d.token, Some(body)).await;
    assert_eq!(s, StatusCode::OK, "{row}");
    row
}

async fn mcp(d: &DaemonGuard, token: &str) -> Client {
    let cfg = StreamableHttpClientTransportConfig::with_uri(d.url()).auth_header(token.to_string());
    let info = ClientConfig::new(ClientCapabilities::default(), Implementation::new("auth-test", "1.0"));
    info.serve(StreamableHttpClientTransport::from_config(cfg)).await.expect("MCP connects")
}

fn secret(row: &Value) -> String {
    row["secret"].as_str().unwrap().to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_token_acts_only_as_its_agent_and_never_on_the_owners_routes() {
    let d = DaemonGuard::start("hash");
    let alice = secret(&create(&d, json!({"kind": "agent", "agent": "alice"})).await);
    let c = mcp(&d, &alice).await;
    let (err, text) = call_tool(&c, "session_start", json!({"agent_name": "bob", "model": "m"})).await;
    assert!(err && text.contains("only as agent 'alice', not 'bob'") && text.contains(r#"fix: session_start({"agent_name":"alice""#), "{text}");
    ok(&c, "session_start", json!({"agent_name": "Alice", "model": "m"})).await;
    let id = ok_json(&c, "brain_remember", json!({"text": "Alice keeps the release checklist"})).await["id"].clone();
    let by: String = Connection::open(d.db()).unwrap().query_row("SELECT created_by FROM memories WHERE id = 1", [], |r| r.get(0)).unwrap();
    assert_eq!((id.as_str(), by.as_str()), (Some("m1"), "alice"));
    assert_eq!(Connection::open(d.db()).unwrap().query_row("SELECT count(*) FROM agents WHERE id = 'bob'", [], |r| r.get::<_, i64>(0)).unwrap(), 0);

    for (method, path) in [(Method::GET, "/api/status"), (Method::GET, "/api/credentials"), (Method::POST, "/api/approvals/a1/approve"), (Method::POST, "/shutdown")] {
        let (s, _, body) = send(&d, method, path, &alice, None).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{path}");
        let text = body.to_string();
        assert!(text.contains("agent tokens and API keys cannot use it") && text.contains("/mcp or /v1"), "{path}: {text}");
    }
    assert!(d.health()["pid"].is_number(), "the daemon is still up");
}

#[tokio::test(flavor = "multi_thread")]
async fn revoked_expired_and_unknown_tokens_get_one_answer() {
    let d = DaemonGuard::start("hash");
    let row = create(&d, json!({"kind": "api_key", "name": "ci", "scopes": ["brain:read"]})).await;
    let key = secret(&row);
    assert_eq!(init(&d, &key).await.0, StatusCode::OK);
    let (_, _, list) = send(&d, Method::GET, "/api/credentials", &d.token, None).await;
    let listed = list.to_string();
    assert!(!listed.contains(&key) && listed.contains(&key[..15]), "only the prefix is ever shown again: {listed}");
    assert!(list["credentials"][0]["last_used_at"].is_string(), "{list}");

    let expiring = secret(&create(&d, json!({"kind": "api_key", "name": "temp", "scopes": ["brain:read"], "expires_at": "2999-01-01"})).await);
    Connection::open(d.db()).unwrap().execute("UPDATE credentials SET expires_at = '2020-01-01T00:00:00.000Z' WHERE name = 'temp'", []).unwrap();
    let (s, _, revoked) = send(&d, Method::POST, &format!("/api/credentials/{}/revoke", row["id"]), &d.token, None).await;
    assert_eq!((s, revoked["status"].as_str()), (StatusCode::OK, Some("revoked")));

    // Revoked, expired, a near miss of a real key and of the owner token, and noise: one answer.
    let flip = |s: &str| format!("{}{}", &s[..s.len() - 1], if s.ends_with('0') { '1' } else { '0' });
    let mut answers = Vec::new();
    for t in [key.clone(), expiring, flip(&key), flip(&d.token), "as_agt_x".into(), "nope".into()] {
        let (s, body) = init(&d, &t).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "{t}");
        answers.push(body.as_str().unwrap().to_string());
    }
    assert!(answers.windows(2).all(|w| w[0] == w[1]), "{answers:#?}");
    let text = &answers[0];
    assert!(text.contains("unknown, revoked or expired") && text.contains("daemon.token") && text.contains("as_key_") && text.contains("\nfix: "), "{text}");
    assert_eq!(init(&d, &d.token).await.0, StatusCode::OK, "the owner is unaffected");
}

#[tokio::test(flavor = "multi_thread")]
async fn api_key_scopes_hold_and_the_human_approves_a_scope_request() {
    let d = DaemonGuard::start("hash");
    let key = secret(&create(&d, json!({"kind": "api_key", "name": "reader", "scopes": ["brain:read"]})).await);
    let c = mcp(&d, &key).await;
    let briefing = ok(&c, "session_start", json!({"agent_name": "key-reader", "model": "script"})).await;
    assert!(briefing.contains("agent key-reader · scopes brain:read\n"), "{briefing}");
    ok_json(&c, "brain_search", json!({"query": "release"})).await;
    for _ in 0..2 {
        let (err, text) = call_tool(&c, "brain_remember", json!({"text": "The reader wrote this"})).await;
        assert!(err && text.contains("needs scope brain:write") && text.contains("Approval a1 waits for the human"), "{text}");
    }
    let (_, _, pending) = send(&d, Method::GET, "/api/approvals?status=pending", &d.token, None).await;
    let list = pending["approvals"].as_array().unwrap();
    assert_eq!(list.len(), 1, "deduped while pending: {pending}");
    assert_eq!((list[0]["agent"].as_str(), list[0]["subject"].as_str()), (Some("key-reader"), Some("brain:write")));

    let (s, _, decided) = send(&d, Method::POST, "/api/approvals/a1/approve", &d.token, None).await;
    assert_eq!((s, decided["status"].as_str()), (StatusCode::OK, Some("approved")), "{decided}");
    let (s, _, again) = send(&d, Method::POST, "/api/approvals/a1/deny", &d.token, None).await;
    assert_eq!(s, StatusCode::CONFLICT, "{again}");
    ok_json(&c, "brain_remember", json!({"text": "The reader wrote this"})).await;
    let (_, _, timeline) = send(&d, Method::GET, "/api/timeline?types=approval.requested,approval.decided", &d.token, None).await;
    let types: Vec<&str> = timeline["events"].as_array().unwrap().iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert_eq!(types, ["approval.decided", "approval.requested"]);

    // Resources and prompts hold to the same scopes: a files-only key reads no brain content.
    let files_only = mcp(&d, &secret(&create(&d, json!({"kind": "api_key", "name": "ci", "scopes": ["files:ci"]})).await)).await;
    let e = files_only.read_resource(ReadResourceRequestParams::new("agentsuite://profile")).await.unwrap_err();
    assert!(e.to_string().contains("no session"), "{e}");
    let briefing = ok(&files_only, "session_start", json!({"agent_name": "key-ci", "model": "script"})).await;
    assert!(briefing.contains("needs scope brain:read") && !briefing.contains("## Core"), "{briefing}");
    let e = files_only.read_resource(ReadResourceRequestParams::new("agentsuite://entity/e1")).await.unwrap_err();
    assert!(e.to_string().contains("needs scope brain:read"), "{e}");
    let e = files_only.get_prompt(GetPromptRequestParams::new("daily-review")).await.unwrap_err();
    assert!(e.to_string().contains("needs scope brain:read"), "{e}");
    files_only.cancel().await.unwrap();

    // The same scopes over /v1, when the REST API is served.
    let (s, _, body) = send(&d, Method::GET, "/v1/brain/search?query=reader", &key, None).await;
    if s != StatusCode::NOT_FOUND {
        assert!(s.is_success(), "a read with brain:read: {s} {body}");
        let ro = secret(&create(&d, json!({"kind": "api_key", "name": "ro2", "scopes": ["brain:read"]})).await);
        let (s, _, body) = send(&d, Method::POST, "/v1/memories", &ro, Some(json!({"text": "Written over REST without brain:write"}))).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{body}");
        assert!(body.to_string().contains("needs scope brain:write"), "{body}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn api_keys_are_rate_limited() {
    let d = DaemonGuard::start("hash");
    let key = secret(&create(&d, json!({"kind": "api_key", "name": "burst", "scopes": ["brain:read"], "rate_limit_per_min": 3})).await);
    for _ in 0..3 {
        assert_eq!(init(&d, &key).await.0, StatusCode::OK);
    }
    let (s, retry, body) = send(&d, Method::POST, "/mcp", &key, Some(json!({}))).await;
    assert_eq!(s, StatusCode::TOO_MANY_REQUESTS, "{body}");
    let wait: u64 = retry.expect("Retry-After").parse().unwrap();
    assert!((1..=61).contains(&wait));
    assert!(body.as_str().unwrap().contains("3 requests per minute\nfix: retry in"), "{body}");
    // The guard runs only on routes that exist, so this needs the REST API to be served.
    let (s, _, body) = send(&d, Method::GET, "/v1/brain/search?query=x", &key, None).await;
    if s != StatusCode::NOT_FOUND {
        assert_eq!(s, StatusCode::TOO_MANY_REQUESTS, "{body}");
        assert_eq!(body["type"], "urn:agentsuite:problem:rate_limited", "/v1 refusals are problem details: {body}");
    }
    assert_eq!(init(&d, &d.token).await.0, StatusCode::OK, "the owner has no rate limit");
}
