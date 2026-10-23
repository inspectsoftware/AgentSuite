//! The watcher on real file events in temp homes: the Markdown mirror's round trip (an agent's
//! memory becomes a note, the human's edit comes back as a human version, deleting the note
//! forgets it), new and malformed notes, renames, mass deletes, a deleted notes folder, start
//! after offline edits and after the brain was replaced; workspace files dropped by hand reach
//! the index, the timeline and the next briefing's Inbox, AgentSuite's own writes do not, nor
//! files behind a link out of the workspace; a watched Downloads folder. Every wait polls against a generous deadline.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use agentsuite_brain::{Brain, Config, Ctx, Reply};
use agentsuite_store::db_err;
use agentsuite_watcher::{Options, Watcher};
use serde_json::{Value, json};
use tempfile::TempDir;

const DEADLINE: Duration = Duration::from_secs(30);

fn open() -> (TempDir, Brain) {
    let dir = tempfile::tempdir().unwrap();
    let b = Brain::open(dir.path(), Config { embedding_model: "hash".into(), writes_per_minute: 1000, ..Config::default() }).unwrap();
    (dir, b)
}

fn watch(b: &Brain, home: &Path, folders: Vec<PathBuf>) -> Watcher {
    Watcher::start(b.clone(), home, Options { folders, quiet: Duration::from_millis(300) }).unwrap()
}

fn call(b: &Brain, ctx: &mut Ctx, tool: &str, args: Value) -> Value {
    match b.call(ctx, tool, args).unwrap_or_else(|e| panic!("{tool}: {e}")) {
        Reply::Json(v) => v,
        Reply::Text(t) => Value::String(t),
    }
}

fn agent(b: &Brain, name: &str) -> Ctx {
    let mut ctx = Ctx::new(Some("test/1".into()));
    call(b, &mut ctx, "session_start", json!({"agent_name": name, "model": "m", "project": "webapp"}));
    ctx
}

/// Polls `f` until it returns `Some`, or panics naming `what` after the deadline.
fn wait<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let until = Instant::now() + DEADLINE;
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < until, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn text(p: &Path) -> Option<String> {
    fs::read_to_string(p).ok()
}

fn int(b: &Brain, sql: &str) -> i64 {
    b.store().read(|c| c.query_row(sql, [], |r| r.get(0)).map_err(db_err)).unwrap()
}

/// Inbox rows of `kind`: `(summary, data)`, oldest first.
fn inbox(b: &Brain, kind: &str) -> Vec<(String, Value)> {
    b.store()
        .read(|c| {
            let mut st = c.prepare("SELECT summary, coalesce(data, 'null') FROM inbox WHERE kind = ?1 ORDER BY id").map_err(db_err)?;
            let rows = st.query_map([kind], |r| Ok((r.get::<_, String>(0)?, serde_json::from_str(&r.get::<_, String>(1)?).unwrap()))).map_err(db_err)?;
            rows.collect::<Result<Vec<_>, _>>().map_err(db_err)
        })
        .unwrap()
}

fn note(home: &Path, rel: &str) -> PathBuf {
    home.join("notes").join(rel)
}

#[test]
fn an_agents_memory_round_trips_through_its_note() {
    let (d, b) = open();
    let home = d.path();
    let w = watch(&b, home, vec![]);
    let mut ctx = agent(&b, "codex");
    call(&b, &mut ctx, "brain_link", json!({"entities": [{"name": "postgres", "kind": "tool"}]}));
    let m = call(&b, &mut ctx, "brain_remember", json!({"title": "Use cargo for builds", "text": "The project builds with cargo.", "tags": ["rust", "#ops"]}));
    assert_eq!(m["id"], "m1");
    call(&b, &mut ctx, "brain_link", json!({"links": [{"from": "m1", "to": "postgres", "rel": "relates_to"}]}));

    let path = note(home, "memories/Use cargo for builds (m1).md");
    let first = wait("the memory's note", || text(&path).filter(|t| t.contains("Links: relates_to [[postgres]]")));
    assert!(first.starts_with("---\nid: m1\nkind: fact\ntags:\n  - rust\n  - ops\nimportance: 3\npinned: false\nentity: webapp\nsource: agent\ncreated_by: codex\n"), "{first}");
    assert!(first.contains("version: 1\n---\n# Use cargo for builds\n\nThe project builds with cargo.\n\nEntity: [[webapp]]\n"), "{first}");
    let project = wait("the project's note", || text(&note(home, "webapp.md")));
    assert!(project.starts_with("---\nid: e1\nkind: project\nstatus:\n") && project.contains("# webapp\n"), "{project}");
    assert!(text(&note(home, "postgres.md")).is_some_and(|t| t.contains("kind: tool")));

    // The human edits the note: text and tags; the footer and read-only fields are ignored, and
    // the tags the human left alone stay as stored ("#ops" was stored as "ops").
    let edited = first.replace("The project builds with cargo.", "The project builds with cargo and nextest.").replace("  - rust\n", "  - rust\n  - Build\n");
    fs::write(&path, &edited).unwrap();
    let mem = wait("the human's edit in the brain", || Some(b.memory("m1").unwrap()).filter(|m| m["version"] == 2));
    assert_eq!((&mem["text"], &mem["tags"], &mem["updated_by"], &mem["title"]), (&json!("The project builds with cargo and nextest."), &json!(["rust", "build", "ops"]), &json!("human"), &json!("Use cargo for builds")));
    assert_eq!(mem["history"][0]["version"], 1);
    let rewritten = wait("the note written again as version 2", || text(&path).filter(|t| t.contains("version: 2")));
    assert!(rewritten.contains("updated_by: human") && rewritten.contains("  - build\n"), "{rewritten}");
    let edits = wait("a note_edited inbox item", || Some(inbox(&b, "note_edited")).filter(|i| !i.is_empty()));
    assert!(edits[0].0.contains("m1 \"Use cargo for builds\" edited"), "{edits:?}");
    // Its own write is not read back: still version 2 a moment later.
    std::thread::sleep(Duration::from_millis(800));
    assert_eq!(b.memory("m1").unwrap()["version"], 2);

    // Deleting the note forgets the memory (restorable) and moves the note to .trash.
    fs::remove_file(&path).unwrap();
    let gone = wait("the memory forgotten", || Some(b.memory("m1").unwrap()).filter(|m| !m["deleted_at"].is_null()));
    assert_eq!(gone["deleted_by"], "human");
    assert!(gone["deleted_reason"].as_str().unwrap().contains("note memories/Use cargo for builds (m1).md was deleted"));
    wait("the note in .trash", || text(&note(home, ".trash/Use cargo for builds (m1).md")).filter(|t| t.contains("version: 2")));

    // Moving it back out of .trash restores the memory.
    fs::rename(note(home, ".trash/Use cargo for builds (m1).md"), &path).unwrap();
    let back = wait("the memory restored", || Some(b.memory("m1").unwrap()).filter(|m| m["deleted_at"].is_null()));
    assert_eq!(back["version"], 2, "restoring is not an edit");
    wait("the note in place again", || (path.exists() && !note(home, ".trash/Use cargo for builds (m1).md").exists()).then_some(()));
    drop(w);
}

#[test]
fn new_notes_become_memories_and_bad_ones_change_nothing() {
    let (d, b) = open();
    let home = d.path();
    let _w = watch(&b, home, vec![]);
    wait("notes/ written at start", || note(home, "memories").is_dir().then_some(()));

    // Editors save an empty note first: nothing happens until it has text.
    let mine = note(home, "My idea.md");
    fs::write(&mine, "").unwrap();
    std::thread::sleep(Duration::from_millis(800));
    assert_eq!(int(&b, "SELECT count(*) FROM memories"), 0);
    fs::write(&mine, "---\ntags: [plans]\nimportance: 4\n---\n# Ship on Friday\n\nShip the watcher on Friday.\n").unwrap();
    wait("a memory from the new note", || (int(&b, "SELECT count(*) FROM memories") == 1).then_some(()));
    let m = b.memory("m1").unwrap();
    assert_eq!((&m["title"], &m["text"], &m["source"], &m["created_by"], &m["importance"], &m["tags"]), (&json!("Ship on Friday"), &json!("Ship the watcher on Friday."), &json!("human"), &json!("human"), &json!(4), &json!(["plans"])));
    // The note stays where the human put it and gains its id.
    let written = wait("the id written into the note", || text(&mine).filter(|t| t.starts_with("---\nid: m1\n")));
    assert!(written.contains("# Ship on Friday\n\nShip the watcher on Friday.\n"), "{written}");
    assert!(!note(home, "memories/Ship on Friday (m1).md").exists());

    // Malformed frontmatter: an inbox item explains, nothing changes, the note is left alone.
    let bad = written.replace("importance: 4", "importance: high").replace("Ship the watcher", "Ship it");
    fs::write(&mine, &bad).unwrap();
    let invalid = wait("a note_invalid inbox item", || inbox(&b, "note_invalid").pop());
    assert!(invalid.0.contains("note My idea.md was not applied: line") && invalid.0.contains("importance must be a whole number"), "{invalid:?}");
    assert_eq!(invalid.1["path"], "My idea.md");
    assert_eq!(b.memory("m1").unwrap()["version"], 1);
    // An agent's change meanwhile does not overwrite the human's unread note.
    let mut ctx = agent(&b, "codex");
    let p = call(&b, &mut ctx, "brain_remember", json!({"id": "m1", "text": "Ship the watcher on Monday."}));
    assert_eq!(p["action"], "proposed", "human-written memories take proposals");
    std::thread::sleep(Duration::from_millis(800));
    assert_eq!(text(&mine).unwrap(), bad);

    // A wrong id is refused the same way.
    fs::write(note(home, "other.md"), "---\nid: m99\n---\n# Lost\n\ntext\n").unwrap();
    wait("the unknown id reported", || inbox(&b, "note_invalid").into_iter().find(|i| i.0.contains("m99 is not in the brain")));
}

#[test]
fn renames_moves_and_mass_deletes() {
    let (d, b) = open();
    let home = d.path();
    let _w = watch(&b, home, vec![]);
    let mut ctx = agent(&b, "codex");
    for i in 1..=12 {
        call(&b, &mut ctx, "brain_remember", json!({"title": format!("Fact number {i}"), "text": format!("Fact {i} is true."), "dedupe": false}));
    }
    let one = note(home, "memories/Fact number 1 (m1).md");
    wait("twelve notes", || note(home, "memories/Fact number 12 (m12).md").exists().then_some(()));

    // Renaming a note named after its title renames the memory (Obsidian's inline title).
    fs::rename(&one, note(home, "memories/Better name (m1).md")).unwrap();
    wait("the new title", || (b.memory("m1").unwrap()["title"] == "Better name").then_some(()));
    let renamed = wait("the heading follows", || text(&note(home, "memories/Better name (m1).md")).filter(|t| t.contains("# Better name\n")));
    assert!(renamed.contains("id: m1"));
    assert!(!one.exists());

    // Moving a note into a folder of the human's keeps its title and its new place.
    fs::create_dir_all(note(home, "mine")).unwrap();
    fs::rename(note(home, "memories/Fact number 2 (m2).md"), note(home, "mine/Fact number 2 (m2).md")).unwrap();
    call(&b, &mut ctx, "brain_remember", json!({"id": "m2", "text": "Fact 2 is still true."}));
    wait("the agent's change in the moved note", || text(&note(home, "mine/Fact number 2 (m2).md")).filter(|t| t.contains("Fact 2 is still true.")));
    assert_eq!(b.memory("m2").unwrap()["title"], "Fact number 2");
    assert!(!note(home, "memories/Fact number 2 (m2).md").exists());

    // Deleting more than 10 notes at once forgets nothing; the notes come back.
    let all: Vec<PathBuf> = fs::read_dir(note(home, "memories")).unwrap().map(|e| e.unwrap().path()).collect();
    assert_eq!(all.len(), 11);
    all.iter().for_each(|p| fs::remove_file(p).unwrap());
    let refused = wait("the mass delete refused", || inbox(&b, "note_invalid").pop());
    assert!(refused.0.contains("11 notes were deleted at once") && refused.0.contains("nothing was forgotten"), "{refused:?}");
    assert_eq!(int(&b, "SELECT count(*) FROM memories WHERE deleted_at IS NULL"), 12);
    wait("the notes written again", || (fs::read_dir(note(home, "memories")).unwrap().count() == 11).then_some(()));

    // Deleting the notes folder itself forgets nothing either: it is written again.
    fs::remove_dir_all(home.join("notes")).unwrap();
    wait("notes/ written again", || note(home, "memories/Better name (m1).md").exists().then_some(()));
    assert_eq!(int(&b, "SELECT count(*) FROM memories WHERE deleted_at IS NULL"), 12);
    assert_eq!(inbox(&b, "note_invalid").len(), 1);
    // And it is watched again.
    let p = note(home, "memories/Fact number 3 (m3).md");
    let t = wait("note 3 back", || text(&p));
    fs::write(&p, t.replace("Fact 3 is true.", "Fact 3 was checked.")).unwrap();
    wait("an edit after the folder came back", || (b.memory("m3").unwrap()["text"] == "Fact 3 was checked.").then_some(()));
}

#[test]
fn start_reads_offline_edits_unless_the_brain_was_replaced() {
    let (d, b) = open();
    let home = d.path();
    let mut ctx = agent(&b, "codex");
    call(&b, &mut ctx, "brain_remember", json!({"title": "Offline", "text": "Written before the edit."}));
    let path = note(home, "memories/Offline (m1).md");
    let w = watch(&b, home, vec![]);
    let t = wait("the note", || text(&path));
    drop(w);

    // Edited while nothing watched: read back at the next start.
    fs::write(&path, t.replace("Written before the edit.", "Edited offline.")).unwrap();
    let w = watch(&b, home, vec![]);
    wait("the offline edit", || (b.memory("m1").unwrap()["text"] == "Edited offline.").then_some(()));
    wait("version 2 in the note", || text(&path).filter(|t| t.contains("version: 2")));
    drop(w);

    // A note edited while the brain was replaced (the marker names another brain): the brain
    // wins and the note is written again, nothing is read back.
    let t = text(&path).unwrap();
    fs::write(&path, t.replace("Edited offline.", "Stale text from another brain.")).unwrap();
    fs::write(note(home, ".agentsuite-mirror.json"), r#"{"event":1,"ts":"1999-01-01T00:00:00.000Z"}"#).unwrap();
    let w = watch(&b, home, vec![]);
    wait("the note written from the brain", || text(&path).filter(|t| t.contains("Edited offline.")));
    assert_eq!(b.memory("m1").unwrap()["text"], "Edited offline.");
    let r = w.rebuild().unwrap();
    assert_eq!((r["notes"].as_i64(), r["written"].as_i64()), (Some(2), Some(2)), "{r}");
    drop(w);
    // Without a daemon: the same rewrite from the brain.
    fs::remove_file(&path).unwrap();
    let r = agentsuite_watcher::rebuild(&b, home).unwrap();
    assert_eq!(r["written"], 2);
    assert!(path.exists());
}

#[test]
fn files_dropped_into_a_workspace_reach_the_next_briefing() {
    let (d, b) = open();
    let home = d.path();
    let _w = watch(&b, home, vec![]);
    let mut ctx = agent(&b, "codex");
    b.store()
        .write(|tx| tx.execute_batch("INSERT INTO permissions(agent_id, scope, granted_by, granted_at) VALUES ('codex', 'files:webapp', 'human', 't')").map_err(db_err))
        .unwrap();
    call(&b, &mut ctx, "files_write", json!({"path": "plan.md", "text": "# Plan\n"}));
    let ws = home.join("workspaces").join("webapp");
    fs::create_dir_all(ws.join("docs")).unwrap();
    fs::write(ws.join("docs").join("dropped.txt"), "dropped by hand: zebra crossing").unwrap();
    fs::write(ws.join(".x.agentsuite-tmp"), "temp").unwrap();

    let item = wait("a files_changed inbox item", || inbox(&b, "files_changed").pop());
    assert_eq!(item.0, "1 file changed in webapp: docs/dropped.txt (new)", "AgentSuite's own write is not news");
    assert_eq!(item.1["files"], json!([{"path": "docs/dropped.txt", "change": "new"}]));
    let ev = call(&b, &mut ctx, "timeline_query", json!({"types": ["file.changed"]}));
    assert_eq!((&ev["events"][0]["agent"], &ev["events"][0]["summary"]), (&json!("human"), &json!("1 file changed in webapp")), "names stay in the inbox");
    let hits = call(&b, &mut ctx, "files_search", json!({"query": "zebra"}));
    assert_eq!(hits["hits"][0]["path"], "docs/dropped.txt");

    // The next agent's briefing shows it once.
    let mut other = Ctx::new(None);
    let brief = call(&b, &mut other, "session_start", json!({"agent_name": "claude", "model": "m"}));
    let brief = brief.as_str().unwrap();
    assert!(brief.contains("## Inbox") && brief.contains("1 file changed in webapp: docs/dropped.txt (new)"), "{brief}");

    // Edited and deleted by hand.
    fs::write(ws.join("plan.md"), "# Plan v2\n").unwrap();
    fs::remove_file(ws.join("docs").join("dropped.txt")).unwrap();
    let item = wait("a second files_changed item", || Some(inbox(&b, "files_changed")).filter(|i| i.len() == 2).and_then(|mut i| i.pop()));
    assert_eq!(item.0, "2 files changed in webapp: docs/dropped.txt (deleted), plan.md");
    assert_eq!(int(&b, "SELECT count(*) FROM files_index WHERE path = 'docs/dropped.txt'"), 0);
    let read = call(&b, &mut ctx, "files_read", json!({"path": "plan.md"}));
    assert!(read["text"].as_str().unwrap().contains("# Plan v2"));

    // A whole project folder moved in: its files, not its .git, nor a stray file beside it.
    let elsewhere = tempfile::tempdir().unwrap();
    let proj = elsewhere.path().join("proj");
    fs::create_dir_all(proj.join("sub")).unwrap();
    fs::create_dir_all(proj.join(".git")).unwrap();
    fs::write(proj.join("a.txt"), "a").unwrap();
    fs::write(proj.join("sub").join("b.txt"), "b").unwrap();
    fs::write(proj.join(".git").join("HEAD"), "ref").unwrap();
    fs::rename(&proj, home.join("workspaces").join("imported")).unwrap();
    fs::write(home.join("workspaces").join("loose.txt"), "no project").unwrap();
    let item = wait("the moved-in project", || inbox(&b, "files_changed").into_iter().find(|i| i.0.contains("in imported")));
    assert_eq!(item.0, "2 files changed in imported: a.txt (new), sub/b.txt (new)");
    assert_eq!(int(&b, "SELECT count(*) FROM files_index WHERE project = 'imported'"), 2);
    assert_eq!(int(&b, "SELECT count(*) FROM files_index WHERE project = 'loose.txt'"), 0);
}

#[test]
fn a_link_out_of_a_workspace_is_not_followed() {
    let (d, b) = open();
    let home = d.path();
    let ws = home.join("workspaces").join("webapp");
    fs::create_dir_all(&ws).unwrap();
    let outside = tempfile::tempdir().unwrap();
    // There before the watch is set up, like a repo's `aws -> ~/.aws`.
    dir_link(outside.path(), &ws.join("aws"));
    let _w = watch(&b, home, vec![]);
    wait("the watch to start", || home.join("notes").is_dir().then_some(()));
    std::thread::sleep(Duration::from_millis(300));

    fs::write(outside.path().join("credentials"), "aws_secret_access_key = SECRET").unwrap();
    fs::write(ws.join("after.txt"), "after").unwrap();
    let item = wait("the change beside the link", || inbox(&b, "files_changed").into_iter().find(|i| i.0.contains("after.txt")));
    assert_eq!(item.0, "1 file changed in webapp: after.txt (new)");
    assert_eq!(int(&b, "SELECT count(*) FROM files_index WHERE path LIKE 'aws/%'"), 0);
}

#[cfg(windows)]
fn dir_link(target: &Path, link: &Path) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let out = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(link).arg(target).creation_flags(CREATE_NO_WINDOW).output().unwrap();
    assert!(out.status.success(), "mklink /J: {}", String::from_utf8_lossy(&out.stderr));
}

#[cfg(unix)]
fn dir_link(target: &Path, link: &Path) {
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[test]
fn a_watched_downloads_folder_reports_finished_downloads() {
    let (d, b) = open();
    let home = d.path();
    let elsewhere = tempfile::tempdir().unwrap();
    let downloads = elsewhere.path().join("Downloads");
    fs::create_dir_all(&downloads).unwrap();
    let _w = watch(&b, home, vec![downloads.clone()]);
    wait("the watch to start", || home.join("notes").is_dir().then_some(()));
    std::thread::sleep(Duration::from_millis(300));
    // Browsers download to a temp name, then rename.
    fs::write(downloads.join("report.pdf.crdownload"), "half").unwrap();
    fs::rename(downloads.join("report.pdf.crdownload"), downloads.join("report.pdf")).unwrap();
    let item = wait("a download inbox item", || inbox(&b, "download").pop());
    assert_eq!(item.0, "new in Downloads: report.pdf");
    assert_eq!(item.1["new"], json!(["report.pdf"]));
    assert!(inbox(&b, "files_changed").is_empty());
}
