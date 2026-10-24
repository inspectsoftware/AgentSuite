//! The shared task board: `tasks_list`, `tasks_update`, `tasks_claim`. A claim is a lease in
//! `locks` (`task:k12`) held by one session until it expires, is released, or the session ends.
//! Edits check `if_version`, and nobody but the holder edits a claimed task (except to flag it
//! blocked with a note), so two agents never overwrite each other's work. A human edit stands
//! against agents' changes for a minute, and the human's questions are their assignee's alone.

use agentsuite_core::{Error, ErrorCode, HUMAN, ItemId, Result, fmt_ts, now, slug, truncate};
use agentsuite_store::{db_err, rusqlite};
use rusqlite::types::Value as Sql;
use rusqlite::{Connection, OptionalExtension, params};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::human::{cursor, limit};
use crate::util::{self, Who, line};
use crate::{Brain, Ctx, Reply};

pub(crate) const LIST_EXAMPLE: &str = r#"tasks_list({"mine":true})"#;
/// The fix for a `tasks_list` call that does not parse: `status` is a list.
pub(crate) const LIST_FIX: &str = r#"tasks_list({"status":["open","blocked"],"mine":true})"#;
pub(crate) const UPDATE_EXAMPLE: &str = r#"tasks_update({"title":"Add refresh tokens","body":"Rotate on every use","priority":2})"#;
pub(crate) const CLAIM_EXAMPLE: &str = r#"tasks_claim({"id":"k12","minutes":60})"#;

/// Statuses that still need work; the default filter and the briefing's "Open tasks".
const OPEN: [&str; 3] = ["open", "in_progress", "blocked"];

/// SQL for task `t`'s dependencies not yet done or cancelled, as a JSON array of ids.
const WAITS_FOR: &str = "(SELECT json_group_array(j.value) FROM json_each(t.depends_on) j
     JOIN tasks d ON 'k' || d.id = j.value WHERE d.status NOT IN ('done', 'cancelled') AND d.deleted_at IS NULL)";

/// The `tasks_update` call that changes task `id` (not one that creates a task), for fixes.
pub(crate) fn update_fix(id: i64) -> String {
    format!(r#"tasks_update({{"id":"k{id}","status":"in_progress"}})"#)
}

fn strings(json: &str) -> Vec<String> {
    serde_json::from_str(json).unwrap_or_default()
}

/// Where a task stands.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Open,
    InProgress,
    Blocked,
    Done,
    Cancelled,
}

impl Status {
    fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::InProgress => "in_progress",
            Self::Blocked => "blocked",
            Self::Done => "done",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct List {
    /// Project id (e7) or name; default: the session's project; "*" for every project.
    pub project: Option<String>,
    /// Default ["open","in_progress","blocked"].
    pub status: Option<Vec<Status>>,
    /// Only tasks assigned to this agent id.
    pub assignee: Option<String>,
    /// Only tasks assigned to you or claimed by you.
    pub mine: Option<bool>,
    /// Default 10, max 50.
    #[schemars(range(min = 1, max = 50))]
    pub limit: Option<u32>,
    /// next_cursor from the previous page.
    pub cursor: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Update {
    /// Task id (k12) to change; omit to create a task.
    pub id: Option<String>,
    /// What to do, one line (max 200 chars); required to create.
    pub title: Option<String>,
    /// Details, acceptance criteria, notes (max 8000 chars).
    pub body: Option<String>,
    pub status: Option<Status>,
    /// 1 (urgent) to 5 (someday), default 3.
    #[schemars(range(min = 1, max = 5))]
    pub priority: Option<u8>,
    /// Agent id to assign it to, e.g. "codex"; "" unassigns.
    pub assignee: Option<String>,
    /// Project id (e7) or name; default: the session's project.
    pub project: Option<String>,
    /// Task ids this one waits for, e.g. ["k3"].
    pub depends_on: Option<Vec<String>>,
    /// The version you read: the update fails if the task changed since.
    pub if_version: Option<i64>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Claim {
    /// Task id, e.g. "k12".
    pub id: String,
    /// Lease length, default 30, max 240; claiming again renews it.
    #[schemars(range(min = 1, max = 240))]
    pub minutes: Option<u32>,
    /// true gives the claim up.
    pub release: Option<bool>,
    /// true takes over your own claim from an earlier session of yours that is gone (restart, crash).
    pub takeover: Option<bool>,
}

/// One task row with its live lease, if any.
struct Task {
    id: i64,
    title: String,
    body: String,
    status: String,
    project: Option<i64>,
    version: i64,
    /// JSON array.
    labels: String,
    assignee: Option<String>,
    updated_by: String,
    updated_at: String,
    /// `(agent, session, expires_at)` of a lease that has not expired.
    lease: Option<(String, Option<i64>, String)>,
}

fn task_id(s: &str, example: &str) -> Result<i64> {
    match s.parse::<ItemId>()? {
        ItemId::Task(n) => Ok(n),
        other => Err(Error::invalid(format!("{other} is not a task id; task ids look like k12")).fix(example)),
    }
}

fn not_found(id: i64) -> Error {
    Error::not_found(format!("task k{id} does not exist or was deleted")).fix(LIST_EXAMPLE)
}

fn load(c: &Connection, id: i64) -> Result<Option<Task>> {
    c.prepare_cached(
        "SELECT t.id, t.title, t.body, t.status, t.project_id, t.version, t.labels, l.holder_agent, l.holder_session, l.expires_at,
                t.assignee, t.updated_by, t.updated_at
         FROM tasks t LEFT JOIN locks l ON l.resource = 'task:k' || t.id AND l.expires_at > ?2
         WHERE t.id = ?1 AND t.deleted_at IS NULL",
    )
    .and_then(|mut st| {
        st.query_row(params![id, now()], |r| {
            let holder: Option<String> = r.get(7)?;
            Ok(Task {
                id: r.get(0)?,
                title: r.get(1)?,
                body: r.get(2)?,
                status: r.get(3)?,
                project: r.get(4)?,
                version: r.get(5)?,
                labels: r.get(6)?,
                assignee: r.get(10)?,
                updated_by: r.get(11)?,
                updated_at: r.get(12)?,
                lease: match holder {
                    Some(a) => Some((a, r.get(8)?, r.get(9)?)),
                    None => None,
                },
            })
        })
        .optional()
    })
    .map_err(db_err)
}

/// "codex (s7) until 14:30 UTC".
fn holder(lease: &(String, Option<i64>, String)) -> String {
    let (agent, session, until) = lease;
    let s = session.map(|s| format!(" (s{s})")).unwrap_or_default();
    format!("{agent}{s} until {} UTC", until.get(11..16).unwrap_or(until))
}

fn held_by_other<'a>(t: &'a Task, who: &Who) -> Option<&'a (String, Option<i64>, String)> {
    t.lease.as_ref().filter(|(agent, session, _)| *agent != who.agent || *session != who.session)
}

/// The Conflict for a task `lease` keeps from `who`. Another agent's claim names its holder,
/// with `then` and `fix` (what to do instead); the caller's own claim from an earlier session (a
/// client restarted without ending it) offers the takeover.
fn claimed(c: &Connection, id: i64, lease: &(String, Option<i64>, String), who: &Who, then: &str, fix: String) -> Error {
    if lease.0 != who.agent {
        return Error::new(ErrorCode::Conflict, format!("k{id} is claimed by {}; {then}", holder(lease))).fix(fix);
    }
    let seen: Option<String> = lease.1.and_then(|s| c.query_row("SELECT last_seen_at FROM sessions WHERE id = ?1", [s], |r| r.get(0)).ok());
    let seen = seen.map(|t| format!(", last active {} UTC", t.get(11..16).unwrap_or(&t))).unwrap_or_default();
    let s = lease.1.map(|s| format!(" s{s}")).unwrap_or_default();
    let until = lease.2.get(11..16).unwrap_or(&lease.2);
    Error::new(
        ErrorCode::Conflict,
        format!("k{id} is claimed by you ({}) in your earlier session{s}{seen}, until {until} UTC; if that session is gone (a restart or crash), take the claim over", who.agent),
    )
    .fix(format!(r#"tasks_claim({{"id":"k{id}","takeover":true}})"#))
}

/// The human's question `t` (labelled `question`) is its assignee's to answer: its title reaches
/// the assignee as the human's own words, so no other agent touches it, and the assignee only
/// answers it (`body` with status done) or takes it up (status in_progress). `change` is the
/// `tasks_update` asked for; `None` for a claim or `session_end`'s `done`. `Ok` for any other
/// task, and for the human.
fn question_guard(t: &Task, who: &Who, change: Option<&Update>) -> Result<()> {
    if who.agent == HUMAN || !is_question(&t.labels) {
        return Ok(());
    }
    let id = t.id;
    if t.assignee.as_deref() != Some(who.agent.as_str()) {
        let to = t.assignee.as_deref().unwrap_or("nobody");
        return Err(Error::new(ErrorCode::Forbidden, format!("k{id} is the human's question to {to}: only {to} answers it, and only the human changes it"))
            .fix(format!("leave k{id} alone; tasks_list({{}}) shows the tasks you may take")));
    }
    if matches!(t.status.as_str(), "done" | "cancelled") {
        return Err(Error::new(ErrorCode::Conflict, format!("k{id} is {}: the human has it and asks again if they need more", t.status))
            .fix(r#"nothing to do; tasks_list({"mine":true}) shows what is still open"#));
    }
    let Some(r) = change else { return Ok(()) };
    let answers = r.status == Some(Status::Done);
    if r.title.is_some()
        || r.priority.is_some()
        || r.assignee.is_some()
        || r.project.is_some()
        || r.depends_on.is_some()
        || !matches!(r.status, None | Some(Status::InProgress | Status::Done))
        || (r.body.is_some() && !answers)
    {
        return Err(Error::invalid(format!("k{id} is the human's question to you: answer it (body and status done) and change nothing else")).fix(answer_call(id)));
    }
    Ok(())
}

/// Whether `t`'s last change is the human's edit (not their creating it) of under a minute ago,
/// which stands against agents' changes ([`util::human_wins`]).
fn human_just_edited(t: &Task) -> bool {
    t.version > 1 && util::human_wins(&t.updated_by, &t.updated_at)
}

/// The Conflict for an agent changing `t` [`human_just_edited`]; `then` is how to go on once it
/// has read the human's change.
fn human_edited(t: &Task, then: &str) -> Error {
    let at = t.updated_at.get(11..19).unwrap_or(&t.updated_at);
    Error::new(ErrorCode::Conflict, format!("the human changed k{} at {at} UTC, less than a minute ago; their edit stands against agents' changes for that minute", t.id))
        .fix(format!(r#"brain_get({{"id":"k{}"}}) to see what they changed, then {then}"#, t.id))
}

/// `Err(NoSession)` when `who`'s session has ended: a call that passed the session check just
/// before the close must not leave a claim behind it.
fn require_open(c: &Connection, ctx: &Ctx, who: &Who) -> Result<()> {
    let Some(sid) = who.session else { return Ok(()) };
    let ended: bool = c.query_row("SELECT ended_at IS NOT NULL FROM sessions WHERE id = ?1", [sid], |r| r.get(0)).optional().map_err(db_err)?.unwrap_or(true);
    if ended { Err(crate::session_closed(c, ctx, sid)) } else { Ok(()) }
}

/// Copies task `id` as JSON into `memory_versions` (`k12`) before it changes.
fn version(c: &Connection, id: i64, who: &Who, reason: &str) -> Result<()> {
    c.prepare_cached(
        "INSERT OR REPLACE INTO memory_versions(item_id, version, data, changed_by, session_id, changed_at, reason)
         SELECT 'k' || id, version, json_object('title', title, 'body', body, 'status', status, 'priority', priority,
                'assignee', assignee, 'project_id', project_id, 'depends_on', json(depends_on), 'created_by', created_by,
                'session_id', session_id, 'created_at', created_at, 'updated_by', updated_by, 'updated_at', updated_at),
                ?2, ?3, ?4, ?5
         FROM tasks WHERE id = ?1",
    )
    .and_then(|mut st| st.execute(params![id, who.agent, who.session, now(), reason]))
    .map_err(db_err)?;
    Ok(())
}

/// The project a call names (id or name; it must exist), else `default` (the session's).
fn project(c: &Connection, default: Option<i64>, p: Option<&str>) -> Result<Option<i64>> {
    match p.map(str::trim).filter(|p| !p.is_empty()) {
        Some(p) => util::resolve_entity(c, p).map(|(id, _)| Some(id)),
        None => Ok(default),
    }
}

fn title_of(s: &str, example: &str) -> Result<String> {
    let t = line(s, 1000);
    match t.chars().count() {
        0 => Err(Error::invalid("title is empty: say what to do in one line").fix(example)),
        n if n > 200 => Err(Error::invalid(format!("title is {n} chars; max 200. Put details in body")).fix(example)),
        _ => Ok(t),
    }
}

/// Validated `depends_on`: existing tasks, deduplicated, never the task itself.
fn deps(c: &Connection, ids: &[String], own: Option<i64>, example: &str) -> Result<String> {
    let mut out: Vec<String> = Vec::new();
    for s in ids {
        let n = task_id(s, example)?;
        if Some(n) == own {
            return Err(Error::invalid(format!("k{n} cannot depend on itself")).fix(example));
        }
        if load(c, n)?.is_none() {
            return Err(not_found(n));
        }
        let id = format!("k{n}");
        if !out.contains(&id) {
            out.push(id);
        }
    }
    Ok(serde_json::to_string(&out)?)
}

/// Inserts an open task and records `task.created`. `title` is checked by the caller.
pub(crate) fn create(c: &Connection, who: &Who, title: &str, body: &str, project: Option<i64>) -> Result<i64> {
    let ts = now();
    c.prepare_cached(
        "INSERT INTO tasks(project_id, title, body, created_by, session_id, created_at, updated_by, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?4, ?6)",
    )
    .and_then(|mut st| st.execute(params![project, title, body, who.agent, who.session, ts]))
    .map_err(db_err)?;
    let id = c.last_insert_rowid();
    util::event(c, who, "task.created", Some(ItemId::Task(id)), project, &format!("created task k{id} \"{}\"", truncate(title, 60)), None)?;
    Ok(id)
}

/// `session_end`'s next steps as open tasks in the session's project. A step whose title matches
/// a task still open there reuses it, so repeating a step left earlier adds no duplicate.
pub(crate) fn from_next(c: &Connection, who: &Who, project: Option<i64>, next: &[String]) -> Result<Vec<String>> {
    let mut ids = Vec::new();
    for step in next {
        let (title, body) = if step.chars().count() > 200 { (truncate(step, 200), step.as_str()) } else { (step.clone(), "") };
        let open: Option<i64> = c
            .prepare_cached(
                "SELECT id FROM tasks WHERE project_id IS ?1 AND title = ?2 COLLATE NOCASE AND deleted_at IS NULL
                   AND status IN ('open', 'in_progress', 'blocked') LIMIT 1",
            )
            .and_then(|mut st| st.query_row(params![project, title], |r| r.get(0)).optional())
            .map_err(db_err)?;
        let id = match open {
            Some(id) => id,
            None => create(c, who, &title, body, project)?,
        };
        ids.push(format!("k{id}"));
    }
    Ok(ids)
}

pub(crate) fn update(b: &Brain, ctx: &Ctx, r: Update) -> Result<(Reply, String)> {
    let (out, action) = apply(b, &Who::of(ctx), ctx.project_id, r, None)?;
    let id = out["id"].as_str().unwrap_or_default().to_string();
    Ok((Reply::Json(out), format!("tasks_update {id} {action}")))
}

/// Creates (no `id`) or changes a task as `who`, with `default_project` (the session's) for a
/// new task naming none: `({id, action, version, note?}, action)`. The human (`who` is
/// [`HUMAN`]) also sets `labels`, edits tasks other sessions hold (the human wins), and a body
/// they send replaces the old one where an agent flagging a blocker appends to it.
fn apply(b: &Brain, who: &Who, default_project: Option<i64>, r: Update, labels: Option<Vec<String>>) -> Result<(Value, &'static str)> {
    let human = who.agent == HUMAN;
    let id = r.id.as_deref().map(|s| task_id(s, UPDATE_EXAMPLE)).transpose()?;
    // A fix copied while changing a task must not create one.
    let example = id.map_or_else(|| UPDATE_EXAMPLE.to_string(), update_fix);
    let body = r.body.as_deref().map(str::trim);
    if body.is_some_and(|b| b.chars().count() > 8000) {
        return Err(Error::invalid("body is longer than 8000 chars").fix(example));
    }
    if r.priority.is_some_and(|p| !(1..=5).contains(&p)) {
        return Err(Error::invalid("priority must be 1 (urgent) to 5 (someday)").fix(example));
    }
    let assignee = r.assignee.as_deref().map(slug);
    let labels = labels.map(|l| util::clean_tags(&l, r#"send at most 12 labels of up to 40 chars each, e.g. ["question"]"#)).transpose()?;
    let Some(id) = id else {
        if r.if_version.is_some() {
            return Err(Error::invalid("if_version is for changing a task; omit it to create one").fix(UPDATE_EXAMPLE));
        }
        let title = title_of(r.title.as_deref().unwrap_or_default(), UPDATE_EXAMPLE)?;
        let (id, note) = b.write(|tx| {
            let project = project(tx, default_project, r.project.as_deref())?;
            let depends = deps(tx, r.depends_on.as_deref().unwrap_or_default(), None, UPDATE_EXAMPLE)?;
            let id = create(tx, who, &title, body.unwrap_or_default(), project)?;
            let status = r.status.unwrap_or(Status::Open).as_str();
            tx.execute(
                "UPDATE tasks SET status = ?2, priority = ?3, assignee = ?4, depends_on = ?5, labels = ?6 WHERE id = ?1",
                params![
                    id,
                    status,
                    r.priority.unwrap_or(3),
                    assignee.as_deref().filter(|a| !a.is_empty()),
                    depends,
                    serde_json::to_string(&labels.unwrap_or_default())?
                ],
            )
            .map_err(db_err)?;
            Ok((id, unknown_assignee(tx, id, assignee.as_deref())?))
        })?;
        let mut out = json!({"id": format!("k{id}"), "action": "created", "version": 1});
        if let Some(n) = note {
            out["note"] = n.into();
        }
        return Ok((out, "created"));
    };
    let title = r.title.as_deref().map(|t| title_of(t, &example)).transpose()?;
    let (version, action, note) = b.write(|tx| {
        let t = load(tx, id)?.ok_or_else(|| not_found(id))?;
        if let Some(v) = r.if_version.filter(|v| *v != t.version) {
            let reread = if human { format!("GET /api/tasks/k{id}") } else { format!(r#"brain_get({{"id":"k{id}"}})"#) };
            return Err(Error::new(ErrorCode::Conflict, format!("k{id} is at version {}, you passed {v}: it changed since you read it", t.version))
                .fix(format!(r#"{reread}, then retry with "if_version":{}"#, t.version)));
        }
        question_guard(&t, who, Some(&r))?;
        // Flagging a blocker (status blocked plus a body, nothing else) adds the body as a note
        // under the task's text, so any agent may do it, even on a task another session holds.
        let flag = !human
            && r.status == Some(Status::Blocked)
            && body.is_some_and(|b| !b.is_empty())
            && title.is_none()
            && r.priority.is_none()
            && r.assignee.is_none()
            && r.project.is_none()
            && r.depends_on.is_none();
        if let Some(lease) = held_by_other(&t, who).filter(|_| !flag && !human) {
            let fix = format!(r#"pick another task (tasks_list({{}})) or wait; to report a blocker: tasks_update({{"id":"k{id}","status":"blocked","body":"<why>"}})"#);
            return Err(claimed(tx, id, lease, who, "only its holder edits it", fix));
        }
        // An agent that read the human's change passes its version.
        if !human && !flag && r.if_version.is_none() && human_just_edited(&t) {
            return Err(human_edited(&t, &format!(r#"retry with "if_version":{} if your change still applies"#, t.version)));
        }
        let body = match (flag, body) {
            (true, Some(note)) => {
                let head = format!("Blocked ({}, {}): {note}", who.agent, &now()[..10]);
                Some(if t.body.is_empty() { head } else { format!("{}\n\n{head}", t.body) })
            }
            (_, b) => b.map(str::to_string),
        };
        let project = match &r.project {
            Some(p) => Some(project(tx, default_project, Some(p))?),
            None => None,
        };
        let depends = r.depends_on.as_deref().map(|d| deps(tx, d, Some(id), &example)).transpose()?;
        let mut changed = Vec::new();
        let mut sets: Vec<(&str, Sql)> = Vec::new();
        let mut set = |col: &'static str, v: Sql, what: String| {
            sets.push((col, v));
            changed.push(what);
        };
        if let Some(t) = &title {
            set("title", Sql::Text(t.clone()), "title".into());
        }
        if let Some(b) = &body {
            set("body", Sql::Text(b.clone()), "body".into());
        }
        if let Some(s) = r.status {
            set("status", Sql::Text(s.as_str().into()), format!("status {}", s.as_str()));
        }
        if let Some(p) = r.priority {
            set("priority", Sql::Integer(p.into()), format!("priority {p}"));
        }
        if let Some(a) = &assignee {
            let shown = if a.is_empty() { "nobody".to_string() } else { a.clone() };
            set("assignee", if a.is_empty() { Sql::Null } else { Sql::Text(a.clone()) }, format!("assignee {shown}"));
        }
        if let Some(p) = project {
            set("project_id", p.map_or(Sql::Null, Sql::Integer), "project".into());
        }
        if let Some(d) = depends {
            set("depends_on", Sql::Text(d), "depends_on".into());
        }
        if let Some(l) = &labels {
            set("labels", Sql::Text(serde_json::to_string(l)?), "labels".into());
        }
        if sets.is_empty() {
            let fields = if human { "title, body, status, priority, assignee, project, depends_on or labels" } else { "title, body, status, priority, assignee, project or depends_on" };
            return Err(Error::invalid(format!("nothing to change on k{id}: pass {fields}")).fix(format!(r#"tasks_update({{"id":"k{id}","status":"done"}})"#)));
        }
        version(tx, id, who, if human { "edited by the human" } else { "updated" })?;
        let assignments: String = sets.iter().enumerate().map(|(i, (col, _))| format!("{col} = ?{}, ", i + 4)).collect();
        let mut args: Vec<Sql> = vec![Sql::Integer(id), Sql::Text(who.agent.clone()), Sql::Text(now())];
        args.extend(sets.into_iter().map(|(_, v)| v));
        tx.execute(
            &format!("UPDATE tasks SET {assignments}updated_by = ?2, updated_at = ?3, version = version + 1 WHERE id = ?1"),
            rusqlite::params_from_iter(args),
        )
        .map_err(db_err)?;
        let title = title.as_deref().unwrap_or(&t.title);
        let summary = format!("changed k{id} \"{}\": {}", truncate(title, 60), changed.join(", "));
        util::event(tx, who, "task.changed", Some(ItemId::Task(id)), t.project, &summary, None)?;
        if matches!(r.status, Some(Status::Done | Status::Cancelled)) {
            release(tx, who, &t, "finished")?;
        }
        if r.status == Some(Status::Done) && t.status != "done" {
            answered(tx, who, &t)?;
        }
        Ok((t.version + 1, if flag { "flagged" } else { "updated" }, unknown_assignee(tx, id, assignee.as_deref())?))
    })?;
    let mut out = json!({"id": format!("k{id}"), "action": action, "version": version});
    if let Some(n) = note {
        out["note"] = n.into();
    }
    Ok((out, action))
}

/// The label of the human's questions (the app's ask mode).
pub(crate) const QUESTION: &str = "question";

fn is_question(labels: &str) -> bool {
    serde_json::from_str::<Vec<String>>(labels).is_ok_and(|l| l.iter().any(|l| l == QUESTION))
}

/// Records `question.answered` when an agent just set `t`, a question of the human's, done:
/// the app shows the answer (the task's body) as a toast.
fn answered(c: &Connection, who: &Who, t: &Task) -> Result<()> {
    if who.agent == HUMAN || !is_question(&t.labels) {
        return Ok(());
    }
    let summary = format!("answered k{} \"{}\"", t.id, truncate(&t.title, 60));
    util::event(c, who, "question.answered", Some(ItemId::Task(t.id)), t.project, &summary, None).map(drop)
}

/// A note when task `id` was just assigned to an agent that never started a session: kept (work
/// may be assigned ahead), but no briefing shows it until that agent connects, so a typo would
/// hide it from everyone.
fn unknown_assignee(c: &Connection, id: i64, assignee: Option<&str>) -> Result<Option<String>> {
    let Some(a) = assignee.filter(|a| !a.is_empty() && *a != HUMAN) else { return Ok(None) };
    let known: Vec<String> = c
        .prepare_cached("SELECT id FROM agents ORDER BY last_seen_at DESC LIMIT 8")
        .and_then(|mut st| st.query_map([], |r| r.get(0))?.collect())
        .map_err(db_err)?;
    if known.iter().any(|k| k == a) {
        return Ok(None);
    }
    let known = if known.is_empty() { "none".to_string() } else { known.join(", ") };
    Ok(Some(format!(
        r#"no agent '{a}' has started a session yet, so no briefing shows k{id} until one does (known: {known}); if that is a typo: tasks_update({{"id":"k{id}","assignee":"<agent>"}})"#
    )))
}

/// `session_end`'s `done`: marks these tasks done as `who` and ends their claims, refused like
/// `tasks_update` while another session holds one. Tasks already done are left as they are.
pub(crate) fn finish(c: &Connection, who: &Who, ids: &[String]) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for s in ids {
        let id = task_id(s, crate::session::END_EXAMPLE)?;
        let t = load(c, id)?.ok_or_else(|| not_found(id))?;
        if let Some(lease) = held_by_other(&t, who) {
            let fix = format!("leave k{id} out of done; its holder finishes it");
            return Err(claimed(c, id, lease, who, "only its holder finishes it", fix));
        }
        if t.status != "done" {
            question_guard(&t, who, None)?;
            if human_just_edited(&t) {
                let then = format!(r#"leave k{id} out of done and set it with tasks_update and "if_version":{} if it is still done"#, t.version);
                return Err(human_edited(&t, &then));
            }
            version(c, id, who, "updated")?;
            c.execute(
                "UPDATE tasks SET status = 'done', updated_by = ?2, updated_at = ?3, version = version + 1 WHERE id = ?1",
                params![id, who.agent, now()],
            )
            .map_err(db_err)?;
            let summary = format!("changed k{id} \"{}\": status done", truncate(&t.title, 60));
            util::event(c, who, "task.changed", Some(ItemId::Task(id)), t.project, &summary, None)?;
            release(c, who, &t, "finished")?;
            answered(c, who, &t)?;
        }
        out.push(format!("k{id}"));
    }
    Ok(out)
}

/// Drops the lease on `t`, whoever holds it, and records `task.released` when there was one.
fn release(c: &Connection, who: &Who, t: &Task, why: &str) -> Result<()> {
    let n = c.execute("DELETE FROM locks WHERE resource = ?1", [format!("task:k{}", t.id)]).map_err(db_err)?;
    if n > 0 && t.lease.is_some() {
        let summary = format!("released k{} \"{}\" ({why})", t.id, truncate(&t.title, 60));
        util::event(c, who, "task.released", Some(ItemId::Task(t.id)), t.project, &summary, None)?;
    }
    Ok(())
}

/// Ends every lease session `sid` holds (on `session_end` and auto-close), as `who`.
pub(crate) fn release_session(c: &Connection, who: &Who, sid: i64) -> Result<()> {
    let held: Vec<i64> = c
        .prepare_cached("SELECT CAST(substr(resource, 7) AS INTEGER) FROM locks WHERE holder_session = ?1 AND expires_at > ?2 AND resource LIKE 'task:k%'")
        .and_then(|mut st| st.query_map(params![sid, now()], |r| r.get(0))?.collect())
        .map_err(db_err)?;
    for id in held {
        if let Some(t) = load(c, id)? {
            release(c, who, &t, "session ended")?;
        }
    }
    c.execute("DELETE FROM locks WHERE holder_session = ?1", [sid]).map_err(db_err)?;
    Ok(())
}

pub(crate) fn claim(b: &Brain, ctx: &Ctx, r: Claim) -> Result<(Reply, String)> {
    let id = task_id(&r.id, CLAIM_EXAMPLE)?;
    let minutes = r.minutes.unwrap_or(30);
    if !(1..=240).contains(&minutes) {
        return Err(Error::invalid(format!("minutes must be 1-240 (got {minutes}); claim again to renew")).fix(CLAIM_EXAMPLE));
    }
    let who = Who::of(ctx);
    let release_it = r.release.unwrap_or(false);
    let out = b.write(|tx| {
        require_open(tx, ctx, &who)?;
        let t = load(tx, id)?.ok_or_else(|| not_found(id))?;
        let mut taken_from = None;
        if let Some(lease) = held_by_other(&t, &who) {
            if lease.0 != who.agent || r.takeover != Some(true) {
                let what = if release_it { "only its holder can release it" } else { "wait until then or pick another task" };
                return Err(claimed(tx, id, lease, &who, what, r#"tasks_list({}) shows tasks nobody holds"#.into()));
            }
            taken_from = Some(lease.1);
        }
        if !release_it {
            question_guard(&t, &who, None)?;
        }
        if release_it {
            release(tx, &who, &t, "released")?;
            return Ok(json!({"id": format!("k{id}"), "released": true}));
        }
        if matches!(t.status.as_str(), "done" | "cancelled") {
            return Err(Error::invalid(format!("k{id} is {}; reopen it before claiming", t.status))
                .fix(format!(r#"tasks_update({{"id":"k{id}","status":"open"}})"#)));
        }
        let until = fmt_ts(chrono::Utc::now() + chrono::Duration::minutes(minutes.into()));
        tx.execute(
            "INSERT INTO locks(resource, holder_agent, holder_session, acquired_at, expires_at) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(resource) DO UPDATE SET holder_agent = excluded.holder_agent, holder_session = excluded.holder_session,
               acquired_at = CASE WHEN ?6 THEN locks.acquired_at ELSE excluded.acquired_at END, expires_at = excluded.expires_at",
            params![format!("task:k{id}"), who.agent, who.session, now(), until, t.lease.is_some()],
        )
        .map_err(db_err)?;
        if let Some(old) = taken_from {
            let from = old.map(|s| format!(" from s{s}")).unwrap_or_default();
            let summary = format!("took over k{id} \"{}\"{from} for {minutes} min", truncate(&t.title, 60));
            util::event(tx, &who, "task.claimed", Some(ItemId::Task(id)), t.project, &summary, None)?;
        } else if t.lease.is_none() {
            let mut summary = format!("claimed k{id} \"{}\" for {minutes} min", truncate(&t.title, 60));
            if t.status == "open" {
                version(tx, id, &who, "claimed")?;
                tx.execute(
                    "UPDATE tasks SET status = 'in_progress', updated_by = ?2, updated_at = ?3, version = version + 1 WHERE id = ?1",
                    params![id, who.agent, now()],
                )
                .map_err(db_err)?;
                summary += ", now in_progress";
            }
            util::event(tx, &who, "task.claimed", Some(ItemId::Task(id)), t.project, &summary, None)?;
        }
        let mut out = json!({"id": format!("k{id}"), "claimed_by": who.agent, "expires_at": until});
        let wait: String = tx.query_row(&format!("SELECT {WAITS_FOR} FROM tasks t WHERE t.id = ?1"), [id], |r| r.get(0)).map_err(db_err)?;
        let wait = strings(&wait);
        if !wait.is_empty() {
            out["waits_for"] = wait.into();
        }
        Ok(out)
    })?;
    let what = if release_it { "released" } else { "claimed" };
    Ok((Reply::Json(out), format!("tasks_claim k{id} {what}")))
}

pub(crate) fn list(b: &Brain, ctx: &Ctx, r: List) -> Result<(Reply, String)> {
    let limit = r.limit.unwrap_or(10).clamp(1, 50) as i64;
    let offset = match r.cursor.as_deref() {
        None => 0,
        Some(c) => c.strip_prefix('o').and_then(|n| n.parse::<i64>().ok()).ok_or_else(|| {
            Error::invalid(format!("cursor '{c}' was not issued by tasks_list; pass next_cursor from the previous response")).fix(LIST_EXAMPLE)
        })?,
    };
    let statuses: Vec<&str> = match r.status.as_deref() {
        Some(s) if !s.is_empty() => s.iter().map(|s| s.as_str()).collect(),
        _ => OPEN.to_vec(),
    };
    let me = ctx.agent_id().unwrap_or_default();
    let (tasks, more) = b.0.store.read(|c| {
        let project = match r.project.as_deref().map(str::trim) {
            Some("*") => None,
            p => project(c, ctx.project_id, p)?,
        };
        let mut st = c
            .prepare_cached(&format!(
                "SELECT t.id, t.title, t.status, t.priority, t.assignee, l.holder_agent, e.name, {WAITS_FOR}, t.labels
                 FROM tasks t LEFT JOIN entities e ON e.id = t.project_id
                 LEFT JOIN locks l ON l.resource = 'task:k' || t.id AND l.expires_at > ?1
                 WHERE t.deleted_at IS NULL AND t.status IN (SELECT value FROM json_each(?2))
                   AND (?3 IS NULL OR t.project_id = ?3) AND (?4 IS NULL OR t.assignee = ?4)
                   AND (NOT ?5 OR t.assignee = ?6 OR l.holder_agent = ?6)
                 ORDER BY t.priority, t.id LIMIT ?7 OFFSET ?8"
            ))
            .map_err(db_err)?;
        let args = params![
            now(),
            serde_json::to_string(&statuses)?,
            project,
            r.assignee.as_deref().map(slug),
            r.mine.unwrap_or(false),
            me,
            limit + 1,
            offset
        ];
        let mut rows: Vec<Value> = st
            .query_map(args, |r| {
                let mut o = Map::new();
                o.insert("id".into(), format!("k{}", r.get::<_, i64>(0)?).into());
                o.insert("title".into(), r.get::<_, String>(1)?.into());
                o.insert("status".into(), r.get::<_, String>(2)?.into());
                o.insert("priority".into(), r.get::<_, i64>(3)?.into());
                for (i, k) in [(4, "assignee"), (5, "claimed_by"), (6, "project")] {
                    if let Some(v) = r.get::<_, Option<String>>(i)? {
                        o.insert(k.into(), v.into());
                    }
                }
                let wait = strings(&r.get::<_, String>(7)?);
                if !wait.is_empty() {
                    o.insert("waits_for".into(), wait.into());
                }
                let labels = strings(&r.get::<_, String>(8)?);
                if !labels.is_empty() {
                    o.insert("labels".into(), labels.into());
                }
                Ok(Value::Object(o))
            })
            .map_err(db_err)?
            .collect::<rusqlite::Result<_>>()
            .map_err(db_err)?;
        let more = rows.len() as i64 > limit;
        rows.truncate(limit as usize);
        Ok((rows, more))
    })?;
    let n = tasks.len();
    let mut out = json!({"tasks": tasks});
    if more {
        out["next_cursor"] = format!("o{}", offset + n as i64).into();
    }
    Ok((Reply::Json(out), format!("tasks_list -> {n} tasks")))
}

/// The briefing's "Open tasks": tasks assigned to `agent` first, then unassigned ones in
/// `project` (in every project without one), by priority; with `whole`, every open task of
/// `project`. The human's questions have a section of their own ([`questions`]). Lines and the
/// total.
pub(crate) fn briefing_lines(c: &Connection, agent: Option<&str>, project: Option<i64>, whole: bool) -> Result<(Vec<String>, usize)> {
    let mut st = c
        .prepare_cached(&format!(
            "SELECT t.id, t.title, t.status, t.priority, t.assignee, l.holder_agent, e.name, t.project_id, count(*) OVER () AS total,
                    {WAITS_FOR} AS waits
             FROM tasks t LEFT JOIN entities e ON e.id = t.project_id
             LEFT JOIN locks l ON l.resource = 'task:k' || t.id AND l.expires_at > ?1
             WHERE t.deleted_at IS NULL AND t.status IN ('open', 'in_progress', 'blocked')
               AND (t.assignee = ?2 OR ((?4 OR t.assignee IS NULL) AND (?3 IS NULL OR t.project_id = ?3)))
               AND 'question' NOT IN (SELECT value FROM json_each(t.labels))
             ORDER BY t.assignee IS NOT ?2, t.priority, t.id LIMIT 8"
        ))
        .map_err(db_err)?;
    let mut total = 0usize;
    let lines = st
        .query_map(params![now(), agent, project, whole], |r| {
            total = r.get::<_, i64>("total")? as usize;
            let mut tags = vec![format!("P{}", r.get::<_, i64>(3)?)];
            if let Some(p) = r.get::<_, Option<String>>(6)?.filter(|_| r.get::<_, Option<i64>>(7).ok().flatten() != project) {
                tags.push(line(&p, 40));
            }
            match r.get::<_, Option<String>>(4)? {
                Some(a) if Some(a.as_str()) == agent => tags.push("for you".into()),
                Some(a) => tags.push(format!("for {a}")),
                None => {}
            }
            let status: String = r.get(2)?;
            if status != "open" {
                tags.push(status);
            }
            if let Some(h) = r.get::<_, Option<String>>(5)? {
                tags.push(format!("claimed by {h}"));
            }
            let wait = strings(&r.get::<_, String>("waits")?);
            if !wait.is_empty() {
                tags.push(format!("waits for {}", wait.join(", ")));
            }
            Ok(format!("- k{} {} ({})", r.get::<_, i64>(0)?, line(&r.get::<_, String>(1)?, 120), tags.join(" · ")))
        })
        .map_err(db_err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(db_err)?;
    Ok((lines, total))
}

/// `brain_get` for a task: the row, its live claim, and `history`/`version` like memories.
pub(crate) fn get(c: &Connection, id: i64) -> Result<Map<String, Value>> {
    let row = c
        .prepare_cached(
            "SELECT t.title, t.body, t.status, t.priority, t.assignee, t.project_id, e.name, t.depends_on, t.created_by,
                    t.session_id, t.created_at, t.updated_by, t.updated_at, t.version, t.deleted_at, t.deleted_reason,
                    l.holder_agent, l.holder_session, l.expires_at, t.labels
             FROM tasks t LEFT JOIN entities e ON e.id = t.project_id
             LEFT JOIN locks l ON l.resource = 'task:k' || t.id AND l.expires_at > ?2
             WHERE t.id = ?1",
        )
        .and_then(|mut st| {
            st.query_row(params![id, now()], |r| {
                let mut o = Map::new();
                o.insert("id".into(), format!("k{id}").into());
                for (i, k) in [(0, "title"), (1, "body"), (2, "status")] {
                    o.insert(k.into(), r.get::<_, String>(i)?.into());
                }
                o.insert("priority".into(), r.get::<_, i64>(3)?.into());
                if let Some(a) = r.get::<_, Option<String>>(4)? {
                    o.insert("assignee".into(), a.into());
                }
                if let Some(p) = r.get::<_, Option<i64>>(5)? {
                    o.insert("project".into(), json!({"id": format!("e{p}"), "name": r.get::<_, Option<String>>(6)?}));
                }
                let deps: Vec<String> = serde_json::from_str(&r.get::<_, String>(7)?).unwrap_or_default();
                if !deps.is_empty() {
                    o.insert("depends_on".into(), deps.into());
                }
                let labels = strings(&r.get::<_, String>(19)?);
                if !labels.is_empty() {
                    o.insert("labels".into(), labels.into());
                }
                o.insert("created_by".into(), r.get::<_, String>(8)?.into());
                if let Some(s) = r.get::<_, Option<i64>>(9)? {
                    o.insert("session".into(), format!("s{s}").into());
                }
                for (i, k) in [(10, "created_at"), (11, "updated_by"), (12, "updated_at")] {
                    o.insert(k.into(), r.get::<_, String>(i)?.into());
                }
                o.insert("version".into(), r.get::<_, i64>(13)?.into());
                for (i, k) in [(14, "deleted_at"), (15, "deleted_reason")] {
                    if let Some(v) = r.get::<_, Option<String>>(i)? {
                        o.insert(k.into(), v.into());
                    }
                }
                if let Some(a) = r.get::<_, Option<String>>(16)? {
                    let s = r.get::<_, Option<i64>>(17)?.map(|s| format!("s{s}"));
                    o.insert("claim".into(), json!({"by": a, "session": s, "expires_at": r.get::<_, String>(18)?}));
                }
                Ok(o)
            })
            .optional()
        })
        .map_err(db_err)?;
    row.ok_or_else(|| {
        Error::not_found(format!("k{id} not found: it never existed")).fix(LIST_EXAMPLE)
    })
}

/// Query of `GET /api/tasks`.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskList {
    /// Project id (e7) or name; default: every project.
    pub project: Option<String>,
    /// Comma-separated statuses; default: every status but cancelled.
    pub status: Option<String>,
    /// Only tasks assigned to this agent id.
    pub assignee: Option<String>,
    /// Only tasks with this label, e.g. `question`.
    pub label: Option<String>,
    /// Words that must each be in the title or the body (case-insensitive for ASCII).
    pub query: Option<String>,
    /// 1-500, default 200.
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}

/// Body of `POST /api/tasks` (`title` required) and `PATCH /api/tasks/{id}`: only the fields to
/// set.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskPatch {
    pub title: Option<String>,
    pub body: Option<String>,
    pub status: Option<Status>,
    /// 1 (urgent) to 5 (someday).
    pub priority: Option<u8>,
    /// Agent id; `""` unassigns.
    pub assignee: Option<String>,
    /// Project id (e7) or name.
    pub project: Option<String>,
    /// Task ids this one waits for, e.g. `["k3"]`.
    pub depends_on: Option<Vec<String>>,
    /// Replaces the labels, e.g. `["question"]`.
    pub labels: Option<Vec<String>>,
    /// The version the form showed: a Conflict when the task changed since.
    pub if_version: Option<i64>,
}

/// Body of `POST /api/ask`: a question from the human for one agent.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ask {
    /// The agent's id, e.g. `claude-code`.
    pub agent: String,
    /// 1-2000 chars.
    pub question: String,
    /// Project id (e7) or name the question is about.
    pub project: Option<String>,
}

/// Columns of a task as the human's API shows it ([`human_row`]).
const HUMAN_COLS: &str = "t.id, t.title, t.body, t.status, t.priority, t.assignee, t.project_id, e.name, t.labels, t.depends_on,
    l.holder_agent, l.holder_session, l.expires_at, t.created_by, t.created_at, t.updated_by, t.updated_at, t.version";

/// Joins for [`HUMAN_COLS`]; `?1` is now.
const HUMAN_FROM: &str = "FROM tasks t LEFT JOIN entities e ON e.id = t.project_id
    LEFT JOIN locks l ON l.resource = 'task:k' || t.id AND l.expires_at > ?1";

/// `{id, title, body, status, priority, assignee, project: {id, name} | null, labels,
/// depends_on, waits_for, claim: {by, session, expires_at} | null, created_by, created_at,
/// updated_by, updated_at, version}`; the [`WAITS_FOR`] array is the last column.
fn human_row(r: &rusqlite::Row) -> rusqlite::Result<Value> {
    let claim = match r.get::<_, Option<String>>(10)? {
        Some(by) => json!({"by": by, "session": r.get::<_, Option<i64>>(11)?.map(|s| format!("s{s}")), "expires_at": r.get::<_, String>(12)?}),
        None => Value::Null,
    };
    Ok(json!({
        "id": format!("k{}", r.get::<_, i64>(0)?),
        "title": r.get::<_, String>(1)?,
        "body": r.get::<_, String>(2)?,
        "status": r.get::<_, String>(3)?,
        "priority": r.get::<_, i64>(4)?,
        "assignee": r.get::<_, Option<String>>(5)?,
        "project": crate::human::item_ref('e', r.get(6)?, r.get(7)?),
        "labels": strings(&r.get::<_, String>(8)?),
        "depends_on": strings(&r.get::<_, String>(9)?),
        "waits_for": strings(&r.get::<_, String>(18)?),
        "claim": claim,
        "created_by": r.get::<_, String>(13)?,
        "created_at": r.get::<_, String>(14)?,
        "updated_by": r.get::<_, String>(15)?,
        "updated_at": r.get::<_, String>(16)?,
        "version": r.get::<_, i64>(17)?,
    }))
}

/// One of the human's open questions to an agent.
pub(crate) struct Question {
    pub id: i64,
    pub title: String,
    pub asked_at: String,
    /// The title cut the question: the body holds it whole (only the human sets it until the
    /// answer replaces it).
    pub cut: bool,
}

impl Question {
    /// The question as one line, pointing at its whole text when the title cut it.
    pub(crate) fn text(&self) -> String {
        let whole = if self.cut { format!(r#" (whole question: brain_get({{"id":"k{}"}}))"#, self.id) } else { String::new() };
        format!("{}{whole}", line(&self.title, 200))
    }
}

/// The human's open questions to `agent`, oldest first, for its briefing and the hint on its
/// next tool reply.
pub(crate) fn questions(c: &Connection, agent: &str) -> Result<Vec<Question>> {
    c.prepare_cached(
        "SELECT id, title, created_at, body <> '' FROM tasks
         WHERE assignee = ?1 AND status IN ('open', 'in_progress', 'blocked') AND deleted_at IS NULL
           AND 'question' IN (SELECT value FROM json_each(labels))
         ORDER BY id LIMIT 20",
    )
    .and_then(|mut st| st.query_map([agent], |r| Ok(Question { id: r.get(0)?, title: r.get(1)?, asked_at: r.get(2)?, cut: r.get(3)? }))?.collect())
    .map_err(db_err)
}

/// `(+2 more: k14 k15; brain_get({"id":"k14"}) reads one)` for questions not named yet: their
/// ids, since every list call filters by project or ranks them among tasks. `rest` is not empty.
pub(crate) fn more_questions(rest: &[i64]) -> String {
    let ids: Vec<String> = rest.iter().map(|id| format!("k{id}")).collect();
    format!(r#"(+{} more: {}; brain_get({{"id":"{}"}}) reads one)"#, ids.len(), ids.join(" "), ids[0])
}

/// The call that answers question `id`.
pub(crate) fn answer_call(id: i64) -> String {
    format!(r#"tasks_update({{"id":"k{id}","body":"<your answer>","status":"done"}})"#)
}

fn human_task_id(id: &str) -> Result<i64> {
    match id.parse::<ItemId>() {
        Ok(ItemId::Task(n)) => Ok(n),
        _ => Err(Error::invalid(format!("'{id}' is not a task id")).fix("pass a task id like k12 from GET /api/tasks")),
    }
}

impl TaskPatch {
    fn into_update(self, id: Option<String>) -> (Update, Option<Vec<String>>) {
        let u = Update {
            id,
            title: self.title,
            body: self.body,
            status: self.status,
            priority: self.priority,
            assignee: self.assignee,
            project: self.project,
            depends_on: self.depends_on,
            if_version: self.if_version,
        };
        (u, self.labels)
    }
}

impl Brain {
    /// `{"tasks":[…], "next_cursor"}` (rows as [`human_row`]), by priority then id; paged by
    /// offset (`o200`).
    pub fn tasks(&self, q: TaskList) -> Result<Value> {
        let limit = limit(q.limit, 200, 500);
        let offset = cursor(q.cursor.as_deref(), 'o')?.unwrap_or(0);
        let statuses: Vec<String> = match q.status.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            None => ["open", "in_progress", "blocked", "done"].map(String::from).to_vec(),
            Some(list) => list
                .split(',')
                .map(|s| {
                    let s = s.trim();
                    serde_json::from_value::<Status>(Value::from(s)).map(|st| st.as_str().to_string()).map_err(|_| {
                        Error::invalid(format!("unknown task status '{s}'")).fix("use any of: open, in_progress, blocked, done, cancelled")
                    })
                })
                .collect::<Result<_>>()?,
        };
        let words: Vec<String> = q.query.as_deref().unwrap_or("").split_whitespace().map(crate::human::like_pattern).collect();
        let rows = self.0.store.read(|c| {
            let project = project(c, None, q.project.as_deref())?;
            let sql = format!(
                "SELECT {HUMAN_COLS}, {WAITS_FOR} {HUMAN_FROM}
                 WHERE t.deleted_at IS NULL AND t.status IN (SELECT value FROM json_each(?2))
                   AND (?3 IS NULL OR t.project_id = ?3) AND (?4 IS NULL OR t.assignee = ?4)
                   AND (?5 IS NULL OR ?5 IN (SELECT value FROM json_each(t.labels)))
                   AND NOT EXISTS (SELECT 1 FROM json_each(?6) w WHERE t.title NOT LIKE w.value ESCAPE '\\' AND t.body NOT LIKE w.value ESCAPE '\\')
                 ORDER BY t.priority, t.id LIMIT ?7 OFFSET ?8"
            );
            let mut st = c.prepare_cached(&sql).map_err(db_err)?;
            let args = params![
                now(),
                serde_json::to_string(&statuses)?,
                project,
                q.assignee.as_deref().map(slug),
                q.label.as_deref().map(util::norm_tag),
                serde_json::to_string(&words)?,
                limit + 1,
                offset
            ];
            st.query_map(args, human_row).map_err(db_err)?.collect::<rusqlite::Result<Vec<_>>>().map_err(db_err)
        })?;
        let more = rows.len() as i64 > limit;
        let rows: Vec<Value> = rows.into_iter().take(limit as usize).collect();
        Ok(json!({"tasks": rows, "next_cursor": more.then(|| format!("o{}", offset + limit))}))
    }

    /// One task as in [`Brain::tasks`] plus `history: [{version, changed_by, changed_at, reason,
    /// data}]` (replaced versions, newest first).
    pub fn task(&self, id: &str) -> Result<Value> {
        let n = human_task_id(id)?;
        self.0.store.read(|c| {
            let sql = format!("SELECT {HUMAN_COLS}, {WAITS_FOR} {HUMAN_FROM} WHERE t.id = ?2 AND t.deleted_at IS NULL");
            let row = c.prepare_cached(&sql).and_then(|mut st| st.query_row(params![now(), n], human_row).optional()).map_err(db_err)?;
            let mut o = row.ok_or_else(|| not_found(n).fix("reload the task board"))?;
            o["history"] = crate::human::history(c, &format!("k{n}"))?;
            Ok(o)
        })
    }

    /// Creates a task as the human: `{id, action, version, note?}`.
    pub fn human_create_task(&self, p: TaskPatch) -> Result<Value> {
        self.human("api.task.create", serde_json::to_value(&p)?, |who| {
            let (u, labels) = p.into_update(None);
            apply(self, who, None, u, labels).map(|(v, _)| v)
        })
    }

    /// Changes a task as the human, whoever holds its claim: `{id, action, version, note?}`.
    pub fn human_patch_task(&self, id: &str, p: TaskPatch) -> Result<Value> {
        let n = human_task_id(id)?;
        let mut args = serde_json::to_value(&p)?;
        args["id"] = id.into();
        self.human("api.task.patch", args, |who| {
            let (u, labels) = p.into_update(Some(format!("k{n}")));
            apply(self, who, None, u, labels).map(|(v, _)| v)
        })
    }

    /// Ends the live claim on a task (a stale lease of a crashed agent): `{id, released, was}`
    /// (`was`: who held it until when).
    pub fn human_release_task(&self, id: &str) -> Result<Value> {
        let n = human_task_id(id)?;
        self.human("api.task.release", json!({"id": id}), |who| {
            self.write(|tx| {
                let t = load(tx, n)?.ok_or_else(|| not_found(n).fix("reload the task board"))?;
                let Some(lease) = &t.lease else {
                    return Err(Error::new(ErrorCode::Conflict, format!("k{n} has no live claim (it may have just expired or been released)"))
                        .fix("reload the task board"));
                };
                let was = holder(lease);
                release(tx, who, &t, "released by the human")?;
                Ok(json!({"id": format!("k{n}"), "released": true, "was": was}))
            })
        })
    }

    /// Asks `agent` a question: a task assigned to it, labelled `question`, priority 2. The
    /// agent's next tool reply carries a one-line hint naming it, its briefing lists it, and it
    /// answers with `tasks_update` (body + done). `{id, agent, status}`.
    pub fn human_ask(&self, a: Ask) -> Result<Value> {
        self.human("api.ask", serde_json::to_value(&a)?, |who| {
            let agent = slug(&a.agent);
            let q = a.question.trim();
            let n = q.chars().count();
            if !(1..=2000).contains(&n) {
                return Err(Error::invalid(format!("the question is {n} chars; ask in 1-2000")).fix("type the question, then send it again"));
            }
            let known: Vec<String> = self.0.store.read(|c| {
                c.prepare_cached("SELECT id FROM agents ORDER BY last_seen_at DESC")
                    .and_then(|mut st| st.query_map([], |r| r.get(0))?.collect())
                    .map_err(db_err)
            })?;
            if agent == HUMAN || !known.contains(&agent) {
                let list = if known.is_empty() { "none has connected yet".to_string() } else { known.join(", ") };
                return Err(Error::not_found(format!("no agent '{}' has connected to this brain", a.agent))
                    .fix(format!("ask one of the agents GET /api/agents lists: {list}")));
            }
            // The title is one line of at most 200 chars; the body keeps the question as typed
            // when that changed it, until the answer replaces it.
            let title = line(q, 200);
            let body = if title == q { String::new() } else { q.to_string() };
            let u = Update {
                id: None,
                title: Some(title),
                body: Some(body),
                status: None,
                priority: Some(2),
                assignee: Some(agent.clone()),
                project: a.project.clone(),
                depends_on: None,
                if_version: None,
            };
            let (out, _) = apply(self, who, None, u, Some(vec![QUESTION.to_string()]))?;
            Ok(json!({"id": out["id"], "agent": agent, "status": "open"}))
        })
    }

    /// Where a question stands: `{id, agent, question, status, answered, answer, answered_by,
    /// answered_at}`. `answer` is the task's body once an agent set it done (null before).
    pub fn ask_state(&self, id: &str) -> Result<Value> {
        let n = human_task_id(id)?;
        self.0.store.read(|c| {
            type Row = (String, String, String, Option<String>, String, i64, String, String);
            let row: Option<Row> = c
                .query_row(
                    "SELECT title, body, status, assignee, labels, version, updated_by, updated_at FROM tasks WHERE id = ?1 AND deleted_at IS NULL",
                    [n],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?)),
                )
                .optional()
                .map_err(db_err)?;
            let Some((title, body, status, agent, _labels, version, by, at)) = row.filter(|r| is_question(&r.4)) else {
                return Err(Error::not_found(format!("k{n} is not a question of the human's")).fix("pass the id POST /api/ask returned"));
            };
            // The question as asked: version 1's body when the title had to cut it.
            let first: (String, String) = if version == 1 {
                (title.clone(), body.clone())
            } else {
                let data: Option<String> = c
                    .query_row("SELECT data FROM memory_versions WHERE item_id = ?1 AND version = 1", [format!("k{n}")], |r| r.get(0))
                    .optional()
                    .map_err(db_err)?;
                let d: Value = data.and_then(|d| serde_json::from_str(&d).ok()).unwrap_or_default();
                (d["title"].as_str().unwrap_or(&title).to_string(), d["body"].as_str().unwrap_or_default().to_string())
            };
            let question = if first.1.is_empty() { first.0 } else { first.1.clone() };
            let answered = status == "done" && by != HUMAN;
            let answer = (answered && body != first.1).then_some(body);
            Ok(json!({
                "id": format!("k{n}"),
                "agent": agent,
                "question": question,
                "status": status,
                "answered": answered,
                "answer": answer,
                "answered_by": answered.then_some(&by),
                "answered_at": answered.then_some(&at),
            }))
        })
    }

    /// On `ctx`'s replies: a one-line hint naming the oldest of the human's questions to its
    /// agent that this connection was not told about yet (`session_start` counts the ones its
    /// briefing showed as told).
    pub(crate) fn ask_hint(&self, ctx: &mut Ctx, tool: &str, reply: Reply) -> Reply {
        let Some(agent) = ctx.agent_id.clone().filter(|_| ctx.session_id.is_some() && tool != "session_start") else { return reply };
        let qs = match self.0.store.read(|c| questions(c, &agent)) {
            Ok(q) => q,
            Err(e) => {
                tracing::warn!("questions for {agent}: {e}");
                return reply;
            }
        };
        let new: Vec<&Question> = qs.iter().filter(|q| !ctx.hinted.contains(&q.id)).collect();
        let Some(q) = new.first() else { return reply };
        ctx.hinted.push(q.id);
        let rest: Vec<i64> = new[1..].iter().map(|q| q.id).collect();
        let more = if rest.is_empty() { String::new() } else { format!(" {}", more_questions(&rest)) };
        let hint = format!("The human asks (k{}): {} Answer with {}{more}", q.id, q.text(), answer_call(q.id));
        match reply {
            Reply::Json(Value::Object(mut m)) => {
                m.insert("human_asks".into(), hint.into());
                Reply::Json(Value::Object(m))
            }
            Reply::Text(t) => Reply::Text(format!("{t}\n\n{hint}")),
            other => other,
        }
    }
}
