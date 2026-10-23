//! `/v1` sessions. A brain session lives in a [`Ctx`]: MCP keeps one per connection, `/v1` one
//! per session id, owned by the credential that opened it (the owner's `daemon.token` counts as
//! one). Agent tokens and API keys that name no session share an implicit one per credential,
//! opened on first use, without a briefing (nobody reads it, and building one would mark the
//! agent's inbox seen). Sessions idle for the brain's `session_idle_minutes` are ended (with the
//! usual digest) a minute (at most half the limit) before the brain itself would, so an implicit
//! one is replaced between requests rather than closing under one.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use agentsuite_brain::{Brain, Ctx, Error, ErrorCode, Principal, Reply, Result};
use axum::Json;
use axum::body::Bytes;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use crate::{Api, Op, Request, args, problem, respond, with_session};

const START: &str = r#"POST /v1/sessions {"agent_name":"<your name>","model":"<your model id>"}"#;

/// The open `/v1` sessions.
pub(crate) struct Sessions {
    open: Mutex<HashMap<i64, Arc<Session>>>,
    /// Credential id → its implicit session.
    implicit: Mutex<HashMap<i64, i64>>,
    idle: Duration,
}

pub(crate) struct Session {
    pub id: i64,
    /// The credential that opened it; `None`: the owner.
    owner: Option<i64>,
    ctx: Mutex<Ctx>,
    last: Mutex<Instant>,
}

/// A panic inside one call must not wedge a session, so poisoning is ignored.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn owner_of(p: &Principal) -> Option<i64> {
    match p {
        Principal::Credential { id, .. } => Some(*id),
        Principal::Owner => None,
    }
}

impl Sessions {
    pub fn new(idle: Duration) -> Self {
        Self { open: Mutex::default(), implicit: Mutex::default(), idle }
    }

    /// The session a request uses: the one its header names, else its credential's implicit
    /// one (opened now if needed). The owner has no implicit session: it acts as whatever agent
    /// its session names, so it must name one.
    pub fn resolve(&self, brain: &Brain, req: &Request) -> Result<Arc<Session>> {
        self.prune(brain);
        if let Some(h) = &req.session {
            return self.named(h, &req.principal);
        }
        let Principal::Credential { id, agent, .. } = &req.principal else {
            return Err(Error::new(ErrorCode::NoSession, "no session: open one with POST /v1/sessions and send its id in the AgentSuite-Session header").fix(START));
        };
        let mut implicit = lock(&self.implicit);
        if let Some(s) = implicit.get(id).and_then(|sid| lock(&self.open).get(sid).cloned()) {
            *lock(&s.last) = Instant::now();
            return Ok(s);
        }
        let start = json!({"agent_name": agent, "model": "unknown", "purpose": "implicit /v1 session"});
        let (s, _) = self.open(brain, req, start, true)?;
        implicit.insert(*id, s.id);
        Ok(s)
    }

    /// Session `h` (`s12`), if this principal opened it and it is still open here.
    pub fn named(&self, h: &str, p: &Principal) -> Result<Arc<Session>> {
        let sid = h.trim().strip_prefix('s').unwrap_or(h.trim()).parse::<i64>().ok();
        let found = sid.and_then(|sid| lock(&self.open).get(&sid).cloned()).filter(|s| s.owner == owner_of(p));
        let Some(s) = found else {
            return Err(Error::not_found(format!(
                "session '{h}' is not open on /v1 for this credential: a session belongs to the credential that opened it and ends with POST /v1/sessions/{h}/end, after {} min idle, or when the daemon restarts",
                self.idle.as_secs() / 60
            ))
            .fix(START));
        };
        *lock(&s.last) = Instant::now();
        Ok(s)
    }

    /// `session_start` in a fresh context bound to the request's credential; an `implicit` one
    /// builds no briefing.
    fn open(&self, brain: &Brain, req: &Request, args: Value, implicit: bool) -> Result<(Arc<Session>, Reply)> {
        let mut ctx = Ctx::new(req.client.clone());
        ctx.allow_large_writes();
        if implicit {
            ctx.skip_briefing();
        }
        ctx.bind(req.principal.bound_agent());
        let reply = brain.call(&mut ctx, "session_start", args)?;
        let id = ctx.session_id().ok_or_else(|| Error::internal("session_start opened no session"))?;
        let s = Arc::new(Session { id, owner: owner_of(&req.principal), ctx: Mutex::new(ctx), last: Mutex::new(Instant::now()) });
        lock(&self.open).insert(id, s.clone());
        Ok((s, reply))
    }

    fn remove(&self, id: i64) {
        lock(&self.open).remove(&id);
        lock(&self.implicit).retain(|_, s| *s != id);
    }

    /// Ends the sessions idle past the limit (early, see the module docs: at most half of it, so
    /// a 1-minute limit does not end every session on its next request).
    fn prune(&self, brain: &Brain) {
        let limit = self.idle - Duration::from_secs(60).min(self.idle / 2);
        let stale: Vec<i64> = lock(&self.open).iter().filter(|(_, s)| lock(&s.last).elapsed() > limit).map(|(id, _)| *id).collect();
        for id in stale {
            self.remove(id);
            if let Err(e) = brain.end_session_auto(id, "idle on /v1") {
                tracing::warn!("auto-ending s{id}: {e}");
            }
        }
    }
}

impl Session {
    /// Runs `tool` here as the request's credential. A session that ended (`session_end`) or
    /// was found closed (the human ended it) is forgotten; an implicit one reopens next time.
    pub fn call(&self, brain: &Brain, sessions: &Sessions, p: &Principal, tool: &str, args: Value) -> Result<Reply> {
        let mut ctx = lock(&self.ctx);
        ctx.bind(p.bound_agent());
        let res = brain.call(&mut ctx, tool, args);
        if ctx.session_id().is_none() {
            drop(ctx);
            sessions.remove(self.id);
        }
        res
    }
}

/// `POST /v1/sessions`: `201 {session, briefing}` and the `AgentSuite-Session` header. An agent
/// token or API key may leave out `agent_name`: it can only be its own agent.
pub(crate) async fn start(api: Arc<Api>, op: &'static Op, req: Request, body: Bytes) -> Response {
    let mut a = match args(op, op.tool, &HashMap::new(), &[], &HeaderMap::new(), &body) {
        Ok(a) => a,
        Err(e) => return problem(e, Some(op), None),
    };
    if let Some(agent) = req.principal.bound_agent() {
        a.as_object_mut().map(|m| m.entry("agent_name").or_insert(agent.into()));
    }
    let res = tokio::task::spawn_blocking(move || {
        api.sessions.prune(&api.brain);
        api.sessions.open(&api.brain, &req, a, false)
    })
    .await
    .unwrap_or_else(|e| Err(Error::internal(format!("API task failed: {e}"))));
    match res {
        Ok((s, briefing)) => {
            let mut resp = (StatusCode::CREATED, Json(json!({"session": format!("s{}", s.id), "briefing": briefing.render()}))).into_response();
            with_session(&mut resp, Some(s.id));
            resp
        }
        Err(e) => problem(e, Some(op), None),
    }
}

/// `POST /v1/sessions/{id}/end`: `session_end` in that session.
pub(crate) async fn end(api: Arc<Api>, op: &'static Op, req: Request, id: String, body: Bytes) -> Response {
    let a = match args(op, op.tool, &HashMap::new(), &[], &HeaderMap::new(), &body) {
        Ok(a) => a,
        Err(e) => return problem(e, Some(op), None),
    };
    let res = tokio::task::spawn_blocking(move || {
        let s = api.sessions.named(&id, &req.principal).map_err(|e| (e, None))?;
        s.call(&api.brain, &api.sessions, &req.principal, op.tool, a).map_err(|e| (e, Some(s.id)))
    })
    .await
    .unwrap_or_else(|e| Err((Error::internal(format!("API task failed: {e}")), None)));
    match res {
        Ok(reply) => respond(op, reply, None, false),
        Err((e, sid)) => problem(e, Some(op), sid),
    }
}
