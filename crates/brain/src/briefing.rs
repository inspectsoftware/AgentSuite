//! Read-only Markdown views: the session briefing, resources and prompts.

use agentsuite_core::{Error, ItemId, Result, truncate};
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
- session_end({\"summary\":\"...\",\"learned\":[\"...\"],\"next\":[\"...\"]}) before you finish; suite_help({\"tool\":\"...\"}) explains any tool.
";

impl Brain {
    /// The compact Markdown briefing `session_start` returns (also `agentsuite://briefing`).
    pub fn briefing(&self, ctx: &Ctx) -> Result<String> {
        let mode = match self.0.embed.keyword_reason() {
            None => "Search: hybrid (keyword + semantic).\n".to_string(),
            Some(r) => format!("Search: keyword-only ({r}).\n"),
        };
        self.0.store.read(|c| {
            let mut out = String::from("# AgentSuite briefing\n");
            out += &match ctx.session_id {
                Some(s) => format!("Session s{s} · agent {} · scopes {}\n", ctx.agent_id.as_deref().unwrap_or("?"), ctx.scopes.join(" ")),
                None => format!("No session yet: {}\n", crate::session::START_EXAMPLE),
            };
            out += &mode;
            core(c, &mut out, 1500)?;
            let listed = match ctx.project_id {
                Some(p) => project(c, &mut out, p, 1000)?,
                None => Vec::new(),
            };
            active_projects(c, &mut out, ctx.project_id, 700)?;
            recent(c, &mut out, ctx.session_id, &listed, 1200)?;
            left_for_you(c, &mut out, ctx.project_id, false, 800)?;
            out += HOW_TO;
            Ok(cap(out, BRIEFING_MAX))
        })
    }

    /// Reads `agentsuite://briefing`, `agentsuite://profile`, `agentsuite://project/{id}` or
    /// `agentsuite://entity/{id}` (id or name).
    pub fn resource(&self, ctx: &Ctx, uri: &str) -> Result<String> {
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

    /// Renders a prompt: `resume-project` (arg `project`), `daily-review` or `handoff`.
    pub fn prompt(&self, ctx: &Ctx, name: &str, args: Map<String, Value>) -> Result<String> {
        match name {
            "resume-project" => {
                let p = args.get("project").and_then(Value::as_str).filter(|p| !p.trim().is_empty()).ok_or_else(|| {
                    Error::invalid("resume-project needs the project argument (id or name)").fix("prompts/get resume-project with {\"project\":\"webapp\"}")
                })?;
                self.0.store.read(|c| {
                    let (id, name) = util::resolve_entity(c, p)?;
                    let mut out = format!("Resume work on project {name} (e{id}).\n\n{}", entity_page(c, id)?);
                    left_for_you(c, &mut out, Some(id), true, 1000)?;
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

/// Core layer: profile/preference/focus or pinned, never untrusted or flagged.
fn core(c: &Connection, out: &mut String, budget: usize) -> Result<()> {
    let (lines, total) = lines(
        c,
        "SELECT id, kind, text, count(*) OVER () AS total FROM memories
         WHERE deleted_at IS NULL AND source <> 'untrusted' AND review IS NULL
           AND (kind IN ('profile', 'preference', 'focus') OR pinned = 1)
         ORDER BY pinned DESC, importance DESC, updated_at DESC LIMIT 40",
        [],
        |r| Ok(format!("- [{}] {} (m{})", r.get::<_, String>(1)?, line(&r.get::<_, String>(2)?, 240), r.get::<_, i64>(0)?)),
    )?;
    if lines.is_empty() {
        out.push_str("\n## Core\n- (empty) Save who the user is and how they like to work: brain_remember({\"text\":\"...\",\"kind\":\"profile\"})\n");
        return Ok(());
    }
    section(out, "Core", &lines, total, budget, r#"brain_search({"query":"...","kinds":["profile","preference","focus"]})"#);
    Ok(())
}

/// The focused project's status, summary and top memories. Returns the ids (`m7`) of the
/// memories it showed.
fn project(c: &Connection, out: &mut String, id: i64, budget: usize) -> Result<Vec<String>> {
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
         ORDER BY importance DESC, updated_at DESC LIMIT 12",
        [id],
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

fn event_line(ts: &str, agent: Option<String>, summary: &str) -> String {
    let when = ts.get(5..16).unwrap_or(ts).replace('T', " ");
    format!("- {when} {}: {summary}", agent.unwrap_or_else(|| "system".into()))
}

/// The last 10 events, except `tool.called`, notes, the caller's own session, and the creation of
/// memories the Project section already lists (`listed`), which would only repeat it.
fn recent(c: &Connection, out: &mut String, session: Option<i64>, listed: &[String], budget: usize) -> Result<()> {
    const SKIP: &str = "type NOT IN ('tool.called', 'note') AND (?1 IS NULL OR session_id IS NOT ?1)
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

/// The current handoff of each project: the `next` list of its most recently ended session
/// that left one (a newer list replaces older ones, so finished steps drop out). Sessions
/// without a project each count on their own. `focus` comes first; with `only`, it is the only
/// project shown.
// ponytail: looks at the 200 latest handoffs only (grouping all of them cost 26 ms at 20k
// sessions); a project idle for longer drops out of the briefing but keeps its resume-project.
fn left_for_you(c: &Connection, out: &mut String, focus: Option<i64>, only: bool, budget: usize) -> Result<()> {
    let mut st = c
        .prepare_cached(
            "SELECT s.id, s.agent_id, s.ended_at, s.next, e.name FROM (
               SELECT id, agent_id, ended_at, next, project_id,
                      row_number() OVER (PARTITION BY coalesce(project_id, -id) ORDER BY ended_at DESC, id DESC) AS nth
               FROM (SELECT id, agent_id, ended_at, next, project_id FROM sessions
                     WHERE ended_at IS NOT NULL AND next IS NOT NULL AND next <> '[]' AND (NOT ?2 OR project_id = ?1)
                     ORDER BY ended_at DESC LIMIT 200)
             ) s LEFT JOIN entities e ON e.id = s.project_id
             WHERE s.nth = 1
             ORDER BY coalesce(s.project_id = ?1, 0) DESC, s.ended_at DESC LIMIT 8",
        )
        .map_err(db_err)?;
    let rows: Vec<(i64, String, String, String, Option<String>)> = st
        .query_map(params![focus, only], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
        .map_err(db_err)?
        .collect::<rusqlite::Result<_>>()
        .map_err(db_err)?;
    let mut all = Vec::new();
    for (sid, agent, ended, next, project) in rows {
        let project = project.map(|p| format!("{} · ", line(&p, 60))).unwrap_or_default();
        for step in serde_json::from_str::<Vec<String>>(&next).unwrap_or_default() {
            all.push(format!("- {} ({project}s{sid} {agent}, {})", line(&step, 200), ended.get(5..10).unwrap_or(&ended)));
        }
    }
    if all.is_empty() {
        return Ok(());
    }
    let total = all.len();
    all.truncate(8);
    section(out, "Left for you", &all, total, budget, r#"timeline_query({"types":["session.ended"]}) then brain_get({"id":"s.."})"#);
    Ok(())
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
