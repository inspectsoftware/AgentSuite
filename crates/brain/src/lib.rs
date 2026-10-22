//! The AgentSuite brain: sessions and the briefing, search, remember, link, forget, get,
//! timeline, embeddings, maintenance and audit. Every tool goes through [`Brain::call`], the one
//! choke point for scope checks, rate limits, provenance, audit and the timeline; adapters (MCP,
//! REST) only turn requests into `call(ctx, tool, args)` and render the [`Reply`]. The human's
//! own edits (desktop app) go through the `human_*` methods: versioned, evented and audited like
//! any write, with no session. [`Brain::subscribe`] streams what happens, live.

mod audit;
mod briefing;
mod docs;
mod embed;
mod forget;
mod get;
mod human;
mod link;
mod live;
mod maintenance;
mod remember;
mod search;
mod session;
mod timeline;
mod util;
mod vindex;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

pub use agentsuite_core::{Error, ErrorCode, Result};
use agentsuite_core::{now, paths, truncate};
use agentsuite_store::rusqlite::{Connection, Transaction};
use agentsuite_store::{Store, db_err, rusqlite};
pub use docs::{INSTRUCTIONS, PromptDoc, ResourceDoc, ToolDoc, prompts, resource_templates, resources, tools};
pub use embed::{HASH_DIMS, entity_embed_text, hash_embed, memory_embed_text};
pub use human::{EntityList, EntityPatch, MemoryList, MemoryPatch, NewMemory, SessionList, TimelineList};
pub use live::LiveEvent;
use serde_json::Value;
use tokio::sync::broadcast;

use crate::docs::Req;

/// Brain settings; the daemon reads them from `config.toml`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Config {
    /// `"bge-small-en-v1.5"` (default), `"hash"` (deterministic, tests/offline) or `"none"`.
    pub embedding_model: String,
    /// Drop the ONNX model after this long unused, to keep idle RAM low.
    pub embed_idle_unload_secs: u64,
    /// Write calls allowed per session per rolling minute.
    pub writes_per_minute: u32,
    /// Items one session may forget; more needs human approval (viewer, Phase 3).
    pub forgets_per_session: u32,
    /// Snapshots in `snapshots/` (daily and pre-import) are deleted after this many days.
    pub snapshot_keep_days: u32,
    /// Soft-deleted rows are purged after this many days.
    pub soft_delete_days: u32,
    /// Open sessions idle longer than this are auto-closed with a digest.
    pub session_idle_minutes: u32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            embedding_model: embed::BGE.into(),
            embed_idle_unload_secs: 600,
            writes_per_minute: 60,
            forgets_per_session: 5,
            snapshot_keep_days: 30,
            soft_delete_days: 30,
            session_idle_minutes: 120,
        }
    }
}

/// What a tool returns: Markdown (briefing, help) or compact JSON.
#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    Text(String),
    Json(Value),
}

impl Reply {
    /// The text a client sees: Markdown as is, JSON without pretty-printing.
    pub fn render(&self) -> String {
        match self {
            Self::Text(s) => s.clone(),
            Self::Json(v) => v.to_string(),
        }
    }
}

/// Per-connection state: who is calling, their session and scopes, and per-session counters.
#[derive(Debug, Default)]
pub struct Ctx {
    client: Option<String>,
    agent_id: Option<String>,
    session_id: Option<i64>,
    project_id: Option<i64>,
    scopes: Vec<String>,
    calls: u32,
    writes: u32,
    nudged: bool,
    forgets: u32,
    write_times: VecDeque<Instant>,
    last_touch: Option<Instant>,
    /// `Inner::session_closes` when the session was last checked.
    closes_seen: u64,
}

impl Ctx {
    /// `client` is the MCP clientInfo (`name/version`), stored on sessions.
    pub fn new(client: Option<String>) -> Self {
        Self { client, ..Self::default() }
    }

    pub fn session_id(&self) -> Option<i64> {
        self.session_id
    }

    pub fn agent_id(&self) -> Option<&str> {
        self.agent_id.as_deref()
    }

    pub fn client(&self) -> Option<&str> {
        self.client.as_deref()
    }

    pub fn scopes(&self) -> &[String] {
        &self.scopes
    }

    /// Project entity the session is focused on (`session_start({"project":..})`).
    pub fn project_id(&self) -> Option<i64> {
        self.project_id
    }

    /// Clears the session and its counters (after `session_end` or when a new one starts).
    fn reset_session(&mut self) {
        *self = Self { client: self.client.take(), agent_id: self.agent_id.take(), ..Self::default() };
    }

    /// Drops the session id when `res` says the session was closed under this context; the
    /// project stays for the restart fix.
    fn forget_closed<T>(&mut self, res: &Result<T>) {
        if res.as_ref().is_err_and(|e| e.code == ErrorCode::NoSession) {
            self.session_id = None;
        }
    }
}

/// The brain service. Cheap to clone; all clones share one store and embedder.
#[derive(Clone)]
pub struct Brain(Arc<Inner>);

struct Inner {
    home: PathBuf,
    cfg: Config,
    store: Store,
    embed: embed::Embedder,
    vindex: vindex::VecIndex,
    audit: audit::Audit,
    /// Set when rows may lack vectors (startup, writes while the model was not ready).
    backfill_due: AtomicBool,
    background: AtomicBool,
    live: broadcast::Sender<LiveEvent>,
    /// Bumped whenever the daemon or the human closes a session, so every context re-checks
    /// its own at once instead of writing to a closed one until the next touch.
    session_closes: AtomicU64,
}

/// The `session_start` call a session-less caller should make. Models copy `fix:` lines as
/// written, so it names the caller's own agent and project when known, placeholders otherwise,
/// never another agent's name.
fn restart_fix(ctx: &Ctx) -> String {
    let name = ctx.agent_id.as_deref().unwrap_or("<your name, e.g. codex>");
    let project = ctx.project_id.map(|p| format!(r#","project":"e{p}""#)).unwrap_or_default();
    format!(r#"session_start({{"agent_name":"{name}","model":"<your model id>"{project}}})"#)
}

/// The `no_session` error for session `sid`, closed under its agent.
fn session_closed(c: &Connection, ctx: &Ctx, sid: i64) -> Error {
    let human = c.query_row("SELECT end_kind = 'human' FROM sessions WHERE id = ?1", [sid], |r| r.get(0)).unwrap_or(false);
    let why = if human {
        format!("the human ended session s{sid} in the AgentSuite app; start a new one only if they ask you to go on")
    } else {
        format!("session s{sid} was closed (idle or superseded); start a new one")
    };
    Error::new(ErrorCode::NoSession, why).fix(restart_fix(ctx))
}

const TOUCH_EVERY: Duration = Duration::from_secs(30);
const NUDGE_AFTER: u32 = 10;
const NUDGE: &str = "No memories saved yet this session: brain_remember({\"text\":\"...\"}) what you learn, and session_end({\"summary\":\"...\",\"next\":[\"...\"]}) before you finish.";

impl Brain {
    /// Opens the brain under `home`: store, migrations, audit log. Fast: never loads the ONNX
    /// model (that happens in [`Brain::start_background`]); `hash` and `none` are ready at once.
    pub fn open(home: &Path, cfg: Config) -> Result<Brain> {
        std::fs::create_dir_all(home)?;
        let store = Store::open(&paths::db(home))?;
        let embed = embed::Embedder::new(&cfg.embedding_model, paths::models(home))?;
        if let Some(dims) = embed.inline_dims() {
            store.ensure_vectors(&cfg.embedding_model, dims)?;
        }
        Ok(Brain(Arc::new(Inner {
            audit: audit::Audit::open(&paths::audit_log(home)),
            home: home.to_path_buf(),
            cfg,
            store,
            embed,
            vindex: Default::default(),
            backfill_due: AtomicBool::new(true),
            background: AtomicBool::new(false),
            live: broadcast::channel(live::CAPACITY).0,
            session_closes: AtomicU64::new(0),
        })))
    }

    /// Live events from now on (see [`LiveEvent`]). A receiver more than 1,024 events behind
    /// loses the oldest (`RecvError::Lagged`); the brain never waits for it.
    pub fn subscribe(&self) -> broadcast::Receiver<LiveEvent> {
        self.0.live.subscribe()
    }

    fn emit(&self, e: LiveEvent) {
        // Err only means nobody is listening.
        let _ = self.0.live.send(e);
    }

    /// [`Store::write`], then the live `event`s of the timeline events it wrote, once committed.
    pub(crate) fn write<T>(&self, f: impl FnOnce(&Transaction) -> Result<T>) -> Result<T> {
        live::take_pending(); // left by a write that went around this method
        let res = self.0.store.write(f);
        let events = live::take_pending();
        if res.is_ok() {
            events.into_iter().for_each(|e| self.emit(e));
        }
        res
    }

    /// The underlying store, for tests and benches.
    #[doc(hidden)]
    pub fn store(&self) -> &Store {
        &self.0.store
    }

    pub fn config(&self) -> &Config {
        &self.0.cfg
    }

    /// Starts background work once: the embedding model warm-up and backfill, and the
    /// maintenance loop (now, then hourly; idle-unload checks every 30 s). Threads hold only a
    /// weak reference and stop when the last `Brain` clone is dropped.
    pub fn start_background(&self) {
        if self.0.background.swap(true, Ordering::SeqCst) {
            return;
        }
        if self.0.embed.needs_load() {
            let weak = Arc::downgrade(&self.0);
            std::thread::Builder::new()
                .name("agentsuite-embed".into())
                .spawn(move || {
                    if let Some(inner) = weak.upgrade() {
                        Brain(inner).load_embedder();
                    }
                })
                .expect("spawn embedder thread");
        }
        let weak = Arc::downgrade(&self.0);
        std::thread::Builder::new()
            .name("agentsuite-maintenance".into())
            .spawn(move || {
                let mut last_run: Option<Instant> = None;
                loop {
                    let Some(inner) = weak.upgrade() else { return };
                    let brain = Brain(inner);
                    if last_run.is_none_or(|t| t.elapsed() >= Duration::from_secs(3600)) {
                        if let Err(e) = brain.run_maintenance() {
                            tracing::warn!("maintenance: {e}");
                        }
                        last_run = Some(Instant::now());
                    }
                    brain.unload_if_idle();
                    drop(brain);
                    std::thread::sleep(TOUCH_EVERY);
                }
            })
            .expect("spawn maintenance thread");
    }

    /// Runs one tool: look up → parse args → session → scope → rate limit → run → timeline
    /// `tool.called` + audit line + live `call` event → maybe a one-time nudge.
    pub fn call(&self, ctx: &mut Ctx, tool: &str, args: Value) -> Result<Reply> {
        let started = Instant::now();
        let tool = tool.replace('.', "_");
        let audit_args = audit::redact(&args);
        let session_before = ctx.session_id;
        let res = self.run(ctx, &tool, args);
        // Sessions and notes have timeline events of their own.
        let quiet = matches!(tool.as_str(), "session_start" | "session_end" | "session_note");
        let (res, summary) = match res {
            Ok((reply, summary)) => {
                if !quiet && ctx.session_id.is_some() {
                    self.record_call(ctx, &tool, &summary, audit_args.get("query"));
                }
                (Ok(self.nudge(ctx, &tool, reply)), summary)
            }
            Err(e) => {
                let code = serde_json::to_value(e.code).unwrap_or_default();
                let summary = format!("{tool} failed: {}", code.as_str().unwrap_or("error"));
                if !quiet && ctx.session_id.is_some() {
                    self.record_call(ctx, &tool, &summary, None);
                }
                (Err(e), summary)
            }
        };
        let text = match &res {
            Ok(r) => r.render(),
            Err(e) => e.to_string(),
        };
        // session_end clears the session; its audit line still names it.
        let session = ctx.session_id.or(session_before);
        let took = started.elapsed();
        if self.0.live.receiver_count() > 0 {
            self.emit(LiveEvent::Call {
                ts: now(),
                agent: ctx.agent_id.clone(),
                session: session.map(|s| format!("s{s}")),
                tool: tool.clone(),
                args: audit_args.clone(),
                ok: res.is_ok(),
                error: res.as_ref().err().map(|e| e.code),
                ms: took.as_millis() as u64,
                bytes: text.len(),
                summary,
                preview: truncate(&text, live::PREVIEW),
            });
        }
        self.0.audit.record(ctx.agent_id.as_deref(), session, &tool, audit_args, res.as_ref().err(), text.len(), took);
        res
    }

    fn run(&self, ctx: &mut Ctx, tool: &str, args: Value) -> Result<(Reply, String)> {
        let req = docs::parse(tool, args)?;
        if let Some(scope) = docs::scope(tool) {
            self.require_session(ctx)?;
            if !ctx.scopes.iter().any(|s| s == scope) {
                return Err(Error::new(
                    ErrorCode::Forbidden,
                    format!("{tool} needs scope {scope}, which agent '{}' has not been granted", ctx.agent_id.as_deref().unwrap_or("?")),
                )
                .fix("ask the human to grant it in the viewer (Settings > Agents)"));
            }
            if scope == "brain:write" {
                self.rate_limit(ctx)?;
            }
        }
        match req {
            Req::SessionStart(r) => session::start(self, ctx, r),
            Req::SessionEnd(r) => session::end(self, ctx, r),
            Req::Search(r) => search::run(self, ctx, r),
            Req::Get(r) => get::run(self, r),
            Req::Remember(r) => remember::run(self, ctx, r),
            Req::Link(r) => link::run(self, ctx, r),
            Req::Forget(r) => forget::run(self, ctx, r),
            Req::Timeline(r) => timeline::run(self, r),
            Req::Note(r) => session::note(self, ctx, r),
            Req::Help(r) => docs::help(r).map(|t| (Reply::Text(t), String::from("suite_help"))),
        }
    }

    /// Fails with a teaching error when the context has no open session. Touches the session's
    /// `last_seen_at` at most every 30 s, and at once after any session was closed, which
    /// notices sessions the daemon or the human closed.
    fn require_session(&self, ctx: &mut Ctx) -> Result<()> {
        let Some(sid) = ctx.session_id else {
            return Err(Error::new(ErrorCode::NoSession, "no session: call session_start first").fix(restart_fix(ctx)));
        };
        // Read before the check: a close after it bumps the count and is caught next call.
        let closes = self.0.session_closes.load(Ordering::SeqCst);
        if closes == ctx.closes_seen && ctx.last_touch.is_some_and(|t| t.elapsed() < TOUCH_EVERY) {
            return Ok(());
        }
        let ts = now();
        let res = self.write(|tx| {
            let open = tx
                .execute("UPDATE sessions SET last_seen_at = ?1 WHERE id = ?2 AND ended_at IS NULL", rusqlite::params![ts, sid])
                .map_err(db_err)?;
            if open == 0 { Err(session_closed(tx, ctx, sid)) } else { Ok(()) }
        });
        ctx.forget_closed(&res);
        res?;
        ctx.last_touch = Some(Instant::now());
        ctx.closes_seen = closes;
        Ok(())
    }

    fn rate_limit(&self, ctx: &mut Ctx) -> Result<()> {
        let window = Duration::from_secs(60);
        while ctx.write_times.front().is_some_and(|t| t.elapsed() >= window) {
            ctx.write_times.pop_front();
        }
        if ctx.write_times.len() >= self.0.cfg.writes_per_minute as usize {
            let wait = window.saturating_sub(ctx.write_times[0].elapsed()).as_secs() + 1;
            return Err(Error::new(
                ErrorCode::RateLimited,
                format!("write limit reached ({} per minute per session)", self.0.cfg.writes_per_minute),
            )
            .fix(format!("retry in {wait}s, and batch related facts into fewer, richer brain_remember calls")));
        }
        ctx.write_times.push_back(Instant::now());
        Ok(())
    }

    /// Records `tool.called`; search queries are kept in `data.q` for session digests.
    fn record_call(&self, ctx: &Ctx, tool: &str, summary: &str, query: Option<&Value>) {
        let who = util::Who::of(ctx);
        let mut data = serde_json::json!({ "tool": tool });
        if let Some(q) = query.filter(|_| tool == "brain_search") {
            data["q"] = q.clone();
        }
        let res = self.write(|tx| util::event(tx, &who, "tool.called", None, ctx.project_id, summary, Some(&data)));
        if let Err(e) = res {
            tracing::warn!("recording tool.called failed: {e}");
        }
    }

    fn nudge(&self, ctx: &mut Ctx, tool: &str, reply: Reply) -> Reply {
        if tool == "session_start" {
            return reply;
        }
        ctx.calls += 1;
        // A note narrates; it saves nothing for the next agent.
        if docs::scope(tool) == Some("brain:write") && tool != "session_note" {
            ctx.writes += 1;
        }
        if ctx.nudged || ctx.writes > 0 || ctx.calls < NUDGE_AFTER || ctx.session_id.is_none() {
            return reply;
        }
        ctx.nudged = true;
        match reply {
            Reply::Json(Value::Object(mut m)) => {
                m.insert("hint".into(), NUDGE.into());
                Reply::Json(Value::Object(m))
            }
            Reply::Text(t) => Reply::Text(format!("{t}\n\n{NUDGE}")),
            other => other,
        }
    }

    /// `{"version","embedder","model","memories","entities","links","sessions_open",
    /// "sessions_total","flagged"}` for `/health` and the app: counts, never content. Memories,
    /// entities and links count live rows; `flagged` is live memories awaiting the human's review.
    pub fn status(&self) -> Value {
        let counts = self.0.store.read(|c| {
            c.query_row(
                "SELECT (SELECT count(*) FROM memories WHERE deleted_at IS NULL),
                        (SELECT count(*) FROM entities WHERE deleted_at IS NULL),
                        (SELECT count(*) FROM links WHERE deleted_at IS NULL),
                        (SELECT count(*) FROM sessions WHERE ended_at IS NULL),
                        (SELECT count(*) FROM sessions),
                        (SELECT count(*) FROM memories WHERE deleted_at IS NULL AND review IS NOT NULL)",
                [],
                |r| (0..6).map(|i| r.get::<_, i64>(i)).collect::<rusqlite::Result<Vec<_>>>(),
            )
            .map_err(db_err)
        });
        let n = counts.unwrap_or_else(|_| vec![0; 6]);
        serde_json::json!({
            "version": env!("CARGO_PKG_VERSION"),
            "embedder": self.0.embed.status(),
            "model": self.0.cfg.embedding_model,
            "memories": n[0],
            "entities": n[1],
            "links": n[2],
            "sessions_open": n[3],
            "sessions_total": n[4],
            "flagged": n[5],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restart_fix_names_the_caller_not_claude_code() {
        let fix = restart_fix(&Ctx::new(Some("codex-mcp-client/1".into())));
        assert_eq!(fix, r#"session_start({"agent_name":"<your name, e.g. codex>","model":"<your model id>"})"#);
        let ctx = Ctx { agent_id: Some("codex".into()), project_id: Some(4), ..Ctx::default() };
        assert_eq!(restart_fix(&ctx), r#"session_start({"agent_name":"codex","model":"<your model id>","project":"e4"})"#);
    }
}
