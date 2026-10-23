//! Phase 2's done checks (docs/PHASE2.md) against a real `agentsuited` in a temp home with the
//! hash embedder:
//!
//! - two agents on one project, one over MCP through the stdio shim and one over `/v1` with an
//!   API key, create and claim tasks and write the same file, racing each other: exactly one
//!   writer wins each race, every replaced content is kept, and each change is recorded as its
//!   agent;
//! - a scope request goes to `/api/approvals`, the human approves it, the retry works;
//! - the curl demo runs clean with an API key;
//! - a memory round-trips through its note (edit in place, delete), and a file dropped into a
//!   workspace reaches each agent's next briefing once, while the agents' own writes do not;
//! - tool descriptions stay within 400 chars and typical replies under 2 KB.
//!
//! The perf targets are `cargo bench -p agentsuite-tests`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use agentsuite_store::rusqlite::types::ValueRef;
use agentsuite_store::rusqlite::{Connection, OptionalExtension};
use agentsuite_tests::{Client, DaemonGuard, call_tool, ok, shim_client};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

/// A typical reply stays under this (PHASE2 done checks).
const TYPICAL: usize = 2048;

/// A caller of `/v1` (and, with the owner's token, `/api`).
struct Rest {
    base: String,
    token: String,
    session: Option<String>,
    http: reqwest::Client,
}

impl Rest {
    fn new(d: &DaemonGuard, token: &str) -> Self {
        Self { base: format!("http://{}", d.addr), token: token.into(), session: None, http: reqwest::Client::new() }
    }

    /// `(status, body)`. A string `body` is sent raw (a file), anything else as JSON; `if_match`
    /// becomes the `If-Match` header. Successful replies other than a session's briefing must
    /// be typical (< 2 KB).
    async fn send(&self, method: Method, path: &str, body: Option<Value>, if_match: Option<&str>) -> (StatusCode, Value) {
        let mut r = self.http.request(method.clone(), format!("{}{path}", self.base)).bearer_auth(&self.token);
        if let Some(s) = &self.session {
            r = r.header("AgentSuite-Session", s);
        }
        r = match body {
            Some(Value::String(raw)) => r.header("content-type", "text/markdown").body(raw),
            Some(b) => r.json(&b),
            None => r,
        };
        if let Some(e) = if_match {
            r = r.header("if-match", format!("\"{e}\""));
        }
        let resp = r.send().await.unwrap();
        let status = resp.status();
        let text = resp.text().await.unwrap();
        if status.is_success() && path != "/v1/sessions" {
            assert!(text.len() < TYPICAL, "{method} {path} replied {} bytes: {text}", text.len());
        }
        (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
    }

    async fn ok(&self, method: Method, path: &str, body: Option<Value>) -> Value {
        let (status, reply) = self.send(method.clone(), path, body, None).await;
        assert!(status.is_success(), "{method} {path}: {status} {reply}");
        reply
    }

    /// Opens a `/v1` session for this credential (its agent) and names it in later requests.
    async fn open(&mut self, project: &str) -> String {
        let (status, opened) = self.send(Method::POST, "/v1/sessions", Some(json!({"model": "gpt-5", "project": project})), None).await;
        assert_eq!(status, StatusCode::CREATED, "{opened}");
        self.session = Some(opened["session"].as_str().unwrap().to_string());
        opened["briefing"].as_str().unwrap().to_string()
    }
}

/// An API key with `scopes`, created by the human; returns its secret.
async fn api_key(owner: &Rest, name: &str, scopes: &[&str]) -> String {
    let row = owner.ok(Method::POST, "/api/credentials", Some(json!({"kind": "api_key", "name": name, "scopes": scopes}))).await;
    row["secret"].as_str().unwrap().to_string()
}

/// A tool call that must succeed with a typical JSON reply.
async fn mcp(c: &Client, tool: &str, args: Value) -> Value {
    let text = ok(c, tool, args).await;
    assert!(text.len() < TYPICAL, "{tool} replied {} bytes: {text}", text.len());
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{tool} reply is not JSON ({e}): {text}"))
}

/// A tool call that must fail; returns the error text.
async fn mcp_err(c: &Client, tool: &str, args: Value) -> String {
    let (err, text) = call_tool(c, tool, args).await;
    assert!(err, "{tool} succeeded: {text}");
    text
}

/// Rows of `sql` (no parameters) as JSON arrays, read beside the running daemon (WAL).
fn rows(db: &Path, sql: &str) -> Vec<Value> {
    let c = Connection::open(db).unwrap();
    let mut st = c.prepare(sql).unwrap();
    let n = st.column_count();
    st.query_map([], |r| {
        (0..n)
            .map(|i| {
                Ok(match r.get_ref(i)? {
                    ValueRef::Integer(v) => json!(v),
                    ValueRef::Text(v) | ValueRef::Blob(v) => json!(String::from_utf8_lossy(v)),
                    ValueRef::Real(v) => json!(v),
                    ValueRef::Null => Value::Null,
                })
            })
            .collect::<agentsuite_store::rusqlite::Result<Value>>()
    })
    .unwrap()
    .collect::<agentsuite_store::rusqlite::Result<_>>()
    .unwrap()
}

/// Polls `f` for up to 45 s (the watcher batches over its real 5 s), panicking with `what`.
async fn wait<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let until = Instant::now() + Duration::from_secs(45);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < until, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The briefing's `## Inbox` section ("" when it has none).
fn inbox_of(briefing: &str) -> &str {
    briefing.split_once("\n## Inbox\n").map_or("", |(_, rest)| rest.split("\n## ").next().unwrap())
}

#[tokio::test(flavor = "multi_thread")]
async fn two_agents_one_over_mcp_one_over_v1_never_lose_an_update() {
    let d = DaemonGuard::start("hash");
    let db = d.db();
    let owner = Rest::new(&d, &d.token);
    let claude = shim_client(&d.home, "claude-code").await;
    ok(&claude, "session_start", json!({"agent_name": "claude", "model": "claude-opus-5-5", "project": "shared"})).await;
    for t in claude.list_all_tools().await.unwrap() {
        let desc = t.description.as_deref().unwrap_or_default();
        assert!(desc.chars().count() <= 400, "{}: description is {} chars", t.name, desc.chars().count());
    }
    let mut beta = Rest::new(&d, &api_key(&owner, "beta", &["brain:read", "brain:write"]).await);
    assert!(beta.open("shared").await.contains("agent key-beta"));

    // Scope request → approval in /api/approvals → approve → retry succeeds, for each agent.
    let file = "/v1/files/shared/notes/plan.md";
    let (status, denied) = beta.send(Method::PUT, file, Some("beta: v1\n".into()), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
    let detail = denied["detail"].as_str().unwrap();
    assert!(detail.contains("needs scope files:shared") && detail.contains("Approval a1 waits for the human"), "{denied}");
    let text = mcp_err(&claude, "files_read", json!({"path": "notes/plan.md"})).await;
    assert!(text.contains("needs scope files:shared") && text.contains("Approval a2 waits for the human") && text.contains("\nfix: "), "{text}");
    let pending = owner.ok(Method::GET, "/api/approvals?status=pending", None).await;
    let mut asked: Vec<(&str, &str, &str)> = pending["approvals"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| (a["id"].as_str().unwrap(), a["agent"].as_str().unwrap(), a["subject"].as_str().unwrap()))
        .collect();
    asked.sort();
    assert_eq!(asked, [("a1", "key-beta", "files:shared"), ("a2", "claude", "files:shared")], "{pending}");
    for id in ["a1", "a2"] {
        assert_eq!(owner.ok(Method::POST, &format!("/api/approvals/{id}/approve"), None).await["status"], "approved");
    }
    let (status, v1) = beta.send(Method::PUT, file, Some("beta: v1\n".into()), None).await;
    assert_eq!((status, v1["version"].as_i64()), (StatusCode::CREATED, Some(1)), "{v1}");

    // Both write the same file, racing with the same etag: exactly one wins each time.
    let text = mcp_err(&claude, "files_write", json!({"path": "notes/plan.md", "text": "claude: v1\n"})).await;
    assert!(text.contains("already exists"), "{text}");
    let mut history = vec![("key-beta", "beta: v1\n".to_string())];
    for round in 1..=6 {
        let etag = mcp(&claude, "files_read", json!({"path": "notes/plan.md"})).await["etag"].as_str().unwrap().to_string();
        assert_eq!(beta.ok(Method::GET, file, None).await["etag"], etag.as_str());
        let (mine, theirs) = (format!("claude: round {round}\n"), format!("beta: round {round}\n"));
        let write = json!({"path": "notes/plan.md", "text": mine, "mode": "overwrite", "if_match": etag});
        let ((mcp_failed, mcp_text), (status, reply)) =
            tokio::join!(call_tool(&claude, "files_write", write), beta.send(Method::PUT, file, Some(theirs.clone().into()), Some(&etag)));
        match (mcp_failed, status) {
            (false, StatusCode::CONFLICT) => {
                assert_eq!(reply["fix"], "GET /v1/files/shared/notes/plan.md, then retry with its etag as if_match", "{reply}");
                history.push(("claude", mine));
            }
            (true, StatusCode::OK) => {
                assert!(mcp_text.contains("changed since you read it") && mcp_text.contains(r#"fix: files_read({"path":"notes/plan.md""#), "{mcp_text}");
                history.push(("key-beta", theirs));
            }
            other => panic!("round {round}: exactly one writer wins, got {other:?}: {mcp_text} / {reply}"),
        }
    }
    // Nothing was lost: every replaced content is in file_versions, named by who replaced it,
    // and the disk holds the last winner's.
    let kept = rows(&db, "SELECT version, CAST(content AS TEXT), changed_by FROM file_versions WHERE path = 'notes/plan.md' ORDER BY version");
    let want: Vec<Value> = history.windows(2).zip(1..).map(|(w, v)| json!([v, w[0].1, w[1].0])).collect();
    assert_eq!(kept, want);
    let on_disk = std::fs::read_to_string(d.home.join("workspaces/shared/notes/plan.md")).unwrap();
    assert_eq!(on_disk, history.last().unwrap().1);
    let writers = rows(&db, "SELECT agent_id FROM events WHERE type = 'file.written' ORDER BY id");
    assert_eq!(writers, history.iter().map(|(a, _)| json!([a])).collect::<Vec<_>>());

    // Tasks: both create and claim; a claim keeps the other out, except for a blocker note.
    assert_eq!(mcp(&claude, "tasks_update", json!({"title": "Fix the flaky login test", "priority": 2})).await["id"], "k1");
    let (status, k2) = beta.send(Method::POST, "/v1/tasks", Some(json!({"title": "Write the release notes"})), None).await;
    assert_eq!((status, k2["id"].as_str()), (StatusCode::CREATED, Some("k2")), "{k2}");
    assert_eq!(mcp(&claude, "tasks_claim", json!({"id": "k1"})).await["claimed_by"], "claude");
    assert_eq!(beta.ok(Method::POST, "/v1/tasks/k2/claim", Some(json!({"minutes": 60}))).await["claimed_by"], "key-beta");
    for (tool, args) in [("tasks_update", json!({"id": "k2", "status": "done"})), ("tasks_claim", json!({"id": "k2"}))] {
        let text = mcp_err(&claude, tool, args).await;
        assert!(text.contains("k2 is claimed by key-beta"), "{tool}: {text}");
    }
    for (method, path, body) in [(Method::PATCH, "/v1/tasks/k1", json!({"title": "Mine now"})), (Method::POST, "/v1/tasks/k1/claim", json!({}))] {
        let (status, reply) = beta.send(method, path, Some(body), None).await;
        assert_eq!(status, StatusCode::CONFLICT, "{path}: {reply}");
        assert!(reply["detail"].as_str().unwrap().contains("k1 is claimed by claude"), "{reply}");
    }
    let flagged = beta.ok(Method::PATCH, "/v1/tasks/k1", Some(json!({"status": "blocked", "body": "Needs the staging password"}))).await;
    assert_eq!(flagged["action"], "flagged");
    // if_version: an edit based on what was read before the note is refused.
    let now = flagged["version"].as_i64().unwrap();
    let text = mcp_err(&claude, "tasks_update", json!({"id": "k1", "priority": 1, "if_version": now - 1})).await;
    assert!(text.contains("it changed since you read it"), "{text}");
    let body = mcp(&claude, "tasks_update", json!({"id": "k1", "priority": 1, "if_version": now})).await;
    assert_eq!(body["version"], now + 1);
    // Both claim one task at once: one lease, and the other is told who holds it.
    assert_eq!(mcp(&claude, "tasks_update", json!({"title": "Rotate the API keys"})).await["id"], "k3");
    let ((mcp_failed, mcp_text), (status, reply)) =
        tokio::join!(call_tool(&claude, "tasks_claim", json!({"id": "k3"})), beta.send(Method::POST, "/v1/tasks/k3/claim", Some(json!({})), None));
    let k3_holder = match (mcp_failed, status) {
        (false, StatusCode::CONFLICT) => {
            assert!(reply["detail"].as_str().unwrap().contains("k3 is claimed by claude"), "{reply}");
            "claude"
        }
        (true, StatusCode::OK) => {
            assert!(mcp_text.contains("k3 is claimed by key-beta"), "{mcp_text}");
            "key-beta"
        }
        other => panic!("exactly one claim wins, got {other:?}: {mcp_text} / {reply}"),
    };
    let board = beta.ok(Method::GET, "/v1/tasks?project=shared", None).await;
    let claims: Vec<(&str, &str, &str)> = board["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| (t["id"].as_str().unwrap(), t["status"].as_str().unwrap(), t["claimed_by"].as_str().unwrap_or("-")))
        .collect();
    assert_eq!(claims, [("k1", "blocked", "claude"), ("k2", "in_progress", "key-beta"), ("k3", "in_progress", k3_holder)], "{board}");

    // Everything is recorded as the agent that did it: rows, timeline and audit.
    let made = rows(&db, "SELECT id, created_by, updated_by FROM tasks ORDER BY id");
    assert_eq!(made, [json!([1, "claude", "claude"]), json!([2, "key-beta", "key-beta"]), json!([3, "claude", k3_holder])]);
    let events = rows(&db, "SELECT item_id, type, agent_id FROM events WHERE type LIKE 'task.%' ORDER BY id");
    let want = [
        ["k1", "task.created", "claude"],
        ["k2", "task.created", "key-beta"],
        ["k1", "task.claimed", "claude"],
        ["k2", "task.claimed", "key-beta"],
        ["k1", "task.changed", "key-beta"],
        ["k1", "task.changed", "claude"],
        ["k3", "task.created", "claude"],
        ["k3", "task.claimed", k3_holder],
    ];
    assert_eq!(events, want.iter().map(|r| json!(r)).collect::<Vec<_>>());
    let audit = std::fs::read_to_string(d.home.join("audit.log")).unwrap();
    let mut by: Vec<String> = audit
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .filter(|l| l["tool"].as_str().is_some_and(|t| t.starts_with("files_") || t.starts_with("tasks_")))
        .map(|l| l["agent"].as_str().unwrap().to_string())
        .collect();
    by.sort();
    by.dedup();
    assert_eq!(by, ["claude", "key-beta"]);

    // Ending the /v1 session releases its claim; the MCP agent's handoff becomes a task.
    let sid = beta.session.clone().unwrap();
    beta.ok(Method::POST, &format!("/v1/sessions/{sid}/end"), Some(json!({"summary": "Drafted the release notes"}))).await;
    assert_eq!(mcp(&claude, "tasks_claim", json!({"id": "k2"})).await["claimed_by"], "claude");
    let ended = mcp(&claude, "session_end", json!({"summary": "Fixed the plan", "next": ["Tag the release"]})).await;
    assert_eq!(ended["tasks"], json!(["k4"]));
    // The next briefing has the board and the human's decisions.
    let brief = ok(&claude, "session_start", json!({"agent_name": "claude", "model": "claude-opus-5-5", "project": "shared"})).await;
    assert!(brief.contains("## Open tasks") && brief.contains("k4") && brief.contains("Tag the release"), "{brief}");
    assert!(inbox_of(&brief).contains("approved a2: scope files:shared for claude"), "{brief}");
    claude.cancel().await.unwrap();
}

/// `exe` with no console window (Windows): the tests may run without one.
fn quiet(exe: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut cmd = Command::new(exe);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut cmd, 0x0800_0000); // CREATE_NO_WINDOW
    cmd.stdin(std::process::Stdio::null());
    cmd
}

fn runs(exe: &Path, args: &[&str]) -> bool {
    quiet(exe).args(args).output().is_ok_and(|o| o.status.success())
}

/// `bash scripts/curl-demo.sh` when bash and curl run here, else the PowerShell version.
fn demo_script() -> Command {
    let scripts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../scripts");
    let bash: PathBuf = if cfg!(windows) { r"C:\Program Files\Git\bin\bash.exe".into() } else { "bash".into() };
    if runs(&bash, &["--version"]) && runs(Path::new("curl"), &["--version"]) {
        let mut cmd = quiet(bash);
        cmd.arg(scripts.join("curl-demo.sh"));
        return cmd;
    }
    let mut cmd = quiet(if cfg!(windows) { "powershell" } else { "pwsh" });
    cmd.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"]).arg(scripts.join("curl-demo.ps1"));
    cmd
}

#[tokio::test(flavor = "multi_thread")]
async fn the_curl_demo_runs_clean_with_an_api_key() {
    let d = DaemonGuard::start("hash");
    let owner = Rest::new(&d, &d.token);
    // The human gives the script its workspace up front, as for any script they trust with one.
    let key = api_key(&owner, "curl", &["brain:read", "brain:write", "files:curl-demo"]).await;
    let out = demo_script()
        .env("AGENTSUITE_URL", format!("http://{}", d.addr))
        .env("AGENTSUITE_TOKEN", &key)
        .env("AGENTSUITE_HOME", &d.home)
        .env("PROJECT", "curl-demo")
        .output()
        .expect("run the demo script");
    let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success() && said.contains("curl demo done") && said.contains("event: task.changed"), "{said}");

    // It did everything as its own agent, and needed no approval.
    let db = d.db();
    assert_eq!(rows(&db, "SELECT agent_id, project_id IS NOT NULL, ended_at IS NOT NULL FROM sessions"), [json!(["key-curl", 1, 1])]);
    assert_eq!(rows(&db, "SELECT count(*) FROM approvals"), [json!([0])]);
    let kinds = rows(&db, "SELECT DISTINCT agent_id FROM events WHERE type NOT IN ('tool.called', 'note')");
    assert_eq!(kinds, [json!(["key-curl"])]);
    let written = rows(&db, "SELECT DISTINCT path FROM file_versions");
    assert_eq!(written.len(), 1, "the If-Match replace kept the first version: {written:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn notes_round_trip_and_a_dropped_file_reaches_the_next_briefings() {
    let d = DaemonGuard::start("hash");
    let db = d.db();
    let owner = Rest::new(&d, &d.token);
    let mut beta = Rest::new(&d, &api_key(&owner, "beta", &["brain:read", "brain:write", "files:webapp"]).await);
    beta.open("webapp").await;
    let claude = shim_client(&d.home, "claude-code").await;
    let start = json!({"agent_name": "claude", "model": "claude-opus-5-5", "project": "webapp"});
    ok(&claude, "session_start", start.clone()).await;

    // An agent's memory appears as a note.
    let (status, m) = beta.send(Method::POST, "/v1/memories", Some(json!({"title": "Release checklist", "text": "Run the smoke tests before tagging."})), None).await;
    assert_eq!((status, m["id"].as_str()), (StatusCode::CREATED, Some("m1")), "{m}");
    let note_path = d.home.join("notes/memories/Release checklist (m1).md");
    let note = wait("the note", || std::fs::read_to_string(&note_path).ok()).await;
    assert!(note.contains("id: m1\n") && note.contains("created_by: key-beta\n") && note.contains("version: 1\n"), "{note}");
    assert!(note.contains("# Release checklist\n\nRun the smoke tests before tagging.\n"), "{note}");

    // Edited in place: the memory changes as the human, with a new version.
    std::fs::write(&note_path, note.replace("before tagging.", "before tagging, then wait for CI.")).unwrap();
    let memory = |sql: &str| rows(&db, &format!("SELECT {sql} FROM memories WHERE id = 1")).remove(0);
    wait("the edit in the brain", || (memory("version") == json!([2])).then_some(())).await;
    let got = mcp(&claude, "brain_get", json!({"id": "m1"})).await;
    assert_eq!((got["updated_by"].as_str(), got["version"].as_i64()), (Some("human"), Some(2)), "{got}");
    assert!(got["text"].as_str().unwrap().contains("then wait for CI"), "{got}");
    wait("the note rewritten as version 2", || std::fs::read_to_string(&note_path).ok().filter(|n| n.contains("version: 2\n"))).await;

    // The agents' own file writes are not news; a file the human drops into the workspace is.
    beta.ok(Method::PUT, "/v1/files/webapp/plan.md", Some("# Plan\n".into())).await;
    std::fs::write(d.home.join("workspaces/webapp/dropped.txt"), "from the human").unwrap();
    let inbox = |kind: &str| {
        Connection::open(&db)
            .unwrap()
            .query_row("SELECT summary FROM inbox WHERE kind = ?1 ORDER BY id DESC LIMIT 1", [kind], |r| r.get::<_, String>(0))
            .optional()
            .unwrap()
    };
    let item = wait("the workspace inbox item", || inbox("files_changed")).await;
    assert_eq!(item, "1 file changed in webapp: dropped.txt (new)");
    assert_eq!(rows(&db, "SELECT agent_id FROM events WHERE type = 'file.changed'"), [json!(["human"])]);

    // Each agent's next briefing shows it once.
    let brief = ok(&claude, "session_start", start.clone()).await;
    let shown = inbox_of(&brief);
    assert!(shown.contains("1 file changed in webapp: dropped.txt (new)") && !shown.contains("plan.md"), "{brief}");
    assert!(shown.contains("the human changed 1 note"), "the note edit is news too: {brief}");
    assert!(!inbox_of(&ok(&claude, "session_start", start).await).contains("dropped.txt"), "shown once per agent");
    let mut later = Rest::new(&d, &beta.token);
    assert!(inbox_of(&later.open("webapp").await).contains("dropped.txt (new)"), "the other agent's next briefing has it too");

    // Deleting the note forgets the memory as the human (restorable); restoring brings the note back.
    std::fs::remove_file(&note_path).unwrap();
    wait("the memory forgotten", || (memory("deleted_at IS NOT NULL, deleted_by") == json!([1, "human"])).then_some(())).await;
    later.ok(Method::POST, "/v1/memories/m1/restore", Some(json!({"reason": "deleted the note by mistake"}))).await;
    let trashed = d.home.join("notes/.trash/Release checklist (m1).md");
    wait("the note back from .trash", || (note_path.exists() && !trashed.exists()).then_some(())).await;
    claude.cancel().await.unwrap();
}
