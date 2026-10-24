//! `GET /v1/events`: the brain's timeline events as they happen, as Server-Sent Events
//! (`event:` type, `id:` timeline id, `data:` JSON), filtered by type and project. A credential's
//! stream ends once it is revoked or its agent loses brain:read: checked before every event it
//! would send, and every 30 s while none come.

use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use agentsuite_brain::{Brain, EVENT_TYPES, EntityList, Error, LiveEvent, Principal, Result};
use axum::http::{HeaderMap, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use serde_json::json;
use tokio::sync::broadcast::error::RecvError;
use tokio::time::{Instant, interval_at};

use crate::{Api, Kind, OPS, Op, Request, problem};

/// Which events a stream wants: types (empty: all) and the entity they are filed under.
struct Filter {
    types: Vec<String>,
    entity: Option<String>,
}

/// How often an idle credential stream re-checks its credential.
const RECHECK: Duration = Duration::from_secs(30);

/// A credential's stream: its bearer secret, credential id and agent, re-checked as it runs.
struct Holder {
    secret: String,
    id: i64,
    agent: String,
}

impl Holder {
    /// Whether the secret still authenticates as this credential (not revoked or expired) and
    /// its agent still holds brain:read. A failed check counts as no: the stream ends, and a
    /// client that reconnects is checked afresh.
    async fn allowed(self: &Arc<Self>, brain: &Brain) -> bool {
        let (h, brain) = (self.clone(), brain.clone());
        tokio::task::spawn_blocking(move || {
            let same = matches!(brain.authenticate(&h.secret), Ok(Some(Principal::Credential { id, .. })) if id == h.id);
            same && brain.store().read(|c| agentsuite_perms::scopes(c, &h.agent)).is_ok_and(|s| s.iter().any(|s| s == "brain:read"))
        })
        .await
        .unwrap_or(false)
    }
}

fn op() -> &'static Op {
    OPS.iter().find(|o| o.kind == Kind::Events).expect("the events route")
}

/// Opens the stream. Agent tokens and API keys (and anyone naming a session) need brain:read,
/// checked by a `timeline_query` in their session, the way every read is; the owner's own
/// programs already see everything on `/api/events`.
pub(crate) async fn stream(api: Arc<Api>, req: Request, query: Vec<(String, String)>, headers: &HeaderMap) -> Response {
    let op = op();
    let mut f = Filter { types: Vec::new(), entity: None };
    let mut project = None;
    for (k, v) in query {
        match k.as_str() {
            "types" => f.types.extend(v.split(',').map(str::trim).filter(|t| !t.is_empty()).map(String::from)),
            "project" => project = Some(v),
            _ => return problem(Error::invalid(format!("unknown query parameter '{k}': GET /v1/events takes only types, project")).fix(op.example), Some(op), None),
        }
    }
    // tool.called and note are live `call`s and notes, not timeline `event`s. plugin.loaded is in
    // the spec's list before plugins exist (Phase 4).
    let mut all: Vec<&str> = EVENT_TYPES.iter().copied().filter(|t| !matches!(*t, "tool.called" | "note")).collect();
    if !all.contains(&"plugin.loaded") {
        all.push("plugin.loaded");
    }
    // A job's end (env_exec, an env's build): its state and exit code, never its output, which
    // is workspace content behind files:<project> (the human's app streams it on /api/events).
    all.push("job.ended");
    if let Some(bad) = f.types.iter().find(|t| !all.contains(&t.as_str())) {
        return problem(Error::invalid(format!("unknown event type '{bad}'. Types: {}", all.join(", "))).fix(op.example), Some(op), None);
    }
    let holder = match (&req.principal, bearer(headers)) {
        (Principal::Credential { id, agent, .. }, Some(secret)) => Some(Arc::new(Holder { secret, id: *id, agent: agent.clone() })),
        _ => None,
    };
    let mut sid = None;
    if req.session.is_some() || req.principal != Principal::Owner {
        let (res, used) = api.call(req, "timeline_query".into(), json!({"limit": 1})).await;
        if let Err(e) = res {
            return problem(e, Some(op), used);
        }
        sid = used;
    }
    if let Some(p) = project {
        let brain = api.brain.clone();
        match tokio::task::spawn_blocking(move || project_id(&brain, &p)).await {
            Ok(Ok(id)) => f.entity = Some(id),
            Ok(Err(e)) => return problem(e, Some(op), sid),
            Err(e) => return problem(Error::internal(format!("API task failed: {e}")), Some(op), sid),
        }
    }
    let tick = interval_at(Instant::now() + RECHECK, RECHECK);
    let state = (api.brain.subscribe(), api.stopping.clone(), Arc::new(f), holder, api.brain.clone(), tick);
    let events = futures::stream::unfold(state, |(mut rx, mut stopping, f, holder, brain, mut tick)| async move {
        let allowed = async |h: &Option<Arc<Holder>>| match h {
            Some(h) => h.allowed(&brain).await,
            None => true,
        };
        loop {
            let next = tokio::select! {
                _ = stopping.wait_for(|s| *s) => return None,
                _ = tick.tick() => None,
                next = rx.recv() => Some(next),
            };
            let Some(next) = next else {
                if !allowed(&holder).await {
                    return None;
                }
                continue;
            };
            match next {
                Ok(LiveEvent::Event { ts, id, event, agent, session, item, entity, summary }) => {
                    if (!f.types.is_empty() && !f.types.contains(&event)) || (f.entity.is_some() && entity != f.entity) {
                        continue;
                    }
                    if !allowed(&holder).await {
                        return None;
                    }
                    let data = json!({"id": id, "ts": ts, "type": event, "agent": agent, "session": session, "item": item, "entity": entity, "summary": summary});
                    let sse = Event::default().event(&event).id(&id).data(data.to_string());
                    return Some((Ok::<_, Infallible>(sse), (rx, stopping, f, holder, brain, tick)));
                }
                Ok(LiveEvent::JobEnded { ts, job, env, agent, session, entity, state, exit_code }) => {
                    if (!f.types.is_empty() && !f.types.iter().any(|t| t == "job.ended")) || (f.entity.is_some() && entity != f.entity) {
                        continue;
                    }
                    if !allowed(&holder).await {
                        return None;
                    }
                    let data = json!({"ts": ts, "type": "job.ended", "agent": agent, "session": session, "item": job, "entity": entity, "env": env, "state": state, "exit_code": exit_code});
                    let sse = Event::default().event("job.ended").data(data.to_string());
                    return Some((Ok::<_, Infallible>(sse), (rx, stopping, f, holder, brain, tick)));
                }
                Ok(_) => {}
                Err(RecvError::Lagged(n)) => tracing::warn!("a /v1/events client fell behind and missed {n} events"),
                Err(RecvError::Closed) => return None,
            }
        }
    });
    let mut resp = Sse::new(events).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("ping")).into_response();
    crate::with_session(&mut resp, sid);
    resp
}

/// The bearer secret, as the daemon's guard reads it.
fn bearer(h: &HeaderMap) -> Option<String> {
    let (scheme, t) = h.get(header::AUTHORIZATION)?.to_str().ok()?.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| t.trim().to_string())
}

/// `project` (`e7`, or a project's name, any case) as the entity id events carry.
fn project_id(brain: &agentsuite_brain::Brain, p: &str) -> Result<String> {
    let p = p.trim();
    if p.strip_prefix('e').is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) {
        return Ok(p.to_string());
    }
    let q = EntityList { query: Some(p.to_string()), kind: Some("project".into()), limit: Some(100), cursor: None };
    let found = brain.entities(q)?;
    let items = found["items"].as_array().cloned().unwrap_or_default();
    items
        .iter()
        .find(|e| e["name"].as_str().is_some_and(|n| n.eq_ignore_ascii_case(p)))
        .and_then(|e| e["id"].as_str().map(String::from))
        .ok_or_else(|| {
            Error::not_found(format!("no project named '{p}'"))
                .fix(format!("GET /v1/brain/search?query={}&kinds=project shows its id; then GET /v1/events?project=<id>", p.replace(' ', "%20")))
        })
}
