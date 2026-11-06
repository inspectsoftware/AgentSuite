//! The brain's side of `atoma-perms`: credentials for the daemon's auth guard and the
//! owner's `/api`, the scope gate (a missing scope files an approval), agent binding, and the
//! human's approval decisions. Requests and decisions are timeline events
//! (`approval.requested`, `approval.decided`), sent live like every event.

use std::collections::HashMap;

use atoma_core::{Error, ErrorCode, ItemId, Result, now, slug};
use atoma_perms::approvals::{self, Filed, Request};
use atoma_perms::{NewCredential, Principal, credentials};
use atoma_store::rusqlite::{self, Connection, OptionalExtension, Row};
use atoma_store::db_err;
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

    /// `{"credentials":[…]}` (see `atoma_perms::credentials::list`); never a secret.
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
    /// expires_at, decided_at, decided_by, preview}], "next_cursor"}`, newest first. `details` of
    /// a delete: `{ids, reason}`. `preview` of a delete: `{items: [{id, kind, title, found,
    /// forgotten}]}` (what each item is now); of a scope: `{grants, agent_scopes}` (what it
    /// allows, what the agent holds now); null for other kinds.
    pub fn approvals(&self, q: ApprovalList) -> Result<Value> {
        let limit = limit(q.limit, 50, 100);
        let before = cursor(q.cursor.as_deref(), 'b')?;
        let rows = self.0.store.read(|c| {
            let mut rows = approvals::list(c, q.status.as_deref(), before, limit + 1)?;
            for a in &mut rows {
                a["preview"] = preview(c, a)?;
            }
            Ok(rows)
        })?;
        Ok(keyset("approvals", rows, limit, 'a'))
    }

    /// The human approves or denies pending approval `id` (`a7`): `{id, status, kind, agent,
    /// subject, note}`. Approving a scope grants it to the agent; approving a delete forgets its
    /// items as the human and adds `results` (`[{id, result}]`). `note` (optional, at most 500
    /// chars) is kept on the approval and told to the asking agent through its inbox.
    pub fn human_decide_approval(&self, id: &str, approve: bool, note: Option<&str>) -> Result<Value> {
        let Ok(ItemId::Approval(n)) = id.parse::<ItemId>() else {
            return Err(Error::invalid(format!("'{id}' is not an approval id")).fix("pass an approval id like a7 from GET /api/approvals"));
        };
        let note = note.map(str::trim).filter(|t| !t.is_empty());
        if note.is_some_and(|t| t.chars().count() > NOTE_MAX) {
            return Err(Error::invalid(format!("the note is longer than {NOTE_MAX} characters")).fix("shorten the note, or decide without one"));
        }
        let (op, verb) = if approve { ("api.approval.approve", "approved") } else { ("api.approval.deny", "denied") };
        let mut out = self.human(op, json!({"id": id, "note": note}), |who| {
            self.write(|tx| {
                let d = approvals::decide(tx, n, approve, note)?;
                let mut out = json!({"id": format!("a{n}"), "status": verb, "kind": d.kind, "agent": d.agent, "subject": d.subject, "note": note});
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
                record_decision(tx, who, &d, verb, note)?;
                Ok(out)
            })
        })?;
        // A plugin approved is loaded now; its state joins the answer.
        if out["kind"] == approvals::PLUGIN
            && let Ok(host) = self.plugin_host()
            && let Some(p) = host.clone().decided(self, &out, approve)
        {
            out["plugin"] = p;
        }
        Ok(out)
    }

    /// Passes when `ctx`'s agent holds `scope`, re-reading its grants first (the human may have
    /// approved a request since). Otherwise files a scope approval and fails naming it. The gate
    /// for fixed scopes (`brain:write`) and per-project ones (`files:<project>`) alike.
    pub(crate) fn require_scope(&self, ctx: &mut Ctx, tool: &str, scope: &str) -> Result<()> {
        if ctx.scopes.iter().any(|s| s == scope) {
            return Ok(());
        }
        let agent = ctx.agent_id.clone().unwrap_or_default();
        ctx.scopes = self.0.store.read(|c| atoma_perms::scopes(c, &agent))?;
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
                .map_err(atoma_store::db_err)?;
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

/// Records the human's decision `d` (`verb`: approved or denied): `approval.decided`, and an
/// inbox item, which tells the asking agent even when its session ended meanwhile.
fn record_decision(c: &Connection, who: &Who, d: &approvals::Decided, verb: &str, note: Option<&str>) -> Result<()> {
    let n = d.id;
    let what = if d.kind == approvals::DELETE { format!("forget {}", d.subject) } else { format!("{} {}", d.kind, d.subject) };
    let mut summary = format!("{verb} a{n}: {what} for {}", d.agent);
    if let Some(t) = note {
        summary.push_str(&format!(" (note: {t})"));
    }
    util::event(c, who, "approval.decided", Some(ItemId::Approval(n)), None, &summary, Some(&json!({"status": verb, "note": note})))?;
    c.execute(
        "INSERT INTO inbox(kind, summary, data, created_at) VALUES ('approval', ?1, ?2, ?3)",
        (&summary, json!({"id": format!("a{n}"), "status": verb, "agent": d.agent, "subject": d.subject, "note": note}).to_string(), now()),
    )
    .map_err(db_err)?;
    Ok(())
}

/// Most approval requests one agent may have waiting at once.
const PENDING_MAX: i64 = 10;
/// Longest note the human may give with a decision, in characters.
const NOTE_MAX: usize = 500;

/// Where the human decides approval `id`.
pub(crate) fn how_to_approve(id: i64) -> String {
    format!("in the Atoma app's Approvals view, or POST /api/approvals/a{id}/approve with daemon.token; it expires in 24 h")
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

/// Body of `POST /api/agents/{id}/scopes`.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScopeChange {
    /// Scopes to grant, e.g. `["files:webapp"]`.
    pub grant: Option<Vec<String>>,
    /// Scopes to take away.
    pub revoke: Option<Vec<String>>,
}

/// One agent's row for the app: see [`Brain::agents`].
fn agent_row(r: &Row, memories: &HashMap<String, i64>) -> rusqlite::Result<Value> {
    let id: String = r.get(0)?;
    let list = |i: usize| -> rusqlite::Result<Value> { Ok(serde_json::from_str(&r.get::<_, String>(i)?).unwrap_or_else(|_| json!([]))) };
    Ok(json!({
        "id": id,
        "name": r.get::<_, String>(1)?,
        "model": r.get::<_, Option<String>>(2)?,
        "models": list(5)?,
        "created_at": r.get::<_, String>(3)?,
        "last_seen_at": r.get::<_, String>(4)?,
        "scopes": list(6)?,
        "sessions_open": r.get::<_, i64>(7)?,
        "sessions_total": r.get::<_, i64>(8)?,
        "credentials": r.get::<_, i64>(9)?,
        "memories": memories.get(&id).copied().unwrap_or(0),
    }))
}

const AGENT_SQL: &str = "SELECT a.id, a.name, a.model, a.created_at, a.last_seen_at,
        (SELECT json_group_array(model) FROM (SELECT DISTINCT model FROM sessions WHERE agent_id = a.id AND model IS NOT NULL ORDER BY model)),
        (SELECT json_group_array(scope) FROM (SELECT scope FROM permissions WHERE agent_id = a.id ORDER BY scope)),
        (SELECT count(*) FROM sessions WHERE agent_id = a.id AND ended_at IS NULL),
        (SELECT count(*) FROM sessions WHERE agent_id = a.id),
        (SELECT count(*) FROM credentials WHERE agent_id = a.id AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at > ?1))
     FROM agents a WHERE ?2 IS NULL OR a.id = ?2 ORDER BY a.last_seen_at DESC";

/// Live memories written per agent (one pass over the memories).
fn memories_by_agent(c: &Connection) -> Result<HashMap<String, i64>> {
    let mut st = c.prepare_cached("SELECT created_by, count(*) FROM memories WHERE deleted_at IS NULL GROUP BY created_by").map_err(db_err)?;
    st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).and_then(|r| r.collect()).map_err(db_err)
}

/// `{"items": [...]}` for a delete approval's ids: what each item is now (`found`, `forgotten`),
/// so the human sees what would go; or, for a scope, what it allows and what the agent holds.
fn preview(c: &Connection, a: &Value) -> Result<Value> {
    match a["kind"].as_str() {
        Some(approvals::DELETE) => {
            let ids = a["details"]["ids"].as_array().cloned().unwrap_or_default();
            let mut items = Vec::new();
            for id in ids.iter().filter_map(Value::as_str) {
                let row: Option<(String, String, bool)> = match id.parse::<ItemId>() {
                    Ok(ItemId::Memory(n)) => c
                        .query_row(
                            "SELECT kind, CASE WHEN source = 'untrusted' THEN '[untrusted] ' ELSE '' END || title, deleted_at IS NOT NULL FROM memories WHERE id = ?1",
                            [n],
                            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                        )
                        .optional(),
                    Ok(ItemId::Entity(n)) => {
                        c.query_row("SELECT kind, name, deleted_at IS NOT NULL FROM entities WHERE id = ?1", [n], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()
                    }
                    Ok(ItemId::Link(n)) => c
                        .query_row("SELECT 'link', src || ' ' || rel || ' ' || dst, deleted_at IS NOT NULL FROM links WHERE id = ?1", [n], |r| {
                            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                        })
                        .optional(),
                    _ => Ok(None),
                }
                .map_err(atoma_store::db_err)?;
                items.push(match row {
                    Some((kind, title, forgotten)) => json!({"id": id, "kind": kind, "title": title, "found": true, "forgotten": forgotten}),
                    None => json!({"id": id, "found": false}),
                });
            }
            Ok(json!({"items": items}))
        }
        Some(approvals::SCOPE) => {
            let subject = a["subject"].as_str().unwrap_or_default();
            let held = atoma_perms::scopes(c, a["agent"].as_str().unwrap_or_default())?;
            Ok(json!({"grants": atoma_perms::describe_scope(subject), "agent_scopes": held}))
        }
        _ => Ok(Value::Null),
    }
}

impl Brain {
    /// `{"agents": [{id, name, model, models, created_at, last_seen_at, scopes, sessions_open,
    /// sessions_total, credentials, memories}], "scopes_available": [..]}`, most recently seen
    /// first. `credentials` counts live tokens and keys (`GET /api/credentials` has them),
    /// `memories` the live memories it wrote; `scopes_available` lists every grantable scope,
    /// with `files:<slug>` for each project and workspace.
    pub fn agents(&self) -> Result<Value> {
        let dirs: Vec<String> = std::fs::read_dir(atoma_core::paths::workspaces(&self.0.home))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| slug(n) == *n)
            .collect();
        self.0.store.read(|c| {
            let mems = memories_by_agent(c)?;
            let mut st = c.prepare_cached(AGENT_SQL).map_err(db_err)?;
            let agents = st
                .query_map(rusqlite::params![now(), None::<String>], |r| agent_row(r, &mems))
                .and_then(|r| r.collect::<rusqlite::Result<Vec<_>>>())
                .map_err(db_err)?;
            let mut st = c.prepare_cached("SELECT name FROM entities WHERE kind = 'project' AND deleted_at IS NULL").map_err(db_err)?;
            let projects: Vec<String> = st.query_map([], |r| r.get(0)).and_then(|r| r.collect()).map_err(db_err)?;
            let mut files: Vec<String> = projects.iter().map(|p| slug(p)).chain(dirs).filter(|s| !s.is_empty()).map(|s| format!("files:{s}")).collect();
            files.sort();
            files.dedup();
            let mut all: Vec<String> = ["brain:read", "brain:write", "env:exec", "env:network", "plugins:create"].map(String::from).to_vec();
            all.extend(atoma_connectors::NAMES.iter().map(|n| format!("connector:{n}")));
            all.extend(files);
            Ok(json!({"agents": agents, "scopes_available": all}))
        })
    }

    /// One agent as in [`Brain::agents`].
    pub fn agent(&self, id: &str) -> Result<Value> {
        let id = slug(id);
        self.0.store.read(|c| {
            let mems = memories_by_agent(c)?;
            let row = c.prepare_cached(AGENT_SQL).and_then(|mut st| st.query_row(rusqlite::params![now(), id], |r| agent_row(r, &mems)).optional());
            row.map_err(db_err)?.ok_or_else(|| unknown_agent(&id))
        })
    }

    /// Grants and revokes scopes of agent `id` as the human: `{agent, scopes}`. Takes effect at
    /// the agent's next call (its connections re-read their scopes); a pending scope request for a
    /// granted scope is approved with it, recorded like any decision (`approval.decided`, the
    /// agent's inbox). Records `scopes.changed`.
    pub fn human_set_scopes(&self, id: &str, ch: ScopeChange) -> Result<Value> {
        let agent = slug(id);
        let args = json!({"agent": agent, "grant": ch.grant, "revoke": ch.revoke});
        self.human("api.agent.scopes", args, |who| {
            let (grant, revoke) = (ch.grant.unwrap_or_default(), ch.revoke.unwrap_or_default());
            if grant.is_empty() && revoke.is_empty() {
                return Err(Error::invalid("nothing to change").fix(r#"send {"grant":["files:webapp"]} or {"revoke":["brain:write"]}"#));
            }
            for s in grant.iter().chain(&revoke) {
                atoma_perms::check_scope(s)?;
            }
            let scopes = self.write(|tx| {
                let known: bool = tx.query_row("SELECT count(*) > 0 FROM agents WHERE id = ?1", [&agent], |r| r.get(0)).map_err(db_err)?;
                if !known || agent == atoma_core::HUMAN {
                    return Err(unknown_agent(&agent));
                }
                let ts = now();
                for s in &grant {
                    tx.execute("INSERT OR IGNORE INTO permissions(agent_id, scope, granted_by, granted_at) VALUES (?1, ?2, ?3, ?4)", (&agent, s, &who.agent, &ts))
                        .map_err(db_err)?;
                    // A request this grant answers is approved with it, and told like any decision.
                    let pending: Vec<i64> = tx
                        .prepare_cached("SELECT id FROM approvals WHERE kind = 'scope' AND agent_id = ?1 AND subject = ?2 AND status = 'pending' AND expires_at > ?3")
                        .and_then(|mut st| st.query_map((&agent, s, &ts), |r| r.get(0))?.collect())
                        .map_err(db_err)?;
                    for n in pending {
                        let d = approvals::decide(tx, n, true, None)?;
                        record_decision(tx, who, &d, "approved", None)?;
                    }
                }
                for s in &revoke {
                    tx.execute("DELETE FROM permissions WHERE agent_id = ?1 AND scope = ?2", (&agent, s)).map_err(db_err)?;
                }
                let mut what = Vec::new();
                if !grant.is_empty() {
                    what.push(format!("granted {}", grant.join(", ")));
                }
                if !revoke.is_empty() {
                    what.push(format!("revoked {}", revoke.join(", ")));
                }
                let data = json!({"agent": agent, "grant": grant, "revoke": revoke});
                util::event(tx, who, "scopes.changed", None, None, &format!("{} for {agent}", what.join("; ")), Some(&data))?;
                atoma_perms::scopes(tx, &agent)
            })?;
            // Every connection re-reads its session and scopes on its next call, so a revoked
            // scope stops working at once rather than within 30 s.
            self.0.session_closes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(json!({"agent": agent, "scopes": scopes}))
        })
    }
}

fn unknown_agent(id: &str) -> Error {
    Error::not_found(format!("no agent '{id}' has connected to this brain")).fix("GET /api/agents lists the agents")
}
