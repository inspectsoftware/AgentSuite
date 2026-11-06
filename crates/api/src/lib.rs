//! The public REST API `/v1`: resource routes that are thin adapters over `Brain::call` (same
//! scopes, provenance, rate limits, audit and events as MCP), sessions named by the
//! `Atoma-Session` header (or implicit per credential), RFC 9457 problem details whose `fix`
//! is the REST request to make, Server-Sent Events, and the OpenAPI 3.1 description with an
//! offline docs page. One route table ([`OPS`]) drives the router, the OpenAPI document and the
//! translation of the brain's `fix:` calls into REST requests.

mod events;
mod fix;
mod openapi;
mod sessions;

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use atoma_brain::{Brain, Ctx, Error, ErrorCode, Principal, Reply, Result, ToolDoc};
use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, PathRejection, QueryRejection};
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodFilter, MethodRouter, any, get, on};
use axum::{Extension, Json, Router};
use base64::prelude::{BASE64_STANDARD, Engine};
pub use openapi::openapi;
use serde_json::{Map, Value, json};
use tokio::sync::watch;

use crate::sessions::Sessions;

/// The header that names a `/v1` session (`s12`); responses that used one carry it too.
pub const SESSION_HEADER: &str = "atoma-session";

/// Largest request body on `PUT /v1/files/...`: a whole workspace file (10 MB, the file cap).
const FILE_BODY_MAX: usize = 10 * 1024 * 1024;
/// Largest JSON body (axum's default, named so the 413 can say it).
const BODY_MAX: usize = 2 * 1024 * 1024;

/// What a route does besides calling its tool with the arguments it gathers.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Kind {
    /// `tool` with the arguments from the URL, query and body.
    Tool,
    /// `POST /v1/call/{tool}`: any tool, the body as its arguments.
    Call,
    /// `POST /v1/sessions`: opens a session.
    SessionStart,
    /// `POST /v1/sessions/{id}/end`.
    SessionEnd,
    /// `GET /v1/events`: SSE.
    Events,
}

/// Where a route's request body goes.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Body {
    None,
    /// A JSON object: the tool's arguments, minus those the URL gives.
    Args,
    /// A JSON object that becomes the one item of this list argument (`{"entities":[body]}`).
    Item(&'static str),
    /// The raw file content: `text` when it is UTF-8, else `base64`.
    File,
}

/// One `/v1` route.
pub(crate) struct Op {
    pub method: &'static str,
    /// axum syntax (`{id}`, `{*path}`); path parameters are tool arguments of the same name.
    pub path: &'static str,
    pub kind: Kind,
    pub tool: &'static str,
    pub tag: &'static str,
    pub summary: &'static str,
    /// The request as a client writes it: `METHOD /path?query {body}`.
    pub example: &'static str,
    /// Query parameters: tool arguments (arrays as comma-separated lists).
    pub query: &'static [&'static str],
    pub body: Body,
    /// Arguments the body may not carry (the route's own job is another route's).
    pub omit: &'static [&'static str],
    /// Body arguments the tool takes as optional that this route requires (what creating needs).
    pub needs: &'static [&'static str],
    /// Arguments the route always adds, as JSON.
    pub fixed: &'static str,
    /// The kind of id `{id}` must be (`m`, `e`, `k`), when it is one.
    pub id_kind: Option<char>,
    /// `{id}` goes in as `ids: [id]` (`brain_forget`).
    pub id_list: bool,
}

const OP: Op = Op {
    method: "GET",
    path: "",
    kind: Kind::Tool,
    tool: "",
    tag: "",
    summary: "",
    example: "",
    query: &[],
    body: Body::None,
    omit: &[],
    needs: &[],
    fixed: "",
    id_kind: None,
    id_list: false,
};

const GET_ID: &[&str] = &["links", "history", "version"];

/// Every `/v1` route. Order matters to [`fix`]: the first route that can express a call wins.
pub(crate) static OPS: &[Op] = &[
    Op {
        method: "POST",
        path: "/v1/sessions",
        kind: Kind::SessionStart,
        tool: "session_start",
        tag: "sessions",
        summary: "Open a session: returns its id and the briefing",
        example: r#"POST /v1/sessions {"agent_name":"my-script","model":"gpt-5","project":"webapp"}"#,
        body: Body::Args,
        ..OP
    },
    Op {
        method: "POST",
        path: "/v1/sessions/{id}/end",
        kind: Kind::SessionEnd,
        tool: "session_end",
        tag: "sessions",
        summary: "End a session: learned/decided become memories, next steps open tasks",
        example: r#"POST /v1/sessions/s12/end {"summary":"Fixed the login redirect","learned":["Auth uses JWT cookies"],"next":["Add refresh tokens"]}"#,
        body: Body::Args,
        ..OP
    },
    Op {
        path: "/v1/brain/search",
        tool: "brain_search",
        tag: "brain",
        summary: "Hybrid keyword + semantic search over memories and entities",
        example: "GET /v1/brain/search?query=deploy%20steps&kinds=fact,howto",
        query: &["query", "kinds", "tags", "entity", "agent", "since", "include_entities", "limit", "cursor"],
        ..OP
    },
    Op {
        method: "POST",
        path: "/v1/memories",
        tool: "brain_remember",
        tag: "memories",
        summary: "Remember a fact, decision, lesson or how-to (near-identical text merges)",
        example: r#"POST /v1/memories {"text":"The staging DB is reset every Sunday","tags":["staging"]}"#,
        body: Body::Args,
        omit: &["id"],
        needs: &["text"],
        ..OP
    },
    Op {
        path: "/v1/memories/{id}",
        tool: "brain_get",
        tag: "memories",
        summary: "A memory in full; links, history or an old version on request",
        example: "GET /v1/memories/m42?history=true",
        query: GET_ID,
        id_kind: Some('m'),
        ..OP
    },
    Op {
        method: "PATCH",
        path: "/v1/memories/{id}",
        tool: "brain_remember",
        tag: "memories",
        summary: "Change a memory (omitted fields keep their values)",
        example: r#"PATCH /v1/memories/m42 {"text":"The staging DB is reset every Saturday"}"#,
        body: Body::Args,
        id_kind: Some('m'),
        ..OP
    },
    Op {
        method: "DELETE",
        path: "/v1/memories/{id}",
        tool: "brain_forget",
        tag: "memories",
        summary: "Forget a memory (soft, restorable for 30 days)",
        example: "DELETE /v1/memories/m42?reason=superseded%20by%20m57",
        query: &["reason"],
        id_kind: Some('m'),
        id_list: true,
        ..OP
    },
    Op {
        method: "POST",
        path: "/v1/memories/{id}/restore",
        tool: "brain_forget",
        tag: "memories",
        summary: "Restore a forgotten memory",
        example: r#"POST /v1/memories/m42/restore {"reason":"still needed"}"#,
        body: Body::Args,
        fixed: r#"{"restore":true}"#,
        id_kind: Some('m'),
        id_list: true,
        ..OP
    },
    Op {
        method: "POST",
        path: "/v1/entities",
        tool: "brain_link",
        tag: "entities",
        summary: "Create or update an entity (project, person, topic, file, tool, environment)",
        example: r#"POST /v1/entities {"name":"webapp","kind":"project","status":"beta"}"#,
        body: Body::Item("entities"),
        ..OP
    },
    Op {
        path: "/v1/entities/{id}",
        tool: "brain_get",
        tag: "entities",
        summary: "An entity in full with its recent memories",
        example: "GET /v1/entities/e7?links=true",
        query: GET_ID,
        id_kind: Some('e'),
        ..OP
    },
    Op {
        method: "POST",
        path: "/v1/links",
        tool: "brain_link",
        tag: "entities",
        summary: "Create or update a typed link between two items",
        example: r#"POST /v1/links {"from":"webapp","to":"e3","rel":"depends_on"}"#,
        body: Body::Item("links"),
        ..OP
    },
    Op {
        path: "/v1/timeline",
        tool: "timeline_query",
        tag: "brain",
        summary: "Timeline events, newest first",
        example: "GET /v1/timeline?since=2026-10-20&types=memory.created,task.changed",
        query: &["since", "until", "agent", "entity", "session", "types", "limit", "cursor"],
        ..OP
    },
    Op {
        path: "/v1/files/{project}",
        tool: "files_list",
        tag: "files",
        summary: "List a folder of a project workspace",
        example: "GET /v1/files/webapp?dir=src&glob=*.rs",
        query: &["dir", "glob", "limit", "cursor"],
        ..OP
    },
    Op {
        path: "/v1/files/{project}/search",
        tool: "files_search",
        tag: "files",
        summary: "Full-text search over a workspace's files and paths",
        example: "GET /v1/files/webapp/search?query=retry%20backoff",
        query: &["query", "glob", "limit"],
        ..OP
    },
    Op {
        path: "/v1/files/{project}/{*path}",
        tool: "files_read",
        tag: "files",
        summary: "Read a workspace file (text wrapped as untrusted data; ETag header)",
        example: "GET /v1/files/webapp/notes/plan.md",
        query: &["offset", "limit", "version"],
        ..OP
    },
    Op {
        method: "PUT",
        path: "/v1/files/{project}/{*path}",
        tool: "files_write",
        tag: "files",
        summary: "Write a workspace file: the body is the content; If-Match replaces, else create",
        example: "PUT /v1/files/webapp/notes/plan.md (body: the content; header If-Match: <etag> to replace it)",
        query: &["mode"],
        body: Body::File,
        ..OP
    },
    Op {
        path: "/v1/tasks",
        tool: "tasks_list",
        tag: "tasks",
        summary: "The task board, priority 1 first",
        example: "GET /v1/tasks?mine=true",
        query: &["project", "status", "assignee", "mine", "limit", "cursor"],
        ..OP
    },
    Op {
        method: "POST",
        path: "/v1/tasks",
        tool: "tasks_update",
        tag: "tasks",
        summary: "Create a task",
        example: r#"POST /v1/tasks {"title":"Add refresh tokens","priority":2}"#,
        body: Body::Args,
        omit: &["id"],
        needs: &["title"],
        ..OP
    },
    Op {
        path: "/v1/tasks/{id}",
        tool: "brain_get",
        tag: "tasks",
        summary: "A task in full, with its claim while one is live",
        example: "GET /v1/tasks/k12?history=true",
        query: GET_ID,
        id_kind: Some('k'),
        ..OP
    },
    Op {
        method: "PATCH",
        path: "/v1/tasks/{id}",
        tool: "tasks_update",
        tag: "tasks",
        summary: "Change a task (a task another session claimed takes only a blocker note)",
        example: r#"PATCH /v1/tasks/k12 {"status":"done","if_version":3}"#,
        body: Body::Args,
        id_kind: Some('k'),
        ..OP
    },
    Op {
        method: "POST",
        path: "/v1/tasks/{id}/claim",
        tool: "tasks_claim",
        tag: "tasks",
        summary: "Claim (or renew) a task: a lease other sessions cannot edit through",
        example: r#"POST /v1/tasks/k12/claim {"minutes":60}"#,
        body: Body::Args,
        omit: &["release"],
        id_kind: Some('k'),
        ..OP
    },
    Op {
        method: "DELETE",
        path: "/v1/tasks/{id}/claim",
        tool: "tasks_claim",
        tag: "tasks",
        summary: "Release your claim on a task",
        example: "DELETE /v1/tasks/k12/claim",
        fixed: r#"{"release":true}"#,
        id_kind: Some('k'),
        ..OP
    },
    Op {
        method: "POST",
        path: "/v1/notes",
        tool: "session_note",
        tag: "sessions",
        summary: "One line on what you are doing, shown live to the human",
        example: r#"POST /v1/notes {"text":"Checking whether sync handles open sessions"}"#,
        body: Body::Args,
        ..OP
    },
    Op {
        method: "POST",
        path: "/v1/webhooks",
        tool: "webhooks",
        tag: "webhooks",
        summary: "Register a webhook for this API key: events POSTed to a URL, signed; the secret is shown once",
        example: r#"POST /v1/webhooks {"url":"https://example.com/atoma","events":["task.created"]}"#,
        body: Body::Args,
        omit: &["id", "limit", "cursor"],
        needs: &["url", "events"],
        fixed: r#"{"action":"create"}"#,
        ..OP
    },
    Op {
        path: "/v1/webhooks",
        tool: "webhooks",
        tag: "webhooks",
        summary: "This API key's webhooks, with delivery counts and the last try",
        example: "GET /v1/webhooks",
        query: &["limit", "cursor"],
        omit: &["url", "events", "project", "id"],
        fixed: r#"{"action":"list"}"#,
        ..OP
    },
    Op {
        method: "DELETE",
        path: "/v1/webhooks/{id}",
        tool: "webhooks",
        tag: "webhooks",
        summary: "Delete a webhook (pending deliveries are dropped)",
        example: "DELETE /v1/webhooks/w3",
        omit: &["url", "events", "project", "limit", "cursor"],
        fixed: r#"{"action":"delete"}"#,
        id_kind: Some('w'),
        ..OP
    },
    Op {
        path: "/v1/webhooks/{id}/deliveries",
        tool: "webhooks",
        tag: "webhooks",
        summary: "A webhook's delivery history, newest first: state, attempts, last status and error",
        example: "GET /v1/webhooks/w3/deliveries?limit=20",
        query: &["limit", "cursor"],
        omit: &["url", "events", "project"],
        fixed: r#"{"action":"deliveries"}"#,
        id_kind: Some('w'),
        ..OP
    },
    Op {
        method: "POST",
        path: "/v1/envs",
        tool: "env_create",
        tag: "envs",
        summary: "Create a named environment: a sandboxed container, or a venv without Docker or Podman",
        example: r#"POST /v1/envs {"name":"py","packages":["numpy"]}"#,
        body: Body::Args,
        ..OP
    },
    Op {
        path: "/v1/envs",
        tool: "env_list",
        tag: "envs",
        summary: "The environments, the runtime new ones get, and the jobs running",
        example: "GET /v1/envs",
        ..OP
    },
    Op {
        method: "POST",
        path: "/v1/envs/{name}/exec",
        tool: "env_exec",
        tag: "envs",
        summary: "Run a command in an environment as a job: exit code, output head and tail, the full log's path",
        example: r#"POST /v1/envs/py/exec {"cmd":"python main.py","cwd":"src"}"#,
        body: Body::Args,
        omit: &["job"],
        ..OP
    },
    Op {
        path: "/v1/jobs/{job}",
        tool: "env_exec",
        tag: "envs",
        summary: "A job's state and output, waiting up to wait_secs (default 20) for it to end",
        example: "GET /v1/jobs/j5?wait_secs=0",
        query: &["wait_secs"],
        omit: &["name", "cmd", "cwd", "timeout_secs", "stdin", "project"],
        ..OP
    },
    Op {
        method: "POST",
        path: "/v1/plugins",
        tool: "plugins_create",
        tag: "plugins",
        summary: "Write a plugin tool: built, checked, then waiting for the human's approval (state pending)",
        example: r#"POST /v1/plugins {"name":"word-count","language":"python","source":"...","manifest":{"capabilities":[]}}"#,
        body: Body::Args,
        ..OP
    },
    Op {
        path: "/v1/plugins",
        tool: "plugins_list",
        tag: "plugins",
        summary: "The plugins and their state; name gives one with its errors and build log, wait_secs waits for its build",
        example: "GET /v1/plugins?name=word-count&wait_secs=20",
        query: &["name", "wait_secs"],
        ..OP
    },
    Op {
        path: "/v1/connectors",
        tool: "connector",
        tag: "connectors",
        summary: "The connectors (calendar, browser, clipboard, terminal, git), the scopes you hold and whether each is ready here",
        example: "GET /v1/connectors",
        // Using one is POST /v1/connectors/{name}.
        omit: &["name", "action", "query", "since", "until", "text", "cmd", "cwd", "timeout_secs", "repo", "rev", "path", "offset", "limit"],
        ..OP
    },
    Op {
        method: "POST",
        path: "/v1/connectors/{name}",
        tool: "connector",
        tag: "connectors",
        summary: "Use a connector: calendar events, browser bookmarks or history, the clipboard, a terminal command (approved by the human each time) or a git repo",
        example: r#"POST /v1/connectors/calendar {"action":"events","until":"2026-11-13"}"#,
        body: Body::Args,
        ..OP
    },
    Op {
        path: "/v1/help",
        tool: "suite_help",
        tag: "meta",
        summary: "Overview of Atoma and its tools (Markdown)",
        example: "GET /v1/help",
        ..OP
    },
    Op {
        path: "/v1/help/{tool}",
        tool: "suite_help",
        tag: "meta",
        summary: "One tool's full docs (Markdown)",
        example: "GET /v1/help/brain_search",
        ..OP
    },
    Op {
        path: "/v1/events",
        kind: Kind::Events,
        tag: "events",
        summary: "Server-Sent Events: what happens in the brain, live",
        example: "GET /v1/events?types=task.changed,memory.created&project=webapp",
        query: &["types", "project"],
        ..OP
    },
    Op {
        method: "POST",
        path: "/v1/call/{tool}",
        kind: Kind::Call,
        tag: "meta",
        summary: "Call any tool with its MCP arguments (what no resource route covers)",
        example: r#"POST /v1/call/brain_forget {"ids":["l3"],"reason":"wrong link"}"#,
        body: Body::Args,
        ..OP
    },
];

/// What every `/v1` handler shares.
pub(crate) struct Api {
    pub brain: Brain,
    pub sessions: Sessions,
    /// Turns true when the daemon shuts down; ends event streams.
    pub stopping: watch::Receiver<bool>,
}

/// The `/v1` routes, to mount behind the daemon's auth guard (which puts the request's
/// [`Principal`] into its extensions). `stopping` turning true ends `/v1/events` streams.
pub fn routes<S: Clone + Send + Sync + 'static>(brain: Brain, stopping: watch::Receiver<bool>) -> Router<S> {
    let idle = std::time::Duration::from_secs(u64::from(brain.config().session_idle_minutes) * 60);
    let api = Arc::new(Api { brain, sessions: Sessions::new(idle), stopping });
    let mut paths: Vec<(&str, MethodRouter<Arc<Api>>)> = Vec::new();
    for op in OPS {
        let filter = match op.method {
            "GET" => MethodFilter::GET,
            "POST" => MethodFilter::POST,
            "PUT" => MethodFilter::PUT,
            "PATCH" => MethodFilter::PATCH,
            _ => MethodFilter::DELETE,
        };
        let route = on(filter, move |st, p, path, q, h, body| handle(op, st, p, path, q, h, body))
            .layer(DefaultBodyLimit::max(body_max(op)));
        match paths.iter_mut().find(|(p, _)| *p == op.path) {
            Some((_, r)) => *r = std::mem::take(r).merge(route),
            None => paths.push((op.path, route)),
        }
    }
    let router = paths.into_iter().fold(Router::new(), |r, (p, m)| r.route(p, m.fallback(move |req| wrong_method(p, req))));
    router.route("/v1", any(unknown)).route("/v1/", any(unknown)).route("/v1/{*rest}", any(unknown)).with_state(api)
}

/// `/v1/openapi.json` and the interactive docs at `/docs`: no brain content, so no auth (the docs
/// page asks for the token to try requests).
pub fn public<S: Clone + Send + Sync + 'static>() -> Router<S> {
    Router::new().route("/v1/openapi.json", get(openapi::serve)).route("/docs", get(openapi::docs))
}

async fn unknown(req: axum::extract::Request) -> Response {
    let e = Error::not_found(format!("no route {} {}", req.method(), req.uri().path()))
        .fix("GET /v1/openapi.json lists every route; /docs shows them with examples");
    problem(e, None, None)
}

/// A `/v1` path called with a method it does not take: 405 naming the ones it does (axum adds
/// `Allow`).
async fn wrong_method(path: &'static str, req: axum::extract::Request) -> Response {
    let at = req.uri().path();
    let takes: Vec<&str> = OPS.iter().filter(|o| o.path == path).map(|o| o.method).collect();
    let e = Error::invalid(format!("{} {at}: that path takes only {}", req.method(), takes.join(", ")))
        .fix(format!("{} (GET /v1/openapi.json describes each)", takes.iter().map(|m| format!("{m} {at}")).collect::<Vec<_>>().join(", or ")));
    problem_with(StatusCode::METHOD_NOT_ALLOWED, e, None, None)
}

fn body_max(op: &Op) -> usize {
    if op.body == Body::File { FILE_BODY_MAX } else { BODY_MAX }
}

/// One `/v1` request: gather the tool's arguments, call it in the right session, render.
async fn handle(
    op: &'static Op,
    State(api): State<Arc<Api>>,
    principal: Option<Extension<Principal>>,
    path: std::result::Result<Path<HashMap<String, String>>, PathRejection>,
    query: std::result::Result<Query<Vec<(String, String)>>, QueryRejection>,
    headers: HeaderMap,
    body: std::result::Result<Bytes, BytesRejection>,
) -> Response {
    let Some(Extension(principal)) = principal else {
        return problem(Error::internal("no principal: /v1 must be mounted behind the daemon's auth guard"), Some(op), None);
    };
    let session = headers.get(SESSION_HEADER).map(|v| v.to_str().unwrap_or("?").trim().to_string());
    let client = headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok()).map(|v| v.chars().take(100).collect());
    let req = Request { principal, session, client };
    let gathered = (|| {
        let params = path.map_err(|e| bad(op, "path", e.body_text()))?.0;
        let query = query.map_err(|e| bad(op, "query", e.body_text()))?.0;
        Ok((params, query))
    })();
    let (params, query) = match gathered {
        Ok(g) => g,
        Err(e) => return problem(e, Some(op), None),
    };
    let body = match body {
        Ok(b) => b,
        Err(e) => {
            let mut resp = if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
                let mb = body_max(op) >> 20;
                let (what, fix) = match op.body {
                    Body::File => ("the largest a workspace file may be", format!("split the content into files of at most {mb} MB, one PUT each")),
                    _ => ("the largest JSON body", format!("send at most {mb} MB: split the content over several requests")),
                };
                let e = Error::invalid(format!("the body is over {mb} MB, {what} ({} {})", op.method, own_path(op, &params))).fix(fix);
                problem_with(StatusCode::PAYLOAD_TOO_LARGE, e, Some(op), None)
            } else {
                problem(localize(bad(op, "body", e.body_text()), op, &params), Some(op), None)
            };
            // The rest of a refused body (over the limit) is never read, so this connection
            // cannot carry another request; say so, or a pooling client reuses it and fails.
            resp.headers_mut().insert(header::CONNECTION, HeaderValue::from_static("close"));
            return resp;
        }
    };
    match op.kind {
        Kind::Events => return events::stream(api, req, query, &headers).await,
        Kind::SessionStart => return sessions::start(api, op, req, body).await,
        Kind::SessionEnd => return sessions::end(api, op, req, params.get("id").cloned().unwrap_or_default(), body).await,
        Kind::Tool | Kind::Call => {}
    }
    let tool = match op.kind {
        Kind::Call => params.get("tool").cloned().unwrap_or_default().replace('.', "_"),
        _ => op.tool.to_string(),
    };
    if matches!(tool.as_str(), "session_start" | "session_end") {
        let e = Error::invalid(format!("{tool} is not called through /v1/call: sessions have their own routes"))
            .fix(r#"POST /v1/sessions {"agent_name":"<your name>","model":"<your model id>"} (end it with POST /v1/sessions/<id>/end)"#);
        return problem(e, Some(op), None);
    }
    let args = match args(op, &tool, &params, &query, &headers, &body) {
        Ok(a) => a,
        Err(e) => return problem(localize(e, op, &params), Some(op), None),
    };
    // A PUT that may only create (no If-Match, no append) created the file when it succeeded.
    let creates = op.body == Body::File && args["mode"].as_str().is_none_or(|m| m == "create");
    let (res, sid) = api.call(req, tool, args).await;
    match res.and_then(|reply| match missed(op, &reply) {
        Some(e) => Err(e),
        None => Ok(reply),
    }) {
        Ok(reply) => respond(op, reply, sid, creates),
        Err(e) => problem(localize(e, op, &params), Some(op), sid),
    }
}

/// A single-id forget or restore that did nothing, as its route's error: a missing id is a 404
/// (as on `GET`), restoring a live memory a 409. Batches keep their per-item results
/// (`POST /v1/call/brain_forget`).
fn missed(op: &Op, reply: &Reply) -> Option<Error> {
    let Reply::Json(v) = reply else { return None };
    let item = &v["results"][0];
    let id = item["id"].as_str().filter(|_| op.id_list)?;
    match item["result"].as_str()? {
        r if r.starts_with("not found") => Some(
            Error::not_found(format!("{id} not found: it never existed, or was purged 30 days after being forgotten"))
                .fix("GET /v1/brain/search?query=<words from it> finds a memory's id"),
        ),
        "not forgotten" => Some(Error::new(ErrorCode::Conflict, format!("{id} is not forgotten: nothing to restore")).fix(format!("GET /v1/memories/{id} shows it"))),
        _ => None,
    }
}

/// Who is asking, and which session they name.
pub(crate) struct Request {
    pub principal: Principal,
    /// The `Atoma-Session` header.
    pub session: Option<String>,
    /// `User-Agent`, stored on the sessions it opens.
    pub client: Option<String>,
}

impl Api {
    /// Runs `tool` (blocking work off the runtime) in the session the request names, or the
    /// credential's implicit one; `suite_help` needs none. Returns the session used.
    pub(crate) async fn call(self: &Arc<Self>, req: Request, tool: String, args: Value) -> (Result<Reply>, Option<i64>) {
        let api = self.clone();
        tokio::task::spawn_blocking(move || {
            if tool == "suite_help" {
                let mut ctx = Ctx::new(req.client.clone());
                ctx.bind(req.principal.bound_agent());
                return (api.brain.call(&mut ctx, &tool, args), None);
            }
            match api.sessions.resolve(&api.brain, &req) {
                Ok(s) => (s.call(&api.brain, &api.sessions, &req.principal, &tool, args), Some(s.id)),
                Err(e) => (Err(e), None),
            }
        })
        .await
        .unwrap_or_else(|e| (Err(Error::internal(format!("API task failed: {e}"))), None))
    }
}

/// The tool docs by name, built once.
pub(crate) fn tool_doc(name: &str) -> Option<&'static ToolDoc> {
    static TOOLS: OnceLock<Vec<ToolDoc>> = OnceLock::new();
    TOOLS.get_or_init(atoma_brain::tools).iter().find(|t| t.name == name)
}

/// The JSON Schema `type` of argument `arg` of `tool` (`"string"` when unknown).
fn arg_type(tool: &str, arg: &str) -> &'static str {
    tool_doc(tool).and_then(|t| t.input_schema["properties"][arg]["type"].as_str()).unwrap_or("string")
}

/// The tool arguments of one request: path parameters, query (typed by the tool's schema), body
/// and the route's fixed arguments.
fn args(op: &Op, tool: &str, params: &HashMap<String, String>, query: &[(String, String)], headers: &HeaderMap, body: &[u8]) -> Result<Value> {
    let mut a = Map::new();
    for (k, v) in params.iter().map(|(k, v)| (k.clone(), v.clone())) {
        match k.as_str() {
            "tool" if op.kind == Kind::Call => continue,
            "id" => {
                if let Some(kind) = op.id_kind
                    && !v.strip_prefix(kind).is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
                {
                    let what = match kind {
                        'm' => "memory",
                        'e' => "entity",
                        'w' => "webhook",
                        _ => "task",
                    };
                    return Err(Error::invalid(format!("'{v}' is not a {what} id (they look like {kind}12)"))
                        .fix(format!("{}; any id: POST /v1/call/brain_get {{\"id\":\"{v}\"}}", template(op, &HashMap::new()))));
                }
                a.insert(if op.id_list { "ids".into() } else { k }, if op.id_list { json!([v]) } else { v.into() });
            }
            _ => {
                a.insert(k, v.into());
            }
        }
    }
    for (k, v) in query {
        if !op.query.contains(&k.as_str()) {
            let takes = if op.query.is_empty() { "no query parameters".to_string() } else { format!("only {}", op.query.join(", ")) };
            return Err(Error::invalid(format!("unknown query parameter '{k}': {} {} takes {takes}", op.method, op.path)).fix(op.example));
        }
        let typed = match arg_type(tool, k) {
            "integer" => v.trim().parse::<i64>().map(Value::from).map_err(|_| format!("'{v}' is not a whole number")),
            "boolean" => match v.trim() {
                "true" | "1" | "" => Ok(true.into()),
                "false" | "0" => Ok(false.into()),
                _ => Err(format!("'{v}' is not true or false")),
            },
            "array" => {
                let mut items = a.remove(k).and_then(|x| x.as_array().cloned()).unwrap_or_default();
                items.extend(v.split(',').map(str::trim).filter(|s| !s.is_empty()).map(Value::from));
                Ok(items.into())
            }
            _ => Ok(v.clone().into()),
        };
        let v = typed.map_err(|why| Error::invalid(format!("query parameter {k}: {why}")).fix(op.example))?;
        a.insert(k.clone(), v);
    }
    match op.body {
        Body::None => {}
        Body::File => {
            let (key, content) = match std::str::from_utf8(body) {
                Ok(t) => ("text", Value::from(t)),
                Err(_) => ("base64", Value::from(BASE64_STANDARD.encode(body))),
            };
            a.insert(key.into(), content);
            if let Some(etag) = headers.get(header::IF_MATCH).and_then(|v| v.to_str().ok()) {
                let etag = etag.trim().trim_start_matches("W/").trim_matches('"');
                if etag == "*" {
                    let at = own_path(op, params);
                    return Err(Error::invalid("If-Match: * (replace whatever is there) is not taken: replacing a file needs the ETag of the version you read, so no one's change is lost")
                        .fix(format!("GET {at}, then PUT {at} with If-Match: <its ETag>")));
                }
                a.insert("if_match".into(), etag.into());
                a.entry("mode").or_insert("overwrite".into());
            }
        }
        Body::Args | Body::Item(_) => {
            let b = if body.iter().all(u8::is_ascii_whitespace) {
                Map::new()
            } else {
                match serde_json::from_slice(body) {
                    Ok(Value::Object(m)) => m,
                    Ok(_) => return Err(Error::invalid("the body must be a JSON object").fix(op.example)),
                    Err(e) => return Err(Error::invalid(format!("the body is not JSON: {e}")).fix(op.example)),
                }
            };
            if let Body::Item(list) = op.body {
                a.insert(list.into(), json!([b]));
            } else {
                if let Some(k) = b.keys().find(|k| op.omit.contains(&k.as_str())) {
                    let msg = format!("'{k}' does not go in the body of {} {}", op.method, op.path);
                    let mut call = a.clone();
                    call.extend(b);
                    return Err(Error::invalid(msg).fix(fix::request(tool, call, None)));
                }
                for (k, v) in b {
                    if a.contains_key(&k) {
                        return Err(Error::invalid(format!("'{k}' comes from the URL; leave it out of the body")).fix(op.example));
                    }
                    a.insert(k, v);
                }
            }
        }
    }
    if !op.fixed.is_empty() {
        let Ok(Value::Object(fixed)) = serde_json::from_str(op.fixed) else { unreachable!("fixed args are JSON objects") };
        a.extend(fixed);
    }
    Ok(Value::Object(a))
}

fn bad(op: &Op, what: &str, why: String) -> Error {
    Error::invalid(format!("bad {what}: {why}")).fix(op.example)
}

/// A tool's reply: JSON (201 when it created something: `creates`, or a POST answering
/// `action: created`; `ETag` when it has an etag) or Markdown, plus the session header when a
/// session was used.
fn respond(op: &Op, reply: Reply, sid: Option<i64>, creates: bool) -> Response {
    let mut resp = match reply {
        Reply::Json(v) => {
            let created = |x: &Value| x["action"] == "created";
            let status = if creates || op.method == "POST" && (created(&v) || created(&v["entities"][0]) || created(&v["links"][0])) {
                StatusCode::CREATED
            } else {
                StatusCode::OK
            };
            let etag = v["etag"].as_str().and_then(|e| HeaderValue::from_str(&format!("\"{e}\"")).ok());
            let mut resp = (status, Json(v)).into_response();
            if let Some(etag) = etag {
                resp.headers_mut().insert(header::ETAG, etag);
            }
            resp
        }
        Reply::Text(t) => ([(header::CONTENT_TYPE, "text/markdown; charset=utf-8")], t).into_response(),
    };
    with_session(&mut resp, sid);
    resp
}

fn with_session(resp: &mut Response, sid: Option<i64>) {
    if let Some(s) = sid.and_then(|s| HeaderValue::from_str(&format!("s{s}")).ok()) {
        resp.headers_mut().insert(SESSION_HEADER, s);
    }
}

/// HTTP status of an error code.
fn status(code: ErrorCode) -> StatusCode {
    match code {
        ErrorCode::InvalidInput | ErrorCode::NoSession => StatusCode::BAD_REQUEST,
        ErrorCode::NotFound => StatusCode::NOT_FOUND,
        ErrorCode::Forbidden => StatusCode::FORBIDDEN,
        ErrorCode::RateLimited => StatusCode::TOO_MANY_REQUESTS,
        ErrorCode::Conflict => StatusCode::CONFLICT,
        ErrorCode::Internal => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

/// An RFC 9457 problem: `{type: "urn:atoma:problem:<code>", title, status, detail, fix}`.
/// The brain's `fix` names MCP calls; they become the REST requests that do the same, and a fix
/// that is only an example becomes the route's [`template`].
pub(crate) fn problem(e: Error, op: Option<&Op>, sid: Option<i64>) -> Response {
    problem_with(status(e.code), e, op, sid)
}

/// [`problem`] with an HTTP status of its own (405, 413), the code staying `invalid_input`.
fn problem_with(status: StatusCode, e: Error, op: Option<&Op>, sid: Option<i64>) -> Response {
    let code = serde_json::to_value(e.code).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_else(|| "internal".into());
    let e = match op {
        Some(op) => localize(e, op, &HashMap::new()),
        None => e,
    };
    let fix = match e.fix {
        Some(f) => fix::rest(&f, sid),
        None if e.code == ErrorCode::Internal => "retry; if it keeps failing, see logs/atomad.log".into(),
        None => "GET /v1/openapi.json describes every route; /docs has examples".into(),
    };
    let body = json!({
        "type": format!("urn:atoma:problem:{code}"),
        "title": status.canonical_reason(),
        "status": status.as_u16(),
        "detail": e.message,
        "fix": fix,
    });
    let mut resp = (status, [(header::CONTENT_TYPE, "application/problem+json")], body.to_string()).into_response();
    with_session(&mut resp, sid);
    resp
}

/// `e` with a fix that is only an example (the tool's generic one, the route's, or none) made
/// into this request's [`template`].
fn localize(mut e: Error, op: &Op, params: &HashMap<String, String>) -> Error {
    let generic = e.fix.as_deref().is_none_or(|f| f == op.example || tool_doc(op.tool).is_some_and(|t| f == t.example));
    if generic && e.code != ErrorCode::Internal {
        e.fix = Some(template(op, params));
    }
    e
}

/// `op`'s example as the fix for one request: the request's own path (`<name>` where it gave
/// none), and for a write `<name>` placeholders instead of the example's query and body values.
/// So a fix never names another resource, and sent as written it never writes example data.
fn template(op: &Op, params: &HashMap<String, String>) -> String {
    let rest = &op.example[op.method.len() + 1..];
    let (target, tail) = rest.split_once(' ').unwrap_or((rest, ""));
    let mut out = format!("{} {}", op.method, own_path(op, params));
    let read = op.method == "GET";
    if let Some((_, q)) = target.split_once('?') {
        let blank = || q.split('&').map(|kv| kv.split_once('=').map_or(kv, |(k, _)| k)).map(|k| format!("{k}=<{k}>")).collect::<Vec<_>>().join("&");
        out += &format!("?{}", if read { q.to_string() } else { blank() });
    }
    match serde_json::from_str::<Map<String, Value>>(tail) {
        Ok(body) if !read => {
            let blank = |k: &String, v: Value| match v {
                Value::String(_) => Value::from(format!("<{k}>")),
                Value::Array(_) => json!([format!("<{k}>")]),
                other => other,
            };
            out += &format!(" {}", Value::Object(body.into_iter().map(|(k, v)| (k.clone(), blank(&k, v))).collect()));
        }
        _ if !tail.is_empty() => out += &format!(" {tail}"),
        _ => {}
    }
    out
}

/// `op`'s path with the request's parameters, `<name>` for any it lacks.
fn own_path(op: &Op, params: &HashMap<String, String>) -> String {
    let mut out = String::new();
    for seg in op.path.split('/').skip(1) {
        out.push('/');
        match seg.strip_prefix('{').and_then(|s| s.strip_suffix('}')).map(|s| s.trim_start_matches('*')) {
            Some(name) => out += &params.get(name).map_or_else(|| format!("<{name}>"), |v| fix::path_value(name, v)),
            None => out += seg,
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn op(method: &str, path: &str) -> &'static Op {
        OPS.iter().find(|o| o.method == method && o.path == path).unwrap()
    }

    fn q(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn every_route_names_a_real_tool_and_arguments_it_takes() {
        for op in OPS {
            let Some(t) = tool_doc(op.tool) else {
                assert!(matches!(op.kind, Kind::Events | Kind::Call), "{} {}", op.method, op.path);
                continue;
            };
            let props = &t.input_schema["properties"];
            for a in op.query.iter().chain(op.omit).chain(op.needs) {
                assert!(props.get(a).is_some(), "{} {}: {a} is not a {} argument", op.method, op.path, op.tool);
            }
            assert!(op.example.starts_with(&format!("{} ", op.method)), "{}", op.example);
        }
    }

    #[test]
    fn every_route_forwards_every_argument_of_its_tool() {
        // Left to the other route of the same tool on purpose (as `omit` says for bodies).
        let elsewhere = [("DELETE /v1/memories/{id}", "restore"), ("DELETE /v1/tasks/{id}/claim", "minutes"), ("DELETE /v1/tasks/{id}/claim", "takeover"), ("GET /v1/help", "tool"), ("POST /v1/entities", "links"), ("POST /v1/links", "entities")];
        for op in OPS.iter().filter(|o| o.kind == Kind::Tool) {
            let t = tool_doc(op.tool).unwrap();
            let fixed: Map<String, Value> = serde_json::from_str(if op.fixed.is_empty() { "{}" } else { op.fixed }).unwrap();
            let route = format!("{} {}", op.method, op.path);
            // A tool without arguments (env_list) has no properties.
            for arg in t.input_schema["properties"].as_object().into_iter().flat_map(|p| p.keys()) {
                let in_path = op.path.contains(&format!("{{{arg}}}")) || op.path.contains(&format!("{{*{arg}}}")) || (arg == "ids" && op.id_list);
                let carried = match op.body {
                    Body::Args => true,
                    Body::File => ["text", "base64", "if_match"].contains(&arg.as_str()),
                    Body::Item(list) => arg == list,
                    Body::None => false,
                };
                let ok = in_path || carried || op.query.contains(&arg.as_str()) || fixed.contains_key(arg) || op.omit.contains(&arg.as_str());
                assert!(ok || elsewhere.contains(&(route.as_str(), arg.as_str())), "{route} cannot pass {}'s argument {arg}", op.tool);
            }
        }
    }

    #[test]
    fn query_values_are_typed_by_the_tool_schema() {
        let op = op("GET", "/v1/brain/search");
        let query = q(&[("query", "deploy"), ("kinds", "fact, howto"), ("kinds", "lesson"), ("limit", "3"), ("include_entities", "false")]);
        let a = args(op, op.tool, &HashMap::new(), &query, &HeaderMap::new(), b"").unwrap();
        assert_eq!(a, json!({"query": "deploy", "kinds": ["fact", "howto", "lesson"], "limit": 3, "include_entities": false}));
        let e = args(op, op.tool, &HashMap::new(), &q(&[("limit", "x")]), &HeaderMap::new(), b"").unwrap_err();
        assert!(e.message.contains("limit") && e.fix.as_deref() == Some(op.example), "{e}");
        let e = args(op, op.tool, &HashMap::new(), &q(&[("q", "x")]), &HeaderMap::new(), b"").unwrap_err();
        assert!(e.message.contains("unknown query parameter 'q'"), "{e}");
    }

    #[test]
    fn path_ids_are_checked_and_bodies_merged() {
        let op = op("DELETE", "/v1/memories/{id}");
        let params = HashMap::from([("id".to_string(), "m4".to_string())]);
        let a = args(op, op.tool, &params, &q(&[("reason", "old")]), &HeaderMap::new(), b"").unwrap();
        assert_eq!(a, json!({"ids": ["m4"], "reason": "old"}));
        let params = HashMap::from([("id".to_string(), "k4".to_string())]);
        assert!(args(op, op.tool, &params, &[], &HeaderMap::new(), b"").unwrap_err().message.contains("not a memory id"));

        let op = self::op("POST", "/v1/memories");
        let e = args(op, op.tool, &HashMap::new(), &[], &HeaderMap::new(), br#"{"id":"m4","text":"x"}"#).unwrap_err();
        assert!(e.fix.unwrap().starts_with(r#"PATCH /v1/memories/m4 {"text":"x"}"#), "the fix is the route that does it");
        let op = self::op("POST", "/v1/entities");
        let a = args(op, op.tool, &HashMap::new(), &[], &HeaderMap::new(), br#"{"name":"webapp","kind":"project"}"#).unwrap();
        assert_eq!(a, json!({"entities": [{"name": "webapp", "kind": "project"}]}));
    }

    #[test]
    fn put_bodies_become_text_or_base64_and_if_match_overwrites() {
        let op = op("PUT", "/v1/files/{project}/{*path}");
        let params = HashMap::from([("project".to_string(), "demo".to_string()), ("path".to_string(), "a/b.md".to_string())]);
        let mut h = HeaderMap::new();
        h.insert(header::IF_MATCH, HeaderValue::from_static("\"abc\""));
        let a = args(op, op.tool, &params, &[], &h, "héllo".as_bytes()).unwrap();
        assert_eq!(a, json!({"project": "demo", "path": "a/b.md", "text": "héllo", "if_match": "abc", "mode": "overwrite"}));
        let a = args(op, op.tool, &params, &q(&[("mode", "append")]), &HeaderMap::new(), &[0xff, 0x00]).unwrap();
        assert_eq!(a["base64"], "/wA=");
        assert_eq!(a["mode"], "append");
        h.insert(header::IF_MATCH, HeaderValue::from_static("*"));
        let e = args(op, op.tool, &params, &[], &h, b"x").unwrap_err();
        assert_eq!(e.fix.as_deref(), Some("GET /v1/files/demo/a/b.md, then PUT /v1/files/demo/a/b.md with If-Match: <its ETag>"), "{e}");
    }

    #[test]
    fn example_fixes_name_the_request_s_own_resource_and_no_example_data() {
        let id = |v: &str| HashMap::from([("id".to_string(), v.to_string())]);
        let cases = [
            (op("DELETE", "/v1/memories/{id}"), id("m1"), "DELETE /v1/memories/m1?reason=<reason>"),
            (op("PATCH", "/v1/tasks/{id}"), id("k3"), r#"PATCH /v1/tasks/k3 {"if_version":3,"status":"<status>"}"#),
            (op("POST", "/v1/sessions/{id}/end"), id("s4"), r#"POST /v1/sessions/s4/end {"learned":["<learned>"],"next":["<next>"],"summary":"<summary>"}"#),
            (op("GET", "/v1/memories/{id}"), id("m1"), "GET /v1/memories/m1?history=true"),
            (op("GET", "/v1/memories/{id}"), HashMap::new(), "GET /v1/memories/<id>?history=true"),
            (op("PUT", "/v1/files/{project}/{*path}"), HashMap::new(), "PUT /v1/files/<project>/<path> (body: the content; header If-Match: <etag> to replace it)"),
        ];
        for (op, params, want) in cases {
            assert_eq!(template(op, &params), want);
        }
        let generic = Error::invalid("missing field `reason`").fix(tool_doc("brain_forget").unwrap().example);
        let e = localize(generic, op("DELETE", "/v1/memories/{id}"), &id("m1"));
        assert_eq!(e.fix.as_deref(), Some("DELETE /v1/memories/m1?reason=<reason>"), "the tool's generic example too");
    }
}
