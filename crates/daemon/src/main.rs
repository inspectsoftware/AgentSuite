//! agentsuited: owns `brain.db` and serves the brain over MCP (Streamable HTTP) on loopback,
//! plus the viewer API (`/api`) for the desktop app. Its commands stop a running daemon and
//! export, import, sync or restore the brain.

mod api;
mod config;
mod sync;
mod transfer;

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{IsTerminal, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use agentsuite_brain::Brain;
use agentsuite_core::{Error, ErrorCode, paths};
use agentsuite_mcp_server::AgentSuiteServer;
use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use serde_json::Value;
use subtle::ConstantTimeEq;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{Notify, watch};

const USAGE: &str = "usage: agentsuited [--bind ADDR] [--home DIR]
       agentsuited stop | export DIR | import DIR [--yes] | sync [--repo URL] [--prefer local|remote]
       agentsuited restore SNAPSHOT [--yes]
       agentsuited --version | --help

Runs the AgentSuite daemon: the shared brain for every AI on this computer, served over MCP
at http://ADDR/mcp (bearer token in <home>/daemon.token). stdio clients use agentsuite-mcp.
One daemon per data directory: a second one says where the first runs and exits.

  --bind ADDR  listen address (default: [server] bind in config.toml, else 127.0.0.1:7878)
  --home DIR   data directory (default: $AGENTSUITE_HOME, else %APPDATA%\\AgentSuite or ~/.agentsuite)

Commands (each takes --home):
  stop         stop the daemon of this data directory (waits up to 10 s for it to finish)
  export DIR   write the brain to DIR/brain/: one JSON-lines file per table and manifest.json.
               Works while the daemon runs. Embeddings are not exported.
  import DIR   replace this brain with the export in DIR. The daemon must be stopped. The old
               brain.db is snapshotted to snapshots/ first; --yes is needed when it holds
               memories or entities. Vectors of rows the import leaves unchanged are kept; the
               daemon embeds the rest.
  sync         move the brain between devices through a private git repo (--repo URL, saved
               to config.toml [sync] once it clones): pushes this brain when only it changed
               (no session may be open while the daemon runs), imports the repo's when only
               that changed (daemon stopped). What the daemon writes on its own (auto-closed
               sessions, digests) is not a change. Single-writer migration, not multi-master:
               use one device at a time and sync when you switch. When both changed it stops;
               --prefer local (push this brain on top of the repo's history) or --prefer remote
               (import the repo's brain after a snapshot) picks the winner.
  restore SNAPSHOT
               replace this brain with snapshots/SNAPSHOT (a file name, e.g.
               brain-2026-10-22.db). The daemon must be stopped. The current brain.db is
               snapshotted first; --yes is needed when it holds memories or entities.

Logging: AGENTSUITE_LOG or RUST_LOG filter (default info), to stderr.";

enum Cmd {
    Serve,
    Stop,
    Export(PathBuf),
    Import(PathBuf),
    Sync,
    Restore(String),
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
    let (mut bind, mut home, mut yes, mut repo, mut prefer) = (None, None, false, None, None);
    let mut words = Vec::new();
    while let Some(a) = it.next() {
        let mut value = || it.next().ok_or_else(|| format!("{a} needs a value"));
        match a.as_str() {
            "--bind" => bind = Some(value()?),
            "--home" => home = Some(value()?.into()),
            "--repo" => repo = Some(value()?),
            "--prefer" => prefer = Some(value()?.parse()?),
            "--yes" | "-y" => yes = true,
            "--version" | "-V" => {
                println!("agentsuited {}", env!("CARGO_PKG_VERSION"));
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
        [c @ ("export" | "import")] => return Err(format!("{c} needs a directory")),
        ["restore"] => return Err("restore needs a snapshot name, e.g. brain-2026-10-22.db".into()),
        _ => return Err(format!("unknown command '{}'", words.join(" "))),
    };
    let stray = [
        ("--bind", bind.is_some() && !matches!(cmd, Cmd::Serve)),
        ("--yes", yes && !matches!(cmd, Cmd::Import(_) | Cmd::Restore(_))),
        ("--repo", repo.is_some() && !matches!(cmd, Cmd::Sync)),
        ("--prefer", prefer.is_some() && !matches!(cmd, Cmd::Sync)),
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
            eprintln!("agentsuited: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let filter = tracing_subscriber::EnvFilter::try_from_env("AGENTSUITE_LOG")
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
            format!(
                "exported {} memories, {} entities, {} sessions and {} events to {} (content_hash {})",
                m.count("memories"),
                m.count("entities"),
                m.count("sessions"),
                m.count("events"),
                transfer::brain_dir(&dir).display(),
                m.content_hash
            )
        }),
        Cmd::Import(dir) => import(&home, &dir, args.yes).map_err(|e| e.to_string()),
        Cmd::Sync => sync::sync(&home, args.repo, args.prefer, false).map(|(_, done)| done).map_err(|e| e.to_string()),
        Cmd::Restore(name) => restore(&home, &name, args.yes).map_err(|e| e.to_string()),
    };
    match done {
        Ok(msg) => {
            if !msg.is_empty() {
                println!("{msg}");
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("agentsuited: {e}");
            ExitCode::FAILURE
        }
    }
}

/// How long a starting daemon waits for a lock held without a `daemon.addr`: an import or sync
/// (seconds, even at 100k memories), or another daemon still opening the brain.
const LOCK_WAIT: Duration = Duration::from_secs(60);

async fn run(home: PathBuf, bind: Option<String>, started: Instant) -> Result<(), String> {
    let started_at = (Instant::now(), agentsuite_core::now());
    // One daemon per home, settled first: a second one must never touch the first one's brain
    // (it would close the "orphan" sessions that are in fact live).
    let mut waiting = false;
    let lock = loop {
        if let Some(lock) = lock_home(&home).map_err(|e| e.to_string())? {
            break lock;
        }
        if let Some(addr) = read_addr(&home) {
            println!("agentsuited is already running for this home ({addr})");
            return Ok(());
        }
        if !std::mem::replace(&mut waiting, true) {
            tracing::info!("waiting for {} (held by an import or sync, or a daemon still starting)", paths::lock(&home).display());
        }
        if started.elapsed() > LOCK_WAIT {
            return Err(format!(
                "{} is still held after {} s, and no daemon wrote {}\nfix: let the agentsuited import or sync that holds it finish (or end that agentsuited process), then {}",
                paths::lock(&home).display(),
                LOCK_WAIT.as_secs(),
                paths::daemon_addr(&home).display(),
                agentsuited(&home, "")
            ));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    // Released by the OS when the process exits, once no background thread can touch brain.db:
    // `agentsuited stop` waits for exactly that before an import may replace the file.
    std::mem::forget(lock);
    let cfg = config::Config::load(&home)?;
    let token = ensure_token(&home)?;

    // Bind before opening the brain, so a daemon that cannot serve leaves it untouched.
    let bind = bind.unwrap_or(cfg.server.bind.clone());
    let fix = format!("fix: {} (or change [server] bind in {})", agentsuited(&home, "--bind 127.0.0.1:7879"), paths::config(&home).display());
    let listener = match TcpListener::bind(&bind).await {
        Ok(l) => l,
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            // The daemon of another home.
            if is_agentsuited(&bind).await {
                println!("agentsuited is already running on {bind}");
                return Ok(());
            }
            return Err(format!("{bind} is in use by another program\n{fix}"));
        }
        Err(e) => return Err(format!("cannot listen on {bind}: {e}\n{fix}")),
    };
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    let brain = Brain::open(&home, cfg.brain()).map_err(|e| e.to_string())?;
    let closed = brain.close_orphan_sessions().map_err(|e| e.to_string())?;
    if closed > 0 {
        tracing::info!("auto-closed {closed} session(s) left open by the last run");
    }
    let addr_file = paths::daemon_addr(&home);
    std::fs::write(&addr_file, addr.to_string()).map_err(|e| format!("cannot write {}: {e}", addr_file.display()))?;
    brain.start_background();

    let mcp_cfg = StreamableHttpServerConfig::default();
    let stop = mcp_cfg.cancellation_token.clone();
    let asked = Arc::new(Notify::new());
    let (stopping_tx, stopping) = watch::channel(false);
    let idle = Duration::from_secs(u64::from(cfg.maintenance.session_idle_minutes) * 60);
    let app = App {
        brain: brain.clone(),
        addr,
        home: home.clone(),
        started: started_at,
        asked: asked.clone(),
        stopping,
        sync_repo: cfg.sync.repo.clone(),
    };
    let app = router(app, token, mcp_cfg, idle);
    tracing::info!("startup: ready in {:.1} ms (http://{addr}/mcp)", started.elapsed().as_secs_f64() * 1000.0);

    tokio::spawn({
        let stop = stop.clone();
        async move {
            tokio::select! {
                _ = shutdown_signal() => {}
                _ = asked.notified() => {}
            }
            tracing::info!("shutting down");
            stop.cancel();
            // Ends the app's event streams, which graceful shutdown would otherwise wait for.
            let _ = stopping_tx.send(true);
        }
    });
    let served = axum::serve(listener, app).with_graceful_shutdown(stop.cancelled_owned()).await;
    let _ = std::fs::remove_file(&addr_file);
    // Session handlers are still being torn down; end their brain sessions (with digests) here.
    match tokio::task::spawn_blocking(move || brain.close_orphan_sessions()).await {
        Ok(Ok(n)) if n > 0 => tracing::info!("auto-closed {n} open session(s)"),
        Ok(Err(e)) => tracing::warn!("closing open sessions: {e}"),
        _ => {}
    }
    served.map_err(|e| format!("server failed: {e}"))
}

/// `agentsuited <args>` as the user would type it for `home`: with `--home` unless that is the
/// default one, so a fix line never acts on another brain.
pub(crate) fn agentsuited(home: &Path, args: &str) -> String {
    let mut cmd = String::from("agentsuited");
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
pub(crate) fn lock_home(home: &Path) -> agentsuite_core::Result<Option<File>> {
    let path = paths::lock(home);
    let fix = "pass --home DIR (or set AGENTSUITE_HOME) to a folder you can write";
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

/// `agentsuited stop`: asks this home's daemon to shut down (`POST /shutdown` with the token)
/// and waits until it has released the home lock.
async fn stop(home: &Path) -> agentsuite_core::Result<String> {
    if lock_home(home)?.is_some() {
        return Ok(format!("agentsuited is not running for {}", home.display()));
    }
    let again = agentsuited(home, "stop");
    let addr = read_addr(home)
        .ok_or_else(|| Error::internal("agentsuited is still starting (no daemon.addr yet)").fix(format!("{again} in a few seconds")))?;
    let token = std::fs::read_to_string(paths::token(home))?;
    let port = addr.rsplit(':').next().unwrap_or_default();
    let req = format!(
        "POST /shutdown HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer {}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        token.trim()
    );
    let resp = http(&addr, &req, Duration::from_secs(5))
        .await
        .map_err(|e| Error::internal(format!("cannot reach agentsuited at {addr}: {e}")).fix(format!("{again} again")))?;
    if !resp.starts_with("HTTP/1.1 200") {
        let body = resp.split_once("\r\n\r\n").map_or(resp.as_str(), |(_, b)| b);
        return Err(Error::internal(format!("agentsuited at {addr} refused to stop: {}", body.trim())));
    }
    let until = Instant::now() + Duration::from_secs(10);
    while lock_home(home)?.is_none() {
        if Instant::now() > until {
            return Err(Error::internal(format!("agentsuited at {addr} did not stop within 10 s"))
                .fix(format!("end the process whose pid http://{addr}/health shows (Task Manager or kill)")));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok(format!("agentsuited stopped ({addr})"))
}

/// `agentsuited import`: [`transfer::import`] under the home lock. The manifest is read first,
/// so a mistyped folder is named before the human stops the daemon for it.
fn import(home: &Path, dir: &Path, yes: bool) -> agentsuite_core::Result<String> {
    transfer::Manifest::read(dir)?;
    let Some(lock) = lock_home(home)? else {
        let again = agentsuited(home, &format!("import {}{}", dir.display(), if yes { " --yes" } else { "" }));
        return Err(Error::new(ErrorCode::Conflict, "agentsuited is running for this home, and import replaces its brain.db")
            .fix(format!("{}, then {again}", agentsuited(home, "stop"))));
    };
    transfer::import(home, dir, yes, &lock)
}

/// `agentsuited restore`: [`transfer::restore`] under the home lock.
fn restore(home: &Path, name: &str, yes: bool) -> agentsuite_core::Result<String> {
    let Some(lock) = lock_home(home)? else {
        let again = agentsuited(home, &format!("restore {name}{}", if yes { " --yes" } else { "" }));
        return Err(Error::new(ErrorCode::Conflict, "agentsuited is running for this home, and restore replaces its brain.db")
            .fix(format!("{}, then {again}", agentsuited(home, "stop"))));
    };
    transfer::restore(home, name, yes, &lock)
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

/// Whether the program holding `addr` is an agentsuited (its `/health` answers within 1 s).
async fn is_agentsuited(addr: &str) -> bool {
    let req = format!("GET /health HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    http(addr, &req, Duration::from_secs(1)).await.is_ok_and(|r| r.contains(r#""service":"agentsuited""#))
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
}

/// What `/mcp`, `/api` and `/shutdown` accept besides their own protocol.
struct Guard {
    hosts: [String; 3],
    origins: [String; 2],
    token: String,
    token_file: PathBuf,
}

fn router(app: App, token: String, cfg: StreamableHttpServerConfig, idle: Duration) -> Router {
    let mut sessions = LocalSessionManager::default();
    sessions.session_config.keep_alive = Some(idle);
    let mcp = StreamableHttpService::new(
        {
            let brain = app.brain.clone();
            move || Ok(AgentSuiteServer::new(brain.clone()))
        },
        Arc::new(sessions),
        cfg,
    );
    let p = app.addr.port();
    let guard = Arc::new(Guard {
        hosts: [format!("127.0.0.1:{p}"), format!("localhost:{p}"), format!("[::1]:{p}")],
        origins: [format!("http://127.0.0.1:{p}"), format!("http://localhost:{p}")],
        token,
        token_file: paths::token(&app.home),
    });
    Router::new()
        .route_service("/mcp", mcp)
        .route("/shutdown", post(shutdown))
        .merge(api::routes())
        .route_layer(middleware::from_fn_with_state(guard, check))
        .route("/health", get(health))
        .with_state(Arc::new(app))
}

/// Host, Origin and bearer token checks for `/mcp`, `/api` and `/shutdown`. rmcp's own Host
/// check (loopback names, any port) stays on underneath; this one is stricter (exact port) and
/// explains itself. `/api` refusals are JSON (`{"error","fix"}`), the others plain text.
async fn check(State(g): State<Arc<Guard>>, req: Request, next: Next) -> Response {
    let path = req.uri().path().to_owned();
    let refuse = |status: StatusCode, error: String, fix: String| -> Response {
        let mut resp = if path.starts_with("/api/") {
            (status, Json(serde_json::json!({"error": error, "fix": fix}))).into_response()
        } else {
            (status, format!("{error}\nfix: {fix}")).into_response()
        };
        if status == StatusCode::UNAUTHORIZED {
            resp.headers_mut().insert(header::WWW_AUTHENTICATE, header::HeaderValue::from_static("Bearer"));
        }
        resp
    };
    let h = req.headers();
    let host = h.get(header::HOST).and_then(|v| v.to_str().ok()).or(req.uri().authority().map(|a| a.as_str()));
    let host = host.unwrap_or_default();
    if !g.hosts.iter().any(|a| a.eq_ignore_ascii_case(host)) {
        let error = format!("Host '{host}' refused: {path} answers only {} (DNS-rebinding protection)", g.hosts.join(", "));
        return refuse(StatusCode::FORBIDDEN, error, format!("connect to http://{}{path}", g.hosts[0]));
    }
    if let Some(origin) = h.get(header::ORIGIN) {
        let origin = origin.to_str().unwrap_or("?");
        if !g.origins.iter().any(|a| a.eq_ignore_ascii_case(origin)) {
            let error = format!("Origin '{origin}' refused: web pages may not call {path} (cross-site protection)");
            let fix = "call it from an MCP client, the AgentSuite app or agentsuited stop, which send no Origin header";
            return refuse(StatusCode::FORBIDDEN, error, fix.into());
        }
    }
    let sent = h
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
        .map(|(_, t)| t.trim());
    if !sent.is_some_and(|t| bool::from(t.as_bytes().ct_eq(g.token.as_bytes()))) {
        let what = if sent.is_some() { "wrong" } else { "missing" };
        let fix = format!("send the header 'Authorization: Bearer <token>' with the token from {}", g.token_file.display());
        return refuse(StatusCode::UNAUTHORIZED, format!("{what} bearer token for {path}"), fix);
    }
    next.run(req).await
}

/// What `agentsuited stop` calls; shutdown then runs as on Ctrl+C.
async fn shutdown(State(app): State<Arc<App>>) -> String {
    tracing::info!("shutdown requested over HTTP");
    app.asked.notify_one();
    format!("agentsuited (pid {}) is shutting down\n", std::process::id())
}

/// Liveness for the shim and humans: embedder state and counts, never brain content. No auth.
async fn health(State(app): State<Arc<App>>) -> Json<Value> {
    let brain = app.brain.clone();
    let mut v = tokio::task::spawn_blocking(move || brain.status()).await.unwrap_or_default();
    v["service"] = "agentsuited".into();
    v["addr"] = app.addr.to_string().into();
    v["pid"] = std::process::id().into();
    Json(v)
}
