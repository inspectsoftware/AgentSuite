//! The dispatcher against a real brain and a local receiver: deliveries are signed and carry the
//! event, failures are retried on the schedule until delivered or given up, a revoked key's hooks
//! stop, agent tokens cannot register hooks, and the daemon itself is never a target.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agentsuite_brain::{Brain, Config, Ctx, ErrorCode, NewCredential, Reply};
use agentsuite_webhooks::{Options, sign, start};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use serde_json::{Value, json};
use tokio::sync::watch;

#[derive(Default)]
struct Receiver {
    got: Mutex<Vec<(HeaderMap, String)>>,
    /// Statuses to answer with, in order; 200 once it is empty.
    script: Mutex<VecDeque<u16>>,
}

async fn hook(State(r): State<Arc<Receiver>>, headers: HeaderMap, body: String) -> StatusCode {
    r.got.lock().unwrap().push((headers, body));
    StatusCode::from_u16(r.script.lock().unwrap().pop_front().unwrap_or(200)).unwrap()
}

async fn receiver() -> (Arc<Receiver>, SocketAddr) {
    let r = Arc::new(Receiver::default());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let slow = async |s: State<Arc<Receiver>>, h: HeaderMap, b: String| {
        tokio::time::sleep(Duration::from_millis(1500)).await;
        hook(s, h, b).await
    };
    let app = axum::Router::new().route("/hook", axum::routing::post(hook)).route("/slow", axum::routing::post(slow)).with_state(r.clone());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (r, addr)
}

/// Runs a test on its own runtime with a temp home, removed after the runtime stops: the
/// dispatcher's tasks hold the brain (brain.db open, which Windows cannot delete) until then.
fn on_runtime(test: impl AsyncFnOnce(&std::path::Path)) {
    let home = tempfile::tempdir().unwrap();
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    rt.block_on(test(home.path()));
    drop(rt);
}

fn brain(home: &std::path::Path) -> Brain {
    Brain::open(home, Config { embedding_model: "hash".into(), ..Config::default() }).unwrap()
}

/// A session as `agent`, bound to it when `bound` (an agent token or API key), else the owner's.
fn session(b: &Brain, agent: &str, bound: bool) -> Ctx {
    let mut ctx = Ctx::new(None);
    ctx.bind(bound.then_some(agent));
    b.call(&mut ctx, "session_start", json!({"agent_name": agent, "model": "test"})).unwrap();
    ctx
}

fn call(b: &Brain, ctx: &mut Ctx, tool: &str, args: Value) -> Value {
    match b.call(ctx, tool, args).unwrap_or_else(|e| panic!("{tool}: {e}")) {
        Reply::Json(v) => v,
        Reply::Text(t) => panic!("{tool} answered text: {t}"),
    }
}

async fn until(what: &str, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(10);
    while !f() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn opts(delays: usize) -> Options {
    Options { daemon: "127.0.0.1:1".parse().unwrap(), delays: vec![Duration::from_millis(50); delays], timeout: Duration::from_secs(2) }
}

#[test]
fn signed_retried_and_recorded() {
    on_runtime(async |home| {
        let b = brain(home);
        let (rx, addr) = receiver().await;
        rx.script.lock().unwrap().extend([500, 503]);
        let (_stop_tx, stop) = watch::channel(false);
        start(b.clone(), opts(7), stop);

        let mut ctx = session(&b, "cli", false);
        let url = format!("http://{addr}/hook");
        let hook = call(&b, &mut ctx, "webhooks", json!({"action": "create", "url": url, "events": ["memory.created"]}));
        let secret = hook["secret"].as_str().unwrap().to_string();
        assert!(secret.starts_with("whsec_") && secret.len() == 6 + 64, "{hook}");
        assert_eq!(hook["action"], "created");
        let id = hook["id"].as_str().unwrap().to_string();

        call(&b, &mut ctx, "brain_remember", json!({"text": "The staging DB is reset every Sunday"}));
        call(&b, &mut ctx, "tasks_update", json!({"title": "not asked for: no delivery"}));
        until("three tries", || rx.got.lock().unwrap().len() >= 3).await;
        let got = rx.got.lock().unwrap().clone();
        let (h, body) = &got[2];
        let ev: Value = serde_json::from_str(body).unwrap();
        assert_eq!((ev["type"].as_str(), ev["hook"].as_str()), (Some("memory.created"), Some(id.as_str())), "{ev}");
        assert!(ev["id"].as_str().unwrap().starts_with('t') && ev["item"].as_str().unwrap().starts_with('m'), "{ev}");
        assert_eq!(h["x-agentsuite-signature"], format!("sha256={}", sign(secret.as_bytes(), body.as_bytes())));
        assert_eq!(h["x-agentsuite-event"], "memory.created");
        assert_eq!(h["x-agentsuite-hook"], id.as_str());
        assert_eq!(h["content-type"], "application/json");
        assert!(got.iter().all(|(g, b)| b == body && g["x-agentsuite-delivery"] == h["x-agentsuite-delivery"]), "retries send the same delivery");

        let hist = || call(&b, &mut session(&b, "cli", false), "webhooks", json!({"action": "deliveries", "id": id}));
        let mut page = hist();
        for _ in 0..100 {
            if page["deliveries"][0]["state"] == "delivered" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
            page = hist();
        }
        let d = &page["deliveries"][0];
        assert_eq!((d["state"].as_str(), d["attempts"].as_i64(), d["status"].as_i64()), (Some("delivered"), Some(3), Some(200)), "{page}");
        assert_eq!(page["deliveries"].as_array().unwrap().len(), 1, "only the event it asked for: {page}");
        let list = call(&b, &mut ctx, "webhooks", json!({"action": "list"}));
        assert_eq!(list["webhooks"][0]["delivered"], 1, "{list}");
        assert!(!list.to_string().contains(&secret), "the secret is shown once");
    });
}

#[test]
fn a_slow_receiver_holds_up_no_other_hook() {
    on_runtime(async |home| {
        let b = brain(home);
        let (slow_rx, slow_addr) = receiver().await;
        let (fast_rx, fast_addr) = receiver().await;
        let (_stop_tx, stop) = watch::channel(false);
        start(b.clone(), opts(7), stop);
        let mut ctx = session(&b, "cli", false);
        call(&b, &mut ctx, "webhooks", json!({"action": "create", "url": format!("http://{slow_addr}/slow"), "events": ["task.created"]}));
        call(&b, &mut ctx, "webhooks", json!({"action": "create", "url": format!("http://{fast_addr}/hook"), "events": ["task.created"]}));
        let started = Instant::now();
        for title in ["one", "two", "three"] {
            call(&b, &mut ctx, "tasks_update", json!({"title": title}));
        }
        until("the fast hook's three deliveries", || fast_rx.got.lock().unwrap().len() == 3).await;
        assert!(started.elapsed() < Duration::from_millis(1200), "waited for the slow one: {:?}", started.elapsed());
        until("the slow hook's three deliveries", || slow_rx.got.lock().unwrap().len() == 3).await;
        let list = call(&b, &mut ctx, "webhooks", json!({"action": "list"}));
        assert!(list["webhooks"].as_array().unwrap().iter().all(|h| h["delivered"] == 3 || h["pending"].as_i64() > Some(0)), "{list}");
    });
}

#[test]
fn gives_up_after_the_last_try() {
    on_runtime(async |home| {
        let b = brain(home);
        let (rx, addr) = receiver().await;
        rx.script.lock().unwrap().extend([500; 10]);
        let (_stop_tx, stop) = watch::channel(false);
        start(b.clone(), opts(2), stop);
        let mut ctx = session(&b, "cli", false);
        let hook = call(&b, &mut ctx, "webhooks", json!({"action": "create", "url": format!("http://{addr}/hook"), "events": ["*"]}));
        call(&b, &mut ctx, "tasks_update", json!({"title": "Ship it"}));
        let id = hook["id"].as_str().unwrap();
        let mut d = Value::Null;
        for _ in 0..200 {
            d = call(&b, &mut ctx, "webhooks", json!({"action": "deliveries", "id": id}))["deliveries"][0].clone();
            if d["state"] == "failed" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!((d["state"].as_str(), d["attempts"].as_i64()), (Some("failed"), Some(3)), "{d}");
        assert!(d["error"].as_str().unwrap().contains("gave up after 3 tries"), "{d}");
        assert_eq!(rx.got.lock().unwrap().len(), 3);
    });
}

#[test]
fn keys_own_their_hooks_and_agent_tokens_cannot_make_any() {
    on_runtime(async |home| {
        let b = brain(home);
        let (rx, addr) = receiver().await;
        let (_stop_tx, stop) = watch::channel(false);
        start(b.clone(), opts(7), stop);
        let url = format!("http://{addr}/hook");
        let key: NewCredential = serde_json::from_value(json!({"kind": "api_key", "name": "ci", "scopes": ["brain:read", "brain:write"]})).unwrap();
        let key = b.human_create_credential(key).unwrap();
        let token: NewCredential = serde_json::from_value(json!({"kind": "agent", "agent": "codex"})).unwrap();
        b.human_create_credential(token).unwrap();

        let mut codex = session(&b, "codex", true);
        let e = b.call(&mut codex, "webhooks", json!({"action": "create", "url": url, "events": ["*"]})).unwrap_err();
        assert_eq!(e.code, ErrorCode::Forbidden, "{e}");
        assert!(e.fix.unwrap().contains("API key"));

        let mut ci = session(&b, "key-ci", true);
        let hook = call(&b, &mut ci, "webhooks", json!({"action": "create", "url": url, "events": ["task.created"]}));
        let id = hook["id"].as_str().unwrap().to_string();
        // Another key sees none of it.
        let other: NewCredential = serde_json::from_value(json!({"kind": "api_key", "name": "other", "scopes": ["brain:read"]})).unwrap();
        b.human_create_credential(other).unwrap();
        let mut other = session(&b, "key-other", true);
        assert_eq!(call(&b, &mut other, "webhooks", json!({"action": "list"}))["webhooks"], json!([]));
        let e = b.call(&mut other, "webhooks", json!({"action": "delete", "id": id})).unwrap_err();
        assert_eq!(e.code, ErrorCode::NotFound);

        call(&b, &mut ci, "tasks_update", json!({"title": "first"}));
        until("the key's delivery", || rx.got.lock().unwrap().len() == 1).await;
        b.human_revoke_credential(&key["id"].to_string()).unwrap();
        call(&b, &mut session(&b, "cli", false), "tasks_update", json!({"title": "after the revoke"}));
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(rx.got.lock().unwrap().len(), 1, "a revoked key's hooks receive nothing");

        // The human's view has every hook, and deletes any.
        assert_eq!(b.webhooks(None, None).unwrap()["webhooks"].as_array().unwrap().len(), 1);
        assert_eq!(b.human_delete_webhook(&id).unwrap()["action"], "deleted");
        assert_eq!(b.webhooks(None, None).unwrap()["webhooks"], json!([]));
    });
}

#[test]
fn never_the_daemon_itself() {
    on_runtime(async |home| {
        let b = brain(home);
        std::fs::write(agentsuite_core_addr(home), "127.0.0.1:7999").unwrap();
        let mut ctx = session(&b, "cli", false);
        for url in ["http://127.0.0.1:7999/v1/memories", "http://localhost:7999/x", "http://[::1]:7999/"] {
            let e = b.call(&mut ctx, "webhooks", json!({"action": "create", "url": url, "events": ["*"]})).unwrap_err();
            assert!(e.message.contains("own daemon"), "{url}: {e}");
        }
        // A hook made while the daemon listened elsewhere is refused at send time.
        let (rx, addr) = receiver().await;
        call(&b, &mut ctx, "webhooks", json!({"action": "create", "url": format!("http://localhost:{}/hook", addr.port()), "events": ["*"]}));
        let (_stop_tx, stop) = watch::channel(false);
        start(b.clone(), Options { daemon: addr, ..opts(7) }, stop);
        call(&b, &mut ctx, "tasks_update", json!({"title": "loop?"}));
        let mut d = Value::Null;
        for _ in 0..100 {
            d = call(&b, &mut ctx, "webhooks", json!({"action": "list"}))["webhooks"][0]["last"].clone();
            if !d.is_null() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(d["state"], "failed", "{d}");
        assert!(d["error"].as_str().unwrap().contains("own daemon"), "{d}");
        assert!(rx.got.lock().unwrap().is_empty());
    });
}

fn agentsuite_core_addr(home: &std::path::Path) -> std::path::PathBuf {
    home.join("daemon.addr")
}

#[test]
fn the_human_registers_a_hook_for_a_key_and_retries_a_failed_delivery() {
    on_runtime(async |home| {
        let b = brain(home);
        let (rx, addr) = receiver().await;
        rx.script.lock().unwrap().extend([500, 500]);
        let (_stop_tx, stop) = watch::channel(false);
        let wake = start(b.clone(), opts(1), stop);
        let key: NewCredential = serde_json::from_value(json!({"kind": "api_key", "name": "ci", "scopes": ["brain:read"]})).unwrap();
        b.human_create_credential(key).unwrap();
        let new = |key: &str| agentsuite_brain::NewWebhook { key: key.into(), url: format!("http://{addr}/hook"), events: vec!["task.created".into()], project: None };
        let e = b.human_create_webhook(new("codex")).unwrap_err();
        assert!(e.message.contains("not an API key") && e.fix.as_deref().unwrap().contains("/api/credentials"), "{e}");
        let hook = b.human_create_webhook(new("key-ci")).unwrap();
        assert!(hook["secret"].as_str().unwrap().starts_with("whsec_"), "{hook}");
        let id = hook["id"].as_str().unwrap().to_string();
        assert_eq!(b.webhooks(None, None).unwrap()["webhooks"][0]["agent"], "key-ci", "the key owns it");

        call(&b, &mut session(&b, "cli", false), "tasks_update", json!({"title": "Ship it"}));
        let state = || b.webhook_deliveries(&id, None, None).unwrap()["deliveries"][0].clone();
        until("two failed tries", || state()["state"] == "failed").await;
        let d = state();
        let did = d["id"].as_str().unwrap().to_string();
        let e = b.human_retry_delivery(&id, "d999").unwrap_err();
        assert_eq!(e.code, ErrorCode::NotFound, "{e}");

        // A retry is one more try, now; the receiver answers 200 this time.
        let r = b.human_retry_delivery(&id, &did).unwrap();
        assert_eq!(r["state"], "pending", "{r}");
        assert_eq!(b.human_retry_delivery(&id, &did).unwrap_err().code, ErrorCode::Conflict, "pending already");
        wake.notify_one();
        until("the retried delivery", || state()["state"] == "delivered").await;
        assert_eq!((state()["attempts"].as_i64(), rx.got.lock().unwrap().len()), (Some(3), 3));
    });
}
