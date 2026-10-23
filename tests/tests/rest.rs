//! The public REST API `/v1` against a real daemon: the curl-demo sequence over HTTP gives the
//! same outcomes as over MCP; two agents (one per front door) on one project never lose an
//! update; a scope request goes through the human's approval and the retry succeeds; errors are
//! problem details whose fix is a REST request; the docs need no token; and the demo scripts
//! themselves run clean.

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use agentsuite_tests::{Client, DaemonGuard, call_tool, ok, ok_json};
use reqwest::header::HeaderMap;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

/// A `/v1` client: bearer token plus, once set, the `AgentSuite-Session` header.
struct Rest {
    base: String,
    token: String,
    session: Option<String>,
    http: reqwest::Client,
}

struct Resp {
    status: StatusCode,
    headers: HeaderMap,
    /// JSON when the body is JSON, else a string.
    body: Value,
}

impl Resp {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }

    fn ok(self) -> Value {
        assert!(self.status.is_success(), "{} {}", self.status, self.body);
        self.body
    }
}

impl Rest {
    fn new(d: &DaemonGuard, token: &str) -> Self {
        Self { base: format!("http://{}", d.addr), token: token.into(), session: None, http: reqwest::Client::new() }
    }

    async fn send(&self, method: Method, path: &str, json: Option<Value>, raw: Option<(&str, Option<&str>)>) -> Resp {
        let mut r = self.http.request(method, format!("{}{path}", self.base)).bearer_auth(&self.token);
        if let Some(s) = &self.session {
            r = r.header("AgentSuite-Session", s);
        }
        if let Some(b) = json {
            r = r.json(&b);
        }
        if let Some((content, etag)) = raw {
            r = r.header("content-type", "text/markdown").body(content.to_string());
            if let Some(e) = etag {
                r = r.header("if-match", format!("\"{e}\""));
            }
        }
        let resp = r.send().await.unwrap();
        let (status, headers) = (resp.status(), resp.headers().clone());
        let text = resp.text().await.unwrap();
        Resp { status, headers, body: serde_json::from_str(&text).unwrap_or(Value::String(text)) }
    }

    async fn get(&self, path: &str) -> Resp {
        self.send(Method::GET, path, None, None).await
    }

    async fn post(&self, path: &str, body: Value) -> Resp {
        self.send(Method::POST, path, Some(body), None).await
    }

    async fn patch(&self, path: &str, body: Value) -> Resp {
        self.send(Method::PATCH, path, Some(body), None).await
    }

    async fn put(&self, path: &str, content: &str, etag: Option<&str>) -> Resp {
        self.send(Method::PUT, path, None, Some((content, etag))).await
    }
}

/// `v` with clock times masked (`14:30:05.123` → `00:00:00.000`): two runs differ only there.
fn masked(v: &Value) -> Value {
    match v {
        Value::String(s) => {
            let mut c: Vec<char> = s.chars().collect();
            let digit = |c: &[char], i: usize| c.get(i).is_some_and(char::is_ascii_digit);
            for i in 0..c.len() {
                if digit(&c, i) && digit(&c, i + 1) && c.get(i + 2) == Some(&':') && digit(&c, i + 3) && digit(&c, i + 4) {
                    for j in [i, i + 1, i + 3, i + 4] {
                        c[j] = '0';
                    }
                }
                if c[i] == '.' && i >= 3 && c[i - 3] == ':' && digit(&c, i - 1) {
                    let mut j = i + 1;
                    while digit(&c, j) {
                        c[j] = '0';
                        j += 1;
                    }
                }
            }
            Value::String(c.into_iter().collect())
        }
        Value::Array(a) => a.iter().map(masked).collect(),
        Value::Object(o) => o.iter().map(|(k, v)| (k.clone(), masked(v))).collect(),
        other => other.clone(),
    }
}

fn same(step: &str, mcp: &Value, rest: &Value) {
    assert_eq!(masked(mcp), masked(rest), "{step}: MCP and REST differ");
}

/// The MCP error's message (before its fix line) next to the problem's detail.
async fn same_error(step: &str, c: &Client, tool: &str, args: Value, rest: &Resp) -> String {
    let (err, text) = call_tool(c, tool, args).await;
    assert!(err, "{step}: MCP call succeeded: {text}");
    assert_eq!(rest.header("content-type"), Some("application/problem+json"), "{step}: {}", rest.body);
    let message = text.split("\nfix: ").next().unwrap();
    assert_eq!(rest.body["detail"].as_str(), Some(message), "{step}");
    rest.body["fix"].as_str().unwrap().to_string()
}

/// Approves pending approval `id` as the human (the owner's `/api`).
async fn approve(d: &DaemonGuard, id: &str) {
    Rest::new(d, &d.token).post(&format!("/api/approvals/{id}/approve"), json!({})).await.ok();
}

/// Reads an SSE response until `want` has been seen (or 10 s pass); returns all text read.
async fn read_events(resp: &mut reqwest::Response, want: &str) -> String {
    let mut text = String::new();
    let until = Instant::now() + Duration::from_secs(10);
    while !text.contains(want) && Instant::now() < until {
        match tokio::time::timeout(Duration::from_secs(1), resp.chunk()).await {
            Ok(Ok(Some(b))) => text.push_str(&String::from_utf8_lossy(&b)),
            Ok(_) => break,
            Err(_) => {}
        }
    }
    text
}

#[tokio::test(flavor = "multi_thread")]
async fn the_curl_demo_over_rest_matches_the_same_calls_over_mcp() {
    let (dm, dr) = (DaemonGuard::start("hash"), DaemonGuard::start("hash"));
    let c = dm.http_client("demo-test").await;
    let mut r = Rest::new(&dr, &dr.token);

    let start = json!({"agent_name": "demo", "model": "test-model", "purpose": "curl demo", "project": "demo"});
    let briefing = ok(&c, "session_start", start.clone()).await;
    let opened = r.post("/v1/sessions", start).await;
    assert_eq!(opened.status, StatusCode::CREATED);
    assert_eq!(opened.header("agentsuite-session"), Some("s1"));
    same("session_start", &json!(briefing), &opened.body["briefing"]);
    r.session = Some(opened.body["session"].as_str().unwrap().to_string());

    let remember = json!({"text": "The demo service listens on port 8080", "tags": ["demo"]});
    let created = r.post("/v1/memories", remember.clone()).await;
    assert_eq!(created.status, StatusCode::CREATED);
    same("remember", &ok_json(&c, "brain_remember", remember).await, &created.body);
    same(
        "search",
        &ok_json(&c, "brain_search", json!({"query": "demo port", "limit": 3})).await,
        &r.get("/v1/brain/search?query=demo%20port&limit=3").await.ok(),
    );
    let entity = json!({"name": "demo-db", "kind": "tool", "summary": "The demo database"});
    same("entity", &ok_json(&c, "brain_link", json!({"entities": [entity]})).await, &r.post("/v1/entities", entity).await.ok());
    let link = json!({"from": "demo", "to": "demo-db", "rel": "depends_on"});
    same("link", &ok_json(&c, "brain_link", json!({"links": [link]})).await, &r.post("/v1/links", link).await.ok());

    // Files: the scope request goes to the human on both daemons; approved, the retry works.
    let file = "/v1/files/demo/notes/plan.md";
    let write = |text: &str| json!({"project": "demo", "path": "notes/plan.md", "text": text});
    let denied = r.put(file, "# Plan\n", None).await;
    assert_eq!(denied.status, StatusCode::FORBIDDEN);
    let fix = same_error("scope", &c, "files_write", write("# Plan\n"), &denied).await;
    assert_eq!(fix, r#"retry this call once a1 is approved; POST /v1/call/brain_get {"id":"a1"} shows its status"#);
    approve(&dm, "a1").await;
    approve(&dr, "a1").await;
    same("create", &ok_json(&c, "files_write", write("# Plan\n")).await, &r.put(file, "# Plan\n", None).await.ok());
    let read = ok_json(&c, "files_read", json!({"project": "demo", "path": "notes/plan.md"})).await;
    let got = r.get(file).await;
    let etag = read["etag"].as_str().unwrap().to_string();
    assert_eq!(got.header("etag"), Some(format!("\"{etag}\"").as_str()));
    same("read", &read, &got.body);
    let mut replace = write("# Plan\n- ship\n");
    replace["mode"] = "overwrite".into();
    replace["if_match"] = etag.clone().into();
    same("overwrite", &ok_json(&c, "files_write", replace.clone()).await, &r.put(file, "# Plan\n- ship\n", Some(&etag)).await.ok());
    let stale = r.put(file, "# lost\n", Some(&etag)).await;
    assert_eq!(stale.status, StatusCode::CONFLICT);
    let fix = same_error("stale etag", &c, "files_write", replace, &stale).await;
    assert_eq!(fix, "GET /v1/files/demo/notes/plan.md, then retry with its etag as if_match");

    // Tasks, with the event stream open (the owner needs no session for it).
    let mut events = r.http.get(format!("{}/v1/events?types=task.created,task.claimed,task.changed&project=demo", r.base)).bearer_auth(&r.token).send().await.unwrap();
    assert_eq!(events.headers()["content-type"], "text/event-stream");
    let task = json!({"title": "Ship the demo", "priority": 2});
    let made = r.post("/v1/tasks", task.clone()).await;
    assert_eq!(made.status, StatusCode::CREATED);
    same("task", &ok_json(&c, "tasks_update", task).await, &made.body);
    same("claim", &ok_json(&c, "tasks_claim", json!({"id": "k1", "minutes": 30})).await, &r.post("/v1/tasks/k1/claim", json!({"minutes": 30})).await.ok());
    same("done", &ok_json(&c, "tasks_update", json!({"id": "k1", "status": "done"})).await, &r.patch("/v1/tasks/k1", json!({"status": "done"})).await.ok());
    let seen = read_events(&mut events, "event: task.changed").await;
    for e in ["event: task.created\nid: t", "event: task.claimed", "event: task.changed"] {
        assert!(seen.contains(e), "{e} in {seen}");
    }
    assert!(seen.contains(r#""agent":"demo""#) && seen.contains(r#""entity":"e1""#), "{seen}");

    same(
        "timeline",
        &ok_json(&c, "timeline_query", json!({"limit": 30})).await,
        &r.get("/v1/timeline?limit=30").await.ok(),
    );
    let end = json!({"summary": "Ran the demo", "learned": ["The /v1 API mirrors the MCP tools"], "next": ["Try /docs"]});
    let sid = r.session.clone().unwrap();
    same("end", &ok_json(&c, "session_end", end.clone()).await, &r.post(&format!("/v1/sessions/{sid}/end"), end).await.ok());
    let gone = r.get("/v1/tasks").await;
    assert_eq!(gone.status, StatusCode::NOT_FOUND, "an ended session is gone: {}", gone.body);
}

#[tokio::test(flavor = "multi_thread")]
async fn two_agents_on_one_project_one_per_front_door_never_lose_an_update() {
    let d = DaemonGuard::start("hash");
    let owner = Rest::new(&d, &d.token);
    let alpha = d.http_client("alpha").await;
    ok(&alpha, "session_start", json!({"agent_name": "alpha", "model": "m", "project": "shared"})).await;
    let key = owner.post("/api/credentials", json!({"kind": "api_key", "name": "beta", "scopes": ["brain:read", "brain:write"]})).await.ok();
    // No AgentSuite-Session header: the key's implicit session.
    let beta = Rest::new(&d, key["secret"].as_str().unwrap());

    // Scope request → approval in /api/approvals → approve → retry succeeds.
    let path = "/v1/files/shared/notes/shared.md";
    let denied = beta.put(path, "beta v1\n", None).await;
    assert_eq!(denied.status, StatusCode::FORBIDDEN, "{}", denied.body);
    assert_eq!(denied.body["type"], "urn:agentsuite:problem:forbidden");
    assert!(denied.body["detail"].as_str().unwrap().contains("needs scope files:shared") && denied.body["detail"].as_str().unwrap().contains("Approval a1"));
    let implicit = denied.header("agentsuite-session").expect("the implicit session is named").to_string();
    let pending = owner.get("/api/approvals?status=pending").await.ok();
    assert_eq!((pending["approvals"][0]["agent"].as_str(), pending["approvals"][0]["subject"].as_str()), (Some("key-beta"), Some("files:shared")));
    approve(&d, "a1").await;
    let v1 = beta.put(path, "beta v1\n", None).await.ok();
    let (err, _) = call_tool(&alpha, "files_write", json!({"path": "notes/shared.md", "text": "a"})).await;
    assert!(err, "alpha has no files scope yet");
    approve(&d, "a2").await;

    // Both write the same file: whoever holds a stale etag gets a Conflict, never a lost update.
    let (err, text) = call_tool(&alpha, "files_write", json!({"path": "notes/shared.md", "text": "alpha\n"})).await;
    assert!(err && text.contains("already exists"), "{text}");
    let e1 = ok_json(&alpha, "files_read", json!({"path": "notes/shared.md"})).await["etag"].as_str().unwrap().to_string();
    assert_eq!(e1, v1["etag"].as_str().unwrap());
    ok_json(&alpha, "files_write", json!({"path": "notes/shared.md", "text": "alpha v2\n", "mode": "overwrite", "if_match": e1})).await;
    let stale = beta.put(path, "beta v3\n", Some(&e1)).await;
    assert_eq!(stale.status, StatusCode::CONFLICT, "{}", stale.body);
    assert_eq!(stale.body["fix"], "GET /v1/files/shared/notes/shared.md, then retry with its etag as if_match");
    let fresh = beta.get(path).await;
    assert!(fresh.body["text"].as_str().unwrap().contains("alpha v2"));
    let e2 = fresh.body["etag"].as_str().unwrap().to_string();
    assert_eq!(beta.get("/v1/files/shared/notes%2Fshared.md").await.ok()["etag"], e2.as_str(), "an encoded slash is a slash");
    let v3 = beta.put(path, "beta v3\n", Some(&e2)).await.ok();
    assert_eq!(v3["version"], 3);
    let old = beta.get(&format!("{path}?version=1")).await.ok();
    assert!(old["text"].as_str().unwrap().contains("beta v1") && old["replaced_by"] == "alpha", "{old}");
    let writers = beta.get("/v1/timeline?types=file.written").await.ok();
    let agents: Vec<&str> = writers["events"].as_array().unwrap().iter().map(|e| e["agent"].as_str().unwrap()).collect();
    assert_eq!(agents, ["key-beta", "alpha", "key-beta"]);

    // Tasks: a claim keeps the other front door out, except for a blocker note.
    ok_json(&alpha, "tasks_update", json!({"title": "Fix the build"})).await;
    ok_json(&alpha, "tasks_claim", json!({"id": "k1"})).await;
    let hijack = beta.patch("/v1/tasks/k1", json!({"title": "Mine now"})).await;
    assert_eq!(hijack.status, StatusCode::CONFLICT);
    assert!(hijack.body["detail"].as_str().unwrap().contains("claimed by alpha"), "{}", hijack.body);
    assert_eq!(beta.post("/v1/tasks/k1/claim", json!({})).await.status, StatusCode::CONFLICT);
    let note = beta.patch("/v1/tasks/k1", json!({"status": "blocked", "body": "Needs the staging password"})).await.ok();
    assert_eq!(note["action"], "flagged");
    let k2 = beta.post("/v1/tasks", json!({"title": "Write the REST docs", "project": "shared"})).await;
    assert_eq!((k2.status, k2.body["id"].as_str()), (StatusCode::CREATED, Some("k2")));
    assert_eq!(beta.post("/v1/tasks/k2/claim", json!({"minutes": 60})).await.ok()["claimed_by"], "key-beta");
    let (err, text) = call_tool(&alpha, "tasks_update", json!({"id": "k2", "status": "done"})).await;
    assert!(err && text.contains("claimed by key-beta"), "{text}");
    let board = beta.get("/v1/tasks?project=shared").await.ok();
    let claims: Vec<(&str, &str)> = board["tasks"].as_array().unwrap().iter().map(|t| (t["id"].as_str().unwrap(), t["claimed_by"].as_str().unwrap_or("-"))).collect();
    assert_eq!(claims, [("k1", "alpha"), ("k2", "key-beta")], "{board}");

    // Live: the key's event stream sees alpha's change.
    let mut events = beta.http.get(format!("{}/v1/events?types=task.changed&project=shared", beta.base)).bearer_auth(&beta.token).send().await.unwrap();
    assert_eq!(events.status(), StatusCode::OK);
    ok_json(&alpha, "tasks_update", json!({"id": "k1", "priority": 1})).await;
    let seen = read_events(&mut events, "event: task.changed").await;
    assert!(seen.contains("event: task.changed") && seen.contains(r#""agent":"alpha""#), "{seen}");

    // Ending the implicit session releases its claim; the key's next request opens a new one.
    let ended = beta.post(&format!("/v1/sessions/{implicit}/end"), json!({"summary": "Wrote the shared notes"})).await.ok();
    assert_eq!(ended["ended"], implicit);
    ok_json(&alpha, "tasks_update", json!({"id": "k2", "status": "done"})).await;
    let again = beta.get("/v1/tasks?project=shared").await;
    assert!(again.status.is_success());
    assert_ne!(again.header("agentsuite-session"), Some(implicit.as_str()));
}

#[tokio::test(flavor = "multi_thread")]
async fn problems_teach_sessions_belong_to_their_credential_and_docs_need_no_token() {
    let d = DaemonGuard::start("hash");
    let mut owner = Rest::new(&d, &d.token);
    let anon = reqwest::Client::new();

    let spec: Value = anon.get(format!("http://{}/v1/openapi.json", d.addr)).send().await.unwrap().json().await.unwrap();
    assert_eq!(spec["openapi"], "3.1.0");
    assert!(spec["paths"]["/v1/files/{project}/{path}"]["put"].is_object());
    let docs = anon.get(format!("http://{}/docs", d.addr)).send().await.unwrap();
    assert_eq!(docs.status(), StatusCode::OK);
    assert!(docs.headers()["content-security-policy"].to_str().unwrap().contains("connect-src 'self'"));
    assert!(docs.text().await.unwrap().contains("/v1/openapi.json"));
    let refused = anon.get(format!("http://{}/v1/tasks", d.addr)).send().await.unwrap();
    assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);

    let missing = owner.get("/v1/nope").await;
    assert_eq!((missing.status, missing.body["type"].as_str()), (StatusCode::NOT_FOUND, Some("urn:agentsuite:problem:not_found")));
    assert!(missing.body["fix"].as_str().unwrap().contains("/v1/openapi.json"));
    let no_session = owner.get("/v1/tasks").await;
    assert_eq!(no_session.status, StatusCode::BAD_REQUEST);
    assert_eq!(no_session.body["type"], "urn:agentsuite:problem:no_session");
    assert!(no_session.body["fix"].as_str().unwrap().starts_with("POST /v1/sessions {"), "{}", no_session.body);
    let help = owner.get("/v1/help/brain_search").await;
    assert_eq!(help.header("content-type"), Some("text/markdown; charset=utf-8"));
    assert!(help.body.as_str().unwrap().starts_with("# brain_search"));

    let opened = owner.post("/v1/sessions", json!({"agent_name": "gamma", "model": "m", "project": "big"})).await.ok();
    owner.session = Some(opened["session"].as_str().unwrap().to_string());
    let wrong = owner.get("/v1/memories/k1").await;
    assert_eq!(wrong.status, StatusCode::BAD_REQUEST);
    assert!(wrong.body["detail"].as_str().unwrap().contains("not a memory id"));
    let no_reason = owner.send(Method::DELETE, "/v1/memories/m1", None, None).await;
    assert_eq!(no_reason.status, StatusCode::BAD_REQUEST);
    assert_eq!(no_reason.body["fix"], "DELETE /v1/memories/m1?reason=<reason>", "a tool's example becomes this request's");
    let bad_json = owner.send(Method::POST, "/v1/notes", None, Some(("{not json", None))).await;
    assert!(bad_json.body["detail"].as_str().unwrap().contains("not JSON"), "{}", bad_json.body);
    let not_here = owner.post("/v1/call/session_start", json!({})).await;
    assert!(not_here.body["fix"].as_str().unwrap().starts_with("POST /v1/sessions"), "{}", not_here.body);
    assert_eq!(owner.post("/v1/notes", json!({"text": "checking problems"})).await.ok(), json!({"ok": true}));

    // A session belongs to the credential that opened it.
    let key = owner.post("/api/credentials", json!({"kind": "api_key", "name": "other", "scopes": ["brain:read"]})).await.ok();
    let mut other = Rest::new(&d, key["secret"].as_str().unwrap());
    other.session = owner.session.clone();
    let foreign = other.get("/v1/timeline").await;
    assert_eq!(foreign.status, StatusCode::NOT_FOUND, "{}", foreign.body);
    assert!(foreign.body["detail"].as_str().unwrap().contains("not open on /v1 for this credential"));

    // A whole file in one PUT (MCP messages stay at 1 MB), once the human grants the scope.
    let big = "x".repeat(3 * 1024 * 1024);
    let first = owner.put("/v1/files/big/blob.txt", &big, None).await;
    assert_eq!(first.status, StatusCode::FORBIDDEN);
    approve(&d, "a1").await;
    assert_eq!(owner.put("/v1/files/big/blob.txt", &big, None).await.ok()["size"], big.len());
    let too_big = owner.put("/v1/files/big/huge.txt", &"x".repeat(11 * 1024 * 1024), None).await;
    assert_eq!(too_big.status, StatusCode::PAYLOAD_TOO_LARGE, "{}", too_big.body);
    assert!(too_big.body["detail"].as_str().unwrap().contains("over 10 MB"), "{}", too_big.body);
    assert_eq!(too_big.header("connection"), Some("close"), "its unread rest makes the connection unusable");
    // Encoded traversal decodes to '..', which the brain refuses before touching the disk.
    let escape = owner.put("/v1/files/big/..%2F..%2Fescape.txt", "x", None).await;
    assert_eq!(escape.status, StatusCode::BAD_REQUEST, "{}", escape.body);
    assert!(escape.body["detail"].as_str().unwrap().contains("'..'"), "{}", escape.body);
    assert!(!d.home.join("escape.txt").exists() && !d.home.join("workspaces").join("escape.txt").exists());
}

/// Reads an SSE response until it ends (or 10 s pass): `(ended, text)`.
async fn read_to_end(resp: &mut reqwest::Response) -> (bool, String) {
    let mut text = String::new();
    let until = Instant::now() + Duration::from_secs(10);
    while Instant::now() < until {
        match tokio::time::timeout(Duration::from_secs(1), resp.chunk()).await {
            Ok(Ok(Some(b))) => text.push_str(&String::from_utf8_lossy(&b)),
            Ok(_) => return (true, text),
            Err(_) => {}
        }
    }
    (false, text)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cut_off_credential_s_stream_ends_and_statuses_say_what_happened() {
    let d = DaemonGuard::start("hash");
    let mut owner = Rest::new(&d, &d.token);
    let opened = owner.post("/v1/sessions", json!({"agent_name": "writer", "model": "m", "project": "web"})).await.ok();
    owner.session = Some(opened["session"].as_str().unwrap().to_string());

    // A stream ends once its key is revoked, or its agent loses brain:read; nothing after reaches it.
    for (name, cut) in [("leak", "revoke"), ("narrowed", "scope")] {
        let key = owner.post("/api/credentials", json!({"kind": "api_key", "name": name, "scopes": ["brain:read"]})).await.ok();
        let secret = key["secret"].as_str().unwrap();
        let mut stream = owner.http.get(format!("{}/v1/events?types=memory.created", owner.base)).bearer_auth(secret).send().await.unwrap();
        assert_eq!(stream.status(), StatusCode::OK);
        owner.post("/v1/memories", json!({"text": format!("Before the {cut}: the staging DB resets on Sundays ({name})")})).await.ok();
        assert!(read_events(&mut stream, "Before the").await.contains("Before the"));
        match cut {
            "revoke" => assert_eq!(owner.post(&format!("/api/credentials/{}/revoke", key["id"]), json!({})).await.ok()["id"], key["id"]),
            _ => {
                let c = agentsuite_store::rusqlite::Connection::open(d.db()).unwrap();
                c.busy_timeout(Duration::from_secs(5)).unwrap();
                c.execute("DELETE FROM permissions WHERE agent_id = ?1 AND scope = 'brain:read'", [format!("key-{name}")]).unwrap();
            }
        }
        owner.post("/v1/memories", json!({"text": format!("After the {cut}: the launch codename is BLUEBIRD ({name})")})).await.ok();
        let (ended, rest) = read_to_end(&mut stream).await;
        assert!(ended && !rest.contains("BLUEBIRD"), "{cut}: ended {ended}: {rest}");
    }

    // An implicit session builds no briefing, so it marks nothing in the inbox seen.
    assert_eq!(owner.put("/v1/files/web/notes/plan.md", "# Plan\n", None).await.status, StatusCode::FORBIDDEN);
    approve(&d, "a1").await;
    let reader = Rest::new(&d, owner.post("/api/credentials", json!({"kind": "api_key", "name": "reader", "scopes": ["brain:read"]})).await.ok()["secret"].as_str().unwrap());
    assert!(reader.get("/v1/tasks").await.header("agentsuite-session").is_some(), "an implicit session");
    let briefing = reader.post("/v1/sessions", json!({"model": "m"})).await.ok()["briefing"].as_str().unwrap().to_string();
    assert!(briefing.contains("## Inbox") && briefing.contains("approved a1"), "{briefing}");

    // Statuses: a create is 201, a wrong method 405, a missing id 404, restoring a live memory 409.
    let created = owner.put("/v1/files/web/notes/plan.md", "# Plan\n", None).await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let again = owner.put("/v1/files/web/notes/plan.md", "# Mine\n", None).await;
    assert_eq!(again.status, StatusCode::CONFLICT, "{}", again.body);
    assert_eq!(again.body["fix"], "GET /v1/files/web/notes/plan.md, then PUT /v1/files/web/notes/plan.md (body: the content; header If-Match: <etag>)");
    let star = owner.send(Method::PUT, "/v1/files/web/notes/plan.md", None, Some(("# Mine\n", Some("*")))).await;
    assert_eq!(star.status, StatusCode::BAD_REQUEST, "{}", star.body);
    assert_eq!(star.body["fix"], "GET /v1/files/web/notes/plan.md, then PUT /v1/files/web/notes/plan.md with If-Match: <its ETag>");
    let wrong = owner.send(Method::DELETE, "/v1/tasks", None, None).await;
    assert_eq!((wrong.status, wrong.header("content-type")), (StatusCode::METHOD_NOT_ALLOWED, Some("application/problem+json")));
    assert_eq!(wrong.header("allow"), Some("GET,HEAD,POST"));
    assert!(wrong.body["fix"].as_str().unwrap().starts_with("GET /v1/tasks, or POST /v1/tasks"), "{}", wrong.body);
    let missing = owner.send(Method::DELETE, "/v1/memories/m99?reason=typo", None, None).await;
    assert_eq!((missing.status, missing.body["type"].as_str()), (StatusCode::NOT_FOUND, Some("urn:agentsuite:problem:not_found")), "{}", missing.body);
    let live = owner.post("/v1/memories/m1/restore", json!({"reason": "x"})).await;
    assert_eq!(live.status, StatusCode::CONFLICT, "{}", live.body);

    // PATCH keeps what it omits, the text included.
    let tagged = owner.patch("/v1/memories/m1", json!({"tags": ["staging"]})).await.ok();
    assert_eq!(tagged["action"], "updated");
    let m1 = owner.get("/v1/memories/m1").await.ok();
    assert!(m1["text"].as_str().unwrap().contains("Before the revoke") && m1["tags"] == json!(["staging"]), "{m1}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_one_minute_idle_limit_keeps_a_session_between_requests() {
    let home = agentsuite_tests::temp_home("hash");
    let cfg = agentsuite_core::paths::config(home.path());
    let text = std::fs::read_to_string(&cfg).unwrap() + "[maintenance]\nsession_idle_minutes = 1\n";
    std::fs::write(&cfg, text).unwrap();
    let d = DaemonGuard::start_in(&agentsuite_tests::bins(false).daemon, home.path());
    let mut r = Rest::new(&d, &d.token);
    let opened = r.post("/v1/sessions", json!({"agent_name": "brief", "model": "m"})).await.ok();
    r.session = Some(opened["session"].as_str().unwrap().to_string());
    assert!(r.get("/v1/tasks").await.status.is_success(), "the session survives its next request");
}

/// `exe` that opens no console window (Windows): the tests may run without one.
fn quiet(exe: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut cmd = Command::new(exe);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x0800_0000); // CREATE_NO_WINDOW
    cmd.stdin(std::process::Stdio::null());
    cmd
}

/// Whether `exe args` runs and exits 0.
fn runs(exe: &Path, args: &[&str]) -> bool {
    quiet(exe).args(args).output().is_ok_and(|o| o.status.success())
}

/// Runs a demo script against `d` and returns `(success, output)`.
fn run_script(mut cmd: Command, d: &DaemonGuard, project: &str) -> (bool, String) {
    let out = cmd
        .env("AGENTSUITE_URL", format!("http://{}", d.addr))
        .env("AGENTSUITE_TOKEN", &d.token)
        .env("AGENTSUITE_HOME", &d.home)
        .env("PROJECT", project)
        .output()
        .expect("run the demo script");
    (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

#[test]
fn the_curl_demo_scripts_run_clean_against_a_temp_daemon() {
    let d = DaemonGuard::start("hash");
    let scripts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../scripts");
    let bash = if cfg!(windows) { Path::new(r"C:\Program Files\Git\bin\bash.exe").to_path_buf() } else { "bash".into() };
    if runs(&bash, &["--version"]) && runs(Path::new("curl"), &["--version"]) {
        let mut cmd = quiet(&bash);
        cmd.arg(scripts.join("curl-demo.sh"));
        let (ok, out) = run_script(cmd, &d, "sh-demo");
        assert!(ok && out.contains("curl demo done"), "{out}");
        assert!(out.contains("POST /api/approvals/a1/approve -> 200") && out.contains("event: task.changed"), "{out}");
    } else {
        eprintln!("skipped curl-demo.sh: no bash or curl");
    }
    let ps = Path::new(if cfg!(windows) { "powershell" } else { "pwsh" });
    if runs(ps, &["-NoProfile", "-NonInteractive", "-Command", "exit 0"]) {
        let mut cmd = quiet(ps);
        cmd.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"]).arg(scripts.join("curl-demo.ps1"));
        let (ok, out) = run_script(cmd, &d, "ps-demo");
        assert!(ok && out.contains("curl demo done") && out.contains("event: task.changed"), "{out}");
    } else {
        eprintln!("skipped curl-demo.ps1: no {}", ps.display());
    }
}
