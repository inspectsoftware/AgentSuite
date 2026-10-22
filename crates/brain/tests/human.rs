//! Live events and the human's operations (the desktop app's `/api`), through the brain.

use agentsuite_brain::{Brain, Config, Ctx, ErrorCode, LiveEvent, MemoryList, MemoryPatch, NewMemory, Reply, SessionList, TimelineList};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::broadcast::Receiver;

fn open() -> (TempDir, Brain) {
    let dir = tempfile::tempdir().unwrap();
    let b = Brain::open(dir.path(), Config { embedding_model: "hash".into(), ..Config::default() }).unwrap();
    (dir, b)
}

fn call(b: &Brain, ctx: &mut Ctx, tool: &str, args: Value) -> Value {
    match b.call(ctx, tool, args).unwrap_or_else(|e| panic!("{tool}: {e}")) {
        Reply::Json(v) => v,
        Reply::Text(t) => Value::String(t),
    }
}

fn start(b: &Brain, agent: &str, project: Option<&str>) -> Ctx {
    let mut ctx = Ctx::new(Some("test/1".into()));
    call(b, &mut ctx, "session_start", json!({"agent_name": agent, "model": "test-model", "purpose": "testing", "project": project}));
    ctx
}

/// Everything received so far, as the JSON the app sees.
fn drain(rx: &mut Receiver<LiveEvent>) -> Vec<Value> {
    std::iter::from_fn(|| rx.try_recv().ok()).map(|e| serde_json::to_value(e).unwrap()).collect()
}

fn of_type<'a>(events: &'a [Value], ty: &str) -> Vec<&'a Value> {
    events.iter().filter(|e| e["type"] == ty).collect()
}

#[test]
fn live_events_cover_calls_events_notes_and_sessions() {
    let (_d, b) = open();
    let mut rx = b.subscribe();
    let mut ctx = start(&b, "claude-code", Some("webapp"));
    let id = call(&b, &mut ctx, "brain_remember", json!({"text": "The API token is rotated monthly", "tags": ["api"]}))["id"].clone();
    assert_eq!(call(&b, &mut ctx, "session_note", json!({"text": "  Checking how tokens rotate  "})), json!({"ok": true}));
    // A write that fails rolls back, so its timeline events never show up live.
    let bad = json!({"entities": [{"name": "ghost", "kind": "topic"}], "links": [{"from": "ghost", "to": "nowhere", "rel": "relates_to"}]});
    assert!(b.call(&mut ctx, "brain_link", bad).is_err());
    call(&b, &mut ctx, "session_end", json!({"summary": "Done"}));

    let ev = drain(&mut rx);
    let sessions = of_type(&ev, "session");
    assert_eq!(sessions.len(), 2, "{ev:#?}");
    assert_eq!(
        (&sessions[0]["state"], &sessions[0]["agent"], &sessions[0]["model"], &sessions[0]["purpose"], &sessions[0]["end_kind"]),
        (&json!("started"), &json!("claude-code"), &json!("test-model"), &json!("testing"), &Value::Null)
    );
    assert_eq!((&sessions[1]["state"], &sessions[1]["end_kind"], &sessions[1]["session"]), (&json!("ended"), &json!("explicit"), &json!("s1")));

    let calls = of_type(&ev, "call");
    let tools: Vec<&str> = calls.iter().map(|c| c["tool"].as_str().unwrap()).collect();
    assert_eq!(tools, ["session_start", "brain_remember", "session_note", "brain_link", "session_end"]);
    let remember = calls[1];
    assert_eq!((&remember["ok"], &remember["error"], &remember["session"], &remember["agent"]), (&json!(true), &Value::Null, &json!("s1"), &json!("claude-code")));
    assert_eq!(remember["args"]["text"], "The API token is rotated monthly");
    assert!(remember["preview"].as_str().unwrap().contains(id.as_str().unwrap()) && remember["summary"].as_str().unwrap().contains("created"));
    assert!(remember["ms"].is_u64() && remember["bytes"].as_u64().unwrap() > 0);
    assert_eq!((&calls[3]["ok"], &calls[3]["error"]), (&json!(false), &json!("not_found")));
    assert!(calls[3]["preview"].as_str().unwrap().contains("fix:"));
    assert!(calls[0]["preview"].as_str().unwrap().chars().count() <= 1500, "briefing preview is cut");

    let notes = of_type(&ev, "note");
    assert_eq!(notes.len(), 1);
    assert_eq!((&notes[0]["text"], &notes[0]["agent"], &notes[0]["session"]), (&json!("Checking how tokens rotate"), &json!("claude-code"), &json!("s1")));

    let events: Vec<&str> = of_type(&ev, "event").iter().map(|e| e["event"].as_str().unwrap()).collect();
    assert_eq!(events, ["entity.created", "session.started", "memory.created", "session.ended"], "no tool.called, note or rolled-back entity");
    let created = of_type(&ev, "event")[2];
    assert_eq!((&created["item"], &created["agent"], &created["session"]), (&id, &json!("claude-code"), &json!("s1")));
    assert!(created["id"].as_str().unwrap().starts_with('t'));

    // Notes stay out of timeline_query unless asked for, and out of the briefing.
    let mut other = start(&b, "codex", Some("webapp"));
    let t = call(&b, &mut other, "timeline_query", json!({"limit": 50}));
    assert!(!t.to_string().contains("Checking how tokens rotate"), "{t}");
    let t = call(&b, &mut other, "timeline_query", json!({"types": ["note"]}));
    assert_eq!(t["events"][0]["summary"], "Checking how tokens rotate");
    let brief = call(&b, &mut ctx, "session_start", json!({"agent_name": "claude-code", "model": "m", "project": "webapp"}));
    assert!(!brief.as_str().unwrap().contains("tokens rotate"));
    let e = b.call(&mut other, "session_note", json!({"text": "x".repeat(501)})).unwrap_err();
    assert!(e.fix.unwrap().starts_with("session_note("));
}

#[test]
fn human_edits_are_versioned_evented_audited_and_protected() {
    let (dir, b) = open();
    let mut ctx = start(&b, "claude-code", None);
    call(&b, &mut ctx, "brain_remember", json!({"text": "Deploys run on Fridays", "tags": ["deploy"]}));
    let mut rx = b.subscribe();

    let patch: MemoryPatch = serde_json::from_value(json!({"text": "Deploys run on Thursdays", "importance": 5, "pinned": true})).unwrap();
    assert_eq!(b.human_patch_memory("m1", patch).unwrap(), json!({"id": "m1", "version": 2}));
    let m = b.memory("m1").unwrap();
    assert_eq!((&m["text"], &m["importance"], &m["pinned"], &m["updated_by"], &m["version"]), (&json!("Deploys run on Thursdays"), &json!(5), &json!(true), &json!("human"), &json!(2)));
    assert_eq!(m["history"][0]["version"], 1);
    assert_eq!((&m["history"][0]["changed_by"], &m["history"][0]["data"]["text"]), (&json!("human"), &json!("Deploys run on Fridays")));
    let ev = drain(&mut rx);
    let updated = of_type(&ev, "event");
    assert_eq!((&updated[0]["event"], &updated[0]["agent"], &updated[0]["session"]), (&json!("memory.updated"), &json!("human"), &Value::Null));

    // An agent's change to it is now a proposal, flagged for review; the human accepts it.
    let p = call(&b, &mut ctx, "brain_remember", json!({"id": "m1", "text": "Deploys run on Mondays"}));
    assert_eq!((&p["action"], &p["id"]), (&json!("proposed"), &json!("m2")));
    let flagged = b.memories(MemoryList { flagged: Some(true), ..Default::default() }).unwrap();
    assert_eq!(flagged["items"].as_array().unwrap().len(), 1);
    assert_eq!(flagged["items"][0]["review"], "proposed change to m1");
    assert_eq!(b.status()["flagged"], 1);
    b.human_patch_memory("m2", serde_json::from_value(json!({"review": null})).unwrap()).unwrap();
    assert_eq!(b.memory("m2").unwrap()["review"], Value::Null);
    assert_eq!(b.status()["flagged"], 0);

    // Revert writes the old content back as a new version.
    assert_eq!(b.human_revert_memory("m1", 1).unwrap(), json!({"id": "m1", "version": 3}));
    let m = b.memory("m1").unwrap();
    assert_eq!((&m["text"], &m["pinned"], &m["importance"]), (&json!("Deploys run on Fridays"), &json!(false), &json!(3)));
    assert_eq!(m["history"][0]["reason"], "reverted to version 1");
    assert_eq!(b.human_revert_memory("m1", 9).unwrap_err().code, ErrorCode::NotFound);

    // Forget (no budget, no protection) and restore.
    assert_eq!(b.human_forget_memory("m1", Some("wrong")).unwrap(), json!({"forgotten": "m1"}));
    assert_eq!(b.human_forget_memory("m1", None).unwrap_err().code, ErrorCode::Conflict);
    let gone = b.memories(MemoryList { deleted: Some(true), ..Default::default() }).unwrap();
    assert_eq!(gone["items"][0]["id"], "m1");
    let e = b.human_patch_memory("m1", serde_json::from_value(json!({"title": "x"})).unwrap()).unwrap_err();
    assert_eq!(e.code, ErrorCode::Conflict);
    assert_eq!(b.human_restore_memory("m1").unwrap(), json!({"restored": "m1"}));
    assert_eq!(b.human_restore_memory("m1").unwrap_err().code, ErrorCode::Conflict);

    // Human-written memories: source human, an agent cannot forget them.
    let new = NewMemory { text: "I prefer tabs".into(), title: None, kind: None, tags: Some(vec!["Style".into()]), importance: None, entity: None, pinned: Some(true) };
    assert_eq!(b.human_create_memory(new).unwrap(), json!({"id": "m3"}));
    let m = b.memory("m3").unwrap();
    assert_eq!((&m["source"], &m["created_by"], &m["tags"], &m["session"]), (&json!("human"), &json!("human"), &json!(["style"]), &Value::Null));
    assert_eq!(b.call(&mut ctx, "brain_forget", json!({"ids": ["m3"], "reason": "x"})).unwrap_err().code, ErrorCode::Forbidden);

    // Bad input teaches.
    for (patch, msg) in [(json!({}), "nothing to change"), (json!({"review": "x"}), "only be cleared"), (json!({"importance": 9}), "out of range"), (json!({"kind": "digest"}), "reserved")] {
        let e = b.human_patch_memory("m3", serde_json::from_value(patch).unwrap()).unwrap_err();
        assert!(e.message.contains(msg) && e.fix.is_some(), "{e}");
    }
    assert_eq!(b.memory("e1").unwrap_err().code, ErrorCode::InvalidInput);
    assert_eq!(b.memory("m99").unwrap_err().code, ErrorCode::NotFound);

    let audit = std::fs::read_to_string(dir.path().join("audit.log")).unwrap();
    for op in ["api.memory.patch", "api.memory.revert", "api.memory.forget", "api.memory.restore", "api.memory.create"] {
        assert!(audit.lines().any(|l| l.contains(&format!("\"tool\":\"{op}\"")) && l.contains("\"agent\":\"human\"")), "{op} audited");
    }
}

#[test]
fn human_ends_a_session_with_digest_rules() {
    let (_d, b) = open();
    let mut ctx = start(&b, "claude-code", None);
    call(&b, &mut ctx, "brain_remember", json!({"text": "Caches expire after an hour"}));
    let idle = start(&b, "codex", None);
    let mut rx = b.subscribe();
    assert_eq!(b.human_end_session("s1").unwrap(), json!({"ended": "s1"}));
    let e = b.human_end_session("s1").unwrap_err();
    assert_eq!(e.code, ErrorCode::Conflict);
    assert_eq!(b.human_end_session("m1").unwrap_err().code, ErrorCode::InvalidInput);
    assert_eq!(b.human_end_session("s99").unwrap_err().code, ErrorCode::NotFound);
    // The agent is stopped at once, not at its next session touch, and cannot end s1 again.
    let e = b.call(&mut ctx, "brain_remember", json!({"text": "Caches are warmed at boot"})).unwrap_err();
    assert!(e.code == ErrorCode::NoSession && e.message.contains("the human ended session s1"), "{e}");
    let e = b.call(&mut ctx, "session_end", json!({"summary": "Agent says it is done"})).unwrap_err();
    assert_eq!(e.code, ErrorCode::NoSession);

    let ev = drain(&mut rx);
    let ended = of_type(&ev, "session");
    assert_eq!(ended.len(), 1, "{ev:#?}");
    assert_eq!((&ended[0]["state"], &ended[0]["end_kind"], &ended[0]["agent"]), (&json!("ended"), &json!("human"), &json!("claude-code")));
    let list = b.sessions(SessionList::default()).unwrap();
    let s1 = &list["sessions"][1];
    assert_eq!((&s1["id"], &s1["end_kind"], &s1["summary"]), (&json!("s1"), &json!("human"), &json!("ended by the human")));
    assert_eq!((&s1["calls"], &s1["writes"], &s1["last_tool"]), (&json!(1), &json!(1), &json!("brain_remember")));
    let digest = b.memories(MemoryList { kind: Some("digest".into()), ..Default::default() }).unwrap();
    assert_eq!(digest["items"].as_array().unwrap().len(), 1, "it wrote, so it gets a digest");
    assert!(b.memory("m2").unwrap()["text"].as_str().unwrap().contains("was ended by the human"));
    let open = b.sessions(SessionList { open: Some(true), ..Default::default() }).unwrap();
    assert_eq!(open["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(open["sessions"][0]["id"], format!("s{}", idle.session_id().unwrap()));
}

#[test]
fn lists_page_and_filter() {
    let (_d, b) = open();
    let mut ctx = start(&b, "claude-code", Some("webapp"));
    for i in 0..5 {
        call(&b, &mut ctx, "brain_remember", json!({"text": format!("Fact number {i} about rollbacks"), "dedupe": false}));
    }
    call(&b, &mut ctx, "session_note", json!({"text": "thinking"}));
    let page = b.memories(MemoryList { limit: Some(2), ..Default::default() }).unwrap();
    assert_eq!(page["items"].as_array().unwrap().iter().map(|m| m["id"].as_str().unwrap()).collect::<Vec<_>>(), ["m5", "m4"]);
    assert_eq!(page["next_cursor"], "o2");
    assert!(page.get("mode").is_none());
    let next = b.memories(MemoryList { limit: Some(2), cursor: Some("o4".into()), ..Default::default() }).unwrap();
    assert_eq!((next["items"].as_array().unwrap().len(), &next["next_cursor"]), (1, &Value::Null));
    assert_eq!(page["items"][0]["entity"], json!({"id": "e1", "name": "webapp"}));
    let hits = b.memories(MemoryList { query: Some("rollbacks number 3".into()), ..Default::default() }).unwrap();
    assert_eq!((&hits["mode"], &hits["items"][0]["id"]), (&json!("hybrid"), &json!("m4")));
    assert!(hits["items"][0]["score"].as_f64().unwrap() > 0.0);
    assert!(b.memories(MemoryList { kind: Some("nope".into()), ..Default::default() }).is_err());
    assert!(b.memories(MemoryList { cursor: Some("b3".into()), ..Default::default() }).is_err());

    let ents = b.entities(agentsuite_brain::EntityList { query: Some("web".into()), ..Default::default() }).unwrap();
    assert_eq!((&ents["items"][0]["id"], &ents["items"][0]["memories"]), (&json!("e1"), &json!(5)));
    let e = b.entity("e1").unwrap();
    assert_eq!((e["memories"].as_array().unwrap().len(), &e["memories_total"]), (5, &json!(5)));
    let p = b.human_patch_entity("e1", serde_json::from_value(json!({"status": "beta", "pinned": true})).unwrap()).unwrap();
    assert_eq!(p, json!({"id": "e1", "version": 2}));
    assert_eq!(b.entity("e1").unwrap()["history"][0]["changed_by"], "human");
    assert!(b.human_patch_entity("e1", Default::default()).is_err());

    let t = b.timeline(TimelineList { limit: Some(3), ..Default::default() }).unwrap();
    assert_eq!(t["events"].as_array().unwrap().len(), 3);
    assert!(t["next_cursor"].as_str().unwrap().starts_with('b'));
    let all = b.timeline(TimelineList { calls: Some(true), limit: Some(200), ..Default::default() }).unwrap();
    let types: Vec<&str> = all["events"].as_array().unwrap().iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert!(types.contains(&"note") && types.contains(&"tool.called"), "{types:?}");
    let notes = b.timeline(TimelineList { types: Some("note".into()), ..Default::default() }).unwrap();
    assert_eq!(notes["events"][0]["data"], json!({"text": "thinking"}));
    assert!(b.timeline(TimelineList { types: Some("bogus".into()), ..Default::default() }).is_err());

    assert_eq!(b.snapshots().unwrap(), json!({"snapshots": []}));
    let name = b.snapshot_now().unwrap()["name"].as_str().unwrap().to_string();
    assert!(name.starts_with("brain-") && name.contains("-manual-") && name.ends_with(".db"), "{name}");
    let snaps = b.snapshots().unwrap();
    assert_eq!((&snaps["snapshots"][0]["name"], &snaps["snapshots"][0]["kind"]), (&json!(name), &json!("manual")));
    assert!(snaps["snapshots"][0]["bytes"].as_u64().unwrap() > 0);
    let st = b.status();
    assert_eq!((&st["links"], &st["sessions_total"], &st["sessions_open"]), (&json!(0), &json!(1), &json!(1)));
}
