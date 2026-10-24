//! `webhooks`: the brain's events as signed HTTP POSTs, registered per API key over
//! `/v1/webhooks` (the owner's own programs may register them too; agent tokens may not). The
//! hooks and their delivery queue live here; the daemon's dispatcher (crate
//! `agentsuite-webhooks`) sends them, signed with the hook's secret and retried with backoff.
//! MCP clients do not list this tool: they cannot receive callbacks.

use std::net::{IpAddr, SocketAddr};

use agentsuite_core::{Error, ErrorCode, Result, fmt_ts, now, paths};
use agentsuite_store::{db_err, rusqlite};
use rusqlite::{Connection, OptionalExtension, params};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::human::{cursor, keyset, limit};
use crate::live::LiveEvent;
use crate::util::{Who, resolve_entity};
use crate::{Brain, Ctx, Reply};

pub(crate) const EXAMPLE: &str = r#"webhooks({"action":"create","url":"https://example.com/agentsuite","events":["task.created"]})"#;
const LIST: &str = r#"webhooks({"action":"list"})"#;
/// Hooks one agent (one API key) may have.
const MAX_HOOKS: i64 = 20;
const MAX_URL: usize = 2000;
/// Finished deliveries are kept this many days, and at most this many per hook.
const KEEP_DAYS: i64 = 7;
const KEEP_PER_HOOK: i64 = 200;
/// How long a claimed delivery is not due again (longer than any try takes).
const LEASE_SECS: i64 = 60;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Webhooks {
    /// create, list, delete or deliveries.
    pub action: Action,
    /// create: where events are POSTed. https, or http to localhost or a private-network IP.
    pub url: Option<String>,
    /// create (required): event types to send, e.g. ["task.created"]; ["*"] sends every type.
    pub events: Option<Vec<String>>,
    /// create: only events filed under this project (id or name).
    pub project: Option<String>,
    /// delete, deliveries: the hook, e.g. w3.
    pub id: Option<String>,
    /// list, deliveries: page size, default 20, max 100.
    pub limit: Option<u32>,
    /// list, deliveries: next_cursor of the previous page.
    pub cursor: Option<String>,
}

#[derive(Deserialize, JsonSchema, Clone, Copy, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Action {
    Create,
    List,
    Delete,
    Deliveries,
}

/// Body of `POST /api/webhooks`: the human registers a hook for an API key.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewWebhook {
    /// The key's agent, `key-<name>`.
    pub key: String,
    pub url: String,
    /// Event types; `["*"]` for every type.
    pub events: Vec<String>,
    /// Only events filed under this project (id or name).
    pub project: Option<String>,
}

/// One delivery the dispatcher should send now: the exact body and what signs it.
#[derive(Debug, Clone)]
pub struct Delivery {
    pub id: i64,
    /// `w3`.
    pub hook: String,
    pub url: String,
    pub secret: String,
    pub event_type: String,
    pub payload: String,
    /// Tries made before this one.
    pub attempts: i64,
}

/// What became of one try.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// A 2xx answer.
    Delivered { status: u16 },
    /// Failed; try again at `at` (RFC 3339).
    Retry { status: Option<u16>, error: String, at: String },
    /// Failed for good (out of tries, or never deliverable).
    Failed { status: Option<u16>, error: String },
}

pub(crate) fn run(b: &Brain, ctx: &Ctx, r: Webhooks) -> Result<(Reply, String)> {
    let mine = ctx.bound.as_ref().map(|_| ctx.agent_id.clone().unwrap_or_default());
    match r.action {
        Action::Create => create(b, ctx, r),
        Action::List => {
            let v = b.0.store.read(|c| list(c, mine.as_deref(), r.limit, r.cursor.as_deref()))?;
            let n = v["webhooks"].as_array().map_or(0, Vec::len);
            Ok((Reply::Json(v), format!("listed {n} webhook(s)")))
        }
        Action::Delete => {
            let id = hook_id(r.id.as_deref(), "delete")?;
            let v = b.0.store.write(|tx| delete(tx, id, mine.as_deref()))?;
            Ok((Reply::Json(v), format!("webhook w{id} deleted")))
        }
        Action::Deliveries => {
            let id = hook_id(r.id.as_deref(), "deliveries")?;
            let v = b.0.store.read(|c| deliveries(c, id, mine.as_deref(), r.limit, r.cursor.as_deref()))?;
            Ok((Reply::Json(v), format!("deliveries of webhook w{id}")))
        }
    }
}

/// `w3` as 3, or a teaching error for `action`.
fn hook_id(id: Option<&str>, action: &str) -> Result<i64> {
    let fix = || format!(r#"webhooks({{"action":"{action}","id":"w3"}}) with an id from {LIST}"#);
    let id = id.ok_or_else(|| Error::invalid(format!("{action} needs the hook's id")).fix(fix()))?;
    id.trim().strip_prefix('w').and_then(|n| n.parse().ok()).ok_or_else(|| Error::invalid(format!("'{id}' is not a webhook id (they look like w3)")).fix(fix()))
}

fn create(b: &Brain, ctx: &Ctx, r: Webhooks) -> Result<(Reply, String)> {
    let agent = ctx.agent_id.clone().unwrap_or_default();
    let raw = r.url.as_deref().map(str::trim).unwrap_or_default();
    if raw.is_empty() {
        return Err(Error::invalid("create needs `url`: where the events are POSTed").fix(EXAMPLE));
    }
    let daemon = std::fs::read_to_string(paths::daemon_addr(&b.0.home)).ok().and_then(|a| a.trim().parse().ok());
    let url = check_url(raw, daemon)?;
    let events = event_filter(r.events.unwrap_or_default())?;
    let mut random = [0u8; 32];
    rand::fill(&mut random);
    let secret = format!("whsec_{}", hex(&random));
    let who = Who::of(ctx);
    let (id, project) = b.0.store.write(|tx| {
        if ctx.bound.is_some() && !api_key_agent(tx, &agent)? {
            return Err(Error::new(ErrorCode::Forbidden, format!("webhooks are registered per API key, and {agent} is not one"))
                .fix("ask the human for an API key with brain:read (AgentSuite app, Settings > Agents & keys), then POST /v1/webhooks with it"));
        }
        let project = r.project.as_deref().map(|p| resolve_entity(tx, p)).transpose()?;
        let n: i64 = tx.query_row("SELECT count(*) FROM webhooks WHERE agent_id = ?1", [&agent], |r| r.get(0)).map_err(db_err)?;
        if n >= MAX_HOOKS {
            return Err(Error::new(ErrorCode::Conflict, format!("{agent} already has {MAX_HOOKS} webhooks, the most one key may have"))
                .fix(format!(r#"{LIST}, then webhooks({{"action":"delete","id":"w3"}}) one you no longer need"#)));
        }
        tx.execute(
            "INSERT INTO webhooks(agent_id, session_id, url, events, project_id, secret, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![who.agent, who.session, url.as_str(), Value::from(events.clone()).to_string(), project.as_ref().map(|p| p.0), secret, now()],
        )
        .map_err(db_err)?;
        Ok((tx.last_insert_rowid(), project))
    })?;
    let host = url.host_str().unwrap_or_default().to_string();
    let reply = json!({
        "id": format!("w{id}"),
        "action": "created",
        "url": url.as_str(),
        "events": events,
        "project": project.map(|p| format!("e{}", p.0)),
        "secret": secret,
        "note": "secret shown once: store it now. Each POST carries X-AgentSuite-Signature: sha256=<hex HMAC-SHA256 of the raw body, keyed with the secret>; check it before trusting the body.",
    });
    Ok((Reply::Json(reply), format!("webhook w{id} created: {} -> {host}", events.join(","))))
}

/// The event types a hook may ask for: the timeline's types the API streams (as `GET /v1/events`).
fn types() -> Vec<&'static str> {
    let mut all: Vec<&str> = crate::EVENT_TYPES.iter().copied().filter(|t| !matches!(*t, "tool.called" | "note")).collect();
    if !all.contains(&"plugin.loaded") {
        all.push("plugin.loaded");
    }
    all
}

/// `events` checked and deduplicated; `["*"]` stays as is (every type).
fn event_filter(events: Vec<String>) -> Result<Vec<String>> {
    let all = types();
    let mut out: Vec<String> = Vec::new();
    for e in events.iter().map(|e| e.trim()) {
        if e != "*" && !all.contains(&e) {
            return Err(Error::invalid(format!("unknown event type '{e}'. Types: {}, or * for all", all.join(", "))).fix(EXAMPLE));
        }
        if !out.iter().any(|o| o == e) {
            out.push(e.to_string());
        }
    }
    if out.is_empty() {
        return Err(Error::invalid("create needs `events`: the event types to send, or [\"*\"] for every type").fix(EXAMPLE));
    }
    Ok(out)
}

/// Whether `agent` is an API key's agent (a live `api_key` credential acts as it).
fn api_key_agent(c: &Connection, agent: &str) -> Result<bool> {
    c.query_row("SELECT EXISTS(SELECT 1 FROM credentials WHERE agent_id = ?1 AND kind = 'api_key' AND revoked_at IS NULL)", [agent], |r| r.get(0))
        .map_err(db_err)
}

/// Whether events may go to `agent`'s hooks now: it holds brain:read (what `GET /v1/events`
/// needs), and when credentials act as it, one of them is still live (not revoked or expired).
fn may_receive(c: &Connection, agent: &str) -> Result<bool> {
    c.prepare_cached(
        "SELECT EXISTS(SELECT 1 FROM permissions WHERE agent_id = ?1 AND scope = 'brain:read')
            AND (NOT EXISTS(SELECT 1 FROM credentials WHERE agent_id = ?1)
                 OR EXISTS(SELECT 1 FROM credentials WHERE agent_id = ?1 AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at > ?2)))",
    )
    .and_then(|mut st| st.query_row(params![agent, now()], |r| r.get(0)))
    .map_err(db_err)
}

/// `url` as a hook may use it: http(s), no user info, https unless the host is this computer or
/// on a private network (plain HTTP would carry the brain's events across the internet in the
/// clear), and never the daemon itself (`daemon`: its listening address, when known).
pub fn check_url(raw: &str, daemon: Option<SocketAddr>) -> Result<url::Url> {
    let bad = |why: String| Error::invalid(format!("webhook url '{}': {why}", agentsuite_core::truncate(raw, 200))).fix(EXAMPLE);
    if raw.len() > MAX_URL {
        return Err(bad(format!("longer than {MAX_URL} chars")));
    }
    let url = url::Url::parse(raw).map_err(|e| bad(e.to_string()))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(bad("only http and https URLs can receive webhooks".into()));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(bad(
            "user:password@ in a URL is stored and listed in the clear; put the secret in the path, or check X-AgentSuite-Signature instead".into()
        ));
    }
    let port = url.port_or_known_default().unwrap_or(80);
    let ip = match url.host() {
        Some(url::Host::Ipv4(a)) => Some(IpAddr::V4(a)),
        Some(url::Host::Ipv6(a)) => Some(IpAddr::V6(a)),
        Some(url::Host::Domain(d)) if d.eq_ignore_ascii_case("localhost") || d.to_ascii_lowercase().ends_with(".localhost") => {
            Some(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST))
        }
        Some(url::Host::Domain(_)) => None,
        None => return Err(bad("no host".into())),
    };
    if url.scheme() == "http" && !ip.is_some_and(local) {
        return Err(bad("plain http is only for this computer or a private network; use https://".into()));
    }
    if let (Some(ip), Some(d)) = (ip, daemon)
        && is_daemon(ip, port, d)
    {
        return Err(bad(format!("that is AgentSuite's own daemon ({d}); webhooks go to other programs")));
    }
    Ok(url)
}

/// Whether `ip:port` reaches the daemon listening on `daemon`: same port on a loopback or
/// unspecified address, its own address, or (when it listens on every interface) any address
/// on a private network.
// ponytail: a public address of this computer with the daemon on 0.0.0.0 is not recognised;
// enumerate the interfaces if remote mode binds that way.
pub fn is_daemon(ip: IpAddr, port: u16, daemon: SocketAddr) -> bool {
    port == daemon.port() && (ip.is_loopback() || ip.is_unspecified() || ip == daemon.ip() || (daemon.ip().is_unspecified() && local(ip)))
}

/// Loopback, private-network or link-local.
fn local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => a.is_loopback() || a.is_private() || a.is_link_local(),
        IpAddr::V6(a) => a.is_loopback() || (a.segments()[0] & 0xfe00) == 0xfc00 || (a.segments()[0] & 0xffc0) == 0xfe80,
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// `text` with every webhook secret cut to its marker, for the live feed (the reply that
/// created a hook is the only place a secret appears).
pub(crate) fn scrub(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains("whsec_") {
        return text.into();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find("whsec_") {
        out += &rest[..i + 6];
        rest = rest[i + 6..].trim_start_matches(|c: char| c.is_ascii_hexdigit());
        out += "…";
    }
    out += rest;
    out.into()
}

/// Hooks newest first (`agent`: only that agent's; `None`: all, for the owner) with their
/// delivery counts and last try.
fn list(c: &Connection, agent: Option<&str>, lim: Option<u32>, cur: Option<&str>) -> Result<Value> {
    let lim = limit(lim, 20, 100);
    let before = cursor(cur, 'b')?;
    let mut st = c
        .prepare_cached(
            "SELECT w.id, w.url, w.events, w.project_id, w.agent_id, w.created_at,
                    (SELECT count(*) FROM webhook_deliveries WHERE hook_id = w.id AND state = 'pending'),
                    (SELECT count(*) FROM webhook_deliveries WHERE hook_id = w.id AND state = 'delivered'),
                    (SELECT count(*) FROM webhook_deliveries WHERE hook_id = w.id AND state = 'failed'),
                    d.state, d.last_status, d.last_error, d.last_attempt_at
             FROM webhooks w
             LEFT JOIN webhook_deliveries d ON d.id = (SELECT id FROM webhook_deliveries WHERE hook_id = w.id AND attempts > 0 ORDER BY last_attempt_at DESC, id DESC LIMIT 1)
             WHERE (?1 IS NULL OR w.agent_id = ?1) AND (?2 IS NULL OR w.id < ?2)
             ORDER BY w.id DESC LIMIT ?3",
        )
        .map_err(db_err)?;
    let rows = st
        .query_map(params![agent, before, lim + 1], |r| {
            let events: String = r.get(2)?;
            let last = match r.get::<_, Option<String>>(9)? {
                Some(state) => json!({"state": state, "status": r.get::<_, Option<i64>>(10)?, "error": r.get::<_, Option<String>>(11)?, "at": r.get::<_, Option<String>>(12)?}),
                None => Value::Null,
            };
            Ok(json!({
                "id": format!("w{}", r.get::<_, i64>(0)?),
                "url": r.get::<_, String>(1)?,
                "events": serde_json::from_str::<Value>(&events).unwrap_or_default(),
                "project": r.get::<_, Option<i64>>(3)?.map(|p| format!("e{p}")),
                "agent": r.get::<_, String>(4)?,
                "created_at": r.get::<_, String>(5)?,
                "pending": r.get::<_, i64>(6)?,
                "delivered": r.get::<_, i64>(7)?,
                "failed": r.get::<_, i64>(8)?,
                "last": last,
            }))
        })
        .map_err(db_err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(db_err)?;
    Ok(keyset("webhooks", rows, lim, 'w'))
}

/// The NotFound for a hook that is not there (or not `agent`'s: the same answer, so a key
/// learns nothing about other keys' hooks).
fn missing(id: i64) -> Error {
    Error::not_found(format!("no webhook w{id} of yours")).fix(LIST)
}

fn owned(c: &Connection, id: i64, agent: Option<&str>) -> Result<()> {
    let found: Option<String> = c.query_row("SELECT agent_id FROM webhooks WHERE id = ?1", [id], |r| r.get(0)).optional().map_err(db_err)?;
    match found {
        Some(a) if agent.is_none_or(|me| me == a) => Ok(()),
        _ => Err(missing(id)),
    }
}

fn delete(c: &Connection, id: i64, agent: Option<&str>) -> Result<Value> {
    owned(c, id, agent)?;
    let dropped: i64 = c.query_row("SELECT count(*) FROM webhook_deliveries WHERE hook_id = ?1 AND state = 'pending'", [id], |r| r.get(0)).map_err(db_err)?;
    c.execute("DELETE FROM webhook_deliveries WHERE hook_id = ?1", [id]).map_err(db_err)?;
    c.execute("DELETE FROM webhooks WHERE id = ?1", [id]).map_err(db_err)?;
    Ok(json!({"id": format!("w{id}"), "action": "deleted", "pending_dropped": dropped}))
}

/// A hook's deliveries, newest first.
fn deliveries(c: &Connection, id: i64, agent: Option<&str>, lim: Option<u32>, cur: Option<&str>) -> Result<Value> {
    owned(c, id, agent)?;
    let lim = limit(lim, 20, 100);
    let before = cursor(cur, 'b')?;
    let mut st = c
        .prepare_cached(
            "SELECT id, event_id, event_type, state, attempts, last_status, last_error, created_at, last_attempt_at, next_at, delivered_at
             FROM webhook_deliveries WHERE hook_id = ?1 AND (?2 IS NULL OR id < ?2) ORDER BY id DESC LIMIT ?3",
        )
        .map_err(db_err)?;
    let rows = st
        .query_map(params![id, before, lim + 1], |r| {
            let state: String = r.get(3)?;
            Ok(json!({
                "id": format!("d{}", r.get::<_, i64>(0)?),
                "event": r.get::<_, String>(1)?,
                "type": r.get::<_, String>(2)?,
                "state": state,
                "attempts": r.get::<_, i64>(4)?,
                "status": r.get::<_, Option<i64>>(5)?,
                "error": r.get::<_, Option<String>>(6)?,
                "created_at": r.get::<_, String>(7)?,
                "last_attempt_at": r.get::<_, Option<String>>(8)?,
                "next_attempt_at": if state == "pending" { r.get::<_, Option<String>>(9)? } else { None },
                "delivered_at": r.get::<_, Option<String>>(10)?,
            }))
        })
        .map_err(db_err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(db_err)?;
    let mut page = keyset("deliveries", rows, lim, 'd');
    page["hook"] = format!("w{id}").into();
    Ok(page)
}

/// Writes one try's outcome on delivery `id`.
fn record(c: &Connection, id: i64, o: &Outcome) -> Result<()> {
    let ts = now();
    let (state, status, error, next, delivered) = match o {
        Outcome::Delivered { status } => ("delivered", Some(*status), None, None, Some(ts.as_str())),
        Outcome::Retry { status, error, at } => ("pending", *status, Some(error.as_str()), Some(at.as_str()), None),
        Outcome::Failed { status, error } => ("failed", *status, Some(error.as_str()), None, None),
    };
    c.prepare_cached(
        "UPDATE webhook_deliveries SET state = ?2, attempts = attempts + 1, last_status = ?3, last_error = ?4, next_at = ?5,
                last_attempt_at = ?6, delivered_at = ?7 WHERE id = ?1",
    )
    .and_then(|mut st| st.execute(params![id, state, status, error.map(|e| agentsuite_core::truncate(e, 300)), next, ts, delivered]))
    .map(drop)
    .map_err(db_err)
}

impl Brain {
    /// Queues `ev` (a timeline `event`; other live events are ignored) for every hook that asked
    /// for its type and project and whose agent may still receive events. Returns how many
    /// deliveries were queued.
    pub fn webhook_enqueue(&self, ev: &LiveEvent) -> Result<usize> {
        let LiveEvent::Event { ts, id, event, agent, session, item, entity, summary } = ev else { return Ok(0) };
        let hooks: Vec<i64> = self.0.store.read(|c| {
            let mut st = c.prepare_cached("SELECT id, agent_id, events, project_id FROM webhooks ORDER BY id").map_err(db_err)?;
            let all = st
                .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, Option<i64>>(3)?)))
                .map_err(db_err)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(db_err)?;
            let mut out = Vec::new();
            for (hook, owner, events, project) in all {
                let types: Vec<String> = serde_json::from_str(&events).unwrap_or_default();
                let wanted = types.iter().any(|t| t == "*" || t == event);
                let here = project.is_none_or(|p| entity.as_deref() == Some(format!("e{p}").as_str()));
                if wanted && here && may_receive(c, &owner)? {
                    out.push(hook);
                }
            }
            Ok(out)
        })?;
        if hooks.is_empty() {
            return Ok(0);
        }
        self.0.store.write(|tx| {
            let ts_now = now();
            for &hook in &hooks {
                let body = json!({"id": id, "ts": ts, "type": event, "agent": agent, "session": session, "item": item, "entity": entity, "summary": summary, "hook": format!("w{hook}")});
                tx.prepare_cached(
                    "INSERT INTO webhook_deliveries(hook_id, event_id, event_type, payload, next_at, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
                )
                .and_then(|mut st| st.execute(params![hook, id, event, body.to_string(), ts_now]))
                .map_err(db_err)?;
            }
            Ok(hooks.len())
        })
    }

    /// Claims up to `max` deliveries due now, oldest first: each is leased for a minute (not
    /// due again meanwhile, so it is sent once even while others are claimed; a daemon that
    /// dies mid-send retries it after the minute), and [`Brain::webhook_record`] ends the lease.
    /// One whose hook's agent may no longer receive events (its key revoked, brain:read taken
    /// away) fails here, untried.
    pub fn webhook_due(&self, max: usize) -> Result<Vec<Delivery>> {
        let ts = now();
        let lease = fmt_ts(chrono::Utc::now() + chrono::Duration::seconds(LEASE_SECS));
        self.0.store.write(|tx| {
            let rows = {
                let mut st = tx
                    .prepare_cached(
                        "SELECT d.id, d.hook_id, w.url, w.secret, d.event_type, d.payload, d.attempts, w.agent_id
                         FROM webhook_deliveries d JOIN webhooks w ON w.id = d.hook_id
                         WHERE d.state = 'pending' AND d.next_at <= ?1 ORDER BY d.next_at, d.id LIMIT ?2",
                    )
                    .map_err(db_err)?;
                st.query_map(params![ts, max as i64], |r| {
                    let d = Delivery {
                        id: r.get(0)?,
                        hook: format!("w{}", r.get::<_, i64>(1)?),
                        url: r.get(2)?,
                        secret: r.get(3)?,
                        event_type: r.get(4)?,
                        payload: r.get(5)?,
                        attempts: r.get(6)?,
                    };
                    Ok((d, r.get::<_, String>(7)?))
                })
                .map_err(db_err)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(db_err)?
            };
            let mut due = Vec::new();
            for (d, agent) in rows {
                if may_receive(tx, &agent)? {
                    tx.execute("UPDATE webhook_deliveries SET next_at = ?2 WHERE id = ?1", params![d.id, lease]).map_err(db_err)?;
                    due.push(d);
                } else {
                    let error = format!("not sent: {agent} may no longer receive events (its key was revoked or expired, or brain:read was taken away)");
                    record(tx, d.id, &Outcome::Failed { status: None, error })?;
                }
            }
            Ok(due)
        })
    }

    /// Records the try of delivery `id` (and ends its lease).
    pub fn webhook_record(&self, id: i64, o: &Outcome) -> Result<()> {
        self.0.store.write(|tx| record(tx, id, o))
    }

    /// When the next pending delivery is due (RFC 3339), if any.
    pub fn webhook_next_due(&self) -> Result<Option<String>> {
        self.0.store.read(|c| c.query_row("SELECT min(next_at) FROM webhook_deliveries WHERE state = 'pending'", [], |r| r.get(0)).map_err(db_err))
    }

    /// Deletes finished deliveries older than 7 days, and all but the newest 200 of each hook.
    pub fn webhook_prune(&self) -> Result<usize> {
        let cutoff = fmt_ts(chrono::Utc::now() - chrono::Duration::days(KEEP_DAYS));
        self.0.store.write(|tx| {
            tx.execute(
                "DELETE FROM webhook_deliveries WHERE state != 'pending' AND (created_at < ?1 OR id IN (
                    SELECT id FROM (SELECT id, row_number() OVER (PARTITION BY hook_id ORDER BY id DESC) AS n
                                    FROM webhook_deliveries WHERE state != 'pending') WHERE n > ?2))",
                params![cutoff, KEEP_PER_HOOK],
            )
            .map_err(db_err)
        })
    }

    /// Every hook (`{"webhooks":[{id, url, events, project, agent, created_at, pending,
    /// delivered, failed, last}], "next_cursor"}`), for the app's Settings > Webhooks.
    pub fn webhooks(&self, lim: Option<u32>, cur: Option<&str>) -> Result<Value> {
        self.0.store.read(|c| list(c, None, lim, cur))
    }

    /// Deliveries of hook `id` (`w3`): `{"hook", "deliveries":[{id, event, type, state,
    /// attempts, status, error, created_at, last_attempt_at, next_attempt_at, delivered_at}],
    /// "next_cursor"}`.
    pub fn webhook_deliveries(&self, id: &str, lim: Option<u32>, cur: Option<&str>) -> Result<Value> {
        let id = hook_id(Some(id), "deliveries")?;
        self.0.store.read(|c| deliveries(c, id, None, lim, cur))
    }

    /// The human registers a webhook for API key agent `key` (`key-release-bot`) in the app,
    /// as if that key had: `{id, action, url, events, project, secret, note}`, the only time the
    /// secret is shown. Body `{key, url, events, project?}`.
    pub fn human_create_webhook(&self, w: NewWebhook) -> Result<Value> {
        let args = json!({"key": w.key, "url": w.url, "events": w.events, "project": w.project});
        self.human("api.webhook.create", args, |_| {
            let key = w.key.trim().to_string();
            if !self.0.store.read(|c| api_key_agent(c, &key))? {
                return Err(Error::invalid(format!("'{key}' is not an API key's agent: webhooks belong to API keys"))
                    .fix("pick a key from GET /api/credentials (its agent is key-<name>), or create one: POST /api/credentials {\"kind\":\"api_key\",...}"));
            }
            let ctx = Ctx { agent_id: Some(key), ..Ctx::default() };
            let r = Webhooks { action: Action::Create, url: Some(w.url), events: Some(w.events), project: w.project, id: None, limit: None, cursor: None };
            create(self, &ctx, r).map(|(reply, _)| match reply {
                Reply::Json(v) => v,
                Reply::Text(t) => Value::String(t),
            })
        })
    }

    /// Sends delivery `delivery` (`d17`) of hook `hook` again as soon as the dispatcher wakes:
    /// pending, due now. A failed one gets one more try (and fails for good if that fails too).
    /// `{id, hook, state: "pending", next_attempt_at}`; 409 while it is still pending.
    pub fn human_retry_delivery(&self, hook: &str, delivery: &str) -> Result<Value> {
        self.human("api.webhook.retry", json!({"hook": hook, "delivery": delivery}), |_| {
            let h = hook_id(Some(hook), "deliveries")?;
            let d = delivery.trim().strip_prefix('d').and_then(|n| n.parse::<i64>().ok()).ok_or_else(|| {
                Error::invalid(format!("'{delivery}' is not a delivery id (they look like d17)")).fix(format!("GET /api/webhooks/w{h}/deliveries lists them"))
            })?;
            let ts = now();
            self.0.store.write(|tx| {
                owned(tx, h, None)?;
                let state: Option<String> =
                    tx.query_row("SELECT state FROM webhook_deliveries WHERE id = ?1 AND hook_id = ?2", params![d, h], |r| r.get(0)).optional().map_err(db_err)?;
                match state.as_deref() {
                    None => Err(Error::not_found(format!("no delivery d{d} of webhook w{h}")).fix(format!("GET /api/webhooks/w{h}/deliveries lists them (finished ones are kept 7 days)"))),
                    Some("pending") => Err(Error::new(ErrorCode::Conflict, format!("d{d} is still pending: it is tried again on its own")).fix(format!("wait for its next try, or GET /api/webhooks/w{h}/deliveries to see when"))),
                    Some(_) => {
                        tx.execute("UPDATE webhook_deliveries SET state = 'pending', next_at = ?2, delivered_at = NULL WHERE id = ?1", params![d, ts]).map_err(db_err)?;
                        Ok(json!({"id": format!("d{d}"), "hook": format!("w{h}"), "state": "pending", "next_attempt_at": ts}))
                    }
                }
            })
        })
    }

    /// Deletes hook `id` (`w3`) and its deliveries, as the human.
    pub fn human_delete_webhook(&self, id: &str) -> Result<Value> {
        self.human("api.webhook.delete", json!({"id": id}), |_| {
            let id = hook_id(Some(id), "delete")?;
            self.0.store.write(|tx| delete(tx, id, None))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_are_checked() {
        let daemon: SocketAddr = "127.0.0.1:7878".parse().unwrap();
        for ok in [
            "https://example.com/hook",
            "http://127.0.0.1:9000/hook",
            "http://localhost:8080",
            "http://192.168.1.20/x",
            "http://[::1]:9000/",
            "https://127.0.0.1:7879/",
        ] {
            check_url(ok, Some(daemon)).unwrap_or_else(|e| panic!("{ok}: {e}"));
        }
        for bad in [
            "ftp://example.com/",
            "http://example.com/hook",
            "https://user:pw@example.com/",
            "http://127.0.0.1:7878/v1/memories",
            "http://localhost:7878/",
            "http://[::1]:7878/",
            "http://0.0.0.0:7878/",
            "not a url",
        ] {
            let e = check_url(bad, Some(daemon)).unwrap_err();
            assert!(e.fix.is_some(), "{bad}");
        }
        let all: SocketAddr = "0.0.0.0:7878".parse().unwrap();
        assert!(is_daemon("192.168.1.5".parse().unwrap(), 7878, all));
        assert!(!is_daemon("192.168.1.5".parse().unwrap(), 7878, daemon));
    }

    #[test]
    fn secrets_are_scrubbed() {
        let s = format!(r#"{{"secret":"whsec_{}","id":"w1"}}"#, "ab".repeat(32));
        assert_eq!(scrub(&s), r#"{"secret":"whsec_…","id":"w1"}"#);
        assert_eq!(scrub("nothing here"), "nothing here");
    }

    #[test]
    fn event_filters_are_checked() {
        assert_eq!(event_filter(vec!["task.created".into(), "task.created".into()]).unwrap(), ["task.created"]);
        assert_eq!(event_filter(vec!["*".into()]).unwrap(), ["*"]);
        assert!(event_filter(vec![]).is_err());
        assert!(event_filter(vec!["task.made".into()]).unwrap_err().message.contains("task.created"));
    }
}
