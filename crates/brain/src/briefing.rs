//! Read-only Markdown views: the session briefing, resources and prompts.

use agentsuite_core::{Error, ItemId, Result, local_short, truncate, untrusted};
use agentsuite_store::{db_err, rusqlite};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Map, Value};

use crate::session::END_EXAMPLE;
use crate::util::{self, line};
use crate::{Brain, Ctx};

/// Hard cap for the briefing (~1,500 tokens).
pub(crate) const BRIEFING_MAX: usize = 6000;

const HOW_TO: &str = "\n## How to use
- brain_search({\"query\":\"...\"}) before re-deriving anything; brain_get({\"id\":\"m3\"}) for full text.
- brain_remember({\"text\":\"...\",\"kind\":\"decision\"}) as soon as you learn or decide something durable.
- brain_link({\"entities\":[{\"name\":\"...\",\"kind\":\"person\"}]}) records projects, people and how they relate.
- tasks_claim({\"id\":\"k3\"}) before you work on a task; files_read/files_write for the project's workspace.
- session_end({\"summary\":\"...\",\"learned\":[\"...\"],\"done\":[\"k3\"],\"next\":[\"...\"]}) before you finish; suite_help({\"tool\":\"...\"}) explains any tool.
";

impl Brain {
    /// The compact Markdown briefing `session_start` returns (also `agentsuite://briefing`).
    pub fn briefing(&self, ctx: &Ctx) -> Result<String> {
        self.brief(ctx).map(|(text, _)| text)
    }

    /// [`Brain::briefing`] and the ids of the human's questions it showed (`k12` as 12).
    pub(crate) fn brief(&self, ctx: &Ctx) -> Result<(String, Vec<i64>)> {
        let mode = match self.0.embed.keyword_reason() {
            None => "Search: hybrid (keyword + semantic).\n".to_string(),
            Some(r) => format!("Search: keyword-only ({r}).\n"),
        };
        let head = match ctx.session_id {
            Some(s) => format!(
                "# AgentSuite briefing\nSession s{s} · agent {} · scopes {}\nEnvironments: {}.\n",
                ctx.agent_id.as_deref().unwrap_or("?"),
                ctx.scopes.join(" "),
                self.env_runtime()
            ),
            None => format!("# AgentSuite briefing\nNo session yet: {}\n", crate::session::START_EXAMPLE),
        };
        // What follows is brain content: a key made for files alone must not read it here.
        if ctx.session_id.is_some() && !ctx.scopes.iter().any(|s| s == "brain:read") {
            return Ok((format!(
                "{head}The rest of the briefing (core profile, projects, recent activity, open tasks, inbox) needs scope brain:read, \
                 which this agent has not been granted. The tools your scopes allow work as usual; suite_help({{}}) explains them.\n"
            ), Vec::new()));
        }
        let (out, newest, told) = self.0.store.read(|c| {
            let mut out = head;
            out += &mode;
            let before = out.len();
            let told = match ctx.agent_id.as_deref() {
                Some(agent) => asks(c, &mut out, agent, 700)?,
                None => Vec::new(),
            };
            let asked = out.len() - before;
            let mut listed = core(c, &mut out, 1400)?;
            if let Some(p) = ctx.project_id {
                let more = project(c, &mut out, p, &listed, 900)?;
                listed.extend(more);
            }
            active_projects(c, &mut out, ctx.project_id, 600)?;
            // The questions' room comes out of the news, so the sections stay within the cap.
            recent(c, &mut out, ctx.session_id, &listed, 1000usize.saturating_sub(asked))?;
            open_tasks(c, &mut out, ctx.agent_id.as_deref(), ctx.project_id, false, 800)?;
            // Last before How to use, in what is left: cap() never cuts an item it marks seen.
            let room = BRIEFING_MAX.saturating_sub(out.len() + HOW_TO.len());
            let newest = inbox(c, &mut out, ctx.agent_id.as_deref(), room.min(500))?;
            out += HOW_TO;
            Ok((cap(out, BRIEFING_MAX), newest, told))
        })?;
        if let (Some(agent), Some(newest)) = (ctx.agent_id.as_deref(), newest) {
            let res = self.write(|tx| {
                tx.execute(
                    "INSERT INTO inbox_seen(agent_id, last_seen) VALUES (?1, ?2)
                     ON CONFLICT(agent_id) DO UPDATE SET last_seen = max(last_seen, excluded.last_seen)",
                    params![agent, newest],
                )
                .map(drop)
                .map_err(db_err)
            });
            // Only means the same items show once more.
            if let Err(e) = res {
                tracing::warn!("inbox_seen for {agent}: {e}");
            }
        }
        Ok((out, told))
    }

    /// Reads `agentsuite://briefing`, `agentsuite://profile`, `agentsuite://project/{id}` or
    /// `agentsuite://entity/{id}` (id or name), gated and audited like a read tool: a credential
    /// needs its open session and `brain:read`.
    pub fn resource(&self, ctx: &mut Ctx, uri: &str) -> Result<String> {
        self.view(ctx, "resources/read", uri, |b, ctx| b.render_resource(ctx, uri))
    }

    /// Renders a prompt: `resume-project` (arg `project`), `daily-review` or `handoff`, gated and
    /// audited like [`Brain::resource`].
    pub fn prompt(&self, ctx: &mut Ctx, name: &str, args: Map<String, Value>) -> Result<String> {
        self.view(ctx, "prompts/get", name, |b, ctx| b.render_prompt(ctx, name, args))
    }

    fn render_resource(&self, ctx: &Ctx, uri: &str) -> Result<String> {
        let unknown = || {
            Error::not_found(format!("unknown resource '{uri}'"))
                .fix("agentsuite://briefing, agentsuite://profile, agentsuite://project/{id}, agentsuite://entity/{id}")
        };
        let rest = uri.strip_prefix("agentsuite://").ok_or_else(unknown)?;
        match rest {
            "briefing" => self.briefing(ctx),
            "profile" => self.0.store.read(|c| {
                let mut out = String::from("# Profile (core layer)\n");
                core(c, &mut out, BRIEFING_MAX - 100)?;
                Ok(cap(out, BRIEFING_MAX))
            }),
            _ => {
                let id = rest.strip_prefix("project/").or_else(|| rest.strip_prefix("entity/")).ok_or_else(unknown)?;
                self.0.store.read(|c| {
                    let (id, _) = util::resolve_entity(c, &percent_decode(id))?;
                    entity_page(c, id)
                })
            }
        }
    }

    fn render_prompt(&self, ctx: &Ctx, name: &str, args: Map<String, Value>) -> Result<String> {
        match name {
            "resume-project" => {
                let p = args.get("project").and_then(Value::as_str).filter(|p| !p.trim().is_empty()).ok_or_else(|| {
                    Error::invalid("resume-project needs the project argument (id or name)").fix("prompts/get resume-project with {\"project\":\"webapp\"}")
                })?;
                self.0.store.read(|c| {
                    let (id, name) = util::resolve_entity(c, p)?;
                    let mut out = format!("Resume work on project {name} (e{id}).\n\n{}", entity_page(c, id)?);
                    open_tasks(c, &mut out, None, Some(id), true, 1000)?;
                    out += &format!(
                        "\nWhat to do:
1. If you have no session yet: session_start({{\"agent_name\":\"<your name>\",\"model\":\"<model id>\",\"project\":\"e{id}\"}}).
2. Read the status, memories and next steps above; brain_get any id for full text, brain_search for more.
3. Continue the most important open item; brain_remember facts and decisions as you go.
4. Before finishing: session_end with summary, learned, decided and concrete next steps.\n"
                    );
                    Ok(cap(out, 8000))
                })
            }
            "daily-review" => self.0.store.read(|c| {
                let today = chrono::Utc::now().date_naive();
                let since = agentsuite_core::fmt_ts(today.and_hms_opt(0, 0, 0).expect("midnight").and_utc());
                let mut out = format!("Daily review for {today}.\n");
                let mut st = c
                    .prepare("SELECT ts, agent_id, summary FROM events WHERE ts >= ?1 AND type NOT IN ('tool.called', 'note') ORDER BY id DESC LIMIT 40")
                    .map_err(db_err)?;
                let lines: Vec<String> = st
                    .query_map([since], |r| Ok(event_line(&r.get::<_, String>(0)?, r.get(1)?, &r.get::<_, String>(2)?)))
                    .map_err(db_err)?
                    .collect::<rusqlite::Result<_>>()
                    .map_err(db_err)?;
                let n = lines.len();
                section(&mut out, "Today's timeline", &lines, n, 3500, &format!(r#"timeline_query({{"since":"{today}"}})"#));
                let digest: Option<(i64, String)> = c
                    .query_row("SELECT id, text FROM memories WHERE kind = 'digest' AND deleted_at IS NULL ORDER BY id DESC LIMIT 1", [], |r| {
                        Ok((r.get(0)?, r.get(1)?))
                    })
                    .optional()
                    .map_err(db_err)?;
                if let Some((id, text)) = digest {
                    out += &format!("\n## Latest digest (m{id})\n{}\n", truncate(&text, 1500));
                }
                out += r#"
Please:
1. Look for duplicate or overlapping memories (brain_search the topics above). Keep the best one, update it with brain_remember({"id":"m..","text":"..."}), and brain_forget the others with a reason.
2. Promote durable lessons and how-tos: brain_remember({"text":"...","kind":"lesson","importance":4}).
3. Update project statuses: brain_link({"entities":[{"name":"...","kind":"project","status":"..."}]}).
4. Finish with session_end, leaving next steps.
"#;
                Ok(out)
            }),
            "handoff" => {
                let session = ctx.session_id.map(|s| format!(" (session s{s})")).unwrap_or_default();
                Ok(format!(
                    "You are handing off this work. Call session_end now{session} so the next agent can continue without asking you anything:
- summary: what you did and where things stand, 1-3 sentences.
- learned: each durable fact or lesson as its own item (a string, or {{\"text\",\"kind\",\"tags\"}}).
- decided: each decision with its reason.
- next: concrete, ordered next steps naming files, ids and commands.
Example: {END_EXAMPLE}\n"
                ))
            }
            _ => Err(Error::not_found(format!("unknown prompt '{name}'")).fix("prompts: resume-project(project), daily-review, handoff")),
        }
    }
}

/// Appends `## title` and as many `lines` as fit in `budget` bytes; if any of `total` are left
/// out, ends with `(+N more: <call>)`. Returns how many lines it showed.
fn section(out: &mut String, title: &str, lines: &[String], total: usize, budget: usize, more: &str) -> usize {
    let mut s = format!("\n## {title}\n");
    let reserve = more.len() + 24;
    let mut shown = 0;
    for l in lines {
        if s.len() + l.len() + 1 + reserve > budget {
            break;
        }
        s += l;
        s.push('\n');
        shown += 1;
    }
    if shown < total {
        s += &format!("(+{} more: {more})\n", total - shown);
    }
    out.push_str(&s);
    shown
}

/// Final guard: cuts at a line break so the text never exceeds `max` bytes.
fn cap(mut s: String, max: usize) -> String {
    if s.len() <= max {
        return s;
    }
    let mut i = max - 4;
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    let cut = s[..i].rfind('\n').unwrap_or(i);
    s.truncate(cut);
    s.push_str("\n…\n");
    s
}

/// Rows of `(line, total)` where the query yields a line and `count(*) OVER ()`.
fn lines(c: &Connection, sql: &str, args: impl rusqlite::Params, mut f: impl FnMut(&rusqlite::Row) -> rusqlite::Result<String>) -> Result<(Vec<String>, usize)> {
    let mut st = c.prepare_cached(sql).map_err(db_err)?;
    let mut total = 0usize;
    let rows: Vec<String> = st
        .query_map(args, |r| {
            total = r.get::<_, i64>("total")? as usize;
            f(r)
        })
        .map_err(db_err)?
        .collect::<rusqlite::Result<_>>()
        .map_err(db_err)?;
    Ok((rows, total))
}

/// Core layer: profile/preference/focus or pinned, never untrusted or flagged. Returns the ids
/// (`m7`) of the memories it showed.
fn core(c: &Connection, out: &mut String, budget: usize) -> Result<Vec<String>> {
    let mut ids = Vec::new();
    let (lines, total) = lines(
        c,
        "SELECT id, kind, text, count(*) OVER () AS total FROM memories
         WHERE deleted_at IS NULL AND source <> 'untrusted' AND review IS NULL
           AND (kind IN ('profile', 'preference', 'focus') OR pinned = 1)
         ORDER BY pinned DESC, importance DESC, updated_at DESC LIMIT 40",
        [],
        |r| {
            let m = format!("m{}", r.get::<_, i64>(0)?);
            let l = format!("- [{}] {} ({m})", r.get::<_, String>(1)?, line(&r.get::<_, String>(2)?, 240));
            ids.push(m);
            Ok(l)
        },
    )?;
    if lines.is_empty() {
        out.push_str("\n## Core\n- (empty) Save who the user is and how they like to work: brain_remember({\"text\":\"...\",\"kind\":\"profile\"})\n");
        return Ok(ids);
    }
    let shown = section(out, "Core", &lines, total, budget, r#"brain_search({"query":"...","kinds":["profile","preference","focus"]})"#);
    ids.truncate(shown);
    Ok(ids)
}

/// The focused project's status, summary and top memories, leaving out the memories Core
/// already showed (`shown`), so its budget goes to the others. Returns the ids (`m7`) it showed.
fn project(c: &Connection, out: &mut String, id: i64, shown: &[String], budget: usize) -> Result<Vec<String>> {
    let row: Option<(String, String, Option<String>)> = c
        .query_row("SELECT name, summary, status FROM entities WHERE id = ?1 AND deleted_at IS NULL", [id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .optional()
        .map_err(db_err)?;
    let Some((name, summary, status)) = row else { return Ok(Vec::new()) };
    let mut ids = Vec::new();
    let (mut list, total) = lines(
        c,
        "SELECT id, kind, title, count(*) OVER () AS total FROM memories
         WHERE entity_id = ?1 AND deleted_at IS NULL AND source <> 'untrusted' AND review IS NULL AND kind <> 'digest'
           AND 'm' || id NOT IN (SELECT value FROM json_each(?2))
         ORDER BY importance DESC, updated_at DESC LIMIT 12",
        params![id, serde_json::to_string(shown)?],
        |r| {
            let m = format!("m{}", r.get::<_, i64>(0)?);
            let l = format!("- {m} {} ({})", line(&r.get::<_, String>(2)?, 100), r.get::<_, String>(1)?);
            ids.push(m);
            Ok(l)
        },
    )?;
    let mut head = Vec::new();
    if let Some(s) = status.filter(|s| !s.is_empty()) {
        head.push(format!("Status: {}", line(&s, 200)));
    }
    if !summary.is_empty() {
        head.push(line(&summary, 300));
    }
    let n = head.len();
    head.append(&mut list);
    let shown = section(out, &format!("Project: {name} (e{id})"), &head, total + n, budget, &format!(r#"brain_search({{"query":"...","entity":"e{id}"}})"#));
    ids.truncate(shown.saturating_sub(n));
    Ok(ids)
}

fn active_projects(c: &Connection, out: &mut String, current: Option<i64>, budget: usize) -> Result<()> {
    let (lines, total) = lines(
        c,
        "SELECT id, name, status, count(*) OVER () AS total FROM entities
         WHERE kind = 'project' AND deleted_at IS NULL AND id IS NOT ?1
           AND NOT (lower(coalesce(status, '')) LIKE 'archived%' OR lower(coalesce(status, '')) LIKE 'done%'
                    OR lower(coalesce(status, '')) LIKE 'inactive%')
         ORDER BY importance DESC, updated_at DESC LIMIT 20",
        [current],
        |r| {
            let status: Option<String> = r.get(2)?;
            Ok(format!(
                "- {} (e{}){}",
                line(&r.get::<_, String>(1)?, 60),
                r.get::<_, i64>(0)?,
                status.filter(|s| !s.is_empty()).map(|s| format!(": {}", line(&s, 100))).unwrap_or_default()
            ))
        },
    )?;
    if !lines.is_empty() {
        section(out, "Active projects", &lines, total, budget, r#"brain_search({"query":"...","kinds":["project"]})"#);
    }
    Ok(())
}

/// `- 10-23 13:00 +03 codex: <summary>`: local time with its offset, as on the human's clock.
fn event_line(ts: &str, agent: Option<String>, summary: &str) -> String {
    format!("- {} {}: {summary}", local_short(ts), agent.unwrap_or_else(|| "system".into()))
}

/// The last 10 events, except the caller's own session, `tool.called`, notes, bookkeeping other
/// sections already carry (task created, claimed, released: Open tasks; files changed and
/// approvals decided: Inbox, where outside file names are wrapped as untrusted), and the
/// creation of memories Core and the Project section list (`listed`). What is left is news,
/// such as handoffs ("ended s4: ...").
fn recent(c: &Connection, out: &mut String, session: Option<i64>, listed: &[String], budget: usize) -> Result<()> {
    const SKIP: &str = "type NOT IN ('tool.called', 'note', 'task.created', 'task.claimed', 'task.released', 'file.changed', 'approval.decided',
                          'question.answered', 'scopes.changed')
        AND (?1 IS NULL OR session_id IS NOT ?1)
        AND NOT (type IN ('memory.created', 'decision.made') AND coalesce(item_id, '') IN (SELECT value FROM json_each(?2)))";
    let listed = serde_json::to_string(listed)?;
    let mut st = c.prepare_cached(&format!("SELECT id, ts, agent_id, summary FROM events WHERE {SKIP} ORDER BY id DESC LIMIT 10")).map_err(db_err)?;
    let rows: Vec<(i64, String)> = st
        .query_map(params![session, listed], |r| Ok((r.get(0)?, event_line(&r.get::<_, String>(1)?, r.get(2)?, &r.get::<_, String>(3)?))))
        .map_err(db_err)?
        .collect::<rusqlite::Result<_>>()
        .map_err(db_err)?;
    let Some(&(oldest, _)) = rows.last() else { return Ok(()) };
    // Bounded count: exact up to 10k older events, which is all "+N more" needs.
    let older: i64 = c
        .query_row(
            &format!("SELECT count(*) FROM (SELECT 1 FROM events WHERE id < ?3 AND {SKIP} LIMIT 10000)"),
            params![session, listed, oldest],
            |r| r.get(0),
        )
        .map_err(db_err)?;
    let lines: Vec<String> = rows.into_iter().map(|(_, l)| l).collect();
    let total = lines.len() + older as usize;
    section(out, "Recent activity", &lines, total, budget, &format!(r#"timeline_query({{"cursor":"b{oldest}"}})"#));
    Ok(())
}

/// The human's open questions to `agent` (from the app's ask mode), first: they wait for an
/// answer. Those left out are named by id. Returns the ids it showed: they count as told, and
/// the others come one by one as hints on the next replies.
fn asks(c: &Connection, out: &mut String, agent: &str, budget: usize) -> Result<Vec<i64>> {
    let qs = crate::tasks::questions(c, agent)?;
    let Some(first) = qs.first() else { return Ok(Vec::new()) };
    let answer = format!("Answer each with {}\n", crate::tasks::answer_call(first.id));
    // Room for the answer line and a "+N more" naming every id.
    let reserve = answer.len() + 50 + 5 * qs.len();
    let mut s = String::from("\n## The human asks you\n");
    let mut told = Vec::new();
    for q in &qs {
        let l = format!("- k{} ({}) {}\n", q.id, local_short(&q.asked_at), q.text());
        if !told.is_empty() && s.len() + l.len() + reserve > budget {
            break;
        }
        s += &l;
        told.push(q.id);
    }
    let rest: Vec<i64> = qs[told.len()..].iter().map(|q| q.id).collect();
    if !rest.is_empty() {
        s += &crate::tasks::more_questions(&rest);
        s.push('\n');
    }
    out.push_str(&s);
    out.push_str(&answer);
    Ok(told)
}

/// Open tasks: assigned to `agent` first, then unassigned ones in `project`; with `whole`, every
/// open task of `project`.
fn open_tasks(c: &Connection, out: &mut String, agent: Option<&str>, project: Option<i64>, whole: bool, budget: usize) -> Result<()> {
    let (lines, total) = crate::tasks::briefing_lines(c, agent, project, whole)?;
    if !lines.is_empty() {
        let more = match (whole, project) {
            (true, Some(p)) => format!(r#"tasks_list({{"project":"e{p}"}})"#),
            _ => r#"tasks_list({"mine":true}) or tasks_list({})"#.to_string(),
        };
        section(out, "Open tasks", &lines, total, budget, &more);
    }
    Ok(())
}

/// Inbox items newer than the last ones `agent` was shown (max 5, newest first), in one
/// untrusted block: the watcher's summaries carry file names from outside. Returns the newest
/// id shown, which the caller records as seen; nothing when no line fits `budget` (the items
/// wait for the next briefing).
fn inbox(c: &Connection, out: &mut String, agent: Option<&str>, budget: usize) -> Result<Option<i64>> {
    let seen: i64 = match agent {
        Some(a) => c.query_row("SELECT last_seen FROM inbox_seen WHERE agent_id = ?1", [a], |r| r.get(0)).optional().map_err(db_err)?.unwrap_or(0),
        None => 0,
    };
    let mut st = c.prepare_cached("SELECT id, created_at, summary, count(*) OVER () FROM inbox WHERE id > ?1 AND dismissed_at IS NULL ORDER BY id DESC LIMIT 5").map_err(db_err)?;
    let mut total = 0usize;
    let rows: Vec<(i64, String)> = st
        .query_map([seen], |r| {
            total = r.get::<_, i64>(3)? as usize;
            let ts: String = r.get(1)?;
            let id: i64 = r.get(0)?;
            Ok((id, format!("- i{id} {} {}", local_short(&ts), line(&r.get::<_, String>(2)?, 160))))
        })
        .map_err(db_err)?
        .collect::<rusqlite::Result<_>>()
        .map_err(db_err)?;
    let Some(&(newest, _)) = rows.first() else { return Ok(None) };
    let mut lines = Vec::new();
    // The heading, the untrusted markers and the "+N older" line, so the section fits `budget`.
    let mut used = 150;
    for (_, l) in &rows {
        if used + l.len() > budget {
            break;
        }
        used += l.len() + 1;
        lines.push(l.as_str());
    }
    if lines.is_empty() {
        return Ok(None);
    }
    *out += &format!("\n## Inbox\n{}\n", untrusted::wrap(&lines.join("\n")));
    if total > lines.len() {
        let oldest = rows[lines.len().saturating_sub(1)].0;
        *out += &format!("(+{} older: brain_get({{\"id\":\"i{}\"}}) reads one)\n", total - lines.len(), oldest - 1);
    }
    Ok(Some(newest))
}

/// Markdown page for one entity: status, summary, memories, links, recent events.
fn entity_page(c: &Connection, id: i64) -> Result<String> {
    let (kind, name, summary, status): (String, String, String, Option<String>) = c
        .query_row("SELECT kind, name, summary, status FROM entities WHERE id = ?1", [id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .map_err(db_err)?;
    let mut out = format!("# {name} ({kind} e{id})\n");
    if let Some(s) = status.filter(|s| !s.is_empty()) {
        out += &format!("Status: {s}\n");
    }
    if !summary.is_empty() {
        out += &format!("{}\n", truncate(&summary, 1500));
    }
    let (mems, total) = lines(
        c,
        "SELECT id, kind, CASE WHEN source = 'untrusted' THEN '[untrusted]' ELSE title END AS title, count(*) OVER () AS total
         FROM memories WHERE entity_id = ?1 AND deleted_at IS NULL AND review IS NULL
         ORDER BY importance DESC, updated_at DESC LIMIT 25",
        [id],
        |r| Ok(format!("- m{} {} ({})", r.get::<_, i64>(0)?, line(&r.get::<_, String>(2)?, 100), r.get::<_, String>(1)?)),
    )?;
    if !mems.is_empty() {
        section(&mut out, "Memories", &mems, total, 2500, &format!(r#"brain_search({{"query":"...","entity":"e{id}"}})"#));
    }
    let key = ItemId::Entity(id).to_string();
    let mut st = c
        .prepare_cached(
            "SELECT l.rel, l.dst, coalesce(e.name, m.title) FROM links l
               LEFT JOIN entities e ON l.dst = 'e' || e.id AND e.deleted_at IS NULL
               LEFT JOIN memories m ON l.dst = 'm' || m.id AND m.deleted_at IS NULL AND m.source <> 'untrusted'
             WHERE l.src = ?1 AND l.deleted_at IS NULL
             UNION ALL
             SELECT l.rel || ' (from)', l.src, coalesce(e.name, m.title) FROM links l
               LEFT JOIN entities e ON l.src = 'e' || e.id AND e.deleted_at IS NULL
               LEFT JOIN memories m ON l.src = 'm' || m.id AND m.deleted_at IS NULL AND m.source <> 'untrusted'
             WHERE l.dst = ?1 AND l.deleted_at IS NULL LIMIT 30",
        )
        .map_err(db_err)?;
    let links: Vec<String> = st
        .query_map([&key], |r| {
            let label: Option<String> = r.get(2)?;
            Ok(format!("- {} {} {}", r.get::<_, String>(0)?, r.get::<_, String>(1)?, label.map(|l| line(&l, 80)).unwrap_or_default()))
        })
        .map_err(db_err)?
        .collect::<rusqlite::Result<_>>()
        .map_err(db_err)?;
    if !links.is_empty() {
        let n = links.len();
        section(&mut out, "Links", &links, n, 1500, &format!(r#"brain_get({{"id":"e{id}","links":true}})"#));
    }
    let mut st = c
        .prepare_cached("SELECT ts, agent_id, summary FROM events WHERE entity_id = ?1 AND type NOT IN ('tool.called', 'note') ORDER BY id DESC LIMIT 10")
        .map_err(db_err)?;
    let events: Vec<String> = st
        .query_map([id], |r| Ok(event_line(&r.get::<_, String>(0)?, r.get(1)?, &r.get::<_, String>(2)?)))
        .map_err(db_err)?
        .collect::<rusqlite::Result<_>>()
        .map_err(db_err)?;
    if !events.is_empty() {
        let n = events.len();
        section(&mut out, "Recent activity", &events, n, 1500, &format!(r#"timeline_query({{"entity":"e{id}"}})"#));
    }
    Ok(cap(out, BRIEFING_MAX))
}

/// Decodes `%XX` escapes in a resource URI segment (names with spaces).
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Some(v) = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_and_cap() {
        assert_eq!(percent_decode("My%20Project"), "My Project");
        assert_eq!(percent_decode("100%"), "100%");
        let long = "line\n".repeat(2000);
        assert!(cap(long, 6000).len() <= 6000);
    }
}
