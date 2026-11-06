//! Who is calling. The guard in front of `/mcp`, `/v1`, `/api` and `/shutdown` checks Host and
//! Origin, resolves the bearer token to a [`Principal`] (the owner's `daemon.token`, an agent
//! token or an API key), keeps `/api` and `/shutdown` to the owner, applies per-credential rate
//! limits, and hands the principal to the route as a request extension (the MCP adapter and
//! `/v1` bind their `Ctx` to it). Also the owner's `/api/credentials` and `/api/approvals`.

use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;

use atoma_brain::{ApprovalList, Brain, NewCredential, Principal};
use atoma_core::paths;
use atoma_perms::RateLimiter;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use subtle::ConstantTimeEq;

use crate::App;
use crate::api::{Reply, Shared, blocking, body, query};

/// What `/mcp`, `/v1`, `/api` and `/shutdown` accept besides their own protocol.
pub(crate) struct Guard {
    hosts: Vec<String>,
    origins: Vec<String>,
    token: String,
    token_file: PathBuf,
    brain: Brain,
    /// Shared by both listeners, so a key's rate limit is one limit.
    limits: Arc<RateLimiter>,
    /// The remote (TLS) listener: agent tokens and API keys only.
    remote: bool,
}

impl Guard {
    pub(crate) fn new(port: u16, token: String, home: &FsPath, brain: Brain) -> Self {
        Self {
            hosts: vec![format!("127.0.0.1:{port}"), format!("localhost:{port}"), format!("[::1]:{port}")],
            origins: vec![format!("http://127.0.0.1:{port}"), format!("http://localhost:{port}")],
            token,
            token_file: paths::token(home),
            brain,
            limits: Arc::default(),
            remote: false,
        }
    }

    /// The remote listener's guard: Host one of `names` (with or without `port`), no Origin at
    /// all, and never the owner's token.
    pub(crate) fn remote(&self, port: u16, names: &[String]) -> Self {
        let hosts = names
            .iter()
            .flat_map(|n| {
                let n = if n.contains(':') { format!("[{n}]") } else { n.clone() };
                [format!("{n}:{port}"), n]
            })
            .collect();
        Self {
            hosts,
            origins: Vec::new(),
            token: self.token.clone(),
            token_file: self.token_file.clone(),
            brain: self.brain.clone(),
            limits: self.limits.clone(),
            remote: true,
        }
    }
}

/// Paths an agent token or API key may use; the rest is the owner's.
fn agent_path(path: &str) -> bool {
    path == "/mcp" || path == "/v1" || path.starts_with("/v1/")
}

/// The guard. rmcp's own Host check (loopback names, any port) stays on underneath; this one is
/// stricter (exact port) and explains itself. Every refusal says what to send instead, and a
/// refused bearer gets one answer whether it is unknown, revoked or expired, so the response
/// tells a guesser nothing.
pub(crate) async fn check(State(g): State<Arc<Guard>>, mut req: Request, next: Next) -> Response {
    let path = req.uri().path().to_owned();
    let refuse = |status: StatusCode, error: String, fix: String| refusal(&path, status, error, fix);
    let h = req.headers();
    let host = h.get(header::HOST).and_then(|v| v.to_str().ok()).or(req.uri().authority().map(|a| a.as_str()));
    let host = host.unwrap_or_default();
    if !g.hosts.iter().any(|a| a.eq_ignore_ascii_case(host)) {
        let error = format!("Host '{host}' refused: {path} answers only {} (DNS-rebinding protection)", g.hosts.join(", "));
        let fix = match (g.remote, g.hosts.first()) {
            (true, Some(h)) => format!("connect to https://{h}{path}, or ask the human to add '{host}' to [remote] hostnames"),
            (_, h) => format!("connect to http://{}{path}", h.map_or("127.0.0.1", String::as_str)),
        };
        return refuse(StatusCode::FORBIDDEN, error, fix);
    }
    if let Some(origin) = h.get(header::ORIGIN) {
        let origin = origin.to_str().unwrap_or("?");
        if !g.origins.iter().any(|a| a.eq_ignore_ascii_case(origin)) {
            let error = format!("Origin '{origin}' refused: web pages may not call {path} (cross-site protection)");
            let fix = "call it from an MCP client, a script, the Atoma app or atomad stop, which send no Origin header";
            return refuse(StatusCode::FORBIDDEN, error, fix.into());
        }
    }
    let token_fix = format!(
        "send the header 'Authorization: Bearer <token>' with the token from {} (this computer's own clients), or an agent token (as_agt_…) or API key (as_key_…) created in the Atoma app (Settings, Agents & keys); a revoked or expired one needs a new one",
        g.token_file.display()
    );
    let principal = match bearer(h) {
        None => return refuse(StatusCode::UNAUTHORIZED, format!("missing bearer token for {path}"), token_fix),
        Some(t) if bool::from(t.as_bytes().ct_eq(g.token.as_bytes())) => Principal::Owner,
        Some(t) => {
            let (brain, t) = (g.brain.clone(), t.to_string());
            match tokio::task::spawn_blocking(move || brain.authenticate(&t)).await {
                Ok(Ok(Some(p))) => p,
                Ok(Ok(None)) => {
                    return refuse(StatusCode::UNAUTHORIZED, format!("bearer token for {path} not accepted (unknown, revoked or expired)"), token_fix);
                }
                Ok(Err(e)) => return refuse(StatusCode::INTERNAL_SERVER_ERROR, e.message, "retry; if it keeps failing, see logs/atomad.log".into()),
                Err(e) => return refuse(StatusCode::INTERNAL_SERVER_ERROR, format!("auth task failed: {e}"), "retry".into()),
            }
        }
    };
    if g.remote && principal == Principal::Owner {
        let error = "daemon.token never works over remote access: it is this computer's own key".to_string();
        return refuse(StatusCode::FORBIDDEN, error, "create an agent token or API key in the Atoma app (Settings, Agents & keys) and send that".into());
    }
    if principal != Principal::Owner && !agent_path(&path) {
        let error = format!("{path} belongs to the Atoma app and atomad; agent tokens and API keys cannot use it");
        return refuse(StatusCode::FORBIDDEN, error, "use /mcp or /v1 with this credential".into());
    }
    if let Some((id, per_min)) = principal.rate_limit()
        && let Err(wait) = g.limits.check(id, per_min)
    {
        let error = format!("rate limit: this credential may make {per_min} requests per minute");
        let mut resp = refuse(StatusCode::TOO_MANY_REQUESTS, error, format!("retry in {wait}s; the human can raise the key's rate limit in the Atoma app"));
        resp.headers_mut().insert(header::RETRY_AFTER, wait.into());
        return resp;
    }
    req.extensions_mut().insert(principal);
    next.run(req).await
}

fn bearer(h: &HeaderMap) -> Option<&str> {
    h.get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
        .map(|(_, t)| t.trim())
}

/// A refusal in the route's own error format: `{"error","fix"}` on `/api`, RFC 9457 problem
/// details on `/v1`, `<error>\nfix: <fix>` text elsewhere. 401 carries `WWW-Authenticate: Bearer`.
fn refusal(path: &str, status: StatusCode, error: String, fix: String) -> Response {
    let mut resp = if path.starts_with("/api/") {
        (status, Json(json!({"error": error, "fix": fix}))).into_response()
    } else if agent_path(path) && path != "/mcp" {
        let code = match status {
            StatusCode::UNAUTHORIZED => "unauthorized",
            StatusCode::FORBIDDEN => "forbidden",
            StatusCode::TOO_MANY_REQUESTS => "rate_limited",
            _ => "internal",
        };
        let problem = json!({
            "type": format!("urn:atoma:problem:{code}"),
            "title": status.canonical_reason(),
            "status": status.as_u16(),
            "detail": error,
            "fix": fix,
        });
        (status, [(header::CONTENT_TYPE, "application/problem+json")], problem.to_string()).into_response()
    } else {
        (status, format!("{error}\nfix: {fix}")).into_response()
    };
    if status == StatusCode::UNAUTHORIZED {
        resp.headers_mut().insert(header::WWW_AUTHENTICATE, header::HeaderValue::from_static("Bearer"));
    }
    resp
}

/// The owner's credential and approval routes (behind the guard, so owner only).
pub(crate) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/credentials", get(credentials).post(create_credential))
        .route("/api/credentials/{id}/revoke", post(revoke_credential))
        .route("/api/approvals", get(approvals))
        .route("/api/approvals/{id}/approve", post(approve))
        .route("/api/approvals/{id}/deny", post(deny))
}

async fn credentials(State(app): Shared) -> Reply {
    blocking(move || app.brain.credentials()).await
}

/// The new credential with `secret`, shown this once.
async fn create_credential(State(app): Shared, b: Result<Json<NewCredential>, JsonRejection>) -> Reply {
    let n = body(b)?;
    blocking(move || app.brain.human_create_credential(n)).await
}

async fn revoke_credential(State(app): Shared, Path(id): Path<String>) -> Reply {
    blocking(move || app.brain.human_revoke_credential(&id)).await
}

async fn approvals(State(app): Shared, q: Result<Query<ApprovalList>, QueryRejection>) -> Reply {
    let q = query(q)?;
    blocking(move || app.brain.approvals(q)).await
}

/// Optional body of approve / deny: the human's note on the decision.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Decision {
    note: Option<String>,
}

async fn approve(State(app): Shared, Path(id): Path<String>, b: axum::body::Bytes) -> Reply {
    decide(app, id, true, b).await
}

async fn deny(State(app): Shared, Path(id): Path<String>, b: axum::body::Bytes) -> Reply {
    decide(app, id, false, b).await
}

/// An empty body decides without a note, whatever its Content-Type (PowerShell's
/// Invoke-RestMethod sends a form type with an empty POST); a body must be the JSON `{"note"}`.
async fn decide(app: Arc<App>, id: String, approve: bool, b: axum::body::Bytes) -> Reply {
    let note = if b.iter().all(u8::is_ascii_whitespace) {
        None
    } else {
        serde_json::from_slice::<Decision>(&b)
            .map_err(|e| atoma_core::Error::invalid(format!("bad body: {e}")).fix(r#"send no body, or {"note":"..."}"#))?
            .note
    };
    blocking(move || app.brain.human_decide_approval(&id, approve, note.as_deref())).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_mcp_and_v1_are_open_to_agents() {
        for p in ["/mcp", "/v1", "/v1/sessions", "/v1/files/x/a.md"] {
            assert!(agent_path(p), "{p}");
        }
        for p in ["/api/status", "/api/credentials", "/shutdown", "/mcpx", "/v10", "/api/v1/x"] {
            assert!(!agent_path(p), "{p}");
        }
    }

    #[test]
    fn refusals_speak_each_route_s_format() {
        let r = refusal("/v1/tasks", StatusCode::TOO_MANY_REQUESTS, "slow down".into(), "wait".into());
        assert_eq!(r.headers()[header::CONTENT_TYPE], "application/problem+json");
        let r = refusal("/api/status", StatusCode::UNAUTHORIZED, "no".into(), "token".into());
        assert_eq!(r.headers()[header::WWW_AUTHENTICATE], "Bearer");
        assert_eq!(r.headers()[header::CONTENT_TYPE], "application/json");
    }
}
