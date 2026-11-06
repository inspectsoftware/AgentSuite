//! `/api`: the viewer API the desktop app calls through its Rust side, which holds the token.
//! Behind the same Host/Origin/bearer guard as `/mcp`. Each route is one brain call (blocking
//! work in `spawn_blocking`); errors are `{"error","fix"}` with a 4xx/5xx status. The shapes
//! are documented on the brain methods and in docs/DESKTOP.md.

use std::convert::Infallible;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path as FsPath, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use atoma_brain::{
    Ask, EntityList, EntityPatch, FileQuery, FileVersion, GraphQuery, InboxList, JobList, MemoryList, MemoryPatch, NewMemory, NewWebhook,
    ScopeChange, SessionList, TaskList, TaskPatch, TimelineList,
};
use atoma_core::{Error, ErrorCode, Result, paths};
use axum::body::Bytes;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use futures::Stream;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;

use crate::{App, config, sync, transfer};

pub(crate) type Shared = State<Arc<App>>;
pub(crate) type Reply = std::result::Result<Json<Value>, ApiError>;

pub(crate) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/status", get(status))
        .route("/api/events", get(events))
        .route("/api/sessions", get(sessions))
        .route("/api/sessions/{id}/end", post(end_session))
        .route("/api/memories", get(memories).post(create_memory))
        .route("/api/memories/{id}", get(memory).patch(patch_memory).delete(forget_memory))
        .route("/api/memories/{id}/restore", post(restore_memory))
        .route("/api/memories/{id}/revert", post(revert_memory))
        .route("/api/entities", get(entities))
        .route("/api/entities/{id}", get(entity).patch(patch_entity))
        .route("/api/entities/{id}/revert", post(revert_entity))
        .route("/api/graph", get(graph))
        .route("/api/tasks", get(tasks).post(create_task))
        .route("/api/tasks/{id}", get(task).patch(patch_task))
        .route("/api/tasks/{id}/release", post(release_task))
        .route("/api/ask", post(ask))
        .route("/api/ask/{id}", get(ask_state))
        .route("/api/files", get(workspaces))
        .route("/api/files/{project}", get(workspace_tree))
        .route("/api/files/{project}/{*path}", get(workspace_file).post(restore_file))
        .route("/api/agents", get(agents))
        .route("/api/agents/{id}", get(agent))
        .route("/api/agents/{id}/scopes", post(set_scopes))
        .route("/api/inbox", get(inbox))
        .route("/api/inbox/{id}/dismiss", post(dismiss_inbox))
        .route("/api/timeline", get(timeline))
        .route("/api/snapshots", get(snapshots))
        .route("/api/snapshot", post(snapshot))
        .route("/api/export", post(export))
        .route("/api/sync", post(sync_now))
        .route("/api/config", get(get_config).put(put_config))
        .route("/api/log", get(log))
        .route("/api/mirror/rebuild", post(mirror_rebuild))
        .route("/api/secrets", get(secrets))
        .route("/api/secrets/{name}", axum::routing::put(set_secret).delete(delete_secret))
        .route("/api/webhooks", get(webhooks).post(create_webhook))
        .route("/api/webhooks/{id}", delete(delete_webhook))
        .route("/api/webhooks/{id}/deliveries", get(webhook_deliveries))
        .route("/api/webhooks/{id}/deliveries/{delivery}/retry", post(retry_delivery))
        .route("/api/envs", get(envs).post(create_env))
        .route("/api/envs/{name}", delete(delete_env))
        .route("/api/jobs", get(jobs))
        .route("/api/jobs/{id}", get(job))
        .route("/api/jobs/{id}/log", get(job_log))
        .route("/api/jobs/{id}/stop", post(stop_job))
        .route("/api/plugins", get(plugins))
        .route("/api/plugins/{name}", get(plugin))
        .route("/api/connectors", get(connectors))
}

/// `{connectors: [{name, scope, ready, detail, actions, agents}], profiles: [{browser, profile,
/// dir}]}`: what each connector can reach here and who holds its scope.
async fn connectors(State(app): Shared) -> Reply {
    blocking(move || app.brain.connectors()).await
}

/// A brain error as `{"error","fix"}` with the HTTP status of its code.
pub(crate) struct ApiError(Error);

impl From<Error> for ApiError {
    fn from(e: Error) -> Self {
        Self(e)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = match self.0.code {
            ErrorCode::InvalidInput | ErrorCode::NoSession => StatusCode::BAD_REQUEST,
            ErrorCode::NotFound => StatusCode::NOT_FOUND,
            ErrorCode::Forbidden => StatusCode::FORBIDDEN,
            ErrorCode::RateLimited => StatusCode::TOO_MANY_REQUESTS,
            ErrorCode::Conflict => StatusCode::CONFLICT,
            ErrorCode::Internal => StatusCode::INTERNAL_SERVER_ERROR,
        };
        (status, Json(json!({"error": self.0.message, "fix": self.0.fix}))).into_response()
    }
}

fn bad(what: &str, why: String) -> ApiError {
    Error::invalid(format!("bad {what}: {why}")).fix("send the fields docs/DESKTOP.md lists for this route").into()
}

pub(crate) fn query<T>(q: std::result::Result<Query<T>, QueryRejection>) -> std::result::Result<T, ApiError> {
    q.map(|Query(q)| q).map_err(|e| bad("query", e.body_text()))
}

pub(crate) fn body<T>(b: std::result::Result<Json<T>, JsonRejection>) -> std::result::Result<T, ApiError> {
    b.map(|Json(b)| b).map_err(|e| bad("body", e.body_text()))
}

/// Runs blocking work (SQLite, ONNX, git, files) off the async runtime.
pub(crate) async fn blocking(f: impl FnOnce() -> Result<Value> + Send + 'static) -> Reply {
    let res = tokio::task::spawn_blocking(f).await.map_err(|e| Error::internal(format!("API task failed: {e}")))?;
    Ok(Json(res?))
}

/// Brain status plus the daemon's own: `{version, pid, addr, home, started_at, uptime_secs,
/// rss_bytes, db_bytes, embedder, model, memories, entities, links, sessions_open,
/// sessions_total, flagged, sync: {repo, last_sync_at} | null, remote: {enabled, addr?, names?,
/// fingerprint?, cert_file?, self_signed?, urls?, error?}}`.
async fn status(State(app): Shared) -> Reply {
    let a = app.clone();
    blocking(move || {
        let mut v = a.brain.status();
        let db = paths::db(&a.home);
        let size = |p: PathBuf| std::fs::metadata(p).map_or(0, |m| m.len());
        v["pid"] = std::process::id().into();
        v["addr"] = a.addr.to_string().into();
        v["home"] = a.home.display().to_string().into();
        v["started_at"] = a.started.1.clone().into();
        v["uptime_secs"] = a.started.0.elapsed().as_secs().into();
        v["rss_bytes"] = rss().into();
        v["db_bytes"] = (size(db.clone()) + size(db.with_extension("db-wal"))).into();
        v["sync"] = sync::status(&a.home, &a.sync_repo).unwrap_or(Value::Null);
        v["remote"] = a.remote.clone();
        Ok(v)
    })
    .await
}

fn rss() -> u64 {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
    let pid = Pid::from_u32(std::process::id());
    let mut sys = System::new();
    sys.refresh_processes_specifics(ProcessesToUpdate::Some(&[pid]), true, ProcessRefreshKind::nothing().with_memory());
    sys.process(pid).map_or(0, |p| p.memory())
}

/// Server-Sent Events: `data: <LiveEvent JSON>` per event, `: ping` every 15 s. A client that
/// falls more than 1,024 events behind misses the oldest. Ends when the daemon shuts down.
async fn events(State(app): Shared) -> Sse<impl Stream<Item = std::result::Result<Event, Infallible>>> {
    let stream = futures::stream::unfold((app.brain.subscribe(), app.stopping.clone()), |(mut rx, mut stopping)| async move {
        loop {
            let next = tokio::select! {
                _ = stopping.wait_for(|s| *s) => return None,
                next = rx.recv() => next,
            };
            match next {
                Ok(ev) => match Event::default().json_data(&ev) {
                    Ok(e) => return Some((Ok(e), (rx, stopping))),
                    Err(e) => tracing::warn!("live event not sent: {e}"),
                },
                Err(RecvError::Lagged(n)) => tracing::warn!("an /api/events client fell behind and missed {n} events"),
                Err(RecvError::Closed) => return None,
            }
        }
    });
    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("ping"))
}

/// Writes every note of the Markdown mirror again from the brain (on the watcher's thread):
/// `{notes, written, moved_away, removed, ms}`.
async fn mirror_rebuild(State(app): Shared) -> Reply {
    blocking(move || app.watcher.rebuild()).await
}

/// `?limit&cursor` of a list.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    limit: Option<u32>,
    cursor: Option<String>,
}

/// Every key's webhooks with delivery counts and the last try (Settings > Webhooks).
async fn webhooks(State(app): Shared, q: std::result::Result<Query<Page>, QueryRejection>) -> Reply {
    let q = query(q)?;
    blocking(move || app.brain.webhooks(q.limit, q.cursor.as_deref())).await
}

async fn webhook_deliveries(State(app): Shared, Path(id): Path<String>, q: std::result::Result<Query<Page>, QueryRejection>) -> Reply {
    let q = query(q)?;
    blocking(move || app.brain.webhook_deliveries(&id, q.limit, q.cursor.as_deref())).await
}

async fn delete_webhook(State(app): Shared, Path(id): Path<String>) -> Reply {
    blocking(move || app.brain.human_delete_webhook(&id)).await
}

/// Body `{key, url, events, project?}`: a hook for API key agent `key`; its secret is in this
/// answer only.
async fn create_webhook(State(app): Shared, b: std::result::Result<Json<NewWebhook>, JsonRejection>) -> Reply {
    let w = body(b)?;
    blocking(move || app.brain.human_create_webhook(w)).await
}

/// Due now, and the sender woken: the try happens within moments.
async fn retry_delivery(State(app): Shared, Path((id, delivery)): Path<(String, String)>) -> Reply {
    let a = app.clone();
    let r = blocking(move || a.brain.human_retry_delivery(&id, &delivery)).await;
    app.webhooks.notify_one();
    r
}

/// `env_list` plus who made each env: `{runtime, sandboxed, envs}`.
async fn envs(State(app): Shared) -> Reply {
    blocking(move || app.brain.env_overview()).await
}

/// Body: `env_create`'s arguments; returns at once with the build job.
async fn create_env(State(app): Shared, b: std::result::Result<Json<Value>, JsonRejection>) -> Reply {
    let v = body(b)?;
    blocking(move || app.brain.human_create_env(v)).await
}

async fn delete_env(State(app): Shared, Path(name): Path<String>) -> Reply {
    blocking(move || app.brain.human_delete_env(&name)).await
}

async fn jobs(State(app): Shared, q: std::result::Result<Query<JobList>, QueryRejection>) -> Reply {
    let q = query(q)?;
    blocking(move || app.brain.jobs(q)).await
}

async fn job(State(app): Shared, Path(id): Path<String>) -> Reply {
    blocking(move || app.brain.job(&id)).await
}

/// The end of a job's full log (512 KB at most).
async fn job_log(State(app): Shared, Path(id): Path<String>) -> Reply {
    blocking(move || app.brain.job_log(&id)).await
}

async fn stop_job(State(app): Shared, Path(id): Path<String>) -> Reply {
    blocking(move || app.brain.human_stop_job(&id)).await
}

async fn plugins(State(app): Shared) -> Reply {
    blocking(move || app.brain.plugins()).await
}

/// One plugin, with the source, manifest and capabilities its approval shows.
async fn plugin(State(app): Shared, Path(name): Path<String>) -> Reply {
    blocking(move || app.brain.plugin(&name)).await
}

async fn sessions(State(app): Shared, q: std::result::Result<Query<SessionList>, QueryRejection>) -> Reply {
    let q = query(q)?;
    blocking(move || app.brain.sessions(q)).await
}

async fn end_session(State(app): Shared, Path(id): Path<String>) -> Reply {
    blocking(move || app.brain.human_end_session(&id)).await
}

async fn memories(State(app): Shared, q: std::result::Result<Query<MemoryList>, QueryRejection>) -> Reply {
    let q = query(q)?;
    blocking(move || app.brain.memories(q)).await
}

async fn memory(State(app): Shared, Path(id): Path<String>) -> Reply {
    blocking(move || app.brain.memory(&id)).await
}

async fn create_memory(State(app): Shared, b: std::result::Result<Json<NewMemory>, JsonRejection>) -> Reply {
    let m = body(b)?;
    blocking(move || app.brain.human_create_memory(m)).await
}

async fn patch_memory(State(app): Shared, Path(id): Path<String>, b: std::result::Result<Json<MemoryPatch>, JsonRejection>) -> Reply {
    let p = body(b)?;
    blocking(move || app.brain.human_patch_memory(&id, p)).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ForgetQuery {
    reason: Option<String>,
}

async fn forget_memory(State(app): Shared, Path(id): Path<String>, q: std::result::Result<Query<ForgetQuery>, QueryRejection>) -> Reply {
    let q = query(q)?;
    blocking(move || app.brain.human_forget_memory(&id, q.reason.as_deref())).await
}

async fn restore_memory(State(app): Shared, Path(id): Path<String>) -> Reply {
    blocking(move || app.brain.human_restore_memory(&id)).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Revert {
    version: i64,
}

async fn revert_memory(State(app): Shared, Path(id): Path<String>, b: std::result::Result<Json<Revert>, JsonRejection>) -> Reply {
    let r = body(b)?;
    blocking(move || app.brain.human_revert_memory(&id, r.version)).await
}

async fn entities(State(app): Shared, q: std::result::Result<Query<EntityList>, QueryRejection>) -> Reply {
    let q = query(q)?;
    blocking(move || app.brain.entities(q)).await
}

async fn entity(State(app): Shared, Path(id): Path<String>) -> Reply {
    blocking(move || app.brain.entity(&id)).await
}

async fn patch_entity(State(app): Shared, Path(id): Path<String>, b: std::result::Result<Json<EntityPatch>, JsonRejection>) -> Reply {
    let p = body(b)?;
    blocking(move || app.brain.human_patch_entity(&id, p)).await
}

async fn revert_entity(State(app): Shared, Path(id): Path<String>, b: std::result::Result<Json<Revert>, JsonRejection>) -> Reply {
    let r = body(b)?;
    blocking(move || app.brain.human_revert_entity(&id, r.version)).await
}

/// Sent as the brain serialized it: a 50k-node graph is ~10 MB of JSON.
async fn graph(State(app): Shared, q: std::result::Result<Query<GraphQuery>, QueryRejection>) -> std::result::Result<Response, ApiError> {
    let q = query(q)?;
    let json = tokio::task::spawn_blocking(move || app.brain.graph_json(q)).await.map_err(|e| Error::internal(format!("API task failed: {e}")))??;
    Ok(([(axum::http::header::CONTENT_TYPE, "application/json")], json).into_response())
}

async fn tasks(State(app): Shared, q: std::result::Result<Query<TaskList>, QueryRejection>) -> Reply {
    let q = query(q)?;
    blocking(move || app.brain.tasks(q)).await
}

async fn task(State(app): Shared, Path(id): Path<String>) -> Reply {
    blocking(move || app.brain.task(&id)).await
}

async fn create_task(State(app): Shared, b: std::result::Result<Json<TaskPatch>, JsonRejection>) -> Reply {
    let p = body(b)?;
    blocking(move || app.brain.human_create_task(p)).await
}

async fn patch_task(State(app): Shared, Path(id): Path<String>, b: std::result::Result<Json<TaskPatch>, JsonRejection>) -> Reply {
    let p = body(b)?;
    blocking(move || app.brain.human_patch_task(&id, p)).await
}

async fn release_task(State(app): Shared, Path(id): Path<String>) -> Reply {
    blocking(move || app.brain.human_release_task(&id)).await
}

async fn ask(State(app): Shared, b: std::result::Result<Json<Ask>, JsonRejection>) -> Reply {
    let a = body(b)?;
    blocking(move || app.brain.human_ask(a)).await
}

async fn ask_state(State(app): Shared, Path(id): Path<String>) -> Reply {
    blocking(move || app.brain.ask_state(&id)).await
}

async fn workspaces(State(app): Shared, q: std::result::Result<Query<FileQuery>, QueryRejection>) -> Reply {
    let q = query(q)?;
    blocking(move || app.brain.workspaces(q)).await
}

async fn workspace_tree(State(app): Shared, Path(project): Path<String>) -> Reply {
    blocking(move || app.brain.workspace_tree(&project)).await
}

async fn workspace_file(
    State(app): Shared,
    Path((project, path)): Path<(String, String)>,
    q: std::result::Result<Query<FileVersion>, QueryRejection>,
) -> Reply {
    let q = query(q)?;
    blocking(move || app.brain.workspace_file(&project, &path, q)).await
}

/// `POST /api/files/{project}/{*path}/restore {version}`: the wildcard takes the rest of the
/// path, so the route strips `/restore` itself.
async fn restore_file(
    State(app): Shared,
    Path((project, path)): Path<(String, String)>,
    b: std::result::Result<Json<Revert>, JsonRejection>,
) -> Reply {
    let Some(file) = path.strip_suffix("/restore").filter(|f| !f.is_empty()) else {
        return Err(Error::not_found(format!("POST /api/files/{project}/{path} is no route"))
            .fix(format!("POST /api/files/{project}/{path}/restore {{\"version\": N}} restores a kept version"))
            .into());
    };
    let (file, version) = (file.to_string(), body(b)?.version);
    blocking(move || app.brain.human_restore_file(&project, &file, version)).await
}

async fn agents(State(app): Shared) -> Reply {
    blocking(move || app.brain.agents()).await
}

async fn agent(State(app): Shared, Path(id): Path<String>) -> Reply {
    blocking(move || app.brain.agent(&id)).await
}

async fn set_scopes(State(app): Shared, Path(id): Path<String>, b: std::result::Result<Json<ScopeChange>, JsonRejection>) -> Reply {
    let ch = body(b)?;
    blocking(move || app.brain.human_set_scopes(&id, ch)).await
}

async fn inbox(State(app): Shared, q: std::result::Result<Query<InboxList>, QueryRejection>) -> Reply {
    let q = query(q)?;
    blocking(move || app.brain.inbox(q)).await
}

async fn dismiss_inbox(State(app): Shared, Path(id): Path<String>) -> Reply {
    blocking(move || app.brain.human_dismiss_inbox(&id)).await
}

async fn timeline(State(app): Shared, q: std::result::Result<Query<TimelineList>, QueryRejection>) -> Reply {
    let q = query(q)?;
    blocking(move || app.brain.timeline(q)).await
}

async fn snapshots(State(app): Shared) -> Reply {
    blocking(move || app.brain.snapshots()).await
}

async fn snapshot(State(app): Shared) -> Reply {
    blocking(move || app.brain.snapshot_now()).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportBody {
    dir: PathBuf,
}

/// `{"dir": "<dir>/brain", "counts": {table: rows}}`.
async fn export(State(app): Shared, b: std::result::Result<Json<ExportBody>, JsonRejection>) -> Reply {
    let dir = body(b)?.dir;
    if !dir.is_absolute() {
        return Err(Error::invalid(format!("'{}' is not an absolute path", dir.display())).fix("pick a folder with the folder picker").into());
    }
    blocking(move || {
        let m = transfer::export(&app.home, &dir)?;
        Ok(json!({"dir": transfer::brain_dir(&dir), "counts": m.counts}))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SyncBody {
    prefer: Option<String>,
}

/// `{"outcome": "pushed" | "up_to_date" | "nothing", "message"}`. Only pushes: an import needs
/// the daemon stopped (409).
async fn sync_now(State(app): Shared, b: Bytes) -> Reply {
    let b: Option<SyncBody> = if b.is_empty() { None } else { serde_json::from_slice(&b).map_err(|e| bad("body", e.to_string()))? };
    let prefer = match b.and_then(|b| b.prefer).as_deref() {
        None => None,
        Some("local") => Some(sync::Prefer::Local),
        Some(other) => {
            return Err(Error::invalid(format!("prefer '{other}' is not possible while the daemon runs"))
                .fix("send \"local\" to push this brain; to take the repo's, stop the daemon, then atomad sync --prefer remote")
                .into());
        }
    };
    blocking(move || {
        // One sync at a time: they share the clone in <home>/sync.
        static RUNNING: Mutex<()> = Mutex::new(());
        let _one = RUNNING.lock().unwrap_or_else(|p| p.into_inner());
        let (outcome, message) = sync::sync(&app.home, None, prefer, true)?;
        Ok(json!({"outcome": outcome, "message": message}))
    })
    .await
}

/// `{"path", "text", "values"}`: config.toml as written (empty when missing), and every
/// setting it gives, defaults filled in (`{server: {bind}, embedding: {model, idle_unload_secs},
/// limits: {..}, maintenance: {..}, sync: {repo}, watcher: {folders}}`; null when the text does
/// not parse), so the app reads values without parsing TOML.
async fn get_config(State(app): Shared) -> Reply {
    blocking(move || {
        let path = paths::config(&app.home);
        let text = match std::fs::read_to_string(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            res => res.map_err(|e| Error::internal(format!("cannot read {}: {e}", path.display())))?,
        };
        let values = config::values(&text);
        Ok(json!({"path": path, "text": text, "values": values}))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigBody {
    text: String,
}

/// Validates and saves config.toml: `{"saved": true, "restart_required": true}`.
async fn put_config(State(app): Shared, b: std::result::Result<Json<ConfigBody>, JsonRejection>) -> Reply {
    let text = body(b)?.text;
    config::validate(&text).map_err(|e| Error::invalid(format!("invalid config.toml: {e}")).fix("correct that line, then save again"))?;
    blocking(move || {
        let path = paths::config(&app.home);
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, &text)
            .and_then(|()| std::fs::rename(&tmp, &path))
            .map_err(|e| Error::internal(format!("cannot write {}: {e}", path.display())).fix("make sure the data folder is writable"))?;
        Ok(json!({"saved": true, "restart_required": true}))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LogQuery {
    lines: Option<u32>,
}

/// `{"path", "lines": [..]}`: the end of logs/atomad.log (300 lines, at most 2,000).
async fn log(State(app): Shared, q: std::result::Result<Query<LogQuery>, QueryRejection>) -> Reply {
    let n = query(q)?.lines.unwrap_or(300).clamp(1, 2000) as usize;
    blocking(move || {
        let path = paths::logs(&app.home).join("atomad.log");
        let lines = tail(&path, n).map_err(|e| Error::internal(format!("cannot read {}: {e}", path.display())))?;
        Ok(json!({"path": path, "lines": lines}))
    })
    .await
}

/// The last `n` lines of the file at `path` (none when it is missing), from its last 1 MB.
fn tail(path: &FsPath, n: usize) -> std::io::Result<Vec<String>> {
    let mut f = match File::open(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        res => res?,
    };
    let start = f.metadata()?.len().saturating_sub(1 << 20);
    f.seek(SeekFrom::Start(start))?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf)?;
    let text = String::from_utf8_lossy(&buf);
    // A cut first line is not a line.
    let lines: Vec<&str> = text.lines().skip(usize::from(start > 0)).collect();
    Ok(lines[lines.len().saturating_sub(n)..].iter().map(|l| l.to_string()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_takes_the_last_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.log");
        assert!(tail(&path, 5).unwrap().is_empty());
        std::fs::write(&path, "one\ntwo\r\nthree\n").unwrap();
        assert_eq!(tail(&path, 2).unwrap(), ["two", "three"]);
        assert_eq!(tail(&path, 9).unwrap(), ["one", "two", "three"]);
        let long = format!("{}\nlast\n", "x".repeat(2 << 20));
        std::fs::write(&path, long).unwrap();
        assert_eq!(tail(&path, 3).unwrap(), ["last"], "the cut line is dropped");
    }
}

/// `{"secrets":[{name, envs, set}], "service"}`: the env secrets, never their values.
async fn secrets(State(app): Shared) -> Reply {
    blocking(move || app.brain.secrets()).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SecretValue {
    value: String,
}

/// Body `{"value":"..."}`: stores the secret in the OS keychain.
async fn set_secret(State(app): Shared, Path(name): Path<String>, b: std::result::Result<Json<SecretValue>, JsonRejection>) -> Reply {
    let v = body(b)?;
    blocking(move || app.brain.human_set_secret(&name, &v.value)).await
}

async fn delete_secret(State(app): Shared, Path(name): Path<String>) -> Reply {
    blocking(move || app.brain.human_delete_secret(&name)).await
}
