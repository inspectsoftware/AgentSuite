//! MCP conformance over a real daemon: the tool list, schemas, description and response budgets,
//! resources and prompts. The brain is seeded with ~200 memories, 20 entities and links first.

use std::path::Path;

use agentsuite_brain::{Brain, Config, Ctx};
use agentsuite_tests::{Client, DaemonGuard, bins, call_tool, ok, ok_json, write_config};
use rmcp::model::{GetPromptRequestParams, ReadResourceRequestParams, ResourceContents};
use serde_json::{Value, json};

const TOOLS: [&str; 22] = [
    "session_start",
    "session_end",
    "brain_search",
    "brain_get",
    "brain_remember",
    "brain_link",
    "brain_forget",
    "timeline_query",
    "files_read",
    "files_write",
    "files_list",
    "files_search",
    "tasks_list",
    "tasks_update",
    "tasks_claim",
    "session_note",
    "plugins_create",
    "plugins_list",
    "env_create",
    "env_exec",
    "env_list",
    "suite_help",
];
const PROJECTS: [(&str, &str); 6] = [
    ("webapp", "beta; auth rework in progress"),
    ("billing-service", "live; migrating to Postgres 17"),
    ("mobile-app", "alpha; offline sync next"),
    ("data-pipeline", "nightly jobs stable"),
    ("docs-site", "rewriting the getting-started guide"),
    ("infra", "moving CI runners to arm64"),
];
const AGENTS: [&str; 3] = ["claude-code", "llama-local", "codex"];
const PEOPLE: [&str; 5] = ["Dana Kim", "Ravi Patel", "Mia Novak", "Tom Berg", "Lena Ortiz"];
const TOPICS: [&str; 5] = ["auth", "deploys", "observability", "testing", "pricing"];
const TOOLS_USED: [&str; 4] = ["postgres", "fly.io", "grafana", "nextest"];
const VERBS: [&str; 8] = ["deploys with", "depends on", "is tested with", "reports to", "caches data in", "logs through", "is migrating off", "benchmarks against"];
const DETAILS: [&str; 10] = [
    "the staging copy is reset every Sunday at 02:00 UTC",
    "rollbacks take about four minutes and need the on-call engineer",
    "the connection pool is capped at 40 to stay under the provider limit",
    "flaky tests are quarantined with the #[ignore] attribute and tracked in the board",
    "feature flags live in config/flags.toml and are read at startup",
    "the API rate limit is 100 requests per minute per key",
    "secrets come from the OS keychain, never from the repository",
    "the release checklist lives in docs/release.md",
    "p95 latency regressed after the ORM upgrade and was fixed by an index on updated_at",
    "customers on the legacy plan keep annual invoices until March",
];

fn pick<'a>(list: &[&'a str], i: usize, salt: usize) -> &'a str {
    list[(i * 7 + salt * 13 + i / list.len()) % list.len()]
}

/// ~200 memories, 20 entities, ~30 links and a few ended sessions, written through `Brain::call`
/// so every row has real provenance, events and vectors.
fn seed(home: &Path) {
    let b = Brain::open(home, Config { embedding_model: "hash".into(), writes_per_minute: 100_000, ..Config::default() }).unwrap();
    let call = |ctx: &mut Ctx, tool: &str, args: Value| b.call(ctx, tool, args).unwrap_or_else(|e| panic!("seed {tool}: {e}"));
    let mut ctx = Ctx::new(Some("seed/1".into()));
    call(&mut ctx, "session_start", json!({"agent_name": "seeder", "model": "seed-model"}));
    let mut entities: Vec<Value> = PROJECTS.iter().map(|(n, s)| json!({"name": n, "kind": "project", "status": s, "summary": format!("{n}: one of the user's active projects")})).collect();
    entities.extend(PEOPLE.iter().map(|n| json!({"name": n, "kind": "person", "summary": format!("{n} works with the user on several projects")})));
    entities.extend(TOPICS.iter().map(|n| json!({"name": n, "kind": "topic"})));
    entities.extend(TOOLS_USED.iter().map(|n| json!({"name": n, "kind": "tool"})));
    let mut links = Vec::new();
    for (i, (p, _)) in PROJECTS.iter().enumerate() {
        links.push(json!({"from": p, "to": TOOLS_USED[i % 4], "rel": "depends_on"}));
        links.push(json!({"from": PEOPLE[i % 5], "to": p, "rel": "relates_to", "note": "reviewer"}));
        links.push(json!({"from": p, "to": TOPICS[i % 5], "rel": "relates_to"}));
        links.push(json!({"from": TOPICS[(i + 1) % 5], "to": p, "rel": "part_of"}));
        links.push(json!({"from": PEOPLE[(i + 2) % 5], "to": TOPICS[i % 5], "rel": "authored_by"}));
    }
    call(&mut ctx, "brain_link", json!({"entities": entities, "links": links}));
    for (kind, text) in [
        ("profile", "The user is Alex, a backend engineer in Berlin (UTC+1/+2) who leads a team of four."),
        ("profile", "Alex mostly writes Rust and TypeScript; Python only for data scripts."),
        ("preference", "Prefers small pull requests with a test for every bug fix."),
        ("preference", "Wants answers in British English, short, with commands ready to paste."),
        ("preference", "Never push to main directly; open a pull request."),
        ("focus", "This month: ship the billing migration and cut CI time in half."),
    ] {
        call(&mut ctx, "brain_remember", json!({"text": text, "kind": kind, "importance": 4, "dedupe": false}));
    }
    let kinds = ["fact", "decision", "lesson", "howto", "fact", "fact", "decision", "howto"];
    for i in 0..195usize {
        if i % 40 == 0 {
            let (project, _) = PROJECTS[i / 40 % 6];
            call(&mut ctx, "session_end", json!({"summary": format!("Worked on {project}"), "next": [format!("Review the open {project} pull requests"), "Update the release checklist"]}));
            call(&mut ctx, "session_start", json!({"agent_name": AGENTS[i / 40 % 3], "model": "seed-model", "project": project}));
        }
        let (project, _) = PROJECTS[i % 6];
        let mut text = format!("{project} {} {}: {}.", pick(&VERBS, i, 1), pick(&TOOLS_USED, i, 2), pick(&DETAILS, i, 3));
        for extra in 0..i % 4 {
            text += &format!(" Also, {} (checked by {}).", pick(&DETAILS, i + extra, 5), pick(&PEOPLE, i, extra));
        }
        let tags = [pick(&TOPICS, i, 4), project];
        call(&mut ctx, "brain_remember", json!({"text": text, "kind": kinds[i % 8], "tags": tags, "importance": 1 + i % 5, "entity": project, "dedupe": false}));
    }
    call(&mut ctx, "session_end", json!({"summary": "Seeded the brain", "next": ["Check the briefing size"]}));
    // The conformance agent may use billing-service's workspace, which holds a few files.
    let mut ctx = Ctx::new(Some("seed/1".into()));
    call(&mut ctx, "session_start", json!({"agent_name": "conformance", "model": "seed-model", "project": "billing-service"}));
    b.store()
        .write(|tx| {
            tx.execute("INSERT INTO permissions VALUES ('conformance', 'files:billing-service', 'human', 't')", [])
                .map(drop)
                .map_err(agentsuite_store::db_err)
        })
        .unwrap();
    for (path, text) in [
        ("README.md", "# billing-service\nInvoices, payments and the Postgres 17 migration.\n"),
        ("docs/cutover.md", "# Cutover\n1. Dry run on staging.\n2. Freeze writes, migrate, verify row counts.\n3. Roll back if p95 latency doubles.\n"),
        ("src/retry.rs", "// Retries with exponential backoff, capped at 30 s.\npub fn backoff(attempt: u32) -> u64 { (1 << attempt.min(5)) * 1000 }\n"),
    ] {
        call(&mut ctx, "files_write", json!({"path": path, "text": text}));
    }
    call(&mut ctx, "tasks_update", json!({"title": "Dry-run the billing cutover on staging", "priority": 1}));
    call(&mut ctx, "session_end", json!({"summary": "Seeded the workspace"}));
}

/// A daemon on a seeded home plus a client with an open session.
async fn seeded() -> (tempfile::TempDir, DaemonGuard, Client, String) {
    let home = tempfile::tempdir().unwrap();
    write_config(home.path(), "hash");
    seed(home.path());
    let d = DaemonGuard::start_in(&bins(false).daemon, home.path());
    let c = d.http_client("conformance").await;
    let briefing = ok(&c, "session_start", json!({"agent_name": "conformance", "model": "test-model", "project": "billing-service"})).await;
    (home, d, c, briefing)
}

/// Every `$ref` must point inside the schema (there are none today: subschemas are inlined).
fn refs_resolve(root: &Value, v: &Value) -> bool {
    match v {
        Value::Object(m) => m.iter().all(|(k, x)| match (k.as_str(), x) {
            ("$ref", Value::String(r)) => r.strip_prefix('#').is_some_and(|p| root.pointer(p).is_some()),
            _ => refs_resolve(root, x),
        }),
        Value::Array(a) => a.iter().all(|x| refs_resolve(root, x)),
        _ => true,
    }
}

/// The JSON arguments of an example call `name({...})`.
fn example_args(example: &str, name: &str) -> Value {
    let args = example.strip_prefix(name).and_then(|s| s.strip_prefix('(')).and_then(|s| s.strip_suffix(')'));
    serde_json::from_str(args.unwrap_or_else(|| panic!("{name}: example is not a call: {example}"))).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn tools_schemas_and_descriptions() {
    let (_home, _d, c, _) = seeded().await;
    let tools = c.list_all_tools().await.unwrap();
    assert_eq!(tools.iter().map(|t| t.name.as_ref()).collect::<Vec<_>>(), TOOLS);
    let docs = agentsuite_brain::tools();
    for (t, doc) in tools.iter().zip(&docs) {
        let name = t.name.as_ref();
        let schema = Value::Object((*t.input_schema).clone());
        assert_eq!(schema["type"], "object", "{name}");
        assert_eq!(schema["additionalProperties"], false, "{name}: unknown arguments must be rejected");
        assert!(refs_resolve(&schema, &schema), "{name}: dangling $ref");
        jsonschema::draft7::meta::validate(&schema).unwrap_or_else(|e| panic!("{name}: not a draft-07 schema: {e}"));
        let validator = jsonschema::draft7::new(&schema).unwrap_or_else(|e| panic!("{name}: schema does not compile: {e}"));

        let desc = t.description.as_deref().unwrap();
        assert!(desc.chars().count() <= 400, "{name}: description is {} chars", desc.chars().count());
        let example = desc.split("Example: ").nth(1).unwrap_or_else(|| panic!("{name}: description has no example call"));
        assert!(example.starts_with(&format!("{name}(")), "{name}: {example}");
        for ex in [example, doc.example] {
            let args = example_args(ex, name);
            assert!(validator.is_valid(&args), "{name}: example args fail the schema: {ex}");
        }
        assert!(!validator.is_valid(&json!({"no_such_arg": 1})), "{name}");
        let a = t.annotations.as_ref().unwrap();
        assert_eq!((a.read_only_hint, a.destructive_hint), (Some(doc.read_only), Some(doc.destructive)), "{name}");

        // Errors teach: a bad argument names the tool and ends with the call that works.
        let (err, text) = call_tool(&c, name, json!({"no_such_arg": 1})).await;
        assert!(err && text.contains("no_such_arg") && text.contains(&format!("\nfix: {name}(")), "{name}: {text}");
    }
}

/// Typical replies stay under 2 KB; the briefing under 6,000 chars. The calls and their args
/// are the ones listed here, on the seeded brain.
#[tokio::test(flavor = "multi_thread")]
async fn typical_responses_fit_the_budget() {
    let (_home, _d, c, briefing) = seeded().await;
    assert!(briefing.len() <= 6000 && briefing.contains("## Core") && briefing.contains("## Project: billing-service"), "{briefing}");
    println!("session_start(project) -> {} bytes", briefing.len());

    let hit = ok_json(&c, "brain_search", json!({"query": "rollback on-call engineer"})).await;
    let mem = hit["results"][0]["id"].as_str().unwrap().to_string();
    let calls = [
        ("brain_search", json!({"query": "how do we deploy billing-service"})),
        ("brain_get", json!({"id": mem})),
        ("brain_get", json!({"id": "e2", "links": true, "history": true})),
        ("brain_remember", json!({"text": "The billing-service cutover is planned for the first Monday of next month, after the dry run."})),
        ("brain_link", json!({"entities": [{"name": "cutover plan", "kind": "topic", "summary": "Steps for the billing cutover"}], "links": [{"from": "cutover plan", "to": "billing-service", "rel": "part_of"}]})),
        ("timeline_query", json!({})),
        ("timeline_query", json!({"entity": "billing-service"})),
        ("suite_help", json!({})),
        ("suite_help", json!({"tool": "brain_remember"})),
        ("brain_forget", json!({"ids": ["e21"], "reason": "conformance check cleanup"})),
        ("files_list", json!({})),
        ("files_read", json!({"path": "docs/cutover.md"})),
        ("files_write", json!({"path": "notes/conformance.md", "text": "Typical replies stay under 2 KB.\n"})),
        ("files_search", json!({"query": "rollback latency backoff"})),
        ("tasks_list", json!({})),
        ("tasks_update", json!({"title": "Keep replies under 2 KB", "priority": 2})),
        ("tasks_claim", json!({"id": "k1"})),
        ("brain_get", json!({"id": "k1"})),
        ("session_note", json!({"text": "Checking that typical replies stay under 2 KB"})),
        ("session_end", json!({"summary": "Checked response sizes", "learned": ["Typical replies stay under 2 KB"], "next": ["Keep it that way"]})),
    ];
    let mut over = Vec::new();
    for (tool, args) in calls {
        let text = ok(&c, tool, args.clone()).await;
        println!("{tool}({args}) -> {} bytes", text.len());
        if text.len() >= 2048 {
            over.push(format!("{tool}({args}): {} bytes", text.len()));
        }
    }
    assert!(over.is_empty(), "replies over 2 KB: {over:#?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn resources_and_prompts() {
    let (_home, _d, c, _) = seeded().await;
    let uris: Vec<String> = c.list_all_resources().await.unwrap().iter().map(|r| r.uri.clone()).collect();
    assert_eq!(uris, ["agentsuite://briefing", "agentsuite://profile"]);
    let templates: Vec<String> = c.list_all_resource_templates().await.unwrap().iter().map(|r| r.uri_template.clone()).collect();
    assert_eq!(templates, ["agentsuite://project/{id}", "agentsuite://entity/{id}"]);
    for (uri, want) in [
        ("agentsuite://briefing", "# AgentSuite briefing"),
        ("agentsuite://profile", "Alex, a backend engineer"),
        ("agentsuite://project/billing-service", "# billing-service (project e2)"),
        ("agentsuite://entity/Dana%20Kim", "# Dana Kim (person"),
    ] {
        let r = c.read_resource(ReadResourceRequestParams::new(uri)).await.unwrap_or_else(|e| panic!("{uri}: {e}"));
        let ResourceContents::TextResourceContents { text, mime_type, .. } = &r.contents[0] else { panic!("{uri}: not text") };
        assert!(text.contains(want) && text.len() <= 6000, "{uri}: {text}");
        assert_eq!(mime_type.as_deref(), Some("text/markdown"));
    }

    let prompts = c.list_all_prompts().await.unwrap();
    assert_eq!(prompts.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["resume-project", "daily-review", "handoff"]);
    for (name, args, want) in [
        ("resume-project", Some(json!({"project": "mobile-app"})), "Resume work on project mobile-app"),
        ("daily-review", None, "Daily review for"),
        ("handoff", None, "session_end"),
    ] {
        let mut req = GetPromptRequestParams::new(name);
        if let Some(Value::Object(a)) = args {
            req = req.with_arguments(a);
        }
        let p = c.get_prompt(req).await.unwrap_or_else(|e| panic!("{name}: {e}"));
        let text = &p.messages[0].content.as_text().unwrap().text;
        assert!(text.contains(want), "{name}: {text}");
    }
    let missing = c.get_prompt(GetPromptRequestParams::new("resume-project")).await.unwrap_err();
    assert!(missing.to_string().contains("fix:"), "{missing}");
}
