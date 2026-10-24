//! The MCP surface through a real rmcp client over an in-process duplex pipe.

use std::time::Duration;

use agentsuite_brain::{Brain, Config};
use agentsuite_mcp_server::AgentSuiteServer;
use agentsuite_store::db_err;
use rmcp::model::{
    CallToolRequestParams, CallToolResult, ClientCapabilities, ClientConfig, GetPromptRequestParams, Implementation,
    ReadResourceRequestParams, ResourceContents,
};
use rmcp::service::RunningService;
use rmcp::{RoleClient, ServiceExt};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::task::JoinHandle;

type Client = RunningService<RoleClient, ClientConfig>;

async fn connect() -> (TempDir, Brain, Client, JoinHandle<()>) {
    let dir = tempfile::tempdir().unwrap();
    let brain = Brain::open(dir.path(), Config { embedding_model: "hash".into(), ..Config::default() }).unwrap();
    let (server_io, client_io) = tokio::io::duplex(1 << 16);
    let server = tokio::spawn({
        let brain = brain.clone();
        async move {
            let running = AgentSuiteServer::new(brain).serve(server_io).await.unwrap();
            running.waiting().await.unwrap();
        }
    });
    let info = ClientConfig::new(ClientCapabilities::default(), Implementation::new("test-client", "1.2.3"));
    let client = info.serve(client_io).await.unwrap();
    (dir, brain, client, server)
}

/// Ends the client and waits for the server task and the session end it starts, which hold the
/// brain: Windows cannot delete the temp home while brain.db is open.
async fn close<C, T>(client: C, server: JoinHandle<T>, brain: &Brain) {
    drop(client);
    let _ = tokio::time::timeout(Duration::from_secs(10), server).await;
    let open = || brain.store().read(|c| c.query_row("SELECT count(*) FROM sessions WHERE end_kind IS NULL", [], |r| r.get::<_, i64>(0)).map_err(db_err)).unwrap();
    for _ in 0..100 {
        if open() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn call(client: &Client, tool: &str, args: Value) -> CallToolResult {
    let Value::Object(args) = args else { panic!("args must be an object") };
    client.call_tool(CallToolRequestParams::new(tool.to_string()).with_arguments(args)).await.unwrap()
}

fn text(r: &CallToolResult) -> &str {
    &r.content[0].as_text().expect("text content").text
}

fn session_row(brain: &Brain) -> (Option<String>, Option<String>) {
    brain
        .store()
        .read(|c| c.query_row("SELECT client, end_kind FROM sessions", [], |r| Ok((r.get(0)?, r.get(1)?))).map_err(db_err))
        .unwrap()
}

#[tokio::test]
async fn lists_tools_resources_and_prompts() {
    let (_dir, brain, client, task) = connect().await;
    let info = client.peer_info().unwrap();
    let server = info.server_info.as_ref().unwrap();
    assert_eq!((server.name.as_str(), server.title.as_deref()), ("agentsuite", Some("AgentSuite")));
    assert_eq!(info.protocol_version.as_str(), "2025-11-25");
    assert!(info.instructions.as_deref().unwrap().contains("session_start"));
    assert!(info.capabilities.tools.as_ref().unwrap().list_changed == Some(true));

    let tools = client.list_all_tools().await.unwrap();
    let names: Vec<_> = tools.iter().map(|t| t.name.as_ref()).collect();
    assert_eq!(
        names,
        [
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
            "suite_help"
        ]
    );
    for t in &tools {
        let desc = t.description.as_deref().unwrap();
        assert!(desc.len() <= 400, "{}: {} chars", t.name, desc.len());
        assert!(t.output_schema.is_none());
        assert_eq!(t.input_schema["type"], "object");
    }
    let search = tools.iter().find(|t| t.name == "brain_search").unwrap().annotations.clone().unwrap();
    assert_eq!((search.read_only_hint, search.destructive_hint), (Some(true), Some(false)));
    let forget = tools.iter().find(|t| t.name == "brain_forget").unwrap().annotations.clone().unwrap();
    assert_eq!((forget.read_only_hint, forget.destructive_hint), (Some(false), Some(true)));

    assert_eq!(client.list_all_resources().await.unwrap().len(), 2);
    assert_eq!(client.list_all_resource_templates().await.unwrap().len(), 2);
    let prompts = client.list_all_prompts().await.unwrap();
    assert_eq!(prompts.len(), 3);
    assert!(prompts[0].arguments.as_ref().unwrap()[0].required == Some(true));

    let briefing = client.read_resource(ReadResourceRequestParams::new("agentsuite://briefing")).await.unwrap();
    let ResourceContents::TextResourceContents { text, mime_type, .. } = &briefing.contents[0] else { panic!() };
    assert!(text.contains("# AgentSuite briefing"));
    assert_eq!(mime_type.as_deref(), Some("text/markdown"));
    let missing = client.read_resource(ReadResourceRequestParams::new("agentsuite://nope")).await.unwrap_err();
    assert!(missing.to_string().contains("fix:"), "{missing}");
    let handoff = client.get_prompt(GetPromptRequestParams::new("handoff")).await.unwrap();
    assert!(!handoff.messages.is_empty());
    close(client, task, &brain).await;
}

#[tokio::test]
async fn session_remember_search_and_teaching_errors() {
    let (_dir, brain, client, server) = connect().await;

    let early = call(&client, "brain_search", json!({"query": "anything"})).await;
    assert_eq!(early.is_error, Some(true));
    assert!(text(&early).contains("fix: session_start("), "{}", text(&early));

    let start = call(&client, "session_start", json!({"agent_name": "claude-code", "model": "test"})).await;
    assert_eq!(start.is_error, Some(false));
    assert!(text(&start).contains("# AgentSuite briefing"));
    assert_eq!(session_row(&brain).0.as_deref(), Some("test-client/1.2.3"));

    let saved = call(&client, "brain_remember", json!({"text": "The deploy script lives in ops/deploy.sh"})).await;
    assert_eq!(saved.is_error, Some(false), "{}", text(&saved));
    let id = serde_json::from_str::<Value>(text(&saved)).unwrap()["id"].as_str().unwrap().to_string();

    let found = call(&client, "brain_search", json!({"query": "deploy script"})).await;
    let found: Value = serde_json::from_str(text(&found)).unwrap();
    assert_eq!(found["results"][0]["id"], id.as_str());

    let bad = call(&client, "brain_remember", json!({"txt": "typo"})).await;
    assert_eq!(bad.is_error, Some(true));
    assert!(text(&bad).contains("\nfix: brain_remember("), "{}", text(&bad));
    let unknown = call(&client, "brain_nope", json!({})).await;
    assert_eq!(unknown.is_error, Some(true));
    close(client, server, &brain).await;
}

#[tokio::test]
async fn dropping_the_client_auto_ends_the_session() {
    let (_dir, brain, client, server) = connect().await;
    call(&client, "session_start", json!({"agent_name": "claude-code", "model": "test"})).await;
    assert_eq!(session_row(&brain).1, None);

    drop(client);
    tokio::time::timeout(Duration::from_secs(10), server).await.unwrap().unwrap();
    for _ in 0..100 {
        if session_row(&brain).1.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(session_row(&brain).1.as_deref(), Some("auto"));
}

/// Counts `notifications/tools/list_changed`.
#[derive(Clone)]
struct Watcher(std::sync::Arc<tokio::sync::Notify>, ClientConfig);

impl rmcp::ClientHandler for Watcher {
    fn get_info(&self) -> ClientConfig {
        self.1.clone()
    }

    async fn on_tool_list_changed(&self, _cx: rmcp::service::NotificationContext<RoleClient>) {
        self.0.notify_one();
    }
}

#[tokio::test]
async fn a_loaded_plugin_tells_connected_clients_their_tool_list_changed() {
    let dir = tempfile::tempdir().unwrap();
    let brain = Brain::open(dir.path(), Config { embedding_model: "hash".into(), ..Config::default() }).unwrap();
    let (server_io, client_io) = tokio::io::duplex(1 << 16);
    let b = brain.clone();
    let server = tokio::spawn(async move { AgentSuiteServer::new(b).serve(server_io).await.unwrap().waiting().await.unwrap() });
    let changed = std::sync::Arc::new(tokio::sync::Notify::new());
    let info = ClientConfig::new(ClientCapabilities::default(), Implementation::new("test-client", "1"));
    let client = Watcher(changed.clone(), info).serve(client_io).await.unwrap();
    client.list_all_tools().await.unwrap();
    // What the plugin host records once the human's approval loaded a plugin.
    let b = brain.clone();
    tokio::task::spawn_blocking(move || b.record_plugin_loaded("human", None, "loaded plugin_demo (demo v1)", &json!({"plugin": "demo"})))
        .await
        .unwrap()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), changed.notified()).await.expect("no tools/list_changed within 10 s");
    let events = brain.timeline(Default::default()).unwrap();
    assert!(events.to_string().contains("plugin.loaded"), "{events}");
    close(client, server, &brain).await;
}
