//! atomad: owns `brain.db` and serves the brain over MCP (Streamable HTTP) on loopback,
//! plus the viewer API (`/api`) for the desktop app and the public REST API (`/v1`, crate
//! `atoma-api`). Its commands stop a running daemon and
//! export, import, sync or restore the brain.

mod api;
mod auth;
mod config;
mod remote;
mod sync;
mod transfer;

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{IsTerminal, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use atoma_brain::Brain;
use atoma_core::{Error, ErrorCode, paths};
use atoma_mcp_server::AtomaServer;
use axum::extract::State;
use axum::middleware;
use axum::routing::{get, post};
use axum::{Json, Router};
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{Notify, watch};

const USAGE: &str = "usage: atomad [--bind ADDR] [--home DIR]
       atomad stop | export DIR | import DIR [--yes] | sync [--repo URL] [--prefer local|remote]
       atomad restore SNAPSHOT [--yes] | mirror --rebuild
       atomad --version | --help

Runs the Atoma daemon: the shared brain for every AI on this computer, served over MCP
at http://ADDR/mcp (bearer token in <home>/daemon.token). stdio clients use atoma-mcp.
One daemon per data directory: a second one says where the first runs and exits.

  --bind ADDR  listen address (default: [server] bind in config.toml, else 127.0.0.1:7878)
  --home DIR   data directory (default: $ATOMA_HOME, else %APPDATA%\\Atoma or ~/.atoma)

Commands (each takes --home):
  stop         stop the daemon of this data directory (waits up to 10 s for it to finish)
  export DIR   write the brain to DIR/brain/: one JSON-lines file per table, manifest.json,
               and the workspace files (up to 10 MB each; .git-like folders, node_modules and
               links stay behind). Works while the daemon runs. Embeddings are not exported.
  import DIR   replace this brain and the workspace files with the export in DIR. The daemon
               must be stopped. The old brain.db is snapshotted to snapshots/ first; --yes is
               needed when it holds memories or entities. What a replaced or removed workspace
               file held is kept as a file version. Vectors of rows the import leaves unchanged
               are kept; the daemon embeds the rest. This device's API keys, agent tokens,
               approvals, task claims, file versions, inbox and mirror state are kept as they
               are (they are never exported).
  sync         move the brain and the workspace files between devices through a private git
               repo (--repo URL, saved to config.toml [sync] once it clones): pushes this
               brain when only it changed (no session may be open while the daemon runs),
               imports the repo's when only that changed (daemon stopped). What the daemon writes on its own (auto-closed
               sessions, digests) is not a change. Single-writer migration, not multi-master:
               use one device at a time and sync when you switch. When both changed it stops;
               --prefer local (push this brain on top of the repo's history) or --prefer remote
               (import the repo's brain after a snapshot) picks the winner.
  restore SNAPSHOT
               replace this brain with snapshots/SNAPSHOT (a file name, e.g.
               brain-2026-10-22.db). The daemon must be stopped. The current brain.db is
               snapshotted first; --yes is needed when it holds memories or entities. This
               device's API keys, agent tokens, approvals, task claims, file versions, inbox
               and mirror state stay as they are now (revoked keys stay revoked); the workspace
               files are not touched.
  mirror --rebuild
               write every note of the Markdown mirror (notes/) again from the brain, edits
               not read back yet included. Through the running daemon, or on its own.

Logging: ATOMA_LOG or RUST_LOG filter (default info), to stderr.";

enum Cmd {
    Serve,
    Stop,
    Export(PathBuf),
    Import(PathBuf),
    Sync,
    Restore(String),
    MirrorRebuild,
}

struct Args {
    cmd: Cmd,
    bind: Option<String>,
    home: Option<PathBuf>,
    yes: bool,
    repo: Option<String>,
    prefer: Option<sync::Prefer>,
}

/// `Ok(None)` when `--help`/`--version` already answered.
fn parse_args(mut it: impl Iterator<Item = String>) -> Result<Option<Args>, String> {
    let (mut bind, mut home, mut yes, mut repo, mut prefer, mut rebuild) = (None, None, false, None, None, false);
    let mut words = Vec::new();
    while let Some(a) = it.next() {
        let mut value = || it.next().ok_or_else(|| format!("{a} needs a value"));
        match a.as_str() {
            "--bind" => bind = Some(value()?),
            "--home" => home = Some(value()?.into()),
            "--repo" => repo = Some(value()?),
            "--prefer" => prefer = Some(value()?.parse()?),
            "--yes" | "-y" => yes = true,
            "--rebuild" => rebuild = true,
            "--version" | "-V" => {
                println!("atomad {}", env!("CARGO_PKG_VERSION"));
                return Ok(None);
            }
            "--help" | "-h" => {
                println!("{USAGE}");
                return Ok(None);
            }
            w if !w.starts_with('-') => words.push(w.to_string()),
            _ => return Err(format!("unknown argument '{a}'")),
        }
    }
    let cmd = match words.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] => Cmd::Serve,
        ["stop"] => Cmd::Stop,
        ["export", dir] => Cmd::Export(dir.into()),
        ["import", dir] => Cmd::Import(dir.into()),
        ["sync"] => Cmd::Sync,
        ["restore", name] => Cmd::Restore(name.into()),
        ["mirror"] if rebuild => Cmd::MirrorRebuild,
        ["mirror"] => return Err("mirror needs --rebuild".into()),
        [c @ ("export" | "import")] => return Err(format!("{c} needs a directory")),
        ["restore"] => return Err("restore needs a snapshot name, e.g. brain-2026-10-22.db".into()),
        _ => return Err(format!("unknown command '{}'", words.join(" "))),
    };
    let stray = [
        ("--bind", bind.is_some() && !matches!(cmd, Cmd::Serve)),
        ("--yes", yes && !matches!(cmd, Cmd::Import(_) | Cmd::Restore(_))),
        ("--repo", repo.is_some() && !matches!(cmd, Cmd::Sync)),
        ("--prefer", prefer.is_some() && !matches!(cmd, Cmd::Sync)),
        ("--rebuild", rebuild && !matches!(cmd, Cmd::MirrorRebuild)),
    ];
    if let Some((flag, _)) = stray.iter().find(|(_, s)| *s) {
        return Err(format!("{flag} does not apply to this command"));
    }
    Ok(Some(Args { cmd, bind, home, yes, repo, prefer }))
}

fn main() -> ExitCode {
    let started = Instant::now();
    let args = match parse_args(std::env::args().skip(1)) {
        Ok(Some(a)) => a,
        Ok(None) => return ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("atomad: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let filter = tracing_subscriber::EnvFilter::try_from_env("ATOMA_LOG")
        .or_else(|_| tracing_subscriber::EnvFilter::try_from_default_env())
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info,rmcp=warn"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .init();
    let home = args.home.unwrap_or_else(paths::home);
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    let done = match args.cmd {
        Cmd::Serve => rt.block_on(run(home, args.bind, started)).map(|()| String::new()),
        Cmd::Stop => rt.block_on(stop(&home)).map_err(|e| e.to_string()),
        Cmd::Export(dir) => transfer::export(&home, &dir).map_err(|e| e.to_string()).map(|m| {
            let done = format!(
                "exported {} memories, {} entities, {} tasks, {} sessions, {} events and {} workspace files to {} (content_hash {})",
                m.count("memories"),
                m.count("entities"),
                m.count("tasks"),
                m.count("sessions"),
                m.count("events"),
                m.count("workspaces"),
                transfer::brain_dir(&dir).display(),
                m.content_hash
            );
            match m.skipped_note() {
                Some(note) => format!("{done}
{note}"),
                None => done,
            }
        }),
        Cmd::Import(dir) => import(&home, &dir, args.yes).map_err(|e| e.to_string()),
        Cmd::Sync => sync::sync(&home, args.repo, args.prefer, false).map(|(_, done)| done).map_err(|e| e.to_string()),
        Cmd::Restore(name) => restore(&home, &name, args.yes).map_err(|e| e.to_string()),
        Cmd::MirrorRebuild => rt.block_on(mirror_rebuild(&home)).map_err(|e| e.to_string()),
    };
    match done {
        Ok(msg) => {
            if !msg.is_empty() {
                println!("{msg}");
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("atomad: {e}");
            ExitCode::FAILURE
        }
    }
}

/// How long a starting daemon waits for a lock held without a `daemon.addr`: an import or sync
/// (seconds, even at 100k memories), or another daemon still opening the brain.
const LOCK_WAIT: Duration = Duration::from_secs(60);

async fn run(home: PathBuf, bind: Option<String>, started: Instant) -> Result<(), String> {
    let started_at = (Instant::now(), atoma_core::now());
    // One daemon per home, settled first: a second one must never touch the first one's brain
    // (it would close the "orphan" sessions that are in fact live).
    let mut waiting = false;
    let lock = loop {
        if let Some(lock) = lock_home(&home).map_err(|e| e.to_string())? {
            break lock;
        }
        if let Some(addr) = read_addr(&home) {
            println!("atomad is already running for this home ({addr})");
            return Ok(());
        }
        if !std::mem::replace(&mut waiting, true) {
            tracing::info!("waiting for {} (held by an import or sync, or a daemon still starting)", paths::lock(&home).display());
        }
        if started.elapsed() > LOCK_WAIT {
            return Err(format!(
                "{} is still held after {} s, and no daemon wrote {}\nfix: let the atomad import or sync that holds it finish (or end that atomad process), then {}",
                paths::lock(&home).display(),
                LOCK_WAIT.as_secs(),
                paths::daemon_addr(&home).display(),
                atomad(&home, "")
            ));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    // Released by the OS when the process exits, once no background thread can touch brain.db:
    // `atomad stop` waits for exactly that before an import may replace the file.
    std::mem::forget(lock);
    let cfg = config::Config::load(&home)?;
    let token = ensure_token(&home)?;

    // Bind before opening the brain, so a daemon that cannot serve leaves it untouched.
    let bind = bind.unwrap_or(cfg.server.bind.clone());
    let fix = format!("fix: {} (or change [server] bind in {})", atomad(&home, "--bind 127.0.0.1:7879"), paths::config(&home).display());
    let listener = match TcpListener::bind(&bind).await {
        Ok(l) => l,
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            // The daemon of another home.
            if is_atomad(&bind).await {
                println!("atomad is already running on {bind}");
                return Ok(());
            }
            return Err(format!("{bind} is in use by another program\n{fix}"));
        }
        Err(e) => return Err(format!("cannot listen on {bind}: {e}\n{fix}")),
    };
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    // Remote mode: its own TLS listener. A failure there is reported (log, /api/status), never
    // fatal: this computer's own clients keep working.
    let remote = if cfg.remote.enabled {
        let bound = match remote::load(&home, &cfg.remote) {
            Ok(tls) => match TcpListener::bind(&cfg.remote.bind).await {
                Ok(l) => Ok((l, tls)),
                Err(e) => Err(format!("cannot listen on {}: {e}\nfix: change [remote] bind in {}", cfg.remote.bind, paths::config(&home).display())),
            },
            Err(e) => Err(e),
        };
        if let Err(e) = &bound {
            tracing::error!("remote mode is off: {e}");
        }
        Some(bound)
    } else {
        None
    };
    let remote_status = match &remote {
        None => remote::status(&cfg.remote, &Err(String::new())),
        Some(Ok((l, tls))) => remote::status(&cfg.remote, &l.local_addr().map(|a| (a, tls)).map_err(|e| e.to_string())),
        Some(Err(e)) => remote::status(&cfg.remote, &Err(e.clone())),
    };
    let brain = Brain::open(&home, cfg.brain()).map_err(|e| e.to_string())?;
    // Webhooks subscribe first, so the events of everything below (the last run's sessions
    // closed, plugins settled, maintenance) are queued for them too.
    let (stopping_tx, stopping) = watch::channel(false);
    let webhooks = atoma_webhooks::start(brain.clone(), atoma_webhooks::Options::new(addr), stopping.clone());
    atoma_plugins::Plugins::start(&brain, &home, &cfg.plugins).map_err(|e| e.to_string())?;
    let closed = brain.close_orphan_sessions().map_err(|e| e.to_string())?;
    if closed > 0 {
        tracing::info!("auto-closed {closed} session(s) left open by the last run");
    }
    let addr_file = paths::daemon_addr(&home);
    std::fs::write(&addr_file, addr.to_string()).map_err(|e| format!("cannot write {}: {e}", addr_file.display()))?;
    brain.start_background();
    let folders = cfg.watcher.folders.iter().map(PathBuf::from).collect();
    let watcher = atoma_watcher::Watcher::start(brain.clone(), &home, atoma_watcher::Options { folders, ..Default::default() });
    let watcher = Arc::new(watcher.map_err(|e| e.to_string())?);

    let mcp_cfg = StreamableHttpServerConfig::default();
    let stop = mcp_cfg.cancellation_token.clone();
    let asked = Arc::new(Notify::new());
    let idle = Duration::from_secs(u64::from(cfg.maintenance.session_idle_minutes) * 60);
    let app = App {
        brain: brain.clone(),
        addr,
        home: home.clone(),
        started: started_at,
        asked: asked.clone(),
        stopping,
        sync_repo: cfg.sync.repo.clone(),
        watcher: watcher.clone(),
        webhooks,
        remote: remote_status,
    };
    let app = Arc::new(app);
    let guard = auth::Guard::new(addr.port(), token, &home, brain.clone());
    if let Some(Ok((tcp, tls))) = remote {
        let port = tcp.local_addr().map_err(|e| e.to_string())?.port();
        let mut rcfg = StreamableHttpServerConfig::default().with_allowed_hosts(tls.names.clone());
        rcfg.cancellation_token = stop.child_token();
        let r = remote_router(app.clone(), Arc::new(guard.remote(port, &tls.names)), rcfg, idle);
        let listener = remote::TlsListener::new(tcp, tls.acceptor).map_err(|e| e.to_string())?;
        tracing::info!("remote: https://{}:{port}/mcp for agent tokens and API keys (certificate {})", tls.names.first().map_or("?", String::as_str), tls.fingerprint);
        let stop = stop.clone();
        tokio::spawn(async move {
            if let Err(e) = axum::serve(listener, r).with_graceful_shutdown(stop.cancelled_owned()).await {
                tracing::error!("remote listener failed: {e}");
            }
        });
    }
    let app = router(app, Arc::new(guard), mcp_cfg, idle);
    tracing::info!("startup: ready in {:.1} ms (http://{addr}/mcp)", started.elapsed().as_secs_f64() * 1000.0);

    // What is written once `stopping` ended the webhook listener, for `queue_late_events`.
    let (late_tx, mut late_rx) = tokio::sync::oneshot::channel();
    tokio::spawn({
        let stop = stop.clone();
        let jobs = brain.clone();
        async move {
            tokio::select! {
                _ = shutdown_signal() => {}
                _ = asked.notified() => {}
            }
            tracing::info!("shutting down");
            let _ = late_tx.send(jobs.subscribe());
            stop.cancel();
            // Running env jobs are killed, so a call waiting on one returns and shutdown is not held up.
            tokio::task::spawn_blocking(move || jobs.stop_jobs());
            // Ends the app's event streams (and the webhook listener), which graceful shutdown
            // would otherwise wait for.
            let _ = stopping_tx.send(true);
        }
    });
    let served = axum::serve(listener, app).with_graceful_shutdown(stop.cancelled_owned()).await;
    let _ = std::fs::remove_file(&addr_file);
    watcher.stop();
    // Session handlers are still being torn down; end their brain sessions (with digests) here.
    let late = late_rx.try_recv().ok();
    let closed = tokio::task::spawn_blocking(move || {
        let n = brain.close_orphan_sessions();
        if let Some(rx) = late {
            queue_late_events(&brain, rx);
        }
        n
    });
    match closed.await {
        Ok(Ok(n)) if n > 0 => tracing::info!("auto-closed {n} open session(s)"),
        Ok(Err(e)) => tracing::warn!("closing open sessions: {e}"),
        _ => {}
    }
    served.map_err(|e| format!("server failed: {e}"))
}

/// Queues for webhooks the events written after their listener stopped (`rx` was subscribed as
/// shutdown began): the last calls, the sessions closed on the way out. The rows are sent on the
/// next start. An event the listener took just before it stopped may be queued twice, which
/// at-least-once delivery allows (receivers dedupe on the event id).
fn queue_late_events(brain: &Brain, mut rx: tokio::sync::broadcast::Receiver<atoma_brain::LiveEvent>) {
    use tokio::sync::broadcast::error::TryRecvError;
    loop {
        match rx.try_recv() {
            Ok(ev) => {
                if let Err(e) = brain.webhook_enqueue(&ev) {
                    tracing::warn!("webhooks: queueing an event failed: {e}");
                }
            }
            Err(TryRecvError::Lagged(n)) => tracing::warn!("webhooks: missed {n} events written while shutting down"),
            Err(_) => return,
        }
    }
}

/// `atomad <args>` as the user would type it for `home`: with `--home` unless that is the
/// default one, so a fix line never acts on another brain.
pub(crate) fn atomad(home: &Path, args: &str) -> String {
    let mut cmd = String::from("atomad");
    if home != paths::home() {
        cmd += &format!(" --home \"{}\"", home.display());
    }
    if !args.is_empty() {
        cmd += &format!(" {args}");
    }
    cmd
}

/// Takes `<home>/daemon.lock`, held until the returned file is dropped or the process exits.
/// `None` when another process (the running daemon, an import) holds it.
pub(crate) fn lock_home(home: &Path) -> atoma_core::Result<Option<File>> {
    let path = paths::lock(home);
    let fix = "pass --home DIR (or set ATOMA_HOME) to a folder you can write";
    std::fs::create_dir_all(home).map_err(transfer::io_err("create", home, fix))?;
    let file = OpenOptions::new().create(true).truncate(false).write(true).open(&path).map_err(transfer::io_err("open", &path, fix))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(Error::internal(format!("cannot lock {}: {e}", path.display()))),
    }
}

/// `ip:port` from `daemon.addr`, when a daemon wrote one.
fn read_addr(home: &Path) -> Option<String> {
    let addr = std::fs::read_to_string(paths::daemon_addr(home)).ok()?;
    Some(addr.trim().to_string()).filter(|a| !a.is_empty())
}

/// `atomad stop`: asks this home's daemon to shut down (`POST /shutdown` with the token)
/// and waits until it has released the home lock.
async fn stop(home: &Path) -> atoma_core::Result<String> {
    if lock_home(home)?.is_some() {
        return Ok(format!("atomad is not running for {}", home.display()));
    }
    let again = atomad(home, "stop");
    let addr = read_addr(home)
        .ok_or_else(|| Error::internal("atomad is still starting (no daemon.addr yet)").fix(format!("{again} in a few seconds")))?;
    let token = std::fs::read_to_string(paths::token(home))?;
    let port = addr.rsplit(':').next().unwrap_or_default();
    let req = format!(
        "POST /shutdown HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        token.trim()
    );
    let resp = http(&addr, &req, Duration::from_secs(5))
        .await
        .map_err(|e| Error::internal(format!("cannot reach atomad at {addr}: {e}")).fix(format!("{again} again")))?;
    if !resp.starts_with("HTTP/1.1 200") {
        let body = resp.split_once("\r\n\r\n").map_or(resp.as_str(), |(_, b)| b);
        return Err(Error::internal(format!("atomad at {addr} refused to stop: {}", body.trim())));
    }
    let until = Instant::now() + Duration::from_secs(10);
    while lock_home(home)?.is_none() {
        if Instant::now() > until {
            return Err(Error::internal(format!("atomad at {addr} did not stop within 10 s"))
                .fix(format!("end the process whose pid http://{addr}/health shows (Task Manager or kill)")));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok(format!("atomad stopped ({addr})"))
}

/// `atomad import`: [`transfer::import`] under the home lock. The manifest is read first,
/// so a mistyped folder is named before the human stops the daemon for it.
fn import(home: &Path, dir: &Path, yes: bool) -> atoma_core::Result<String> {
    transfer::Manifest::read(dir)?;
    let Some(lock) = lock_home(home)? else {
        let again = atomad(home, &format!("import {}{}", dir.display(), if yes { " --yes" } else { "" }));
        return Err(Error::new(ErrorCode::Conflict, "atomad is running for this home, and import replaces its brain.db")
            .fix(format!("{}, then {again}", atomad(home, "stop"))));
    };
    transfer::import(home, dir, yes, &lock)
}

/// `atomad restore`: [`transfer::restore`] under the home lock.
fn restore(home: &Path, name: &str, yes: bool) -> atoma_core::Result<String> {
    let Some(lock) = lock_home(home)? else {
        let again = atomad(home, &format!("restore {name}{}", if yes { " --yes" } else { "" }));
        return Err(Error::new(ErrorCode::Conflict, "atomad is running for this home, and restore replaces its brain.db")
            .fix(format!("{}, then {again}", atomad(home, "stop"))));
    };
    transfer::restore(home, name, yes, &lock)
}

/// `atomad mirror --rebuild`: every note written again from the brain, by the running
/// daemon (its watcher owns `notes/`) or, when none runs, here under the home lock.
async fn mirror_rebuild(home: &Path) -> atoma_core::Result<String> {
    let done = |v: Value| {
        format!(
            "wrote {} of {} notes to {} in {} ms ({} stale notes moved to .trash)",
            v["written"],
            v["notes"],
            paths::notes(home).display(),
            v["ms"],
            v["moved_away"]
        )
    };
    if let Some(_lock) = lock_home(home)? {
        let cfg = config::Config::load(home).map_err(Error::internal)?;
        let brain = Brain::open(home, cfg.brain())?;
        return atoma_watcher::rebuild(&brain, home).map(done);
    }
    let again = atomad(home, "mirror --rebuild");
    let addr = read_addr(home).ok_or_else(|| Error::internal("atomad is still starting (no daemon.addr yet)").fix(format!("{again} in a few seconds")))?;
    let token = std::fs::read_to_string(paths::token(home))?;
    let port = addr.rsplit(':').next().unwrap_or_default();
    let req = format!(
        "POST /api/mirror/rebuild HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        token.trim()
    );
    let resp = http(&addr, &req, Duration::from_secs(600))
        .await
        .map_err(|e| Error::internal(format!("cannot reach atomad at {addr}: {e}")).fix(format!("{again} again")))?;
    let (head, body) = resp.split_once("\r\n\r\n").unwrap_or((resp.as_str(), ""));
    if !head.starts_with("HTTP/1.1 200") {
        return Err(Error::internal(format!("atomad at {addr} could not rebuild the notes: {}", body.trim())));
    }
    Ok(done(serde_json::from_str(body.trim())?))
}

/// Reads `daemon.token`, creating it (32 random bytes, hex; 0600 on Unix) when missing or empty.
fn ensure_token(home: &Path) -> Result<String, String> {
    let path = paths::token(home);
    match std::fs::read_to_string(&path) {
        Ok(t) if !t.trim().is_empty() => return Ok(t.trim().to_string()),
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(format!("cannot read {}: {e}", path.display())),
        _ => {}
    }
    let mut bytes = [0u8; 32];
    rand::fill(&mut bytes);
    let token = transfer::hex(&bytes);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    opts.open(&path)
        .and_then(|mut f| f.write_all(token.as_bytes()))
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok(token)
}

/// One HTTP/1.1 exchange with `addr` (`req` should say `Connection: close`): the whole response.
async fn http(addr: &str, req: &str, limit: Duration) -> std::io::Result<String> {
    let exchange = async {
        let mut s = tokio::net::TcpStream::connect(addr).await?;
        s.write_all(req.as_bytes()).await?;
        let mut buf = Vec::new();
        s.read_to_end(&mut buf).await?;
        Ok(String::from_utf8_lossy(&buf).into_owned())
    };
    tokio::time::timeout(limit, exchange).await.unwrap_or_else(|_| Err(std::io::ErrorKind::TimedOut.into()))
}

/// Whether the program holding `addr` is an atomad (its `/health` answers within 1 s).
async fn is_atomad(addr: &str) -> bool {
    let req = format!("GET /health HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    http(addr, &req, Duration::from_secs(1)).await.is_ok_and(|r| r.contains(r#""service":"atomad""#))
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    // Ctrl+Break is what process managers can send to a console process group on Windows.
    #[cfg(windows)]
    {
        let mut brk = tokio::signal::windows::ctrl_break().expect("Ctrl+Break handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = brk.recv() => {}
        }
    }
}

pub(crate) struct App {
    pub brain: Brain,
    pub addr: SocketAddr,
    pub home: PathBuf,
    /// When the daemon started serving, and that time as RFC 3339.
    pub started: (Instant, String),
    /// Notified by `POST /shutdown`.
    asked: Arc<Notify>,
    /// Turns true when the daemon shuts down; ends `/api/events` streams.
    pub stopping: watch::Receiver<bool>,
    /// `[sync] repo` from config.toml at start.
    pub sync_repo: String,
    /// File watcher and Markdown mirror (`POST /api/mirror/rebuild`).
    pub watcher: Arc<atoma_watcher::Watcher>,
    /// Wakes the webhook sender (a delivery the human retried is due now).
    pub webhooks: Arc<Notify>,
    /// Remote mode as it started: `{enabled, addr, names, fingerprint, …}` or `{enabled, error}`.
    pub remote: Value,
}

fn mcp_service(brain: Brain, cfg: StreamableHttpServerConfig, idle: Duration) -> StreamableHttpService<AtomaServer, LocalSessionManager> {
    let mut sessions = LocalSessionManager::default();
    sessions.session_config.keep_alive = Some(idle);
    StreamableHttpService::new(move || Ok(AtomaServer::new(brain.clone())), Arc::new(sessions), cfg)
}

fn router(app: Arc<App>, guard: Arc<auth::Guard>, cfg: StreamableHttpServerConfig, idle: Duration) -> Router {
    Router::new()
        .route_service("/mcp", mcp_service(app.brain.clone(), cfg, idle))
        .route("/shutdown", post(shutdown))
        .merge(api::routes())
        .merge(auth::routes())
        .merge(atoma_api::routes(app.brain.clone(), app.stopping.clone()))
        .route_layer(middleware::from_fn_with_state(guard, auth::check))
        .route("/health", get(health))
        .merge(atoma_api::public())
        .with_state(app)
}

/// The remote listener's routes: `/mcp` and `/v1` behind the remote guard, a `/health` that
/// tells only what answers, and the API docs. Never `/api` or `/shutdown`.
fn remote_router(app: Arc<App>, guard: Arc<auth::Guard>, cfg: StreamableHttpServerConfig, idle: Duration) -> Router {
    Router::new()
        .route_service("/mcp", mcp_service(app.brain.clone(), cfg, idle))
        .merge(atoma_api::routes(app.brain.clone(), app.stopping.clone()))
        .route_layer(middleware::from_fn_with_state(guard, auth::check))
        .route("/health", get(|| async { Json(serde_json::json!({"service": "atomad", "version": env!("CARGO_PKG_VERSION"), "remote": true})) }))
        .merge(atoma_api::public())
        .with_state(app)
}

/// What `atomad stop` calls; shutdown then runs as on Ctrl+C.
async fn shutdown(State(app): State<Arc<App>>) -> String {
    tracing::info!("shutdown requested over HTTP");
    app.asked.notify_one();
    format!("atomad (pid {}) is shutting down\n", std::process::id())
}

/// Liveness for the shim and humans: embedder state and counts, never brain content. No auth.
async fn health(State(app): State<Arc<App>>) -> Json<Value> {
    let brain = app.brain.clone();
    let mut v = tokio::task::spawn_blocking(move || brain.status()).await.unwrap_or_default();
    v["service"] = "atomad".into();
    v["addr"] = app.addr.to_string().into();
    v["pid"] = std::process::id().into();
    Json(v)
}
