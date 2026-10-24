//! `session_start` / `session_end` / `session_note`, and closing sessions the agent never ended.

use std::sync::atomic::Ordering;
use std::time::Instant;

use agentsuite_core::{DEFAULT_SCOPES, Error, ErrorCode, HUMAN, ItemId, MemoryKind, Result, now, slug, truncate};
use agentsuite_store::{db_err, rusqlite};
use rusqlite::{Connection, OptionalExtension, params};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;

use crate::remember::{self, Remember};
use crate::util::{self, Who, line};
use crate::{Brain, Ctx, LiveEvent, Reply};

pub(crate) const START_EXAMPLE: &str =
    r#"session_start({"agent_name":"claude-code","model":"claude-opus-4","purpose":"fix login bug","project":"webapp"})"#;
pub(crate) const END_EXAMPLE: &str = r#"session_end({"summary":"Fixed the login redirect loop","learned":["Auth uses JWT in httpOnly cookies"],"decided":["Sessions last 7 days"],"next":["Add refresh tokens"]})"#;
pub(crate) const NOTE_EXAMPLE: &str = r#"session_note({"text":"Checking whether sync handles open sessions"})"#;

/// Why a session the human ended from the desktop app was closed.
const HUMAN_END: &str = "ended by the human";

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Note {
    /// What you are doing or why, one line (max 500 chars).
    pub text: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Start {
    /// Your stable name, e.g. "claude-code"; becomes your agent id.
    pub agent_name: String,
    /// Model id, e.g. "claude-opus-4".
    pub model: String,
    /// What this session is for, one line.
    pub purpose: Option<String>,
    /// Project id (e7) or name to focus on; created if new.
    pub project: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct End {
    /// What happened and where things stand, 1-3 sentences.
    pub summary: String,
    /// Facts and lessons worth keeping (saved as kind fact unless given).
    #[serde(default)]
    pub learned: Vec<Item>,
    /// Decisions made, with the reason (saved as kind decision).
    #[serde(default)]
    pub decided: Vec<Item>,
    /// Concrete next steps; each becomes an open task in the session's project.
    #[serde(default)]
    pub next: Vec<String>,
    /// Ids of tasks you finished (e.g. ["k3"]): set to done, their claims end.
    #[serde(default)]
    pub done: Vec<String>,
}

/// A memory to save: plain text, or text with options.
#[derive(Deserialize, JsonSchema)]
#[serde(untagged)]
pub(crate) enum Item {
    Text(String),
    Full(ItemFull),
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ItemFull {
    /// Self-contained text.
    pub text: String,
    /// Default: first sentence.
    pub title: Option<String>,
    /// Overrides the list's default kind.
    pub kind: Option<MemoryKind>,
    /// Up to 12 tags.
    pub tags: Option<Vec<String>>,
    /// 1-5, default 3.
    #[schemars(range(min = 1, max = 5))]
    pub importance: Option<u8>,
    /// Entity id or name; default: the session's project.
    pub entity: Option<String>,
}

impl Item {
    fn into_remember(self, default_kind: MemoryKind) -> Remember {
        let f = match self {
            Self::Text(text) => ItemFull { text, title: None, kind: None, tags: None, importance: None, entity: None },
            Self::Full(f) => f,
        };
        Remember {
            text: Some(f.text),
            title: f.title,
            kind: Some(f.kind.unwrap_or(default_kind)),
            tags: f.tags,
            importance: f.importance,
            entity: f.entity,
            untrusted: None,
            id: None,
            dedupe: None,
        }
    }
}

pub(crate) fn start(b: &Brain, ctx: &mut Ctx, r: Start) -> Result<(Reply, String)> {
    let agent = slug(&r.agent_name);
    if agent.is_empty() {
        return Err(Error::invalid("agent_name needs letters or digits").fix(START_EXAMPLE));
    }
    if agent == HUMAN {
        return Err(Error::invalid("'human' is reserved for the person who owns this brain; use your own agent name").fix(START_EXAMPLE));
    }
    let model = line(&r.model, 100);
    if model.is_empty() {
        return Err(Error::invalid("model is empty; pass your model id").fix(START_EXAMPLE));
    }
    let purpose = r.purpose.as_deref().map(|p| line(p, 200)).filter(|p| !p.is_empty());
    let ts = now();
    let closes = b.0.session_closes.load(Ordering::SeqCst);
    let (sid, project, created, scopes) = b.write(|tx| {
        let added = tx
            .execute(
                "INSERT OR IGNORE INTO agents(id, name, model, created_at, last_seen_at) VALUES (?1, ?2, ?3, ?4, ?4)",
                params![agent, line(&r.agent_name, 100), model, ts],
            )
            .map_err(db_err)?;
        if added == 1 {
            for scope in DEFAULT_SCOPES {
                tx.execute(
                    "INSERT INTO permissions(agent_id, scope, granted_by, granted_at) VALUES (?1, ?2, 'system', ?3)",
                    params![agent, scope, ts],
                )
                .map_err(db_err)?;
            }
        } else {
            tx.execute("UPDATE agents SET model = ?2, last_seen_at = ?3 WHERE id = ?1", params![agent, model, ts]).map_err(db_err)?;
        }
        tx.execute(
            "INSERT INTO sessions(agent_id, model, purpose, client, started_at, last_seen_at) VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
            params![agent, model, purpose, ctx.client, ts],
        )
        .map_err(db_err)?;
        let sid = tx.last_insert_rowid();
        let who = Who { agent: agent.clone(), session: Some(sid) };
        let scopes = agentsuite_perms::scopes(tx, &agent)?;
        let (project, created) = match &r.project {
            Some(p) => {
                let (id, created) = project_for(tx, &who, p, scopes.iter().any(|s| s == "brain:write"))?;
                tx.execute("UPDATE sessions SET project_id = ?1 WHERE id = ?2", params![id, sid]).map_err(db_err)?;
                (Some(id), created)
            }
            None => (None, false),
        };
        let summary = format!("started s{sid}{}", purpose.as_deref().map(|p| format!(": {p}")).unwrap_or_default());
        util::event(tx, &who, "session.started", Some(ItemId::Session(sid)), project, &summary, None)?;
        Ok((sid, project, created, scopes))
    })?;
    b.emit(LiveEvent::Session {
        ts,
        session: format!("s{sid}"),
        agent: agent.clone(),
        model: Some(model),
        purpose,
        state: "started",
        end_kind: None,
    });
    if created {
        crate::link::embed_entities(b, &[project.unwrap_or_default()]);
    }
    if let Some(old) = ctx.session_id
        && let Err(e) = b.end_session_auto(old, &format!("superseded by s{sid}"))
    {
        tracing::warn!("closing superseded session s{old}: {e}");
    }
    ctx.reset_session();
    ctx.agent_id = Some(agent);
    ctx.session_id = Some(sid);
    ctx.project_id = project;
    ctx.scopes = scopes;
    ctx.last_touch = Some(Instant::now());
    ctx.closes_seen = closes;
    let briefing = if ctx.no_briefing {
        String::new()
    } else {
        // The questions it shows count as told; hints name the rest.
        let (text, told) = b.brief(ctx)?;
        ctx.hinted = told;
        text
    };
    Ok((Reply::Text(briefing), format!("session_start s{sid}")))
}

/// The session's project: an entity id, or a project name (created when new, which takes
/// `brain:write`).
fn project_for(c: &Connection, who: &Who, p: &str, can_create: bool) -> Result<(i64, bool)> {
    let p = p.trim();
    if p.parse::<ItemId>().is_ok() {
        return util::resolve_entity(c, p).map(|(id, _)| (id, false));
    }
    if p.is_empty() || p.chars().count() > 200 {
        return Err(Error::invalid("project must be an entity id or a name of 1-200 chars").fix(START_EXAMPLE));
    }
    let found: Option<i64> = c
        .query_row("SELECT id FROM entities WHERE kind = 'project' AND name = ?1 COLLATE NOCASE AND deleted_at IS NULL", [p], |r| r.get(0))
        .optional()
        .map_err(db_err)?;
    if let Some(id) = found {
        return Ok((id, false));
    }
    if !can_create {
        return Err(Error::new(
            ErrorCode::Forbidden,
            format!("there is no project '{p}', and creating one needs scope brain:write, which agent '{}' has not been granted", who.agent),
        )
        .fix(format!(r#"session_start({{"agent_name":"{}","model":"<your model id>"}}), with "project" only for an existing project"#, who.agent)));
    }
    let ts = now();
    c.execute(
        "INSERT INTO entities(kind, name, created_by, session_id, created_at, updated_by, updated_at) VALUES ('project', ?1, ?2, ?3, ?4, ?2, ?4)",
        params![p, who.agent, who.session, ts],
    )
    .map_err(db_err)?;
    let id = c.last_insert_rowid();
    util::event(c, who, "entity.created", Some(ItemId::Entity(id)), Some(id), &format!("created project e{id} \"{p}\""), None)?;
    Ok((id, true))
}

pub(crate) fn end(b: &Brain, ctx: &mut Ctx, r: End) -> Result<(Reply, String)> {
    let sid = ctx.session_id.expect("session checked by Brain::call");
    let summary = r.summary.trim();
    if summary.is_empty() || summary.chars().count() > 2000 {
        return Err(Error::invalid("summary must be 1-2000 chars").fix(END_EXAMPLE));
    }
    if r.learned.len() + r.decided.len() > 25 {
        return Err(Error::invalid("at most 25 learned + decided items per session_end; merge related facts into richer items").fix(END_EXAMPLE));
    }
    let next: Vec<String> = r.next.iter().map(|n| line(n, 500)).filter(|n| !n.is_empty()).collect();
    if next.len() > 20 {
        return Err(Error::invalid("at most 20 next steps").fix(END_EXAMPLE));
    }
    let items = r.learned.into_iter().map(|i| i.into_remember(MemoryKind::Fact));
    let items = items.chain(r.decided.into_iter().map(|i| i.into_remember(MemoryKind::Decision)));
    // Validate everything before writing anything, so a bad item leaves no partial save.
    let prepared = items.map(|m| remember::prepare(b, ctx, m, END_EXAMPLE)).collect::<Result<Vec<_>>>()?;
    let who = Who::of(ctx);
    let ts = now();
    // One transaction: a session closed meanwhile (by the human, say) keeps how it was closed,
    // and nothing is saved to it.
    let res = b.write(|tx| {
        let open = tx
            .execute(
                "UPDATE sessions SET ended_at = ?1, last_seen_at = ?1, end_kind = 'explicit', summary = ?2, next = ?3
                 WHERE id = ?4 AND ended_at IS NULL",
                params![ts, summary, serde_json::to_string(&next)?, sid],
            )
            .map_err(db_err)?;
        if open == 0 {
            return Err(crate::session_closed(tx, ctx, sid));
        }
        let saved = prepared
            .iter()
            .map(|p| remember::near(b, tx, p).and_then(|near| remember::save(b, tx, &who, p, &near)))
            .collect::<Result<Vec<_>>>()?;
        let done = crate::tasks::finish(tx, &who, &r.done)?;
        let tasks = crate::tasks::from_next(tx, &who, ctx.project_id, &next)?;
        crate::tasks::release_session(tx, &who, sid)?;
        util::event(tx, &who, "session.ended", Some(ItemId::Session(sid)), ctx.project_id, &format!("ended s{sid}: {summary}"), None)?;
        let (model, purpose) =
            tx.query_row("SELECT model, purpose FROM sessions WHERE id = ?1", [sid], |r| Ok((r.get(0)?, r.get(1)?))).map_err(db_err)?;
        Ok((saved, done, tasks, model, purpose))
    });
    ctx.forget_closed(&res);
    let (saved, done, tasks, model, purpose) = res?;
    b.emit(LiveEvent::Session {
        ts,
        session: format!("s{sid}"),
        agent: who.agent,
        model,
        purpose,
        state: "ended",
        end_kind: Some("explicit"),
    });
    ctx.reset_session();
    let saved: Vec<_> = saved.iter().map(|s| json!({"id": format!("m{}", s.id), "action": s.action})).collect();
    let mut out = json!({"ended": format!("s{sid}"), "saved": saved, "tasks": tasks});
    if !done.is_empty() {
        out["done"] = done.into();
    }
    Ok((Reply::Json(out), format!("session_end s{sid}")))
}

/// `session_note`: a `note` event the human sees live; never in the briefing or (unless asked)
/// in `timeline_query`.
pub(crate) fn note(b: &Brain, ctx: &Ctx, r: Note) -> Result<(Reply, String)> {
    let text = r.text.trim();
    let n = text.chars().count();
    if n == 0 || n > 500 {
        return Err(Error::invalid(format!("text must be 1-500 chars (got {n}); one line on what you are doing")).fix(NOTE_EXAMPLE));
    }
    let who = Who::of(ctx);
    let ts = now();
    b.write(|tx| util::event(tx, &who, "note", None, ctx.project_id, text, Some(&json!({"text": text}))))?;
    let session = format!("s{}", who.session.unwrap_or_default());
    b.emit(LiveEvent::Note { ts, agent: who.agent, session, text: text.to_string() });
    Ok((Reply::Json(json!({"ok": true})), String::from("session_note")))
}

impl Brain {
    /// Closes a session the agent did not end (disconnect, idle, daemon restart, superseded).
    /// Idempotent. If the session did anything (a write, or 3+ tool calls) a `digest` memory
    /// built from its timeline is saved first.
    pub fn end_session_auto(&self, session_id: i64, why: &str) -> Result<()> {
        self.close_session(session_id, why, "auto").map(drop)
    }

    /// Ends session `id` (`s5`) for the human, with an auto-close's digest rules. A conflict when
    /// it has already ended.
    pub fn human_end_session(&self, id: &str) -> Result<serde_json::Value> {
        let Ok(ItemId::Session(sid)) = id.parse::<ItemId>() else {
            return Err(Error::invalid(format!("'{id}' is not a session id")).fix("pass a session id like s5"));
        };
        self.human("api.session.end", json!({"id": id}), |_| {
            if !self.close_session(sid, HUMAN_END, "human")? {
                return Err(Error::new(ErrorCode::Conflict, format!("s{sid} has already ended")).fix("reload the session list"));
            }
            Ok(json!({"ended": format!("s{sid}")}))
        })
    }

    /// Ends an open session (`kind`: `auto` or `human`), with a digest when it did anything.
    /// `Ok(false)` when it had already ended.
    fn close_session(&self, session_id: i64, why: &str, kind: &'static str) -> Result<bool> {
        let store = &self.0.store;
        type Row = (String, Option<String>, Option<String>, Option<i64>, bool);
        let row: Option<Row> = store.read(|c| {
            c.query_row(
                "SELECT agent_id, model, purpose, project_id, ended_at IS NOT NULL FROM sessions WHERE id = ?1",
                [session_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()
            .map_err(db_err)
        })?;
        let Some((agent, model, purpose, project, ended)) = row else {
            return Err(Error::not_found(format!("session s{session_id} does not exist")).fix("list the sessions to see which exist"));
        };
        if ended {
            return Ok(false);
        }
        let closed = if kind == "auto" { format!("auto-closed: {why}") } else { why.to_string() };
        let digest = store.read(|c| session_digest(c, session_id, &agent, model.as_deref(), purpose.as_deref(), &closed))?;
        let tags = vec!["digest".to_string(), "session".to_string()];
        let vec = digest.as_ref().and_then(|(title, text)| self.0.embed.embed_one(crate::memory_embed_text(title, text, &tags)));
        let who = Who { agent, session: Some(session_id) };
        let ts = now();
        let done = self.write(|tx| {
            let n = tx
                .execute(
                    "UPDATE sessions SET ended_at = ?1, end_kind = ?2, summary = ?3 WHERE id = ?4 AND ended_at IS NULL",
                    params![ts, kind, closed, session_id],
                )
                .map_err(db_err)?;
            if n == 0 {
                return Ok(false);
            }
            if let Some((title, text)) = &digest {
                let id = remember::insert_digest(tx, &who, title, text, &tags, project)?;
                match &vec {
                    Some(v) => self.put_vec(tx, "memory_vec", id, v)?,
                    None => self.0.backfill_due.store(true, std::sync::atomic::Ordering::SeqCst),
                }
                util::event(tx, &who, "digest.created", Some(ItemId::Memory(id)), project, &format!("session digest m{id} for s{session_id}"), None)?;
            }
            crate::tasks::release_session(tx, &who, session_id)?;
            util::event(tx, &who, "session.ended", Some(ItemId::Session(session_id)), project, &format!("s{session_id} {closed}"), None)?;
            Ok(true)
        })?;
        if done {
            self.0.session_closes.fetch_add(1, Ordering::SeqCst);
            let session = format!("s{session_id}");
            self.emit(LiveEvent::Session { ts, session, agent: who.agent, model, purpose, state: "ended", end_kind: Some(kind) });
        }
        Ok(done)
    }

    /// Auto-closes every session still open (call at daemon start). Returns how many.
    pub fn close_orphan_sessions(&self) -> Result<usize> {
        let ids: Vec<i64> = self.0.store.read(|c| {
            let mut st = c.prepare("SELECT id FROM sessions WHERE ended_at IS NULL").map_err(db_err)?;
            st.query_map([], |r| r.get(0)).map_err(db_err)?.collect::<rusqlite::Result<_>>().map_err(db_err)
        })?;
        for &id in &ids {
            self.end_session_auto(id, "left open when the daemon stopped")?;
        }
        Ok(ids.len())
    }
}

/// `(title, text)` of the digest for a session the daemon or the human closed (`closed` says
/// how), or `None` when it did nothing worth keeping (no writes and fewer than 3 tool calls).
/// Notes are narration, not changes.
fn session_digest(
    c: &Connection,
    sid: i64,
    agent: &str,
    model: Option<&str>,
    purpose: Option<&str>,
    closed: &str,
) -> Result<Option<(String, String)>> {
    let mut st = c
        .prepare(
            "SELECT json_extract(data, '$.tool'), count(*) FROM events WHERE session_id = ?1 AND type = 'tool.called'
             GROUP BY 1 ORDER BY 2 DESC, 1",
        )
        .map_err(db_err)?;
    let calls: Vec<(String, i64)> = st
        .query_map([sid], |r| Ok((r.get::<_, Option<String>>(0)?.unwrap_or_default(), r.get(1)?)))
        .map_err(db_err)?
        .collect::<rusqlite::Result<_>>()
        .map_err(db_err)?;
    let mut st = c
        .prepare(
            "SELECT json_extract(data, '$.q') FROM events WHERE session_id = ?1 AND type = 'tool.called'
             AND json_extract(data, '$.q') IS NOT NULL ORDER BY id LIMIT 5",
        )
        .map_err(db_err)?;
    let queries: Vec<String> = st.query_map([sid], |r| r.get(0)).map_err(db_err)?.collect::<rusqlite::Result<_>>().map_err(db_err)?;
    let mut st = c
        .prepare(
            "SELECT summary FROM events WHERE session_id = ?1
             AND type NOT IN ('tool.called', 'note', 'session.started', 'session.ended') ORDER BY id LIMIT 31",
        )
        .map_err(db_err)?;
    let changes: Vec<String> = st.query_map([sid], |r| r.get(0)).map_err(db_err)?.collect::<rusqlite::Result<_>>().map_err(db_err)?;
    let total_calls: i64 = calls.iter().map(|(_, n)| n).sum();
    if changes.is_empty() && total_calls < 3 {
        return Ok(None);
    }
    let mut text = format!("Session s{sid} by {agent}{} was {closed}.\n", model.map(|m| format!(" ({m})")).unwrap_or_default());
    if let Some(p) = purpose {
        text += &format!("Purpose: {p}\n");
    }
    if !calls.is_empty() {
        let list: Vec<String> = calls.iter().map(|(t, n)| format!("{t} ×{n}")).collect();
        text += &format!("Tool calls: {}.\n", list.join(", "));
    }
    if !queries.is_empty() {
        let list: Vec<String> = queries.iter().map(|q| format!("\"{}\"", line(q, 80))).collect();
        text += &format!("Searches: {}.\n", list.join(", "));
    }
    if !changes.is_empty() {
        text += "Changes:\n";
        for ch in changes.iter().take(30) {
            text += &format!("- {ch}\n");
        }
        if changes.len() > 30 {
            text += &format!("- … more: timeline_query({{\"session\":\"s{sid}\"}})\n");
        }
    }
    let title = format!("Session s{sid} digest{}", purpose.map(|p| format!(": {}", truncate(p, 60))).unwrap_or_default());
    Ok(Some((title, text.trim_end().to_string())))
}
