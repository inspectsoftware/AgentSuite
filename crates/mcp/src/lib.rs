//! MCP adapter: an rmcp [`ServerHandler`] that turns MCP requests into `Brain` calls.
//!
//! Tools, resources and prompts are data from `agentsuite_brain` (not `#[tool]` macros) so later
//! phases can add tools at runtime. One [`AgentSuiteServer`] lives per MCP session; dropping it
//! (client DELETE, idle expiry, stdio EOF) auto-ends the brain session it opened.

use std::borrow::Cow;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use agentsuite_brain::{Brain, Ctx, Error, ErrorCode, Principal, Result};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, GetPromptRequestParams, GetPromptResponse,
    GetPromptResult, Implementation, InitializeRequestParams, InitializeResult, ListPromptsResult,
    ListResourceTemplatesResult, ListResourcesResult, ListToolsResult, PaginatedRequestParams, Prompt, PromptArgument,
    PromptMessage, ProtocolVersion, ReadResourceRequestParams, ReadResourceResponse, ReadResourceResult, Resource,
    ResourceContents, ResourceTemplate, Role, ServerCapabilities, ServerConfig, Tool, ToolAnnotations,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler};
use serde_json::Value;

/// The MCP server for one MCP session: the shared brain plus this connection's [`Ctx`].
pub struct AgentSuiteServer {
    brain: Brain,
    ctx: Arc<Mutex<Ctx>>,
    /// Sends `notifications/tools/list_changed` to this session's client when a plugin loads.
    notifier: Mutex<Option<tokio::task::AbortHandle>>,
}

impl AgentSuiteServer {
    pub fn new(brain: Brain) -> Self {
        Self { brain, ctx: Arc::default(), notifier: Mutex::default() }
    }

    /// Watches the brain's live events for `plugin.loaded` and tells `peer` its tool list changed,
    /// until the client is gone or this session ends.
    fn watch_tools(&self, peer: rmcp::Peer<RoleServer>) {
        let mut events = self.brain.subscribe();
        let task = tokio::spawn(async move {
            loop {
                match events.recv().await {
                    Ok(agentsuite_brain::LiveEvent::Event { event, .. }) if event == "plugin.loaded" => {
                        if peer.notify_tool_list_changed().await.is_err() {
                            return;
                        }
                    }
                    Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                }
            }
        });
        if let Some(old) = self.notifier.lock().unwrap_or_else(PoisonError::into_inner).replace(task.abort_handle()) {
            old.abort();
        }
    }

    /// Runs blocking brain work (SQLite, ONNX) off the async runtime with this session's `Ctx`.
    async fn run<T: Send + 'static>(&self, f: impl FnOnce(&Brain, &mut Ctx) -> Result<T> + Send + 'static) -> Result<T> {
        let (brain, ctx) = (self.brain.clone(), self.ctx.clone());
        tokio::task::spawn_blocking(move || f(&brain, &mut lock(&ctx)))
            .await
            .unwrap_or_else(|e| Err(Error::internal(format!("brain task failed: {e}"))))
    }
}

/// A panic inside one call must not wedge the session, so poisoning is ignored.
fn lock(ctx: &Mutex<Ctx>) -> MutexGuard<'_, Ctx> {
    ctx.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The agent the request's credential is bound to: the daemon's auth guard puts the
/// [`Principal`] into the HTTP request, which rmcp passes along. `None` for the owner, and for
/// transports without HTTP (in-process tests).
fn bound_agent(cx: &RequestContext<RoleServer>) -> Option<String> {
    let parts = cx.extensions.get::<http::request::Parts>()?;
    parts.extensions.get::<Principal>()?.bound_agent().map(str::to_string)
}

/// Resources and prompts have no `isError` result, so their failures are JSON-RPC errors.
fn protocol_error(e: Error) -> ErrorData {
    match e.code {
        ErrorCode::NotFound | ErrorCode::InvalidInput => ErrorData::invalid_params(e.to_string(), None),
        ErrorCode::NoSession | ErrorCode::Forbidden | ErrorCode::RateLimited | ErrorCode::Conflict => ErrorData::invalid_request(e.to_string(), None),
        ErrorCode::Internal => ErrorData::internal_error(e.to_string(), None),
    }
}

impl Drop for AgentSuiteServer {
    fn drop(&mut self) {
        if let Some(t) = self.notifier.lock().unwrap_or_else(PoisonError::into_inner).take() {
            t.abort();
        }
        let (brain, ctx) = (self.brain.clone(), self.ctx.clone());
        let end = move || {
            let Some(id) = lock(&ctx).session_id() else { return };
            if let Err(e) = brain.end_session_auto(id, "client disconnected") {
                tracing::warn!("auto-ending s{id}: {e}");
            }
        };
        match tokio::runtime::Handle::try_current() {
            Ok(rt) => drop(rt.spawn_blocking(end)),
            Err(_) => end(),
        }
    }
}

impl ServerHandler for AgentSuiteServer {
    fn get_info(&self) -> ServerConfig {
        let caps =
            ServerCapabilities::builder().enable_prompts().enable_resources().enable_tools().enable_tool_list_changed().build();
        ServerConfig::new(caps)
            .with_server_info(Implementation::new("agentsuite", env!("CARGO_PKG_VERSION")).with_title("AgentSuite"))
            .with_instructions(agentsuite_brain::INSTRUCTIONS)
    }

    /// 2026-07-28 drops MCP sessions, and a brain session lives in the per-connection `Ctx`, so
    /// only versions with an `initialize` handshake are offered.
    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        Cow::Borrowed(ProtocolVersion::known_up_to(&ProtocolVersion::LATEST_WITH_INITIALIZE))
    }

    async fn initialize(
        &self,
        req: InitializeRequestParams,
        cx: RequestContext<RoleServer>,
    ) -> Result<InitializeResult, ErrorData> {
        cx.peer.set_peer_info(req.clone());
        let c = &req.client_info;
        *lock(&self.ctx) = Ctx::new(Some(format!("{}/{}", c.name, c.version)));
        self.watch_tools(cx.peer.clone());
        self.negotiate_initialize(&req)
    }

    async fn list_tools(
        &self,
        _req: Option<PaginatedRequestParams>,
        _cx: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        // Plugins come and go: their tools follow the brain's own (notified on plugin.loaded).
        let tools = agentsuite_brain::mcp_tools()
            .into_iter()
            .chain(self.brain.plugin_tools())
            .map(|d| {
                let Value::Object(schema) = d.input_schema else { unreachable!("tool schemas are objects") };
                Tool::new(d.name, d.description, schema)
                    .with_title(d.title)
                    .with_annotations(ToolAnnotations::new().read_only(d.read_only).destructive(d.destructive))
            })
            .collect();
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        req: CallToolRequestParams,
        cx: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let args = req.arguments.map_or(Value::Null, Value::Object);
        let bound = bound_agent(&cx);
        let res = self
            .run(move |b, ctx| {
                ctx.bind(bound.as_deref());
                b.call(ctx, &req.name, args)
            })
            .await;
        Ok(match res {
            Ok(reply) => CallToolResult::success(vec![ContentBlock::text(reply.render())]),
            Err(e) => CallToolResult::error(vec![ContentBlock::text(e.to_string())]),
        }
        .into())
    }

    async fn list_resources(
        &self,
        _req: Option<PaginatedRequestParams>,
        _cx: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        let list = agentsuite_brain::resources()
            .into_iter()
            .map(|d| Resource::new(d.uri, d.name).with_description(d.description).with_mime_type(d.mime_type))
            .collect();
        Ok(ListResourcesResult::with_all_items(list))
    }

    async fn list_resource_templates(
        &self,
        _req: Option<PaginatedRequestParams>,
        _cx: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, ErrorData> {
        let list = agentsuite_brain::resource_templates()
            .into_iter()
            .map(|d| ResourceTemplate::new(d.uri, d.name).with_description(d.description).with_mime_type(d.mime_type))
            .collect();
        Ok(ListResourceTemplatesResult::with_all_items(list))
    }

    /// Gated like a read tool (see [`Brain::resource`]): a credential needs its session.
    async fn read_resource(
        &self,
        req: ReadResourceRequestParams,
        cx: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        let uri = req.uri.clone();
        let bound = bound_agent(&cx);
        let res = self
            .run(move |b, ctx| {
                ctx.bind(bound.as_deref());
                b.resource(ctx, &uri)
            })
            .await;
        match res {
            Ok(text) => {
                let contents = ResourceContents::text(text, req.uri).with_mime_type("text/markdown");
                Ok(ReadResourceResult::new(vec![contents]).into())
            }
            Err(e) if e.code == ErrorCode::NotFound => Err(ErrorData::resource_not_found(e.to_string(), None)),
            Err(e) => Err(protocol_error(e)),
        }
    }

    async fn list_prompts(
        &self,
        _req: Option<PaginatedRequestParams>,
        _cx: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, ErrorData> {
        let list = agentsuite_brain::prompts()
            .into_iter()
            .map(|d| {
                let args = d.args.iter().map(|&(n, desc, req)| PromptArgument::new(n).with_description(desc).with_required(req));
                Prompt::new(d.name, Some(d.description), Some(args.collect::<Vec<_>>()).filter(|a| !a.is_empty()))
            })
            .collect();
        Ok(ListPromptsResult::with_all_items(list))
    }

    /// Gated like [`Self::read_resource`].
    async fn get_prompt(
        &self,
        req: GetPromptRequestParams,
        cx: RequestContext<RoleServer>,
    ) -> Result<GetPromptResponse, ErrorData> {
        let args = req.arguments.unwrap_or_default();
        let bound = bound_agent(&cx);
        let res = self
            .run(move |b, ctx| {
                ctx.bind(bound.as_deref());
                b.prompt(ctx, &req.name, args)
            })
            .await;
        let text = res.map_err(protocol_error)?;
        Ok(GetPromptResult::new(vec![PromptMessage::new_text(Role::User, text)]).into())
    }
}
