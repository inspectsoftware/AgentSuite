//! The brain's side of `agentsuite-perms`: credentials for the daemon's auth guard and the
//! owner's `/api`, the scope gate (a missing scope files an approval), agent binding, and the
//! human's approval decisions. Requests and decisions are timeline events
//! (`approval.requested`, `approval.decided`), sent live like every event.

use agentsuite_core::{Error, ErrorCode, ItemId, Result, now, slug};
use agentsuite_perms::approvals::{self, Filed, Request};
use agentsuite_perms::{NewCredential, Principal, credentials};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::docs::Req;
use crate::human::{cursor, keyset, limit};
use crate::util::{self, Who};
use crate::{Brain, Ctx, forget};

/// Query of `GET /api/approvals`.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalList {
    /// pending, approved, denied or expired.
    pub status: Option<String>,
    /// 1-100, default 50.
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}

impl Brain {
    /// The principal behind an agent token or API key, or `None` when the secret is unknown,
    /// revoked or expired (callers answer all three alike). The daemon recognizes
    /// `daemon.token` (the owner) itself. Writes `last_used_at` at most once a minute.
    pub fn authenticate(&self, secret: &str) -> Result<Option<Principal>> {
        let Some((p, due)) = self.0.store.read(|c| credentials::authenticate(c, secret))? else { return Ok(None) };
        if let (true, Principal::Credential { id, .. }) = (due, &p)
            && let Err(e) = self.0.store.write(|tx| credentials::touch(tx, *id))
        {
            // Bookkeeping only: it must never refuse a valid credential.
            tracing::warn!("credential {id}: last_used_at not written: {e}");
        }
        Ok(Some(p))
    }

    /// `{"credentials":[…]}` (see `agentsuite_perms::credentials::list`); never a secret.
    pub fn credentials(&self) -> Result<Value> {
        self.0.store.read(credentials::list)
    }

    /// Creates an agent token or API key: its row plus `secret`, shown this once.
    pub fn human_create_credential(&self, n: NewCredential) -> Result<Value> {
        let args = serde_json::to_value(&n).unwrap_or_default();
        self.human("api.credential.create", args, |_| self.write(|tx| credentials::create(tx, &n)))
    }

    /// Revokes credential `id` (`"3"`); requests with it are refused from now on.
    pub fn human_revoke_credential(&self, id: &str) -> Result<Value> {
        self.human("api.credential.revoke", json!({"id": id}), |_| self.write(|tx| credentials::revoke(tx, id)))
    }

    /// `{"approvals":[{id, kind, agent, session, subject, reason, details, status, created_at,
    /// expires_at, decided_at, decided_by}], "next_cursor"}`, newest first. `details` of a delete:
    /// `{ids, reason}`.
    pub fn approvals(&self, q: ApprovalList) -> Result<Value> {
        let limit = limit(q.limit, 50, 100);
        let before = cursor(q.cursor.as_deref(), 'b')?;
        let rows = self.0.store.read(|c| approvals::list(c, q.status.as_deref(), before, limit + 1))?;
        Ok(keyset("approvals", rows, limit, 'a'))
    }

    /// The human approves or denies pending approval `id` (`a7`): `{id, status, kind, agent,
    /// subject}`. Approving a scope grants it to the agent; approving a delete forgets its items
    /// as the human and adds `results` (`[{id, result}]`).
    pub fn human_decide_approval(&self, id: &str, approve: bool) -> Result<Value> {
        let Ok(ItemId::Approval(n)) = id.parse::<ItemId>() else {
            return Err(Error::invalid(format!("'{id}' is not an approval id")).fix("pass an approval id like a7 from GET /api/approvals"));
        };
        let (op, verb) = if approve { ("api.approval.approve", "approved") } else { ("api.approval.deny", "denied") };
        self.human(op, json!({"id": id}), |who| {
            self.write(|tx| {
                let d = approvals::decide(tx, n, approve)?;
                let mut out = json!({"id": format!("a{n}"), "status": verb, "kind": d.kind, "agent": d.agent, "subject": d.subject});
                if approve && d.kind == approvals::DELETE {
                    let reason = format!("{} (approved a{n}, asked by {})", d.reason.as_deref().unwrap_or("bulk forget"), d.agent);
                    let ids = d.details.as_ref().and_then(|v| v["ids"].as_array()).cloned().unwrap_or_default();
                    let mut results = Vec::new();
                    for item in ids.iter().filter_map(|i| i.as_str()?.parse::<ItemId>().ok()) {
                        let it = forget::load(tx, item)?;
                        let result = match (it.found, it.deleted) {
                            (false, _) => "not found",
                            (true, true) => "already forgotten",
                            (true, false) => {
                                forget::set_deleted(tx, &it, Some(&now()), who, &reason)?;
                                "forgotten"
                            }
                        };
                        results.push(json!({"id": item.to_string(), "result": result}));
                    }
                    out["results"] = results.into();
                }
                let what = if d.kind == approvals::DELETE { format!("forget {}", d.subject) } else { format!("{} {}", d.kind, d.subject) };
                let summary = format!("{verb} a{n}: {what} for {}", d.agent);
                util::event(tx, who, "approval.decided", Some(ItemId::Approval(n)), None, &summary, Some(&json!({"status": verb})))?;
                // News for the next briefings: the asking agent's session may have ended meanwhile.
                tx.execute(
                    "INSERT INTO inbox(kind, summary, data, created_at) VALUES ('approval', ?1, ?2, ?3)",
                    (&summary, json!({"id": format!("a{n}"), "status": verb, "agent": d.agent, "subject": d.subject}).to_string(), now()),
                )
                .map_err(agentsuite_store::db_err)?;
                Ok(out)
            })
        })
    }

    /// Passes when `ctx`'s agent holds `scope`, re-reading its grants first (the human may have
    /// approved a request since). Otherwise files a scope approval and fails naming it. The gate
    /// for fixed scopes (`brain:write`) and per-project ones (`files:<project>`) alike.
    pub(crate) fn require_scope(&self, ctx: &mut Ctx, tool: &str, scope: &str) -> Result<()> {
        if ctx.scopes.iter().any(|s| s == scope) {
            return Ok(());
        }
        let agent = ctx.agent_id.clone().unwrap_or_default();
        ctx.scopes = self.0.store.read(|c| agentsuite_perms::scopes(c, &agent))?;
        if ctx.scopes.iter().any(|s| s == scope) {
            return Ok(());
        }
        let missing = format!("{tool} needs scope {scope}, which agent '{agent}' has not been granted");
        Err(match self.request_approval(ctx, approvals::SCOPE, scope, &format!("{tool} needs it"), None)? {
            Filed::Denied(id) => Error::new(ErrorCode::Forbidden, format!("{missing}; the human denied it (a{id}) in the last 24 h"))
                .fix("carry on without it; do not ask again today"),
            f => {
                let id = f.id();
                // Without brain:read, brain_get is refused too: no status check to offer.
                let status = if scope == "brain:read" { String::new() } else { format!(r#"; brain_get({{"id":"a{id}"}}) shows its status"#) };
                Error::new(ErrorCode::Forbidden, format!("{missing}. Approval a{id} waits for the human: ask them to approve it ({})", how_to_approve(id)))
                    .fix(format!("retry this call once a{id} is approved{status}"))
            }
        })
    }

    /// Files an approval request for `ctx`'s agent, recording `approval.requested` when it is new.
    /// An agent with `PENDING_MAX` requests waiting is refused instead, so a loop over made-up
    /// subjects cannot bury the human's queue.
    pub(crate) fn request_approval(&self, ctx: &Ctx, kind: &str, subject: &str, reason: &str, details: Option<&Value>) -> Result<Filed> {
        let who = Who::of(ctx);
        self.write(|tx| {
            let waiting: i64 = tx
                .query_row(
                    "SELECT count(*) FROM approvals WHERE agent_id = ?1 AND status = 'pending' AND expires_at > ?2 AND NOT (kind = ?3 AND subject = ?4)",
                    (&who.agent, now(), kind, subject),
                    |r| r.get(0),
                )
                .map_err(agentsuite_store::db_err)?;
            if waiting >= PENDING_MAX {
                return Err(Error::new(
                    ErrorCode::Forbidden,
                    format!("no approval filed for {kind} {subject}: agent '{}' already has {waiting} requests waiting for the human", who.agent),
                )
                .fix("carry on without it until the human decides those (unanswered ones expire after 24 h)"));
            }
            let r = Request { kind, agent: &who.agent, session: who.session, subject, reason, details };
            let filed = approvals::file(tx, &r)?;
            if let Filed::New(id) = filed {
                let what = if kind == approvals::DELETE { format!("to forget {subject}") } else { format!("for {kind} {subject}") };
                util::event(tx, &who, "approval.requested", Some(ItemId::Approval(id)), ctx.project_id, &format!("asks {what}: {reason}"), None)?;
            }
            Ok(filed)
        })
    }
}

/// Most approval requests one agent may have waiting at once.
const PENDING_MAX: i64 = 10;

/// Where the human decides approval `id` today (the app's Approvals view comes in Phase 3).
pub(crate) fn how_to_approve(id: i64) -> String {
    format!("README, Approvals: POST /api/approvals/a{id}/approve with daemon.token; it expires in 24 h")
}

/// A credential bound to an agent (agent token, API key) acts only as that agent: `session_start`
/// must name it, and a session another principal opened on the same connection is refused.
pub(crate) fn check_bound(ctx: &Ctx, req: &Req) -> Result<()> {
    match req {
        Req::SessionStart(r) => check_agent(ctx, Some(&slug(&r.agent_name))),
        _ => check_agent(ctx, ctx.agent_id.as_deref()),
    }
}

/// Fails when `ctx` is bound to an agent other than `asked`.
pub(crate) fn check_agent(ctx: &Ctx, asked: Option<&str>) -> Result<()> {
    let (Some(bound), Some(asked)) = (ctx.bound.as_deref(), asked) else { return Ok(()) };
    if asked == bound {
        return Ok(());
    }
    Err(Error::new(ErrorCode::Forbidden, format!("this credential acts only as agent '{bound}', not '{asked}'"))
        .fix(format!(r#"session_start({{"agent_name":"{bound}","model":"<your model id>"}})"#)))
}
