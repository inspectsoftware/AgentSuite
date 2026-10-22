//! `agentsuite-mcp`: line-delimited JSON-RPC on stdin/stdout ⇄ the daemon's Streamable HTTP `/mcp`.
//!
//! A raw JSON-RPC proxy (no MCP library), so MCP methods it has never heard of pass through
//! untouched. Starts `agentsuited` when nothing answers. stdout carries only JSON-RPC lines;
//! diagnostics go to stderr.

use std::path::{Path, PathBuf};
use std::process::{ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agentsuite_core::{Error, paths, truncate};
use reqwest::header::{ACCEPT, CONTENT_TYPE};
use reqwest::{Client, Method, RequestBuilder, Response, StatusCode, Url};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::{sleep, timeout};

const DEFAULT_BIND: &str = "127.0.0.1:7878";
const SESSION: &str = "mcp-session-id";
const PROTOCOL: &str = "mcp-protocol-version";
const USAGE: &str = "\
agentsuite-mcp: stdio bridge from an MCP client to the AgentSuite daemon (agentsuited),
which it starts if nothing answers.

usage: agentsuite-mcp [--url URL] [--token TOKEN]
  --url URL      daemon endpoint, e.g. http://127.0.0.1:7878/mcp
                 (default: <home>/daemon.addr, else config.toml [server] bind)
  --token TOKEN  bearer token (default: $AGENTSUITE_TOKEN, else <home>/daemon.token)
  -h, --help     this text
  -V, --version  version
env: AGENTSUITE_HOME (data dir), AGENTSUITE_TOKEN, AGENTSUITE_DAEMON_BIN (daemon to start)
";

macro_rules! diag {
    ($($arg:tt)*) => {
        eprintln!("agentsuite-mcp: {}", format!($($arg)*).replace('\n', " | "))
    };
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let Args { url: url_arg, token: token_arg } = match parse_args(std::env::args().skip(1)) {
        Ok(Some(args)) => args,
        Ok(None) => return ExitCode::SUCCESS,
        Err(e) => {
            diag!("{e} (see agentsuite-mcp --help)");
            return ExitCode::from(2);
        }
    };
    let http = match Client::builder().no_proxy().build() {
        Ok(http) => http,
        Err(e) => {
            diag!("cannot create HTTP client: {}", chain(&e));
            return ExitCode::FAILURE;
        }
    };
    let token_arg = token_arg
        .or_else(|| std::env::var("AGENTSUITE_TOKEN").ok())
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty());
    let (out, lines_out) = unbounded_channel();
    let writer = tokio::spawn(write_stdout(lines_out));
    let shim = Arc::new(Shim {
        http,
        home: paths::home(),
        url_arg,
        token_arg,
        session: Mutex::default(),
        protocol: Mutex::default(),
        up: AtomicBool::new(false),
        start: tokio::sync::Mutex::default(),
        initialized: AtomicBool::new(false),
        ended: AtomicBool::new(false),
        stream: Mutex::default(),
        out,
    });

    let mut tasks = JoinSet::new();
    let mut stdin = BufReader::new(tokio::io::stdin()).lines();
    loop {
        match stdin.next_line().await {
            Ok(Some(line)) => {
                let line = line.trim_end_matches('\r');
                if !line.trim().is_empty() {
                    tasks.spawn(shim.clone().handle(line.to_owned()));
                }
                while tasks.try_join_next().is_some() {}
            }
            Ok(None) => break,
            Err(e) => {
                diag!("stdin: {e}");
                break;
            }
        }
    }

    // stdin closed: let in-flight answers reach stdout, end the session, drain the writer.
    let _ = timeout(Duration::from_secs(5), async { while tasks.join_next().await.is_some() {} }).await;
    tasks.shutdown().await;
    let stream = shim.stream.lock().unwrap().take();
    if let Some(stream) = stream {
        stream.abort();
        let _ = stream.await;
    }
    shim.close_session().await;
    drop(shim); // last sender: the writer ends once everything queued is written
    let _ = timeout(Duration::from_secs(2), writer).await;
    ExitCode::SUCCESS
}

#[derive(Default)]
struct Args {
    url: Option<String>,
    token: Option<String>,
}

/// `Ok(None)` when `--help` or `--version` was answered.
fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Option<Args>, String> {
    let mut parsed = Args::default();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}home: {}", paths::home().display());
                return Ok(None);
            }
            "-V" | "--version" => {
                println!("agentsuite-mcp {}", env!("CARGO_PKG_VERSION"));
                return Ok(None);
            }
            "--url" => {
                let u = args.next().ok_or("--url needs a value")?;
                Url::parse(&u).map_err(|e| format!("bad --url {u}: {e}"))?;
                parsed.url = Some(u);
            }
            "--token" => parsed.token = Some(args.next().ok_or("--token needs a value")?),
            _ => return Err(format!("unknown argument {arg}")),
        }
    }
    Ok(Some(parsed))
}

struct Shim {
    http: Client,
    home: PathBuf,
    url_arg: Option<String>,
    /// `--token` or `AGENTSUITE_TOKEN`; without it the token file is re-read per request,
    /// because the daemon creates it on first start.
    token_arg: Option<String>,
    session: Mutex<Option<String>>,
    protocol: Mutex<Option<String>>,
    /// A daemon answered `/health`; until then each POST checks first.
    up: AtomicBool,
    /// Serializes autostart and keeps its failure, so later requests fail fast with the same advice.
    start: tokio::sync::Mutex<Option<String>>,
    /// `initialize` returned a result; the GET stream opens after `notifications/initialized`.
    initialized: AtomicBool,
    /// The daemon lost the session (stopped or restarted). Until the next `initialize` the shim
    /// answers requests itself: a daemon it started would not know the session either, and
    /// would only block `agentsuited import`/`sync`.
    ended: AtomicBool,
    stream: Mutex<Option<JoinHandle<()>>>,
    out: UnboundedSender<String>,
}

impl Shim {
    fn url(&self) -> String {
        resolve_url(self.url_arg.as_deref(), &self.home)
    }

    /// Whether requests may go out: `--url` names the daemon, or this home's daemon runs. Else
    /// whatever listens at an old or default address is not it and must not get the token.
    fn trusted(&self) -> bool {
        self.url_arg.is_some() || running_addr(&self.home).is_some()
    }

    fn log_path(&self) -> PathBuf {
        paths::logs(&self.home).join("agentsuited.log")
    }

    fn request(&self, method: Method, accept: &str, init: bool) -> RequestBuilder {
        let mut req = self.http.request(method, self.url()).header(ACCEPT, accept);
        if self.trusted()
            && let Some(token) = resolve_token(self.token_arg.as_deref(), &self.home)
        {
            req = req.bearer_auth(token);
        }
        // `initialize` opens a new session, so it carries none.
        if !init {
            if let Some(sid) = self.session.lock().unwrap().clone() {
                req = req.header(SESSION, sid);
            }
            if let Some(version) = self.protocol.lock().unwrap().clone() {
                req = req.header(PROTOCOL, version);
            }
        }
        req
    }

    /// Forwards one stdin message and writes whatever answers it.
    async fn handle(self: Arc<Self>, line: String) {
        let msg: Value = serde_json::from_str(&line).unwrap_or_default();
        let method = msg.get("method").and_then(Value::as_str);
        let init = method == Some("initialize");
        let id = msg.get("id").filter(|id| method.is_some() && !id.is_null());
        if !init && self.ended.load(Relaxed) {
            return self.fail(&msg, &session_ended());
        }
        let resp = match self.post(line, init).await {
            Ok(resp) => resp,
            Err(e) => return self.fail(&msg, &e),
        };
        let status = resp.status();
        if init && let Some(sid) = resp.headers().get(SESSION).and_then(|v| v.to_str().ok()) {
            *self.session.lock().unwrap() = Some(sid.to_owned());
            self.ended.store(false, Relaxed);
        }
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            // rmcp answers some JSON-RPC errors (unknown method, bad headers) with a 4xx.
            if serde_json::from_str::<Value>(&body).is_ok_and(|v| v.get("jsonrpc").is_some()) {
                return self.emit(&body);
            }
            return self.fail(&msg, &self.status_error(status, &body, init));
        }
        if method == Some("notifications/initialized") && self.initialized.load(Relaxed) {
            self.open_stream();
        }
        if matches!(status, StatusCode::ACCEPTED | StatusCode::NO_CONTENT) {
            return;
        }
        if !self.relay(resp, id, init).await {
            let fix = format!("retry; if it keeps failing see {}", self.log_path().display());
            self.fail(&msg, &teach("agentsuited closed the response before answering", fix));
        }
    }

    /// POSTs one message. Checks `/health` (starting the daemon if needed) before the first POST
    /// and after a refused connection, unless that refusal ended the session. `Err` is a
    /// teaching message.
    async fn post(&self, body: String, init: bool) -> Result<Response, String> {
        // The daemon is gone (stopped or killed): treated like a refused connection.
        if self.up.load(Relaxed) && !self.trusted() {
            self.up.store(false, Relaxed);
            if !init && self.end_session() {
                return Err(session_ended());
            }
        }
        if !self.up.load(Relaxed) {
            self.ensure_daemon().await?;
        }
        let send = || {
            self.request(Method::POST, "application/json, text/event-stream", init)
                .header(CONTENT_TYPE, "application/json")
                .body(body.clone())
                .send()
        };
        let resp = match send().await {
            Err(e) if e.is_connect() && !init && self.end_session() => return Err(session_ended()),
            Err(e) if e.is_connect() => {
                self.ensure_daemon().await?;
                send().await
            }
            resp => resp,
        };
        resp.map_err(|e| {
            teach(
                format!("cannot reach AgentSuite at {}: {}", self.url(), chain(&e)),
                "start the daemon: agentsuited",
            )
        })
    }

    /// Makes sure `/health` answers, starting agentsuited if it does not.
    async fn ensure_daemon(&self) -> Result<(), String> {
        let mut failed = self.start.lock().await;
        // Generous: a slow but running daemon must not get a second one started next to it.
        let result = if self.healthy(Duration::from_secs(1)).await {
            Ok(())
        } else if let Some(e) = &*failed {
            Err(e.clone())
        } else {
            self.start_daemon().await
        };
        match &result {
            Ok(()) => self.up.store(true, Relaxed),
            Err(e) => *failed = Some(e.clone()),
        }
        result
    }

    /// Whether this home's daemon (or `--url`) answers HTTP. A server that is not AgentSuite is
    /// reported by the POST's own status; starting a daemon on a taken port would not help.
    async fn healthy(&self, wait: Duration) -> bool {
        if !self.trusted() {
            return false;
        }
        let Ok(url) = Url::parse(&self.url()).and_then(|u| u.join("/health")) else {
            return false;
        };
        self.http.get(url).timeout(wait).send().await.is_ok()
    }

    async fn start_daemon(&self) -> Result<(), String> {
        let bin = daemon_bin()?;
        let log = self.log_path();
        let bind = self.url_arg.as_deref().and_then(bind_of);
        let mut child = spawn_daemon(&bin, &self.home, &log, bind).map_err(|e| {
            let what = format!("cannot start {}: {e}", bin.display());
            teach(what, "run agentsuited in a terminal to see why")
        })?;
        diag!("started {} (log: {})", bin.display(), log.display());
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            sleep(Duration::from_millis(100)).await;
            // Short: Windows takes ~2 s to report a refused loopback connection.
            if self.healthy(Duration::from_millis(300)).await {
                return Ok(());
            }
            // Exit 0 too: "already running" for another home that holds the address.
            if let Ok(Some(status)) = child.try_wait()
                && !self.healthy(Duration::from_secs(1)).await
            {
                let what = format!("agentsuited exited at start ({status}); see {}", log.display());
                return Err(teach(what, "run agentsuited in a terminal to see the error"));
            }
        }
        let what = format!(
            "started agentsuited but {} did not answer /health within 10 s; see {}",
            self.url(),
            log.display()
        );
        Err(teach(what, "run agentsuited in a terminal to see why"))
    }

    /// Writes each payload of a JSON or SSE body as one stdout line as soon as it arrives.
    /// Returns whether one of them answered `id` (true when there is nothing to answer).
    async fn relay(&self, mut resp: Response, id: Option<&Value>, init: bool) -> bool {
        let mut answered = id.is_none();
        let mut emit = |payload: &str| {
            if !answered || init {
                let v: Value = serde_json::from_str(payload).unwrap_or_default();
                answered |= v.get("method").is_none() && v.get("id") == id;
                if init && let Some(version) = v["result"]["protocolVersion"].as_str() {
                    *self.protocol.lock().unwrap() = Some(version.to_owned());
                    self.initialized.store(true, Relaxed);
                }
            }
            self.emit(payload);
        };
        let sse = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("text/event-stream"));
        if !sse {
            match resp.text().await {
                Ok(body) if !body.trim().is_empty() => emit(&body),
                Ok(_) => {}
                Err(e) => diag!("reading response: {}", chain(&e)),
            }
            return answered;
        }
        let mut events = Sse::default();
        loop {
            match resp.chunk().await {
                Ok(Some(bytes)) => events.push(&bytes).iter().for_each(|p| emit(p)),
                Ok(None) => break,
                Err(e) => {
                    diag!("event stream broke: {}", chain(&e));
                    break;
                }
            }
        }
        answered
    }

    fn emit(&self, payload: &str) {
        let _ = self.out.send(one_line(payload));
    }

    /// Answers the requests in `msg` with a JSON-RPC error; everything is also logged.
    fn fail(&self, msg: &Value, text: &str) {
        diag!("{text}");
        if let Some(reply) = error_reply(msg, text) {
            let _ = self.out.send(reply);
        }
    }

    /// Teaching message for an HTTP error that carried no JSON-RPC answer.
    fn status_error(&self, status: StatusCode, body: &str, init: bool) -> String {
        let body = truncate(body.trim(), 200);
        if status == StatusCode::NOT_FOUND && !init && self.end_session() {
            return session_ended();
        }
        match status.as_u16() {
            401 => teach(
                "AgentSuite rejected the bearer token (401)",
                format!(
                    "the token is in {}; drop or correct --token/AGENTSUITE_TOKEN, then restart this MCP client",
                    paths::token(&self.home).display()
                ),
            ),
            403 => teach(
                format!("AgentSuite refused the request (403): {body}"),
                format!("use the loopback address: agentsuite-mcp --url http://{DEFAULT_BIND}/mcp"),
            ),
            404 => teach(
                format!("{} is not an AgentSuite /mcp endpoint (404)", self.url()),
                format!("agentsuite-mcp --url http://{DEFAULT_BIND}/mcp"),
            ),
            500.. => teach(
                format!("agentsuited failed ({status}): {body}"),
                format!("retry; if it keeps failing see {}", self.log_path().display()),
            ),
            _ => format!("AgentSuite answered {status}: {body}"),
        }
    }

    /// Opens the GET stream for server-initiated messages unless it is already running.
    fn open_stream(self: &Arc<Self>) {
        let mut stream = self.stream.lock().unwrap();
        if stream.as_ref().is_none_or(JoinHandle::is_finished) {
            *stream = Some(tokio::spawn(self.clone().listen()));
        }
    }

    /// Forwards the GET event stream, reconnecting with backoff until the session ends; `main`
    /// aborts it on stdin EOF.
    async fn listen(self: Arc<Self>) {
        let mut backoff = Duration::from_secs(1);
        while !self.ended.load(Relaxed) {
            match self.request(Method::GET, "text/event-stream", false).send().await {
                // 405: the server offers no stream. 404: the session is gone; POSTs report that.
                Ok(r) if matches!(r.status(), StatusCode::METHOD_NOT_ALLOWED | StatusCode::NOT_FOUND) => {
                    return;
                }
                Ok(r) if r.status().is_success() => {
                    backoff = Duration::from_secs(1);
                    self.relay(r, None, false).await;
                }
                Ok(r) => diag!("event stream: HTTP {}", r.status()),
                Err(e) if e.is_connect() && self.end_session() => return,
                Err(e) => diag!("event stream: {}", chain(&e)),
            }
            sleep(backoff).await;
            backoff = (backoff * 2).min(Duration::from_secs(30));
        }
    }

    /// Drops the session after the daemon refused a connection or did not know it. Returns
    /// whether a session was dropped, now or earlier, so the caller answers with `session_ended`.
    fn end_session(&self) -> bool {
        let mut session = self.session.lock().unwrap();
        if session.take().is_some() {
            self.ended.store(true, Relaxed);
        }
        self.ended.load(Relaxed)
    }

    /// Ends the MCP session now instead of leaving it to the daemon's idle timeout.
    async fn close_session(&self) {
        if self.session.lock().unwrap().is_none() || !self.trusted() {
            return;
        }
        let req = self.request(Method::DELETE, "application/json", false);
        if let Err(e) = req.timeout(Duration::from_secs(2)).send().await {
            diag!("ending session: {}", chain(&e));
        }
    }
}

/// The only writer of stdout, so lines of concurrent responses never interleave.
async fn write_stdout(mut lines: UnboundedReceiver<String>) {
    let mut stdout = tokio::io::stdout();
    while let Some(mut line) = lines.recv().await {
        line.push('\n');
        if stdout.write_all(line.as_bytes()).await.is_err() || stdout.flush().await.is_err() {
            return;
        }
    }
}

/// `--url`, else `http://<daemon.addr>/mcp` of the running daemon, else config `[server] bind`,
/// else 127.0.0.1:7878 (only named in messages: see [`Shim::trusted`]).
fn resolve_url(arg: Option<&str>, home: &Path) -> String {
    if let Some(url) = arg {
        return url.to_owned();
    }
    let addr = running_addr(home).unwrap_or_else(|| config_bind(home));
    format!("http://{addr}/mcp")
}

/// `daemon.addr`, only while another process holds `daemon.lock` (the daemon of this home):
/// after a crash the file stays, and another program may have taken that address since. Such a
/// stale file is removed under the lock, so a daemon starting meanwhile never takes it for a
/// running one (as the desktop app does).
fn running_addr(home: &Path) -> Option<String> {
    let lock = std::fs::OpenOptions::new().write(true).open(paths::lock(home)).ok()?;
    match lock.try_lock() {
        Err(std::fs::TryLockError::WouldBlock) => {}
        Ok(()) => {
            let _ = std::fs::remove_file(paths::daemon_addr(home));
            return None;
        }
        Err(std::fs::TryLockError::Error(_)) => return None,
    }
    let addr = std::fs::read_to_string(paths::daemon_addr(home)).ok()?;
    Some(addr.trim().to_owned()).filter(|a| !a.is_empty())
}

fn config_bind(home: &Path) -> String {
    let path = paths::config(home);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return DEFAULT_BIND.to_owned();
    };
    match text.parse::<toml::Table>() {
        Ok(cfg) => cfg
            .get("server")
            .and_then(|s| s.get("bind"))
            .and_then(|b| b.as_str())
            .unwrap_or(DEFAULT_BIND)
            .to_owned(),
        Err(e) => {
            diag!("ignoring {}: {e}", path.display());
            DEFAULT_BIND.to_owned()
        }
    }
}

/// `--token`/`AGENTSUITE_TOKEN`, else the trimmed token file.
fn resolve_token(arg: Option<&str>, home: &Path) -> Option<String> {
    if let Some(token) = arg {
        return Some(token.to_owned());
    }
    let token = std::fs::read_to_string(paths::token(home)).ok()?;
    Some(token.trim().to_owned()).filter(|t| !t.is_empty())
}

/// `host:port` of `--url`, so a daemon we start binds where the shim looks.
fn bind_of(url: &str) -> Option<String> {
    let url = Url::parse(url).ok()?;
    Some(format!("{}:{}", url.host_str()?, url.port_or_known_default()?))
}

/// `AGENTSUITE_DAEMON_BIN`, else `agentsuited` next to this exe, else on `PATH`.
fn daemon_bin() -> Result<PathBuf, String> {
    let name = format!("agentsuited{}", std::env::consts::EXE_SUFFIX);
    if let Some(bin) = std::env::var_os("AGENTSUITE_DAEMON_BIN").filter(|b| !b.is_empty()) {
        let bin = PathBuf::from(bin);
        return if bin.is_file() {
            Ok(bin)
        } else {
            Err(teach(
                format!("AgentSuite is not running and AGENTSUITE_DAEMON_BIN={} does not exist", bin.display()),
                format!("point AGENTSUITE_DAEMON_BIN at {name} or unset it, then restart this MCP client"),
            ))
        };
    }
    let beside = std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.join(&name)));
    let path = std::env::var_os("PATH").unwrap_or_default();
    let on_path = std::env::split_paths(&path).map(|dir| dir.join(&name));
    beside.into_iter().chain(on_path).find(|p| p.is_file()).ok_or_else(|| {
        teach(
            "AgentSuite is not running and agentsuited was not found next to agentsuite-mcp or on PATH",
            "install it (cargo install --path crates/daemon) or start agentsuited, then restart this MCP client",
        )
    })
}

/// Starts the daemon detached (no console window, outlives the shim), output appended to `log`.
fn spawn_daemon(bin: &Path, home: &Path, log: &Path, bind: Option<String>) -> std::io::Result<std::process::Child> {
    std::fs::create_dir_all(paths::logs(home))?;
    let log = std::fs::OpenOptions::new().create(true).append(true).open(log)?;
    let mut cmd = std::process::Command::new(bin);
    cmd.env("AGENTSUITE_HOME", home).stdin(Stdio::null()).stdout(log.try_clone()?).stderr(log);
    if let Some(bind) = bind {
        cmd.arg("--bind").arg(bind);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        keep_stdio_from_children();
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.spawn()
}

/// Windows children inherit every inheritable handle, including the client's stdio pipes held by
/// this process. A daemon holding our stdout would keep the client from ever seeing it close.
#[cfg(windows)]
fn keep_stdio_from_children() {
    use std::os::windows::io::AsRawHandle;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetHandleInformation(handle: *mut std::ffi::c_void, mask: u32, flags: u32) -> i32;
    }
    const HANDLE_FLAG_INHERIT: u32 = 1;
    let std_handles = [
        std::io::stdin().as_raw_handle(),
        std::io::stdout().as_raw_handle(),
        std::io::stderr().as_raw_handle(),
    ];
    for handle in std_handles {
        // SAFETY: only clears the inherit flag of this process's own std handles; a null or
        // invalid handle makes the call fail harmlessly.
        unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) };
    }
}

/// JSON-RPC error answering every request in `msg` (one message or a batch); `None` when
/// nothing waits for an answer (notifications, responses, unparseable input).
fn error_reply(msg: &Value, text: &str) -> Option<String> {
    let reply = |m: &Value| {
        let id = m.get("id").filter(|id| !id.is_null() && m.get("method").is_some())?;
        Some(json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32000, "message": text}}))
    };
    match msg {
        Value::Array(batch) => {
            let replies: Vec<Value> = batch.iter().filter_map(reply).collect();
            (!replies.is_empty()).then(|| Value::Array(replies).to_string())
        }
        m => reply(m).map(|r| r.to_string()),
    }
}

/// The answer to every request after the daemon lost the session. Only the client can open a
/// new one, and a client restarted mid-import would start the daemon too early.
fn session_ended() -> String {
    teach(
        "the MCP session ended: agentsuited was stopped or restarted (agentsuited stop, import and sync stop it)",
        "restart this MCP client once any import or sync has finished; it starts agentsuited again",
    )
}

/// "<what went wrong>\nfix: <exact fix>", the format of every AgentSuite error.
fn teach(what: impl Into<String>, fix: impl Into<String>) -> String {
    Error::internal(what).fix(fix).to_string()
}

/// A JSON payload as one stdout line. Raw newlines in JSON can only be whitespace between
/// tokens (inside strings they are escaped), so turning them into spaces keeps it equal.
fn one_line(payload: &str) -> String {
    payload.trim().replace(['\r', '\n'], " ")
}

/// An error with its causes; reqwest's own message rarely says why a request failed.
fn chain(e: &dyn std::error::Error) -> String {
    let mut out = e.to_string();
    let mut cause = e.source();
    while let Some(c) = cause {
        out.push_str(": ");
        out.push_str(&c.to_string());
        cause = c.source();
    }
    out
}

/// Incremental `text/event-stream` parser: yields each event's data (multiple `data:` lines
/// joined with `\n`), skips events without data, and ignores comments and other fields.
/// Takes `\n`, `\r\n` or `\r` line endings, split anywhere across chunks.
#[derive(Default)]
struct Sse {
    line: Vec<u8>,
    data: Vec<u8>,
    after_cr: bool,
}

impl Sse {
    fn push(&mut self, bytes: &[u8]) -> Vec<String> {
        let mut events = Vec::new();
        for &b in bytes {
            let after_cr = std::mem::replace(&mut self.after_cr, b == b'\r');
            match b {
                b'\n' if after_cr => {} // second half of \r\n
                b'\r' | b'\n' => self.end_line(&mut events),
                _ => self.line.push(b),
            }
        }
        events
    }

    fn end_line(&mut self, events: &mut Vec<String>) {
        let line = std::mem::take(&mut self.line);
        if line.is_empty() {
            let data = std::mem::take(&mut self.data);
            let data = data.strip_suffix(b"\n").unwrap_or(&data);
            if !data.is_empty() {
                events.push(String::from_utf8_lossy(data).into_owned());
            }
        } else if let Some(value) = line.strip_prefix(b"data:") {
            self.data.extend_from_slice(value.strip_prefix(b" ").unwrap_or(value));
            self.data.push(b'\n');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(chunks: &[&str]) -> Vec<String> {
        let mut sse = Sse::default();
        chunks.iter().flat_map(|c| sse.push(c.as_bytes())).collect()
    }

    #[test]
    fn sse_splits_anywhere() {
        let stream = "id: 0\r\ndata:\r\n\r\n: ping\r\n\r\nevent: message\r\ndata: {\"a\":1}\r\n\r\n";
        let whole = feed(&[stream]);
        assert_eq!(whole, ["{\"a\":1}"]);
        let bytes: Vec<String> = stream.chars().map(String::from).collect();
        assert_eq!(feed(&bytes.iter().map(String::as_str).collect::<Vec<_>>()), whole);
        // mid-line and mid-CRLF: a split \r\n must not end the event early
        assert_eq!(feed(&["data: a\r", "\ndata: b\r", "\n\r", "\n"]), ["a\nb"]);
        assert_eq!(feed(&["data: {\"x\"", ":2}\n", "\n"]), ["{\"x\":2}"]);
    }

    #[test]
    fn sse_fields_and_endings() {
        let stream = ": comment\nretry: 10\nid: 7\nevent: message\ndata:one\ndata: two\nfoo: bar\n\n";
        assert_eq!(feed(&[stream]), ["one\ntwo"]);
        assert_eq!(feed(&["data: x\r\rdata: y\n\n"]), ["x", "y"]);
        assert!(feed(&["data:\n\nid: 1\n\n", "data: never ended\n"]).is_empty());
    }

    #[test]
    fn url_resolution_order() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        assert_eq!(resolve_url(None, home), "http://127.0.0.1:7878/mcp");
        std::fs::write(paths::config(home), "[server]\nbind = \"127.0.0.1:9000\"\n").unwrap();
        assert_eq!(resolve_url(None, home), "http://127.0.0.1:9000/mcp");
        // A daemon.addr counts only while the daemon holds the lock; a stale one is removed.
        std::fs::write(paths::daemon_addr(home), "127.0.0.1:5555\r\n").unwrap();
        assert_eq!(running_addr(home), None, "no lock file: no daemon ever ran here");
        let lock = std::fs::File::create(paths::lock(home)).unwrap();
        assert_eq!(resolve_url(None, home), "http://127.0.0.1:9000/mcp");
        assert!(!paths::daemon_addr(home).exists(), "the stale daemon.addr is removed");
        std::fs::write(paths::daemon_addr(home), "127.0.0.1:5555\r\n").unwrap();
        lock.try_lock().unwrap();
        assert_eq!(resolve_url(None, home), "http://127.0.0.1:5555/mcp");
        assert_eq!(resolve_url(Some("http://h:1/mcp"), home), "http://h:1/mcp");
        assert_eq!(bind_of("http://127.0.0.1:9000/mcp").as_deref(), Some("127.0.0.1:9000"));
        assert_eq!(bind_of("http://[::1]/mcp").as_deref(), Some("[::1]:80"));
    }

    #[test]
    fn token_resolution_order() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        assert_eq!(resolve_token(None, home), None);
        std::fs::write(paths::token(home), "  \n").unwrap();
        assert_eq!(resolve_token(None, home), None);
        std::fs::write(paths::token(home), "abc123\r\n").unwrap();
        assert_eq!(resolve_token(None, home).as_deref(), Some("abc123"));
        assert_eq!(resolve_token(Some("cli"), home).as_deref(), Some("cli"));
    }

    #[test]
    fn errors_answer_requests_only() {
        let req = json!({"jsonrpc": "2.0", "id": 7, "method": "tools/list"});
        let reply: Value = serde_json::from_str(&error_reply(&req, "down\nfix: x").unwrap()).unwrap();
        assert_eq!(reply, json!({"jsonrpc": "2.0", "id": 7, "error": {"code": -32000, "message": "down\nfix: x"}}));
        assert!(error_reply(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}), "x").is_none());
        assert!(error_reply(&json!({"jsonrpc": "2.0", "id": 1, "result": {}}), "x").is_none());
        assert!(error_reply(&Value::Null, "x").is_none());
        let batch = json!([req, {"jsonrpc": "2.0", "method": "notifications/x"}]);
        let replies: Value = serde_json::from_str(&error_reply(&batch, "x").unwrap()).unwrap();
        assert_eq!(replies.as_array().unwrap().len(), 1);
        assert_eq!(one_line("{\"a\":\r\n1}\n"), "{\"a\":  1}");
    }
}
