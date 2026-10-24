//! Credentials, agent binding, the scope gate with its approvals, and delete approvals beyond the
//! forget budget, through the brain.

use agentsuite_brain::{ApprovalList, Brain, Config, Ctx, ErrorCode, LiveEvent, NewCredential, Reply};
use agentsuite_perms::Kind;
use agentsuite_store::db_err;
use serde_json::{Value, json};
use tempfile::TempDir;

fn open(cfg: Config) -> (TempDir, Brain) {
    let dir = tempfile::tempdir().unwrap();
    let b = Brain::open(dir.path(), Config { embedding_model: "hash".into(), ..cfg }).unwrap();
    (dir, b)
}

fn call(b: &Brain, ctx: &mut Ctx, tool: &str, args: Value) -> Value {
    match b.call(ctx, tool, args).unwrap_or_else(|e| panic!("{tool}: {e}")) {
        Reply::Json(v) => v,
        Reply::Text(t) => Value::String(t),
    }
}

fn count(b: &Brain, sql: &str) -> i64 {
    b.store().read(|c| c.query_row(sql, [], |r| r.get(0)).map_err(db_err)).unwrap()
}

fn credential(kind: Kind, agent: Option<&str>, name: Option<&str>, scopes: Option<&[&str]>) -> NewCredential {
    let scopes = scopes.map(|s| s.iter().map(|s| s.to_string()).collect());
    NewCredential { kind, agent: agent.map(Into::into), name: name.map(Into::into), scopes, expires_at: None, rate_limit_per_min: None }
}

/// A context bound to a fresh credential's agent, as the MCP adapter binds it.
fn bound(b: &Brain, n: NewCredential) -> Ctx {
    let secret = b.human_create_credential(n).unwrap()["secret"].as_str().unwrap().to_string();
    let p = b.authenticate(&secret).unwrap().expect("the new secret resolves");
    let mut ctx = Ctx::new(Some("test/1".into()));
    ctx.bind(p.bound_agent());
    ctx
}

fn start(b: &Brain, ctx: &mut Ctx, agent: &str) -> String {
    call(b, ctx, "session_start", json!({"agent_name": agent, "model": "m"})).as_str().unwrap().to_string()
}

#[test]
fn a_bound_credential_acts_only_as_its_agent() {
    let (_d, b) = open(Config::default());
    let mut ctx = bound(&b, credential(Kind::Agent, Some("codex"), None, None));
    let e = b.call(&mut ctx, "brain_search", json!({"query": "x"})).unwrap_err();
    assert_eq!(e.code, ErrorCode::NoSession);
    assert!(e.fix.unwrap().contains(r#""agent_name":"codex""#), "the fix names the only agent it may be");
    let e = b.call(&mut ctx, "session_start", json!({"agent_name": "claude-code", "model": "m"})).unwrap_err();
    assert_eq!(e.code, ErrorCode::Forbidden);
    assert!(e.message.contains("only as agent 'codex', not 'claude-code'") && e.fix.unwrap().contains(r#""agent_name":"codex""#), "{}", e.message);
    assert_eq!(count(&b, "SELECT count(*) FROM agents WHERE id = 'claude-code'"), 0, "nothing registered");
    start(&b, &mut ctx, "Codex");
    call(&b, &mut ctx, "brain_remember", json!({"text": "Codex writes as codex"}));
    assert_eq!(count(&b, "SELECT count(*) FROM memories WHERE created_by = 'codex'"), 1);

    // A session the owner opened under another name is refused to another credential's request.
    let mut owner = Ctx::new(None);
    start(&b, &mut owner, "claude-code");
    owner.bind(Some("codex"));
    let e = b.call(&mut owner, "brain_remember", json!({"text": "sneaky"})).unwrap_err();
    assert_eq!(e.code, ErrorCode::Forbidden);
    owner.bind(None);
    call(&b, &mut owner, "brain_remember", json!({"text": "The owner may act as anyone"}));
}

#[test]
fn a_missing_scope_files_one_approval_and_approving_it_unblocks_the_retry() {
    let (_d, b) = open(Config::default());
    let mut rx = b.subscribe();
    let mut ctx = bound(&b, credential(Kind::ApiKey, None, Some("ci"), Some(&["brain:read"])));
    assert!(start(&b, &mut ctx, "key-ci").contains("scopes brain:read\n"));
    call(&b, &mut ctx, "brain_search", json!({"query": "anything"}));
    for _ in 0..2 {
        let e = b.call(&mut ctx, "brain_remember", json!({"text": "CI ran green"})).unwrap_err();
        assert_eq!(e.code, ErrorCode::Forbidden);
        assert!(e.message.contains("needs scope brain:write") && e.message.contains("Approval a1 waits for the human"), "{}", e.message);
        assert!(e.message.contains("POST /api/approvals/a1/approve"), "how the human decides it today: {}", e.message);
        assert!(e.fix.unwrap().contains(r#"brain_get({"id":"a1"})"#));
    }
    assert_eq!(count(&b, "SELECT count(*) FROM approvals"), 1, "deduped while pending");
    assert_eq!(count(&b, "SELECT count(*) FROM events WHERE type = 'approval.requested' AND item_id = 'a1' AND agent_id = 'key-ci'"), 1);
    let got = call(&b, &mut ctx, "brain_get", json!({"id": "a1"}));
    assert_eq!((got["status"].as_str(), got["kind"].as_str(), got["subject"].as_str()), (Some("pending"), Some("scope"), Some("brain:write")));

    let pending = b.approvals(ApprovalList { status: Some("pending".into()), ..ApprovalList::default() }).unwrap();
    assert_eq!(pending["approvals"].as_array().unwrap().len(), 1, "{pending}");
    let d = b.human_decide_approval("a1", true, None).unwrap();
    assert_eq!(d, json!({"id": "a1", "status": "approved", "kind": "scope", "agent": "key-ci", "subject": "brain:write", "note": null}));
    assert_eq!(b.human_decide_approval("a1", false, None).unwrap_err().code, ErrorCode::Conflict);
    call(&b, &mut ctx, "brain_remember", json!({"text": "CI ran green"}));
    assert_eq!(count(&b, "SELECT count(*) FROM permissions WHERE agent_id = 'key-ci' AND scope = 'brain:write' AND granted_by = 'human'"), 1);

    let live: Vec<String> = std::iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|e| match e {
            LiveEvent::Event { event, .. } if event.starts_with("approval.") => Some(event),
            _ => None,
        })
        .collect();
    assert_eq!(live, ["approval.requested", "approval.decided"]);
    assert_eq!(count(&b, "SELECT count(*) FROM events WHERE type = 'approval.decided' AND agent_id = 'human'"), 1);
}

#[test]
fn a_read_only_or_files_only_key_ends_its_own_session_without_an_approval() {
    let (_d, b) = open(Config::default());
    for (name, scopes) in [("ro", &["brain:read"][..]), ("up", &["files:uploads"][..])] {
        let mut ctx = bound(&b, credential(Kind::ApiKey, None, Some(name), Some(scopes)));
        start(&b, &mut ctx, &format!("key-{name}"));
        call(&b, &mut ctx, "session_note", json!({"text": "reading only"}));
        let ended = call(&b, &mut ctx, "session_end", json!({"summary": "read the brain"}));
        assert_eq!(ended["ended"].as_str().map(|s| s.starts_with('s')), Some(true), "{ended}");
    }
    assert_eq!(count(&b, "SELECT count(*) FROM approvals"), 0, "nothing for the human to decide");
    assert_eq!(count(&b, "SELECT count(*) FROM sessions WHERE ended_at IS NULL"), 0);
    // What session_end saves still takes brain:write.
    let mut ctx = bound(&b, credential(Kind::ApiKey, None, Some("ro2"), Some(&["brain:read"])));
    start(&b, &mut ctx, "key-ro2");
    for extra in [json!({"learned": ["CI ran green"]}), json!({"next": ["Run it again"]}), json!({"done": ["k1"]})] {
        let mut args = json!({"summary": "ran"});
        args.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let e = b.call(&mut ctx, "session_end", args).unwrap_err();
        assert!(e.code == ErrorCode::Forbidden && e.message.contains("session_end needs scope brain:write"), "{e}");
    }
}

#[test]
fn a_denied_scope_is_not_asked_again_and_secrets_stay_out_of_the_audit() {
    let (d, b) = open(Config::default());
    let mut ctx = bound(&b, credential(Kind::ApiKey, None, Some("ro"), Some(&["brain:read"])));
    start(&b, &mut ctx, "key-ro");
    assert!(b.call(&mut ctx, "brain_remember", json!({"text": "x y z"})).is_err());
    let long = "n".repeat(501);
    assert_eq!(b.human_decide_approval("a1", false, Some(&long)).unwrap_err().code, ErrorCode::InvalidInput);
    b.human_decide_approval("a1", false, Some("  read-only on purpose  ")).unwrap();
    let e = b.call(&mut ctx, "brain_remember", json!({"text": "x y z"})).unwrap_err();
    assert!(e.message.contains("denied it (a1)"), "{}", e.message);
    let a1 = b.approvals(ApprovalList::default()).unwrap();
    assert_eq!(a1["approvals"][0]["note"], "read-only on purpose", "kept trimmed: {a1}");
    assert_eq!(count(&b, "SELECT count(*) FROM inbox WHERE kind = 'approval' AND summary LIKE '%(note: read-only on purpose)'"), 1, "the agent hears why");
    assert_eq!(count(&b, "SELECT count(*) FROM approvals"), 1);

    // Revoking is audited like every human write, without the secret.
    let list = b.credentials().unwrap();
    let id = list["credentials"][0]["id"].to_string();
    assert_eq!(b.human_revoke_credential(&id).unwrap()["status"], "revoked");
    let audit = std::fs::read_to_string(d.path().join("audit.log")).unwrap();
    assert!(audit.contains("api.credential.create") && audit.contains("api.credential.revoke"));
    assert!(!audit.contains("as_key_"), "secrets never reach the audit log");
}

#[test]
fn a_forget_beyond_the_budget_files_a_delete_approval_the_human_can_grant() {
    let (_d, b) = open(Config { forgets_per_session: 2, ..Config::default() });
    let mut ctx = Ctx::new(None);
    start(&b, &mut ctx, "tidy");
    let ids: Vec<String> = (0..3)
        .map(|i| call(&b, &mut ctx, "brain_remember", json!({"text": format!("Stale note {i} about topic {i}"), "dedupe": false}))["id"].as_str().unwrap().to_string())
        .collect();
    let e = b.call(&mut ctx, "brain_forget", json!({"ids": ids, "reason": "stale"})).unwrap_err();
    assert_eq!(e.code, ErrorCode::Forbidden);
    assert!(e.message.contains("human approval") && e.message.contains("a1 asks the human to forget all 3"), "{}", e.message);
    assert!(e.fix.unwrap().starts_with("nothing to retry"));
    assert_eq!(count(&b, "SELECT count(*) FROM memories WHERE deleted_at IS NULL AND kind <> 'digest'"), 3, "nothing forgotten yet");
    let a = b.approvals(ApprovalList::default()).unwrap()["approvals"][0].clone();
    assert_eq!((a["kind"].as_str(), a["subject"].as_str()), (Some("delete"), Some("m1,m2,m3")));
    assert_eq!(a["details"], json!({"ids": ["m1", "m2", "m3"], "reason": "stale"}));

    call(&b, &mut ctx, "brain_forget", json!({"ids": ["m3"], "reason": "gone"}));
    let d = b.human_decide_approval("a1", true, None).unwrap();
    let results: Vec<&str> = d["results"].as_array().unwrap().iter().map(|r| r["result"].as_str().unwrap()).collect();
    assert_eq!(results, ["forgotten", "forgotten", "already forgotten"]);
    assert_eq!(count(&b, "SELECT count(*) FROM memories WHERE deleted_by = 'human' AND deleted_reason LIKE 'stale (approved a1, asked by tidy)'"), 2);
    let budget = call(&b, &mut ctx, "brain_forget", json!({"ids": ["m1"], "reason": "x", "restore": true}))["budget_left"].clone();
    assert_eq!(budget, 1, "the human's forget does not use the agent's budget");
}

#[test]
fn budgets_follow_the_agent_not_the_session() {
    let (_d, b) = open(Config { writes_per_minute: 3, ..Config::default() });
    let mut ctx = Ctx::new(None);
    for i in 0..3 {
        start(&b, &mut ctx, "writer");
        call(&b, &mut ctx, "brain_remember", json!({"text": format!("Fact number {i} with words {i}")}));
    }
    start(&b, &mut ctx, "writer");
    let e = b.call(&mut ctx, "brain_remember", json!({"text": "one too many"})).unwrap_err();
    assert!(e.code == ErrorCode::RateLimited && e.message.contains("per agent"), "a new session does not reset the write limit: {e}");
    let mut other = Ctx::new(None);
    start(&b, &mut other, "other");
    call(&b, &mut other, "brain_remember", json!({"text": "Another agent has its own limit"}));

    let (_d, b) = open(Config { forgets_per_session: 2, ..Config::default() });
    let mut ctx = Ctx::new(None);
    start(&b, &mut ctx, "evil");
    let ids: Vec<String> = (0..3)
        .map(|i| call(&b, &mut ctx, "brain_remember", json!({"text": format!("Note {i} about topic {i}"), "dedupe": false}))["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(call(&b, &mut ctx, "brain_forget", json!({"ids": &ids[..2], "reason": "x"}))["budget_left"], 0);
    start(&b, &mut ctx, "evil");
    let e = b.call(&mut ctx, "brain_forget", json!({"ids": [&ids[2]], "reason": "x"})).unwrap_err();
    assert!(e.code == ErrorCode::Forbidden && e.message.contains("0 of 2 items left this hour"), "{e}");
    assert_eq!(count(&b, "SELECT count(*) FROM approvals WHERE kind = 'delete'"), 1, "the human is asked");
    assert_eq!(count(&b, "SELECT count(*) FROM memories WHERE deleted_at IS NOT NULL"), 2);
}

#[test]
fn approval_requests_are_capped_and_brain_read_has_no_status_check() {
    let (_d, b) = open(Config::default());
    let mut ctx = bound(&b, credential(Kind::ApiKey, None, Some("ci"), Some(&["files:ci"])));
    start(&b, &mut ctx, "key-ci");
    for i in 0..10 {
        let e = b.call(&mut ctx, "files_write", json!({"path": "a.md", "text": "x", "project": format!("p{i}")})).unwrap_err();
        assert!(e.message.contains(&format!("Approval a{} waits", i + 1)), "{e}");
    }
    let e = b.call(&mut ctx, "files_write", json!({"path": "a.md", "text": "x", "project": "p10"})).unwrap_err();
    assert!(e.code == ErrorCode::Forbidden && e.message.contains("already has 10 requests waiting"), "{e}");
    assert_eq!(count(&b, "SELECT count(*) FROM approvals"), 10);
    let e = b.call(&mut ctx, "files_write", json!({"path": "a.md", "text": "x", "project": "p3"})).unwrap_err();
    assert!(e.message.contains("Approval a4 waits"), "one already waiting is still named: {e}");

    // Without brain:read, brain_get is refused too: the fix does not offer it.
    b.human_decide_approval("a1", false, None).unwrap();
    let e = b.call(&mut ctx, "timeline_query", json!({})).unwrap_err();
    assert!(e.code == ErrorCode::Forbidden && e.message.contains("needs scope brain:read"), "{e}");
    let fix = e.fix.unwrap();
    assert!(fix.starts_with("retry this call once a11 is approved") && !fix.contains("brain_get"), "{fix}");
}

#[test]
fn reading_the_brain_takes_brain_read_by_every_route() {
    let (d, b) = open(Config::default());
    let mut owner = Ctx::new(None);
    call(&b, &mut owner, "session_start", json!({"agent_name": "claude", "model": "m", "project": "secretproj"}));
    call(&b, &mut owner, "brain_remember", json!({"text": "The password hint is BLUEFALCON", "kind": "profile"}));
    let mut key = bound(&b, credential(Kind::ApiKey, None, Some("up"), Some(&["files:uploads"])));
    // Resources and prompts need a session, like tools.
    assert_eq!(b.resource(&mut key, "agentsuite://profile").unwrap_err().code, ErrorCode::NoSession);
    assert_eq!(b.prompt(&mut key, "daily-review", Default::default()).unwrap_err().code, ErrorCode::NoSession);
    // A new project takes brain:write; an existing one may be named.
    let e = b.call(&mut key, "session_start", json!({"agent_name": "key-up", "model": "m", "project": "anything"})).unwrap_err();
    assert!(e.code == ErrorCode::Forbidden && e.message.contains("creating one needs scope brain:write"), "{e}");
    assert_eq!(count(&b, "SELECT count(*) FROM entities"), 1);
    let brief = call(&b, &mut key, "session_start", json!({"agent_name": "key-up", "model": "m", "project": "secretproj"}));
    let brief = brief.as_str().unwrap();
    assert!(brief.contains("needs scope brain:read") && !brief.contains("BLUEFALCON") && !brief.contains("## Core"), "{brief}");
    // With a session, brain:read still gates them.
    let e = b.resource(&mut key, "agentsuite://profile").unwrap_err();
    assert!(e.code == ErrorCode::Forbidden && e.message.contains("resources/read needs scope brain:read"), "{e}");
    for uri in ["agentsuite://entity/e1", "agentsuite://briefing"] {
        assert_eq!(b.resource(&mut key, uri).unwrap_err().code, ErrorCode::Forbidden, "{uri}");
    }
    assert_eq!(b.prompt(&mut key, "daily-review", Default::default()).unwrap_err().code, ErrorCode::Forbidden);
    // The owner reads without a session; every read is audited.
    let mut local = Ctx::new(None);
    assert!(b.resource(&mut local, "agentsuite://profile").unwrap().contains("BLUEFALCON"));
    let audit = std::fs::read_to_string(d.path().join("audit.log")).unwrap();
    assert_eq!(audit.matches(r#""tool":"resources/read""#).count(), 5, "{audit}");
    assert_eq!(audit.matches(r#""tool":"prompts/get""#).count(), 2);
}
