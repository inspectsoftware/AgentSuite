//! End to end: real `agentsuited` processes, real MCP clients over HTTP and through the shim.

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use agentsuite_tests::{DaemonGuard, call_tool, health, kill_pid, ok, ok_json, shim_client, temp_home};
use serde_json::{Value, json};

/// `s5` from a briefing's header line `Session s5 · agent ...`.
fn session_id(briefing: &str) -> String {
    let rest = briefing.split("Session s").nth(1).expect("briefing names its session");
    format!("s{}", rest.chars().take_while(char::is_ascii_digit).collect::<String>())
}

async fn wait_sessions_closed(d: &DaemonGuard) {
    let until = Instant::now() + Duration::from_secs(10);
    while d.health()["sessions_open"] != 0 {
        assert!(Instant::now() < until, "session still open: {}", d.health());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Phase 1 definition of done: one client writes over HTTP, a second client through the stdio
/// shim is briefed on it and finds the memory with a paraphrase.
#[tokio::test(flavor = "multi_thread")]
async fn second_client_through_the_shim_finds_what_the_first_remembered() {
    let d = DaemonGuard::start("hash");

    let a = d.http_client("claude-desktop").await;
    let briefing = ok(&a, "session_start", json!({"agent_name": "claude-desktop", "model": "claude-opus-5-5", "purpose": "e2e"})).await;
    assert!(briefing.starts_with("# AgentSuite briefing") && briefing.contains("agent claude-desktop"), "{briefing}");
    let saved = ok_json(
        &a,
        "brain_remember",
        json!({"text": "The billing service deploys to Fly.io every Tuesday after the staging smoke tests pass.", "tags": ["deploy", "billing"]}),
    )
    .await;
    assert_eq!(saved["action"], "created", "{saved}");
    let id = saved["id"].as_str().unwrap().to_string();
    let ended = ok_json(&a, "session_end", json!({"summary": "Recorded the billing deploy schedule", "next": ["Automate the Tuesday billing deploy"]})).await;
    assert_eq!(ended["ended"], session_id(&briefing));
    a.cancel().await.unwrap();

    let b = shim_client(&d.home, "llama-frontend").await;
    let briefing = ok(&b, "session_start", json!({"agent_name": "llama-local", "model": "llama-3.3-70b"})).await;
    for want in ["agent llama-local", "claude-desktop: remembered", id.as_str(), "Automate the Tuesday billing deploy"] {
        assert!(briefing.contains(want), "briefing lacks {want:?}:\n{briefing}");
    }
    let found = ok_json(&b, "brain_search", json!({"query": "when is the billing service deployed?"})).await;
    assert_eq!(found["results"][0]["id"], id.as_str(), "{found}");
    assert_eq!(found["mode"], "hybrid");
    let full = ok_json(&b, "brain_get", json!({"id": id})).await;
    assert_eq!(full["created_by"], "claude-desktop");
    b.cancel().await.unwrap();
}

/// Kills the daemon that a shim started in `home` (pid from `/health`), even if the test failed.
struct StopDaemon(PathBuf);

impl Drop for StopDaemon {
    fn drop(&mut self) {
        let addr = std::fs::read_to_string(self.0.join("daemon.addr")).unwrap_or_default();
        if let Some(pid) = health(addr.trim()).and_then(|h| h["pid"].as_u64()) {
            kill_pid(pid as u32);
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn shim_starts_the_daemon_when_none_runs() {
    let home = temp_home("hash");
    let _stop = StopDaemon(home.path().to_path_buf());
    assert!(!home.path().join("daemon.addr").exists());

    let c = shim_client(home.path(), "autostart").await;
    let briefing = ok(&c, "session_start", json!({"agent_name": "autostart-test", "model": "m"})).await;
    assert!(briefing.contains("# AgentSuite briefing"), "{briefing}");

    let addr = std::fs::read_to_string(home.path().join("daemon.addr")).expect("the shim started a daemon");
    let h = health(addr.trim()).expect("/health of the started daemon");
    assert_eq!((h["service"].as_str(), h["sessions_open"].as_i64()), (Some("agentsuited"), Some(1)), "{h}");
    assert!(home.path().join("logs").join("agentsuited.log").exists());
    c.cancel().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn disconnect_without_session_end_leaves_an_auto_ended_session_and_digest() {
    let d = DaemonGuard::start("hash");
    let c = d.http_client("flaky").await;
    let briefing = ok(&c, "session_start", json!({"agent_name": "flaky-agent", "model": "m", "purpose": "left without session_end"})).await;
    let sid = session_id(&briefing);
    ok(&c, "brain_remember", json!({"text": "The CI cache key includes the Rust toolchain version"})).await;
    ok(&c, "brain_search", json!({"query": "CI cache"})).await;
    c.cancel().await.unwrap(); // DELETE /mcp, no session_end
    wait_sessions_closed(&d).await;

    let next = d.http_client("next").await;
    let briefing = ok(&next, "session_start", json!({"agent_name": "next-agent", "model": "m"})).await;
    for want in [format!("{sid} auto-closed: client disconnected"), format!("session digest m2 for {sid}")] {
        assert!(briefing.contains(&want), "briefing lacks {want:?}:\n{briefing}");
    }
    let session = ok_json(&next, "brain_get", json!({"id": sid})).await;
    assert_eq!((session["end_kind"].as_str(), session["agent"].as_str()), (Some("auto"), Some("flaky-agent")), "{session}");
    let digest = ok_json(&next, "brain_get", json!({"id": "m2"})).await;
    assert_eq!(digest["kind"], "digest");
    let text = digest["text"].as_str().unwrap();
    assert!(text.contains("Purpose: left without session_end") && text.contains("\"CI cache\""), "{text}");
}

/// A few hundred distinct words, so generated memories never look like near-duplicates.
fn words(seed: u64, n: usize) -> String {
    const VOCAB: &str = "alpha bravo cargo delta engine falcon garden harbor island jungle kernel ladder mirror nectar \
        orbit pepper quartz river saddle timber umbra violet walnut xenon yonder zephyr anchor beacon cobalt dune ember \
        fjord glacier hollow ivory jasper kettle lantern meadow nickel onyx prairie quiver raven summit thistle \
        uplift vortex willow yarrow zinc amber birch cedar dahlia elm fern grove heath iris juniper kelp lotus maple";
    let vocab: Vec<&str> = VOCAB.split_whitespace().collect();
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            vocab[(x % vocab.len() as u64) as usize]
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[tokio::test(flavor = "multi_thread")]
async fn four_concurrent_clients_write_eighty_memories() {
    let d = DaemonGuard::start("hash");
    let mut clients = Vec::new();
    for a in 0..4 {
        clients.push((a, d.http_client(&format!("writer-{a}")).await));
    }
    let mut tasks = tokio::task::JoinSet::new();
    for (a, c) in clients {
        tasks.spawn(async move {
            ok(&c, "session_start", json!({"agent_name": format!("writer-{a}"), "model": "m"})).await;
            let mut saved = Vec::new();
            for i in 0..20u64 {
                let text = format!("Writer {a} note {i}: {}.", words(a * 1000 + i, 12));
                let (err, reply) = call_tool(&c, "brain_remember", json!({"text": text})).await;
                assert!(!err, "writer {a} note {i}: {reply}");
                let v: Value = serde_json::from_str(&reply).unwrap();
                assert_eq!(v["action"], "created", "{v}");
                saved.push((v["id"].as_str().unwrap().to_string(), text));
            }
            ok(&c, "session_end", json!({"summary": format!("writer {a} done")})).await;
            c.cancel().await.unwrap();
            saved
        });
    }
    let mut all = Vec::new();
    while let Some(r) = tasks.join_next().await {
        all.extend(r.unwrap());
    }
    assert_eq!(all.len(), 80);
    assert_eq!(all.iter().map(|(id, _)| id).collect::<HashSet<_>>().len(), 80, "ids are unique");

    let reader = d.http_client("reader").await;
    ok(&reader, "session_start", json!({"agent_name": "reader", "model": "m"})).await;
    for (id, text) in &all {
        let m = ok_json(&reader, "brain_get", json!({"id": id})).await;
        assert_eq!(m["text"].as_str(), Some(text.as_str()), "{id}");
    }
    assert_eq!(d.health()["memories"], 80);
}
