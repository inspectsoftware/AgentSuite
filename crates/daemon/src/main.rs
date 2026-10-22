//! agentsuited: owns `brain.db` and serves the brain over MCP (Streamable HTTP) on loopback.

mod config;

use std::io::{IsTerminal, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use agentsuite_brain::Brain;
use agentsuite_core::paths;
use agentsuite_mcp_server::AgentSuiteServer;
use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use serde_json::Value;
use subtle::ConstantTimeEq;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const USAGE: &str = "usage: agentsuited [--bind ADDR] [--home DIR] [--version] [--help]

Runs the AgentSuite daemon: the shared brain for every AI on this computer, served over MCP
at http://ADDR/mcp (bearer token in <home>/daemon.token). stdio clients use agentsuite-mcp.

  --bind ADDR  listen address (default: [server] bind in config.toml, else 127.0.0.1:7878)
  --home DIR   data directory (default: $AGENTSUITE_HOME, else %APPDATA%\\AgentSuite or ~/.agentsuite)

Logging: AGENTSUITE_LOG or RUST_LOG filter (default info), to stderr.";

struct Args {
    bind: Option<String>,
    home: Option<PathBuf>,
}

/// `Ok(None)` when `--help`/`--version` already answered.
fn parse_args(mut it: impl Iterator<Item = String>) -> Result<Option<Args>, String> {
    let mut args = Args { bind: None, home: None };
    while let Some(a) = it.next() {
        let mut value = || it.next().ok_or_else(|| format!("{a} needs a value"));
        match a.as_str() {
            "--bind" => args.bind = Some(value()?),
            "--home" => args.home = Some(value()?.into()),
            "--version" | "-V" => {
                println!("agentsuited {}", env!("CARGO_PKG_VERSION"));
                return Ok(None);
            }
            "--help" | "-h" => {
                println!("{USAGE}");
                return Ok(None);
            }
            _ => return Err(format!("unknown argument '{a}'")),
        }
    }
    Ok(Some(args))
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
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    match rt.block_on(run(args, started)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("agentsuited: {e}");
            ExitCode::FAILURE
        }
    }
}

async fn run(args: Args, started: Instant) -> Result<(), String> {
    let home = args.home.unwrap_or_else(paths::home);
    std::fs::create_dir_all(&home).map_err(|e| format!("cannot create {}: {e}", home.display()))?;
    let cfg = config::Config::load(&home)?;
    let token = ensure_token(&home)?;

    // Bind before opening the brain: a second agentsuited must not touch the running one's
    // database (closing "orphan" sessions that are in fact live).
    let bind = args.bind.unwrap_or(cfg.server.bind.clone());
    let fix = format!("fix: agentsuited --bind 127.0.0.1:7879 (or change [server] bind in {})", paths::config(&home).display());
    let listener = match TcpListener::bind(&bind).await {
        Ok(l) => l,
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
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
    let addr_file = home.join("daemon.addr");
    std::fs::write(&addr_file, addr.to_string()).map_err(|e| format!("cannot write {}: {e}", addr_file.display()))?;
    brain.start_background();

    let mcp_cfg = StreamableHttpServerConfig::default();
    let stop = mcp_cfg.cancellation_token.clone();
    let idle = Duration::from_secs(u64::from(cfg.maintenance.session_idle_minutes) * 60);
    let app = router(brain.clone(), addr, &home, token, mcp_cfg, idle);
    tracing::info!("startup: ready in {:.1} ms (http://{addr}/mcp)", started.elapsed().as_secs_f64() * 1000.0);

    tokio::spawn({
        let stop = stop.clone();
        async move {
            shutdown_signal().await;
            tracing::info!("shutting down");
            stop.cancel();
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
    let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    opts.open(&path)
        .and_then(|mut f| f.write_all(token.as_bytes()))
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok(token)
}

/// Whether the program holding `addr` is an agentsuited (its `/health` answers within 1 s).
async fn is_agentsuited(addr: &str) -> bool {
    let probe = async {
        let mut s = tokio::net::TcpStream::connect(addr).await?;
        let req = format!("GET /health HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
        s.write_all(req.as_bytes()).await?;
        let mut buf = Vec::new();
        s.read_to_end(&mut buf).await?;
        std::io::Result::Ok(String::from_utf8_lossy(&buf).contains(r#""service":"agentsuited""#))
    };
    matches!(tokio::time::timeout(Duration::from_secs(1), probe).await, Ok(Ok(true)))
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

struct App {
    brain: Brain,
    addr: SocketAddr,
}

/// What `/mcp` accepts besides the MCP protocol itself.
struct Guard {
    hosts: [String; 3],
    origins: [String; 2],
    token: String,
    token_file: PathBuf,
}

fn router(brain: Brain, addr: SocketAddr, home: &Path, token: String, cfg: StreamableHttpServerConfig, idle: Duration) -> Router {
    let mut sessions = LocalSessionManager::default();
    sessions.session_config.keep_alive = Some(idle);
    let mcp = StreamableHttpService::new(
        {
            let brain = brain.clone();
            move || Ok(AgentSuiteServer::new(brain.clone()))
        },
        Arc::new(sessions),
        cfg,
    );
    let p = addr.port();
    let guard = Arc::new(Guard {
        hosts: [format!("127.0.0.1:{p}"), format!("localhost:{p}"), format!("[::1]:{p}")],
        origins: [format!("http://127.0.0.1:{p}"), format!("http://localhost:{p}")],
        token,
        token_file: paths::token(home),
    });
    Router::new()
        .route_service("/mcp", mcp)
        .route_layer(middleware::from_fn_with_state(guard, check))
        .route("/health", get(health))
        .with_state(Arc::new(App { brain, addr }))
}

/// Host, Origin and bearer token checks for `/mcp`. rmcp's own Host check (loopback names, any
/// port) stays on underneath; this one is stricter (exact port) and explains itself.
async fn check(State(g): State<Arc<Guard>>, req: Request, next: Next) -> Response {
    let h = req.headers();
    let host = h.get(header::HOST).and_then(|v| v.to_str().ok()).or(req.uri().authority().map(|a| a.as_str()));
    let host = host.unwrap_or_default();
    if !g.hosts.iter().any(|a| a.eq_ignore_ascii_case(host)) {
        let msg = format!(
            "Host '{host}' refused: /mcp answers only {} (DNS-rebinding protection)\nfix: connect to http://{}/mcp",
            g.hosts.join(", "),
            g.hosts[0]
        );
        return (StatusCode::FORBIDDEN, msg).into_response();
    }
    if let Some(origin) = h.get(header::ORIGIN) {
        let origin = origin.to_str().unwrap_or("?");
        if !g.origins.iter().any(|a| a.eq_ignore_ascii_case(origin)) {
            let msg = format!(
                "Origin '{origin}' refused: web pages may not call /mcp (cross-site protection)\nfix: call it from an MCP client, which sends no Origin header"
            );
            return (StatusCode::FORBIDDEN, msg).into_response();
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
        let msg = format!(
            "{what} bearer token for /mcp\nfix: send the header 'Authorization: Bearer <token>' with the token from {}",
            g.token_file.display()
        );
        return (StatusCode::UNAUTHORIZED, [(header::WWW_AUTHENTICATE, "Bearer")], msg).into_response();
    }
    next.run(req).await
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
