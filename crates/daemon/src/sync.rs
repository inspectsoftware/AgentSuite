//! `agentsuited sync`: moves the brain and the workspace files between devices through a
//! private git repo holding an export (see `transfer`), using the git CLI. Single-writer
//! migration, not multi-master: ids are rowids, so two devices writing between syncs would
//! collide. When both sides changed it stops unless told which one wins. What the daemon writes
//! on its own (auto-closed sessions, digests, purges) is not a change, nor is what changed only
//! rows that stay on this device: only the events agents (and the human, in workspace files)
//! cause in what travels count, and workspace files changed while no daemon watched.

use std::io::IsTerminal;
use std::path::Path;
use std::process::{Command, Output};
use std::str::FromStr;

use agentsuite_core::{Error, ErrorCode, Result, now, paths};
use agentsuite_store::db_err;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::transfer::{self, Manifest, io_err};
use crate::{agentsuited, config, lock_home};

/// Which side wins when both changed since the last sync.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Prefer {
    Local,
    Remote,
}

impl FromStr for Prefer {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "local" => Ok(Self::Local),
            "remote" => Ok(Self::Remote),
            _ => Err(format!("--prefer takes local or remote, not '{s}'")),
        }
    }
}

/// `sync-state.json`: the repo, and the brain's content hash and last event, after the last
/// successful sync.
#[derive(Serialize, Deserialize)]
struct State {
    repo: String,
    content_hash: String,
    /// Highest `events.id` of the brain synced: later events were written on this device since.
    #[serde(default)]
    last_event: i64,
    /// The workspace files' listing hash then: files edited while no daemon ran leave no event.
    #[serde(default)]
    files_hash: String,
    synced_at: String,
}

enum Step {
    Nothing,
    Push,
    Import,
}

/// Syncs the brain under `home` with the data repo (`repo`, else config `[sync] repo`; a
/// `repo` given here is saved there once it clones, when the config has no `[sync]` yet).
/// `push_only` (the running daemon syncing for the app) refuses an import, which needs the
/// daemon stopped. Returns the outcome (`nothing`, `up_to_date`, `pushed` or `imported`) and
/// what it did.
pub fn sync(home: &Path, repo: Option<String>, prefer: Option<Prefer>, push_only: bool) -> Result<(&'static str, String)> {
    let writable = format!("make sure {} is a folder you can write, then {}", home.display(), agentsuited(home, "sync"));
    std::fs::create_dir_all(home).map_err(io_err("create", home, &writable))?;
    let cfg = config::Config::load(home).map_err(Error::invalid)?;
    let explicit = repo.is_some();
    let Some(repo) = repo.or(Some(cfg.sync.repo).filter(|r| !r.is_empty())) else {
        return Err(Error::invalid("no data repo to sync with").fix(format!(
            "{} (a private repo, empty at first; it is saved in config.toml)",
            agentsuited(home, "sync --repo https://github.com/YOU/AgentSuite-brain")
        )));
    };
    let again = agentsuited(home, match prefer {
        Some(Prefer::Local) => "sync --prefer local",
        Some(Prefer::Remote) => "sync --prefer remote",
        None => "sync",
    });
    let clone = paths::sync(home);
    update_clone(home, &repo)?;
    // Only now: a mistyped URL must not become the default.
    if explicit && config::save_sync_repo(home, &repo).map_err(Error::invalid)? {
        println!("saved [sync] repo = {repo} in {}", paths::config(home).display());
    }
    let remote = transfer::brain_dir(&clone).join("manifest.json").exists().then(|| Manifest::read(&clone)).transpose()?;
    let tmp = tempfile::tempdir_in(home).map_err(io_err("create a folder in", home, &writable))?;
    let db = paths::db(home);
    // Read before the export, so an event landing in between is counted as new next time.
    let mark = if db.exists() { last_event(home)? } else { 0 };
    let local = db.exists().then(|| transfer::export(home, tmp.path())).transpose()?;

    let l = local.as_ref().map(|m| m.content_hash.as_str());
    let r = remote.as_ref().map(|m| m.content_hash.as_str());
    let state = read_state(home).filter(|s| s.repo == repo);
    let last = state.as_ref().map(|s| s.content_hash.as_str());
    let local_empty = local.as_ref().is_none_or(|m| m.items() == 0);
    let step = match r {
        _ if l == r => Step::Nothing,
        None if local_empty => Step::Nothing,
        None => Step::Push,
        Some(_) if local_empty || last == l => Step::Import,
        Some(_) if last == r => Step::Push,
        Some(_) => match prefer {
            Some(Prefer::Local) => Step::Push,
            Some(Prefer::Remote) => Step::Import,
            None => {
                let changes = state.as_ref().map(|s| changes_since(home, s.last_event)).transpose()?;
                let files_changed = state.as_ref().zip(local.as_ref()).is_some_and(|(s, m)| s.files_hash != m.files_hash);
                let changes = changes.map(|(n, mut first)| {
                    if files_changed {
                        first.insert(0, "workspace files changed".into());
                    }
                    (n + usize::from(files_changed), first)
                });
                // Only the daemon's upkeep here: the repo's brain loses nothing of this one.
                if changes.as_ref().is_some_and(|(n, _)| *n == 0) {
                    Step::Import
                } else {
                    return Err(conflict(home, &repo, local.as_ref(), remote.as_ref(), changes));
                }
            }
        },
    };

    let (outcome, done, synced, mark) = match step {
        Step::Nothing if r.is_none() => ("nothing", format!("nothing to sync yet: this brain and {repo} are both empty"), None, mark),
        Step::Nothing => ("up_to_date", format!("up to date with {repo}"), local.as_ref(), mark),
        Step::Push => {
            let m = local.as_ref().expect("only a local brain is pushed");
            // Without a daemon they are left over from a crash, and the next start closes them.
            let open = open_sessions(home)?;
            if !open.is_empty() && lock_home(home)?.is_none() {
                return Err(Error::new(
                    ErrorCode::Conflict,
                    format!(
                        "open sessions here: {}. Pushing now would leave how they end (summary, learned, next) on this device only",
                        open.join(", ")
                    ),
                )
                .fix(format!(
                    "end them first (session_end in that agent, or quit its MCP client; {} ends every open session), then {again}",
                    agentsuited(home, "stop")
                )));
            }
            // Pushing over a brain this device never had: say where it stays.
            let replaced = (r.is_some() && last != r)
                .then(|| git_ok(&clone, &["rev-parse", "--short", "HEAD"], &restart(home)))
                .transpose()?;
            publish(home, tmp.path(), m, &repo)?;
            let mut done = format!(
                "pushed this brain ({} memories, {} entities, {} workspace files) to {repo}",
                m.count("memories"),
                m.count("entities"),
                m.count("workspaces")
            );
            if let Some(note) = m.skipped_note() {
                done += &format!("\n{note}");
            }
            if let Some(c) = replaced.as_deref().map(str::trim) {
                done += &format!(
                    "\nthe repo's previous brain stays in its history as commit {c}; to get it back: git clone {repo} DIR, git -C DIR checkout {c}, {}, {}",
                    agentsuited(home, "stop"),
                    agentsuited(home, "import DIR --yes")
                );
            }
            ("pushed", done, local.as_ref(), mark)
        }
        Step::Import if push_only => {
            return Err(Error::new(
                ErrorCode::Conflict,
                format!("{repo} has a brain to import, which replaces this one; that needs the daemon stopped"),
            )
            .fix(format!("stop the daemon, then {}", agentsuited(home, "sync"))));
        }
        Step::Import => {
            let Some(lock) = lock_home(home)? else {
                return Err(Error::new(
                    ErrorCode::Conflict,
                    format!("{repo} has a brain to import, but agentsuited is running for this home"),
                )
                .fix(format!("{}, then {again} (the next MCP connection starts the daemon again)", agentsuited(home, "stop"))));
            };
            let done = transfer::import(home, &clone, true, &lock)?;
            ("imported", format!("{done}\nfrom {repo}"), remote.as_ref(), last_event(home)?)
        }
    };
    if let Some(m) = synced {
        let state = State { repo, content_hash: m.content_hash.clone(), last_event: mark, files_hash: m.files_hash.clone(), synced_at: now() };
        let file = paths::sync_state(home);
        std::fs::write(&file, serde_json::to_string_pretty(&state)? + "\n").map_err(io_err("write", &file, &writable))?;
    }
    Ok((outcome, done))
}

/// `{"repo","last_sync_at"}` for the app: the last sync with the `configured` repo (or with any
/// repo when none is configured), else the configured repo with `last_sync_at` null. `None`
/// when there is neither.
pub fn status(home: &Path, configured: &str) -> Option<Value> {
    match read_state(home) {
        Some(s) if configured.is_empty() || s.repo == configured => Some(json!({"repo": s.repo, "last_sync_at": s.synced_at})),
        _ if !configured.is_empty() => Some(json!({"repo": configured, "last_sync_at": null})),
        _ => None,
    }
}

/// The refusal when both sides hold a brain the other does not. `changes` are this brain's
/// since the last sync, `None` when this device never synced with `repo`.
fn conflict(home: &Path, repo: &str, local: Option<&Manifest>, remote: Option<&Manifest>, changes: Option<(usize, Vec<String>)>) -> Error {
    let count = |m: Option<&Manifest>, t: &str| m.map_or(0, |m| m.count(t));
    let (why, here) = match changes {
        Some((n, first)) => (
            "this brain and the data repo both changed since the last sync",
            format!(" ({n} changes since the last sync: {}{})", first.join("; "), if n > first.len() { "; ..." } else { "" }),
        ),
        None => ("this brain has not synced with the data repo since it was made, imported or restored, and both hold a brain", String::new()),
    };
    let (from, at) = remote.map_or(("?", "?"), |m| (m.host.as_str(), m.exported_at.as_str()));
    Error::new(
        ErrorCode::Conflict,
        format!(
            "{why}: here {} memories and {} entities{here}, in {repo} {} memories and {} entities (from {from}, {at}). Sync moves one brain between devices; it does not merge.",
            count(local, "memories"),
            count(local, "entities"),
            count(remote, "memories"),
            count(remote, "entities"),
        ),
    )
    .fix(format!(
        "{} (push this brain; the repo's stays in its git history) or {} (replace this brain; it is snapshotted first)",
        agentsuited(home, "sync --prefer local"),
        agentsuited(home, "sync --prefer remote")
    ))
}

fn read_state(home: &Path) -> Option<State> {
    serde_json::from_str(&std::fs::read_to_string(paths::sync_state(home)).ok()?).ok()
}

/// Highest event id in the brain under `home` (0 without events).
fn last_event(home: &Path) -> Result<i64> {
    transfer::read_only(&paths::db(home))?.query_row("SELECT coalesce(max(id), 0) FROM events", [], |r| r.get(0)).map_err(db_err)
}

/// How many events after `after` agents caused in the brain under `home`, and the first few of
/// their summaries. The daemon's upkeep is left out: tool-call records, notes (narration) and
/// session starts (a session that only read), sessions closed by the daemon or the human (as
/// an auto-close) and digests. So is what changed only rows that stay on this device (see
/// `transfer::LOCAL`): leases, approval requests and denials. Workspace files travel, so their
/// events count. The events table is append-only, so every write an agent makes shows up here.
fn changes_since(home: &Path, after: i64) -> Result<(usize, Vec<String>)> {
    let c = transfer::read_only(&paths::db(home))?;
    let mut st = c
        .prepare(
            "SELECT summary, count(*) OVER () FROM events WHERE id > ?1
               AND type NOT IN ('tool.called', 'note', 'session.started', 'digest.created', 'task.released', 'approval.requested')
               AND NOT (type = 'session.ended' AND session_id IN (SELECT id FROM sessions WHERE end_kind IN ('auto', 'human')))
               AND NOT (type = 'approval.decided' AND data ->> '$.status' = 'denied')
             ORDER BY id LIMIT 3",
        )
        .map_err(db_err)?;
    let rows: Vec<(String, i64)> =
        st.query_map([after], |r| Ok((r.get(0)?, r.get(1)?))).map_err(db_err)?.collect::<Result<_, _>>().map_err(db_err)?;
    Ok((rows.first().map_or(0, |r| r.1 as usize), rows.into_iter().map(|r| r.0).collect()))
}

/// Sessions still open in the brain under `home`, as `s3 (claude-desktop, started <time>)`.
fn open_sessions(home: &Path) -> Result<Vec<String>> {
    let c = transfer::read_only(&paths::db(home))?;
    let mut st = c
        .prepare("SELECT 's' || id || ' (' || agent_id || ', started ' || started_at || ')' FROM sessions WHERE ended_at IS NULL ORDER BY id")
        .map_err(db_err)?;
    st.query_map([], |r| r.get(0)).map_err(db_err)?.collect::<Result<_, _>>().map_err(db_err)
}

/// The fix for a clone in a bad state: it only holds exports, so starting over loses nothing.
fn restart(home: &Path) -> String {
    format!("delete {} (it only holds exports), then {}", paths::sync(home).display(), agentsuited(home, "sync"))
}

fn reach(home: &Path, repo: &str) -> String {
    format!("check that you can reach {repo}: git ls-remote {repo} (for GitHub: gh auth login), then {}", agentsuited(home, "sync"))
}

/// Leaves `<home>/sync` a clean clone of `repo` at the repo's latest commit.
fn update_clone(home: &Path, repo: &str) -> Result<()> {
    let (clone, restart) = (paths::sync(home), restart(home));
    if clone.exists() {
        if !clone.join(".git").exists() {
            return Err(Error::invalid(format!("{} exists but is not a git clone", clone.display())).fix(restart));
        }
        let origin = git_ok(&clone, &["remote", "get-url", "origin"], &restart)?;
        let origin = origin.trim();
        if origin != repo {
            return Err(Error::invalid(format!("{} is a clone of {origin}, not {repo}", clone.display())).fix(format!(
                "{}; to switch to {repo}, set it as [sync] repo in config.toml and delete {}",
                agentsuited(home, &format!("sync --repo {origin}")),
                clone.display()
            )));
        }
        // Without an upstream the clone was made while the repo was empty and never pushed
        // to; cloning again also picks up whatever another device pushed since.
        if git(&clone, &["rev-parse", "-q", "--verify", "@{u}"])?.status.success() {
            // Commits a failed push left behind and leftovers of a failed commit are only
            // exports of this brain; they must not pass for the repo's brain.
            git_ok(&clone, &["reset", "-q", "--hard", "@{u}"], &restart)?;
            git_ok(&clone, &["pull", "-q", "--ff-only"], &format!("{}; if git cannot fast-forward, {restart}", reach(home, repo)))?;
            return Ok(());
        }
        std::fs::remove_dir_all(&clone).map_err(io_err("delete", &clone, &restart))?;
    }
    let parent = clone.parent().unwrap_or(Path::new("."));
    git_ok(parent, &["clone", "-q", repo, &clone.to_string_lossy()], &reach(home, repo)).map(drop)
}

/// Replaces the export in `<home>/sync` with the one in `export` and pushes it.
fn publish(home: &Path, export: &Path, m: &Manifest, repo: &str) -> Result<()> {
    let (clone, restart) = (paths::sync(home), restart(home));
    let dest = transfer::brain_dir(&clone);
    if dest.exists() {
        std::fs::remove_dir_all(&dest).map_err(io_err("delete", &dest, &restart))?;
    }
    std::fs::rename(transfer::brain_dir(export), &dest).map_err(io_err("move the export to", &dest, &restart))?;
    // Byte-exact checkouts everywhere: line-ending conversion (core.autocrlf, on by default in
    // Git for Windows) would change the files and break the content hash. Whatever the repo
    // put at that path is replaced, never written through.
    let attributes = clone.join(".gitattributes");
    transfer::remove_if_exists(&attributes)
        .and_then(|()| std::fs::write(&attributes, "* -text\n"))
        .map_err(io_err("write", &attributes, &restart))?;
    git_ok(&clone, &["add", "-A"], &restart)?;
    let msg = format!("sync: {} {} ({} memories)", m.host, m.exported_at, m.count("memories"));
    // No git identity on this device: these are machine commits, so sign them as AgentSuite.
    let anonymous: &[&str] = if git(&clone, &["var", "GIT_COMMITTER_IDENT"])?.status.success() {
        &[]
    } else {
        &["-c", "user.name=AgentSuite", "-c", "user.email=agentsuite@localhost"]
    };
    git_ok(&clone, &[anonymous, &["commit", "-q", "-m", &msg]].concat(), &restart)?;
    git_ok(&clone, &["push", "-q", "-u", "origin", "HEAD"], &reach(home, repo)).map(drop)
}

/// Runs git in `dir`. Only a missing git is an error here. The repo's content is not trusted:
/// symlinks in it are checked out as plain files, so no read or write here follows one out of
/// the clone. Without a terminal to ask in (the daemon syncing for the app) git must not ask
/// for credentials, which would hang the call: it fails, and the `reach` fix says how to sign in.
fn git(dir: &Path, args: &[&str]) -> Result<Output> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(dir).args(["-c", "core.symlinks=false"]).args(args);
    if !std::io::stdin().is_terminal() {
        transfer::no_window(&mut cmd).env("GIT_TERMINAL_PROMPT", "0").env("GCM_INTERACTIVE", "never");
    }
    cmd.output().map_err(|e| {
        Error::internal(format!("cannot run git: {e}"))
            .fix("install Git (https://git-scm.com/downloads) so that git is on PATH, then run the sync again")
    })
}

/// [`git`] that must succeed. Returns stdout; a failure carries git's own message and `fix`.
fn git_ok(dir: &Path, args: &[&str], fix: &str) -> Result<String> {
    let out = git(dir, args)?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr);
        return Err(Error::internal(format!("git {} failed:\n{}", args.join(" "), why.trim())).fix(fix));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use agentsuite_store::Store;

    use super::*;

    #[test]
    fn only_what_travels_is_a_change() {
        let home = tempfile::tempdir().unwrap();
        let store = Store::open(&paths::db(home.path())).unwrap();
        store
            .write(|tx| {
                tx.execute_batch(
                    r#"INSERT INTO events(ts, type, agent_id, summary, data) VALUES
                         ('t', 'file.changed', 'human', '1 file changed in webapp', NULL),
                         ('t', 'file.written', 'codex', 'wrote webapp/plan.md', NULL),
                         ('t', 'approval.requested', 'codex', 'asks scope files:x', NULL),
                         ('t', 'approval.decided', 'human', 'denied a1: scope files:y for codex', '{"status":"denied"}'),
                         ('t', 'task.released', 'codex', 'released k1 (released)', NULL),
                         ('t', 'approval.decided', 'human', 'approved a2: scope files:x for codex', '{"status":"approved"}'),
                         ('t', 'memory.created', 'codex', 'saved m1', NULL);"#,
                )
                .map_err(db_err)
            })
            .unwrap();
        drop(store);
        let (n, first) = changes_since(home.path(), 0).unwrap();
        let want = ["1 file changed in webapp", "wrote webapp/plan.md", "approved a2: scope files:x for codex"].map(String::from);
        assert_eq!((n, first), (4, want.to_vec()), "workspace files travel, and a granted scope is in permissions, which travels too");
    }
}
