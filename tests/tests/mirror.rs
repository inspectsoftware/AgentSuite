//! The watcher and the Markdown mirror in a real `agentsuited` (PHASE2's done checks): an agent's
//! memory appears as a note, editing the note in place updates the memory as `human` with a new
//! version, deleting the note forgets it; a file dropped into a workspace shows in the next
//! briefing's Inbox; a `[watcher]` folder reports a download; `agentsuited mirror --rebuild`
//! works with the daemon running and stopped. The daemon batches over its real 5 s.

use std::path::Path;
use std::time::{Duration, Instant};

use agentsuite_store::rusqlite::{Connection, OptionalExtension};
use agentsuite_tests::{DaemonGuard, agentsuited, bins, ok, ok_json};
use serde_json::json;

const DEADLINE: Duration = Duration::from_secs(45);

/// Polls `f` until it returns `Some`, or panics naming `what` after the deadline.
async fn wait<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let until = Instant::now() + DEADLINE;
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < until, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// `(text, version, updated_by, deleted)` of memory `id`, read beside the running daemon (WAL).
fn memory(db: &Path, id: i64) -> (String, i64, String, bool) {
    let c = Connection::open(db).unwrap();
    c.query_row("SELECT text, version, updated_by, deleted_at IS NOT NULL FROM memories WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap()
}

fn inbox(db: &Path, kind: &str) -> Option<String> {
    let c = Connection::open(db).unwrap();
    c.query_row("SELECT summary FROM inbox WHERE kind = ?1 ORDER BY id DESC LIMIT 1", [kind], |r| r.get(0)).optional().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn notes_inbox_and_rebuild_in_a_real_daemon() {
    let home = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let downloads = elsewhere.path().join("Downloads");
    std::fs::create_dir_all(&downloads).unwrap();
    let cfg = format!("[server]\nbind = \"127.0.0.1:0\"\n[embedding]\nmodel = \"hash\"\n[watcher]\nfolders = ['{}']\n", downloads.display());
    std::fs::write(home.path().join("config.toml"), cfg).unwrap();
    let mut d = DaemonGuard::start_in(&bins(false).daemon, home.path());
    let db = d.db();
    let c = d.http_client("codex-e2e").await;
    ok(&c, "session_start", json!({"agent_name": "codex", "model": "m", "project": "webapp"})).await;
    let m = ok_json(&c, "brain_remember", json!({"title": "Deploy with blue/green", "text": "Deploys switch traffic between two stacks."})).await;
    assert_eq!(m["id"], "m1");

    // The memory appears as a note.
    let path = home.path().join("notes").join("memories").join("Deploy with blue green (m1).md");
    let note = wait("the note", || std::fs::read_to_string(&path).ok()).await;
    assert!(note.contains("id: m1\n") && note.contains("# Deploy with blue/green\n\nDeploys switch traffic between two stacks.\n"), "{note}");

    // Edited in place: the memory changes as the human, with a new version.
    std::fs::write(&path, note.replace("between two stacks.", "between two stacks; roll back by switching again.")).unwrap();
    let (text, version, by, _) = wait("the edit in the brain", || Some(memory(&db, 1)).filter(|m| m.1 == 2)).await;
    assert_eq!((text.as_str(), version, by.as_str()), ("Deploys switch traffic between two stacks; roll back by switching again.", 2, "human"));

    // A file dropped into the workspace shows in the next briefing's Inbox; so does a download.
    let ws = home.path().join("workspaces").join("webapp");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(ws.join("dropped.txt"), "from the human").unwrap();
    std::fs::write(downloads.join("report.pdf"), "%PDF").unwrap();
    wait("the workspace inbox item", || inbox(&db, "files_changed")).await;
    let download = wait("the download inbox item", || inbox(&db, "download")).await;
    assert_eq!(download, "new in Downloads: report.pdf");
    let other = d.http_client("claude-e2e").await;
    let brief = ok(&other, "session_start", json!({"agent_name": "claude", "model": "m"})).await;
    assert!(brief.contains("## Inbox") && brief.contains("1 file changed in webapp: dropped.txt (new)") && brief.contains("new in Downloads: report.pdf"), "{brief}");

    // Deleting the note forgets the memory (restorable).
    std::fs::remove_file(&path).unwrap();
    wait("the memory forgotten", || memory(&db, 1).3.then_some(())).await;

    // mirror --rebuild, through the running daemon, then on its own.
    let out = agentsuited(home.path(), &["mirror", "--rebuild"]).output().unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && said.starts_with("wrote 2 of 2 notes"), "{said}{}", String::from_utf8_lossy(&out.stderr));
    c.cancel().await.unwrap();
    other.cancel().await.unwrap();
    assert!(agentsuited(home.path(), &["stop"]).status().unwrap().success());
    assert!(d.wait_exit(Duration::from_secs(15)).is_some(), "the daemon stops (the watcher thread too)");
    std::fs::remove_dir_all(home.path().join("notes")).unwrap();
    let out = agentsuited(home.path(), &["mirror", "--rebuild"]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(home.path().join("notes").join(".trash").join("Deploy with blue green (m1).md").exists());
    let out = agentsuited(home.path(), &["mirror"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2), "mirror without --rebuild is a usage error");
}
