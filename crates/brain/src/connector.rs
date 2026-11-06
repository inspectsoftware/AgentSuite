//! `connector`: the brain's side of `atoma-connectors`. Each connector needs its own scope
//! (`connector:<name>`, checked like every scope in [`Brain::call`]); a terminal command also
//! needs the human's approval of that exact command, used once. What a connector reads comes
//! back wrapped as untrusted data, in one `data` block per reply.

use std::path::PathBuf;
use std::time::Duration;

use atoma_connectors::{NAMES, browser, calendar, clipboard, git, terminal};
use atoma_core::{Error, ErrorCode, Result, fmt_ts, now, parse_ts, truncate, untrusted};
use atoma_perms::approvals::{self, Filed};
use atoma_store::rusqlite::params;
use atoma_store::db_err;
use chrono::Utc;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{Brain, Ctx, Reply};

pub(crate) const EXAMPLE: &str = r#"connector({"name":"calendar","action":"events","until":"2026-11-13"})"#;
const LIST_EXAMPLE: &str = r#"connector({})"#;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Connector {
    /// calendar, browser, clipboard, terminal or git. Omit to list the connectors and the scopes you hold.
    pub name: Option<String>,
    /// calendar: events. browser: bookmarks, history. clipboard: read, write. terminal: run. git: repos, status, log, diff, show.
    pub action: Option<String>,
    /// calendar, browser, git log: words that must all match.
    pub query: Option<String>,
    /// calendar: start of the range (default now). browser history: visited since (default 7 days ago). YYYY-MM-DD or RFC 3339.
    pub since: Option<String>,
    /// calendar: end of the range (default since + 14 days).
    pub until: Option<String>,
    /// clipboard write: the text to put on the clipboard.
    pub text: Option<String>,
    /// terminal run: the command line (PowerShell on Windows, sh elsewhere).
    pub cmd: Option<String>,
    /// terminal run: absolute folder to run in (default the home folder).
    pub cwd: Option<String>,
    /// terminal run: seconds before the command is stopped (default and max: the human's setting, 120).
    #[schemars(range(min = 1))]
    pub timeout_secs: Option<u32>,
    /// git: the repo's folder name or path (default: the only one set up).
    pub repo: Option<String>,
    /// git log, diff, show: a revision or range (HEAD~3, main..feature); show needs one.
    pub rev: Option<String>,
    /// git log, diff, show: only this path in the repo.
    pub path: Option<String>,
    /// git diff, show: where the patch goes on (the last reply's next_offset).
    pub offset: Option<u32>,
    /// Items to return: default 20 (calendar, browser, git status) or 10 (git log), max 100.
    #[schemars(range(min = 1, max = 100))]
    pub limit: Option<u32>,
}

/// The actions of each connector, in [`NAMES`] order.
const ACTIONS: [&[&str]; 5] = [&["events"], &["bookmarks", "history"], &["read", "write"], &["run"], &["repos", "status", "log", "diff", "show"]];

fn actions(name: &str) -> &'static [&'static str] {
    NAMES.iter().position(|n| *n == name).map_or(&[], |i| ACTIONS[i])
}

/// Checks the name and action at parse time, so a typo never files a scope request.
pub(crate) fn check(c: &mut Connector) -> Result<()> {
    let Some(name) = c.name.as_mut() else { return Ok(()) };
    *name = name.trim().to_ascii_lowercase();
    if !NAMES.contains(&name.as_str()) {
        return Err(Error::invalid(format!("no connector named '{name}'; connectors: {}", NAMES.join(", "))).fix(LIST_EXAMPLE));
    }
    let acts = actions(name);
    let action = match c.action.as_deref().map(str::trim).filter(|a| !a.is_empty()) {
        Some(a) => a.to_ascii_lowercase(),
        // A connector with one action needs no action.
        None if acts.len() == 1 => acts[0].to_string(),
        None => {
            return Err(Error::invalid(format!("connector {name} needs an action: {}", acts.join(", "))).fix(format!(r#"connector({{"name":"{name}","action":"{}"}})"#, acts[0])));
        }
    };
    if !acts.contains(&action.as_str()) {
        return Err(Error::invalid(format!("connector {name} has no action '{action}'; it has: {}", acts.join(", "))).fix(format!(r#"connector({{"name":"{name}","action":"{}"}})"#, acts[0])));
    }
    c.action = Some(action);
    Ok(())
}

fn limit(l: Option<u32>, default: u32) -> usize {
    l.unwrap_or(default).clamp(1, 100) as usize
}

fn when(s: Option<&str>, what: &str) -> Result<Option<chrono::DateTime<Utc>>> {
    s.map(|t| parse_ts(t.trim()).ok_or_else(|| Error::invalid(format!("{what} '{t}' is not a date; use 2026-11-06 or RFC 3339")).fix(EXAMPLE))).transpose()
}

/// `{"name", "action", "count"?, ..., "data": <<untrusted-data …>>}`: `meta` as plain JSON,
/// `items` one line each inside the untrusted block ([`row`]).
fn wrapped_items(name: &str, action: &str, items: &[Value], meta: Value) -> Value {
    let lines: Vec<String> = items.iter().map(|v| row(action, v)).collect();
    let mut o = json!({"name": name, "action": action, "count": items.len()});
    merge(&mut o, meta);
    o["data"] = untrusted::wrap(&lines.join("\n")).into();
    o
}

/// One item as a line a person would read: JSON inside the `data` string would escape every
/// quote, which costs tokens and reads badly.
fn row(action: &str, v: &Value) -> String {
    let s = |k: &str| v[k].as_str().unwrap_or_default();
    let opt = |k: &str| v[k].as_str().map(|x| format!(" · {x}")).unwrap_or_default();
    match action {
        "events" => {
            let when = if v["all_day"] == true {
                if s("start") == s("end") { format!("{} (all day)", s("start")) } else { format!("{} – {} (all day)", s("start"), s("end")) }
            } else {
                span(s("start"), s("end"))
            };
            let recurring = if v["recurring"] == true { " · recurring" } else { "" };
            let desc = v["description"].as_str().map(|d| format!("\n  {}", d.replace(['\r', '\n'], " "))).unwrap_or_default();
            format!("{when} · {}{} · {}{recurring}{desc}", s("title"), opt("location"), s("calendar"))
        }
        "bookmarks" => format!("{} · {}{} ({})", s("title"), s("url"), opt("folder"), s("browser")),
        "history" => format!("{} · {} · {} ({} visits, {})", atoma_core::local_short(s("visited")), s("title"), s("url"), v["visits"], s("browser")),
        "status" => format!("{} {}", s("status"), s("path")),
        "log" => format!("{} {} {}: {}", s("hash"), s("date").get(..10).unwrap_or_default(), s("author"), s("subject")),
        "repos" => match v["error"].as_str() {
            Some(e) => format!("{} · {} · {e}", s("name"), s("path")),
            None => format!("{} · {} · branch {} · {} changed{}", s("name"), s("path"), s("branch"), v["changed"], v["last"].as_str().map(|l| format!(" · last {l}")).unwrap_or_default()),
        },
        _ => v.to_string(),
    }
}

/// `2026-11-09 10:00–10:30 +02:00` (or both dates when it spans midnight).
fn span(start: &str, end: &str) -> String {
    match (chrono::DateTime::parse_from_rfc3339(start), chrono::DateTime::parse_from_rfc3339(end)) {
        (Ok(a), Ok(b)) if a.date_naive() == b.date_naive() => format!("{} {}–{} {}", a.format("%Y-%m-%d"), a.format("%H:%M"), b.format("%H:%M"), a.format("%:z")),
        (Ok(a), Ok(b)) => format!("{} – {} {}", a.format("%Y-%m-%d %H:%M"), b.format("%Y-%m-%d %H:%M"), a.format("%:z")),
        _ => format!("{start} – {end}"),
    }
}

fn wrapped_text(name: &str, action: &str, text: &str, meta: Value) -> Value {
    let mut o = json!({"name": name, "action": action});
    merge(&mut o, meta);
    o["data"] = untrusted::wrap(text).into();
    o
}

fn merge(o: &mut Value, meta: Value) {
    if let (Some(o), Value::Object(m)) = (o.as_object_mut(), meta) {
        o.extend(m.into_iter().filter(|(_, v)| !v.is_null()));
    }
}

/// Takes `keys` out of `v` into a new object (the meta that stays outside the untrusted block).
fn take(v: &mut Value, keys: &[&str]) -> Value {
    let mut out = json!({});
    for k in keys {
        if let Some(x) = v.as_object_mut().and_then(|o| o.remove(*k)) {
            out[*k] = x;
        }
    }
    out
}

pub(crate) fn run(b: &Brain, ctx: &mut Ctx, c: Connector) -> Result<(Reply, String)> {
    let cfg = &b.0.cfg.connectors;
    let Some(name) = c.name.clone() else {
        return Ok((Reply::Json(overview(b, ctx)), "connector list".into()));
    };
    let action = c.action.clone().unwrap_or_default();
    let summary = format!("connector {name} {action}");
    let reply = match (name.as_str(), action.as_str()) {
        ("calendar", _) => {
            let since = when(c.since.as_deref(), "since")?.unwrap_or_else(Utc::now);
            let until = when(c.until.as_deref(), "until")?.unwrap_or(since + chrono::Duration::days(14));
            let q = calendar::Query { from: since, to: until, query: c.query.as_deref(), limit: limit(c.limit, 20) };
            let mut v = calendar::events(&cfg.calendars, &q)?;
            let items = v["events"].as_array().cloned().unwrap_or_default();
            let mut meta = take(&mut v, &["more", "calendars", "errors"]);
            meta["since"] = fmt_ts(since).into();
            meta["until"] = fmt_ts(until).into();
            wrapped_items(&name, &action, &items, meta)
        }
        ("browser", "bookmarks") => {
            let mut v = browser::bookmarks(&cfg.browser_profiles, c.query.as_deref(), limit(c.limit, 20))?;
            let items = v["bookmarks"].as_array().cloned().unwrap_or_default();
            wrapped_items(&name, &action, &items, take(&mut v, &["more"]))
        }
        ("browser", _) => {
            let since = when(c.since.as_deref(), "since")?.unwrap_or_else(|| Utc::now() - chrono::Duration::days(7));
            let v = browser::history(&cfg.browser_profiles, c.query.as_deref(), since, limit(c.limit, 20))?;
            let items = v["history"].as_array().cloned().unwrap_or_default();
            wrapped_items(&name, &action, &items, json!({"since": fmt_ts(since)}))
        }
        ("clipboard", "read") => {
            let (text, chars) = clipboard::read()?;
            let cut = chars > clipboard::READ_MAX;
            wrapped_text(&name, &action, &text, json!({"chars": chars, "truncated": cut.then_some(true)}))
        }
        ("clipboard", _) => {
            let text = c.text.as_deref().ok_or_else(|| Error::invalid("clipboard write needs text").fix(r#"connector({"name":"clipboard","action":"write","text":"..."})"#))?;
            clipboard::write(text)?;
            json!({"name": name, "action": action, "chars": text.chars().count()})
        }
        ("terminal", _) => return run_terminal(b, ctx, &c),
        ("git", "repos") => {
            let v = git::repos(&cfg.git_repos);
            let items = v["repos"].as_array().cloned().unwrap_or_default();
            wrapped_items(&name, &action, &items, json!({}))
        }
        ("git", act) => {
            let repo = git::resolve(&cfg.git_repos, c.repo.as_deref())?;
            let (rev, path) = (c.rev.as_deref(), c.path.as_deref());
            match act {
                "status" => {
                    let mut v = git::status(&repo, limit(c.limit, 20))?;
                    let items = v["changed"].as_array().cloned().unwrap_or_default();
                    let meta = take(&mut v, &["repo", "branch", "upstream", "ahead", "behind", "more"]);
                    wrapped_items(&name, act, &items, meta)
                }
                "log" => {
                    let mut v = git::log(&repo, rev, path, c.query.as_deref(), limit(c.limit, 10))?;
                    let items = v["commits"].as_array().cloned().unwrap_or_default();
                    wrapped_items(&name, act, &items, take(&mut v, &["repo"]))
                }
                _ => {
                    let offset = c.offset.unwrap_or(0) as usize;
                    let mut v = if act == "diff" {
                        git::diff(&repo, rev, path, offset)?
                    } else {
                        let rev = rev.ok_or_else(|| Error::invalid("git show needs rev").fix(r#"connector({"name":"git","action":"show","rev":"HEAD"})"#))?;
                        git::show(&repo, rev, path, offset)?
                    };
                    let mut meta = take(&mut v, &["repo", "rev", "hash", "date", "next_offset", "patch_chars"]);
                    if let Some(next) = meta["next_offset"].as_u64() {
                        // The exact call that reads on, as this one was made.
                        let mut again = json!({"name": "git", "action": act});
                        for (k, x) in [("repo", c.repo.as_deref()), ("rev", c.rev.as_deref()), ("path", path)] {
                            if let Some(x) = x {
                                again[k] = x.into();
                            }
                        }
                        again["offset"] = next.into();
                        meta["note"] = format!("the patch goes on: connector({again})").into();
                    }
                    let mut text = String::new();
                    for k in ["author", "message", "stat", "patch"] {
                        if let Some(s) = v[k].as_str().filter(|s| !s.is_empty()) {
                            text += &format!("{s}\n\n");
                        }
                    }
                    wrapped_text(&name, act, text.trim_end(), meta)
                }
            }
        }
        _ => unreachable!("check() admits only known connector actions"),
    };
    Ok((Reply::Json(reply), summary))
}

impl Brain {
    /// For the app's Settings: `{"connectors": [{name, scope, ready, detail, actions, agents}],
    /// "profiles": [{browser, profile, dir}]}`, `agents` being those granted the connector's scope.
    pub fn connectors(&self) -> Result<Value> {
        let grants: Vec<(String, String)> = self.0.store.read(|c| {
            let mut st = c.prepare_cached("SELECT scope, agent_id FROM permissions WHERE scope LIKE 'connector:%' ORDER BY agent_id").map_err(db_err)?;
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).and_then(|r| r.collect()).map_err(db_err)
        })?;
        let mut v = overview(self, &Ctx::default());
        for row in v["connectors"].as_array_mut().into_iter().flatten() {
            let scope = row["scope"].as_str().unwrap_or_default().to_string();
            row["agents"] = grants.iter().filter(|(s, _)| *s == scope).map(|(_, a)| a.clone()).collect::<Vec<_>>().into();
            if let Some(o) = row.as_object_mut() {
                o.remove("granted");
            }
        }
        if let Some(o) = v.as_object_mut() {
            o.remove("note");
        }
        let profiles: Vec<Value> = browser::profiles(&self.0.cfg.connectors.browser_profiles)
            .iter()
            .map(|p| json!({"browser": p.browser, "profile": p.name, "dir": p.dir.display().to_string()}))
            .collect();
        v["profiles"] = profiles.into();
        Ok(v)
    }
}

/// `{"connectors": [{name, scope, granted, ready, detail, actions}]}`: what each needs here.
fn overview(b: &Brain, ctx: &Ctx) -> Value {
    let cfg = &b.0.cfg.connectors;
    let held = ctx.scopes();
    let rows: Vec<Value> = NAMES
        .iter()
        .map(|&n| {
            let (ready, detail) = match n {
                "calendar" => (!cfg.calendars.is_empty(), format!("{} calendar(s) set up by the human", cfg.calendars.len())),
                "browser" => {
                    let ps = browser::profiles(&cfg.browser_profiles);
                    let names: Vec<String> = ps.iter().map(|p| format!("{} ({})", p.browser, p.name)).collect();
                    (!ps.is_empty(), if names.is_empty() { "no browser profile found".into() } else { format!("read-only: {}", truncate(&names.join(", "), 200)) })
                }
                "clipboard" => (true, "text only".into()),
                "terminal" => (true, format!("{}; every command needs the human's approval, once", terminal::shell_name())),
                _ => (!cfg.git_repos.is_empty(), format!("{} repo(s) set up by the human, read-only", cfg.git_repos.len())),
            };
            let scope = format!("connector:{n}");
            json!({"name": n, "scope": scope, "granted": held.contains(&scope), "ready": ready, "detail": detail, "actions": actions(n)})
        })
        .collect();
    json!({"connectors": rows, "note": "a connector you lack the scope of files a request for the human on first use"})
}

/// `terminal run`: runs the command when the human approved exactly it (same command and
/// folder) and that approval was not used yet; otherwise files one and fails naming it.
fn run_terminal(b: &Brain, ctx: &Ctx, c: &Connector) -> Result<(Reply, String)> {
    const RUN_EXAMPLE: &str = r#"connector({"name":"terminal","cmd":"git status","cwd":"C:\\code\\webapp"})"#;
    let cmd = c.cmd.as_deref().map(str::trim).filter(|s| !s.is_empty()).ok_or_else(|| Error::invalid("terminal run needs cmd").fix(RUN_EXAMPLE))?;
    if cmd.chars().count() > terminal::CMD_MAX {
        return Err(Error::invalid(format!("cmd is longer than {} characters", terminal::CMD_MAX)).fix("write a script into a workspace file with files_write and run that"));
    }
    let cwd = match c.cwd.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(d) if std::path::Path::new(d).is_absolute() => PathBuf::from(d),
        Some(d) => return Err(Error::invalid(format!("cwd '{d}' is not an absolute folder")).fix(RUN_EXAMPLE)),
        None => atoma_core::paths::user_home().ok_or_else(|| Error::internal("this computer has no home folder").fix(RUN_EXAMPLE))?,
    };
    let max = b.0.cfg.connectors.terminal_timeout_secs.max(1);
    let timeout = c.timeout_secs.unwrap_or(max).clamp(1, max);
    let cwd_text = cwd.display().to_string();
    let agent = ctx.agent_id.clone().unwrap_or_default();
    // Without connector:terminal the command's approval asks for it too: one decision, not two.
    let scoped = b.0.store.read(|c| atoma_perms::scopes(c, &agent))?.iter().any(|s| s == "connector:terminal");
    let mut details = json!({"command": cmd, "cwd": cwd_text, "shell": terminal::shell_name()});
    if !scoped {
        details["grants"] = "connector:terminal".into();
    }
    let since = fmt_ts(Utc::now() - chrono::Duration::hours(approvals::TTL_HOURS));
    // Claimed in one write, so two calls racing for one approval run the command once.
    let approved = b.write(|tx| {
        let mut st = tx
            .prepare_cached(
                "SELECT id, details FROM approvals WHERE kind = ?1 AND agent_id = ?2 AND subject = ?3 AND status = 'approved'
                 AND used_at IS NULL AND decided_at > ?4 ORDER BY id DESC",
            )
            .map_err(db_err)?;
        let rows: Vec<(i64, Option<String>)> = st
            .query_map(params![approvals::TERMINAL, agent, cmd, since], |r| Ok((r.get(0)?, r.get(1)?)))
            .and_then(|r| r.collect())
            .map_err(db_err)?;
        let id = rows.into_iter().find(|(_, d)| d.as_deref().and_then(|d| serde_json::from_str::<Value>(d).ok()).is_some_and(|d| d["command"] == cmd && d["cwd"] == cwd_text)).map(|(id, _)| id);
        if let Some(id) = id {
            tx.execute("UPDATE approvals SET used_at = ?2 WHERE id = ?1", params![id, now()]).map_err(db_err)?;
        }
        Ok(id)
    })?;
    let summary = format!("connector terminal run: {}", truncate(cmd, 80));
    let Some(id) = approved else {
        let reason = format!("run in {cwd_text} ({})", terminal::shell_name());
        return Err(match b.request_approval(ctx, approvals::TERMINAL, cmd, &reason, Some(&details))? {
            Filed::Denied(n) => Error::new(ErrorCode::Forbidden, format!("the human denied this command (a{n}) in the last 24 h")).fix("carry on without it; do not ask again today"),
            f => {
                let n = f.id();
                let also = if scoped { "" } else { " (approving it also grants you connector:terminal; each later command still asks)" };
                Error::new(
                    ErrorCode::Forbidden,
                    format!("every terminal command needs the human's approval. Approval a{n}{also} waits for them: ask them to approve it ({})", crate::access::how_to_approve(n)),
                )
                .fix(format!(r#"retry this exact call once a{n} is approved (it runs once); brain_get({{"id":"a{n}"}}) shows its status"#))
            }
        });
    };
    let ran = terminal::run(cmd, &cwd, Duration::from_secs(u64::from(timeout)))?;
    let meta = json!({
        "approval": format!("a{id}"),
        "exit_code": ran.exit_code,
        "timed_out": ran.timed_out.then_some(true),
        "bytes": ran.bytes,
        "ms": ran.ms,
    });
    Ok((Reply::Json(wrapped_text("terminal", "run", &ran.output, meta)), summary))
}
