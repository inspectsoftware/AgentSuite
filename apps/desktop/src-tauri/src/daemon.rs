//! The daemon as the app sees it: its binary, its address and token (read on every call; the
//! token never reaches the webview), its viewer API, its live events and its CLI.

use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agentsuite_core::paths;
use reqwest::{Client, Method};
use serde::Serialize;
use serde_json::Value;
use tauri::{AppHandle, Emitter};
use tokio::sync::Notify;

/// Why a command failed and the exact fix. `offline`: no daemon answered, so the webview shows
/// its Start daemon banner. `status` is the HTTP status, 0 when there was no HTTP answer.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Failure {
    pub error: String,
    pub fix: Option<String>,
    pub status: u16,
    pub offline: bool,
}

impl Failure {
    pub fn new(error: impl Into<String>, fix: impl Into<String>) -> Self {
        Self { error: error.into(), fix: Some(fix.into()), status: 0, offline: false }
    }

    fn offline() -> Self {
        Self { offline: true, ..Self::new("AgentSuite is not running", "start the daemon") }
    }

    /// From an AgentSuite CLI error: `agentsuited: <what>\nfix: <how>`.
    fn from_cli(stderr: &str) -> Self {
        let text = stderr.trim();
        let text = text.strip_prefix("agentsuited: ").unwrap_or(text);
        let (error, fix) = match text.split_once("\nfix: ") {
            Some((what, fix)) => (what.trim().to_owned(), Some(fix.trim().to_owned())),
            None => (text.to_owned(), None),
        };
        Self { error, fix, status: 0, offline: false }
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.fix {
            Some(fix) => write!(f, "{}\nfix: {fix}", self.error),
            None => f.write_str(&self.error),
        }
    }
}

/// Whether a daemon answers, and whether its live event stream is connected.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct Link {
    pub online: bool,
    pub live: bool,
}

/// `(addr, token)` of this home's running daemon; `None` when no daemon has written
/// `daemon.addr`, or when nothing holds `daemon.lock` (the daemon was killed, so whatever now
/// listens at that address must not get the token). A stale `daemon.addr` is removed under the
/// lock, so a daemon starting meanwhile never mistakes it for a running one.
fn conn(home: &Path) -> Option<(String, String)> {
    let read = |p: PathBuf| std::fs::read_to_string(p).ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    let addr = read(paths::daemon_addr(home))?;
    let lock = std::fs::OpenOptions::new().write(true).open(paths::lock(home)).ok()?;
    match lock.try_lock() {
        Err(std::fs::TryLockError::WouldBlock) => Some((addr, read(paths::token(home))?)),
        Ok(()) => {
            let _ = std::fs::remove_file(paths::daemon_addr(home));
            None
        }
        Err(std::fs::TryLockError::Error(_)) => None,
    }
}

/// One viewer API call with the daemon's bearer token. `path` must be under `/api/`.
pub async fn api(http: &Client, method: &str, path: &str, body: Option<Value>) -> Result<Value, Failure> {
    if !is_api_path(path) {
        return Err(Failure::new(format!("'{path}' is not a viewer API path"), "call a path under /api/"));
    }
    let method = Method::from_bytes(method.to_ascii_uppercase().as_bytes())
        .map_err(|_| Failure::new(format!("unknown HTTP method '{method}'"), "use GET, POST, PUT, PATCH or DELETE"))?;
    let (addr, token) = conn(&paths::home()).ok_or_else(Failure::offline)?;
    // Writes may run an export, a snapshot or a git push.
    let limit = if method == Method::GET { 30 } else { 600 };
    let mut req = http.request(method, format!("http://{addr}{path}")).bearer_auth(token).timeout(Duration::from_secs(limit));
    if let Some(body) = body {
        req = req.json(&body);
    }
    let resp = req.send().await.map_err(|e| {
        if e.is_connect() {
            Failure::offline()
        } else {
            Failure::new(format!("the daemon at {addr} did not answer {path}: {e}"), "check the Daemon log, or restart the daemon")
        }
    })?;
    let status = resp.status().as_u16();
    let text = resp.text().await.unwrap_or_default();
    if !(200..300).contains(&status) {
        return Err(http_failure(status, path, &text));
    }
    if text.trim().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(&text).map_err(|e| Failure::new(format!("{path} answered with invalid JSON: {e}"), "update AgentSuite"))
}

/// Under `/api/` once the URL is normalized: no dot segments (`..`, `%2e%2e`) or backslashes in
/// the path, so the token never reaches `/mcp` or `/shutdown` from here. The query may hold anything.
fn is_api_path(path: &str) -> bool {
    let route = path.split('?').next().unwrap_or_default().to_ascii_lowercase();
    route.starts_with("/api/") && !route.contains("..") && !route.contains("%2e") && !route.contains('\\')
}

/// An error answer as a [`Failure`]: the API's `{"error","fix"}`, the guard's
/// "<what>\nfix: <how>" text, or a route this daemon does not have yet.
fn http_failure(status: u16, path: &str, body: &str) -> Failure {
    let route = path.split('?').next().unwrap_or(path);
    let body = body.trim();
    let (error, fix) = match serde_json::from_str::<Value>(body) {
        Ok(v) if v.get("error").is_some_and(Value::is_string) => {
            (v["error"].as_str().unwrap_or_default().to_owned(), v.get("fix").and_then(Value::as_str).map(str::to_owned))
        }
        _ if body.is_empty() && matches!(status, 404 | 405) => (
            format!("this agentsuited has no {route} (HTTP {status})"),
            Some("update AgentSuite: the daemon is older than this app".to_owned()),
        ),
        _ if body.is_empty() => (format!("{route} failed (HTTP {status})"), None),
        _ => match body.split_once("\nfix: ") {
            Some((what, fix)) => (what.to_owned(), Some(fix.to_owned())),
            None => (body.to_owned(), None),
        },
    };
    Failure { error, fix, status, offline: false }
}

/// Holds the SSE connection to `/api/events`: every event is re-emitted as `suite://event`, every
/// change of [`Link`] as `suite://daemon`. Retries with backoff (0.5 s doubling to 5 s); `wake`
/// (notified after Start daemon) retries at once.
pub async fn bridge(app: AppHandle, http: Client, link: Arc<Mutex<Link>>, wake: Arc<Notify>) {
    const MIN: Duration = Duration::from_millis(500);
    const MAX: Duration = Duration::from_secs(5);
    let set = |now: Link| {
        let mut cur = link.lock().unwrap_or_else(|e| e.into_inner());
        if *cur != now {
            *cur = now;
            let _ = app.emit("suite://daemon", now);
        }
    };
    let mut backoff = MIN;
    loop {
        let now = match conn(&paths::home()) {
            None => Link::default(),
            Some((addr, token)) => {
                let req = http.get(format!("http://{addr}/api/events")).bearer_auth(token).header("accept", "text/event-stream");
                match req.send().await {
                    Err(_) => Link::default(),
                    // Any HTTP answer means a daemon runs; one without /api/events has no live stream.
                    Ok(resp) if !resp.status().is_success() => Link { online: true, live: false },
                    Ok(mut resp) => {
                        set(Link { online: true, live: true });
                        backoff = MIN;
                        let mut sse = Sse::default();
                        // The daemon pings every 15 s, so 40 s of silence is a dead connection.
                        while let Ok(Ok(Some(chunk))) = tokio::time::timeout(Duration::from_secs(40), resp.chunk()).await {
                            for data in sse.push(&chunk) {
                                if let Ok(event) = serde_json::from_str::<Value>(&data) {
                                    let _ = app.emit("suite://event", event);
                                }
                            }
                        }
                        Link { online: true, live: false }
                    }
                }
            }
        };
        set(now);
        let _ = tokio::time::timeout(backoff, wake.notified()).await;
        backoff = (backoff * 2).min(MAX);
    }
}

/// Incremental `text/event-stream` parser (the shim's): yields each event's data, joining
/// multiple `data:` lines with `\n`; comments (`: ping`) and other fields are skipped.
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
                b'\n' if after_cr => {}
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

/// `<name>.exe` next to this app, else on `PATH`.
pub fn find_bin(name: &str) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok();
    find_in(name, exe.as_deref().and_then(Path::parent), std::env::var_os("PATH").as_deref())
}

fn find_in(name: &str, beside: Option<&Path>, path: Option<&OsStr>) -> Option<PathBuf> {
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    let on_path = path.map(|p| std::env::split_paths(p).collect::<Vec<_>>()).unwrap_or_default();
    beside.map(Path::to_path_buf).into_iter().chain(on_path).map(|dir| dir.join(&file)).find(|p| p.is_file())
}

/// `AGENTSUITE_DAEMON_BIN` (strict, as in the shim), else `agentsuited` next to this app, else on `PATH`.
pub fn daemon_bin() -> Result<PathBuf, Failure> {
    if let Some(bin) = std::env::var_os("AGENTSUITE_DAEMON_BIN").filter(|b| !b.is_empty()) {
        let bin = PathBuf::from(bin);
        return match bin.is_file() {
            true => Ok(bin),
            false => Err(Failure::new(
                format!("AGENTSUITE_DAEMON_BIN={} does not exist", bin.display()),
                "point AGENTSUITE_DAEMON_BIN at agentsuited.exe or unset it",
            )),
        };
    }
    find_bin("agentsuited").ok_or_else(|| {
        Failure::new("agentsuited was not found next to AgentSuite or on PATH", "reinstall AgentSuite")
    })
}

/// Console programs run without a console window.
pub fn no_window(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// `agentsuited <args>` for this home, hidden, with no stdin.
fn cli(args: &[String]) -> Result<Command, Failure> {
    let mut cmd = Command::new(daemon_bin()?);
    cmd.args(args).env("AGENTSUITE_HOME", paths::home()).stdin(Stdio::null());
    no_window(&mut cmd);
    Ok(cmd)
}

fn log_path(home: &Path) -> PathBuf {
    paths::logs(home).join("agentsuited.log")
}

/// Whether something answers `GET /health` at `addr` with 200 within about a second.
fn healthy(addr: &str) -> bool {
    let Ok(sock) = addr.parse::<std::net::SocketAddr>() else { return false };
    let Ok(mut s) = std::net::TcpStream::connect_timeout(&sock, Duration::from_secs(1)) else { return false };
    let _ = s.set_read_timeout(Some(Duration::from_secs(1)));
    let req = format!("GET /health HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    let mut head = [0u8; 12];
    s.write_all(req.as_bytes()).is_ok() && s.read_exact(&mut head).is_ok() && head.starts_with(b"HTTP/1.1 200")
}

fn running(home: &Path) -> Option<String> {
    conn(home).map(|(addr, _)| addr).filter(|addr| healthy(addr))
}

/// Starts this home's daemon hidden and detached (it outlives the app), output appended to
/// `logs/agentsuited.log`, and waits until it answers. Returns its address.
pub fn start() -> Result<String, Failure> {
    let home = paths::home();
    if let Some(addr) = running(&home) {
        return Ok(addr);
    }
    let bin = daemon_bin()?;
    let log = log_path(&home);
    let mut child = spawn_detached(&bin, &home, &log).map_err(|e| {
        Failure::new(format!("cannot start {}: {e}", bin.display()), "reinstall AgentSuite, or allow agentsuited.exe in your antivirus")
    })?;
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if let Some(addr) = running(&home) {
            return Ok(addr);
        }
        // Exit 0 without daemon.addr: another home's daemon holds the address.
        if let Ok(Some(status)) = child.try_wait() {
            let why = tail_lines(&log, 2).join(" | ");
            return Err(Failure::new(
                format!("agentsuited exited ({status}) without starting: {why}"),
                "read the Daemon log tab, fix what it names, then start again",
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(Failure::new(
        "agentsuited did not answer within 20 s",
        "read the Daemon log tab: it may still be waiting for an import or sync to finish",
    ))
}

fn spawn_detached(bin: &Path, home: &Path, log: &Path) -> std::io::Result<Child> {
    std::fs::create_dir_all(paths::logs(home))?;
    let log = std::fs::OpenOptions::new().create(true).append(true).open(log)?;
    let mut cmd = Command::new(bin);
    cmd.env("AGENTSUITE_HOME", home).stdin(Stdio::null()).stdout(log.try_clone()?).stderr(log);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.spawn()
}

/// `agentsuited stop`: asks the daemon to shut down and waits (up to 10 s) until it has.
pub fn stop() -> Result<String, Failure> {
    let out = cli(&["stop".to_owned()])?
        .output()
        .map_err(|e| Failure::new(format!("cannot run agentsuited stop: {e}"), "reinstall AgentSuite"))?;
    match out.status.success() {
        true => Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned()),
        false => Err(Failure::from_cli(&String::from_utf8_lossy(&out.stderr))),
    }
}

#[derive(Clone, Serialize)]
struct CliLine {
    id: u32,
    stream: &'static str,
    line: String,
}

/// Runs `agentsuited <args>` hidden, emitting each output line as `suite://cli` (tagged with
/// `id`), and returns its exit code.
pub fn run_cli(app: &AppHandle, id: u32, args: &[String]) -> Result<i32, Failure> {
    let serves = args.first().is_none_or(|a| a.starts_with('-') && !matches!(a.as_str(), "-h" | "--help" | "-V" | "--version"));
    if serves {
        return Err(Failure::new(
            "agentsuited without a command would run the daemon inside this terminal",
            "use start (or the Start daemon button), which runs it in the background",
        ));
    }
    let mut child = cli(args)?
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| Failure::new(format!("cannot run agentsuited: {e}"), "reinstall AgentSuite"))?;
    let out = child.stdout.take().map(|s| pump(app, id, "out", s));
    let err = child.stderr.take().map(|s| pump(app, id, "err", s));
    let status = child.wait().map_err(|e| Failure::new(format!("agentsuited did not finish: {e}"), "run the command again"))?;
    for pump in [out, err].into_iter().flatten() {
        let _ = pump.join();
    }
    Ok(status.code().unwrap_or(-1))
}

fn pump(app: &AppHandle, id: u32, stream: &'static str, from: impl Read + Send + 'static) -> std::thread::JoinHandle<()> {
    let app = app.clone();
    std::thread::spawn(move || {
        for line in BufReader::new(from).split(b'\n').map_while(Result::ok) {
            let line = String::from_utf8_lossy(&line).trim_end_matches('\r').to_owned();
            let _ = app.emit("suite://cli", CliLine { id, stream, line });
        }
    })
}

#[derive(Serialize)]
pub struct LogTail {
    path: String,
    lines: Vec<String>,
}

/// The tail of `logs/agentsuited.log`, readable while the daemon is down.
pub fn read_log(lines: usize) -> LogTail {
    let path = log_path(&paths::home());
    LogTail { lines: tail_lines(&path, lines.clamp(1, 2000)), path: path.display().to_string() }
}

/// The last `n` lines of a file, reading at most its last 512 KB; none when it is missing.
fn tail_lines(path: &Path, n: usize) -> Vec<String> {
    let Ok(mut f) = std::fs::File::open(path) else { return Vec::new() };
    let start = f.metadata().map(|m| m.len()).unwrap_or(0).saturating_sub(512 * 1024);
    let mut buf = Vec::new();
    if f.seek(SeekFrom::Start(start)).is_err() || f.read_to_end(&mut buf).is_err() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&buf);
    let mut lines: Vec<&str> = text.lines().collect();
    if start > 0 && !lines.is_empty() {
        lines.remove(0); // cut mid-line
    }
    lines[lines.len().saturating_sub(n)..].iter().map(|l| (*l).to_owned()).collect()
}

/// Opens the data folder, or a path inside it, in the file manager. Anything else is refused.
pub fn open_path(path: Option<String>) -> Result<(), Failure> {
    let home = paths::home();
    let target = path.map(PathBuf::from).unwrap_or_else(|| home.clone());
    if target == home {
        let _ = std::fs::create_dir_all(&home);
    }
    let inside = match (target.canonicalize(), home.canonicalize()) {
        (Ok(t), Ok(h)) => t.starts_with(h),
        _ => false,
    };
    if !inside {
        return Err(Failure::new(
            format!("{} is not inside the data folder {}", target.display(), home.display()),
            "open the data folder or something in it",
        ));
    }
    let opener = if cfg!(windows) { "explorer" } else if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    Command::new(opener).arg(&target).spawn().map(drop).map_err(|e| Failure::new(format!("cannot open {}: {e}", target.display()), "open it from your file manager"))
}

/// Puts `Authorization: Bearer <token>` on the clipboard, so the token never passes through the webview.
pub fn copy_auth_header() -> Result<(), Failure> {
    let token = std::fs::read_to_string(paths::token(&paths::home())).map(|t| t.trim().to_owned()).unwrap_or_default();
    if token.is_empty() {
        return Err(Failure::new("there is no daemon.token yet", "start the daemon once; it creates the token"));
    }
    let header = format!("Authorization: Bearer {token}");
    let fail = |e: std::io::Error| Failure::new(format!("cannot use the clipboard: {e}"), "copy the token from daemon.token in the data folder");
    if !cfg!(windows) {
        return Err(fail(std::io::Error::other("only clip.exe (Windows) is supported")));
    }
    let mut clip = no_window(&mut Command::new("clip")).stdin(Stdio::piped()).spawn().map_err(fail)?;
    clip.stdin.take().map(|mut s| s.write_all(header.as_bytes())).transpose().map_err(fail)?;
    clip.wait().map_err(fail)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_failures_teach() {
        let api = http_failure(400, "/api/memories", r#"{"error":"text is empty","fix":"send text"}"#);
        assert_eq!((api.error.as_str(), api.fix.as_deref(), api.status), ("text is empty", Some("send text"), 400));
        let guard = http_failure(401, "/api/status", "missing bearer token for /api/status\nfix: send the header");
        assert_eq!((guard.error.as_str(), guard.fix.as_deref()), ("missing bearer token for /api/status", Some("send the header")));
        let missing = http_failure(404, "/api/log?lines=5", "");
        assert_eq!(missing.error, "this agentsuited has no /api/log (HTTP 404)");
        assert!(missing.fix.unwrap().contains("update AgentSuite"));
        assert_eq!(http_failure(500, "/api/x", "").error, "/api/x failed (HTTP 500)");
        assert_eq!(http_failure(409, "/api/sync", "plain").error, "plain");
        assert!(!http_failure(409, "/api/sync", "plain").offline);
    }

    #[test]
    fn only_api_paths_get_the_token() {
        assert!(is_api_path("/api/memories?query=a..b%2e"));
        assert!(is_api_path("/api/memories/m4/restore"));
        for bad in ["/mcp", "/shutdown", "/api/../shutdown", "/api/%2E%2E/mcp", "/api/.%2e/mcp", "/api\\..\\mcp", "api/status", "//api/x"] {
            assert!(!is_api_path(bad), "{bad}");
        }
    }

    #[test]
    fn cli_errors_split_into_what_and_fix() {
        let f = Failure::from_cli("agentsuited: the daemon is running\nfix: agentsuited stop\n");
        assert_eq!((f.error.as_str(), f.fix.as_deref()), ("the daemon is running", Some("agentsuited stop")));
        assert_eq!(f.to_string(), "the daemon is running\nfix: agentsuited stop");
        assert_eq!(Failure::from_cli("boom").fix, None);
    }

    #[test]
    fn daemon_lookup_prefers_the_app_folder_then_path() {
        let (app, path_a, path_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let exe = |dir: &Path| dir.join(format!("agentsuited{}", std::env::consts::EXE_SUFFIX));
        let path = std::env::join_paths([path_a.path(), path_b.path()]).unwrap();
        assert_eq!(find_in("agentsuited", Some(app.path()), Some(&path)), None);
        std::fs::write(exe(path_b.path()), "").unwrap();
        assert_eq!(find_in("agentsuited", Some(app.path()), Some(&path)), Some(exe(path_b.path())));
        std::fs::write(exe(app.path()), "").unwrap();
        assert_eq!(find_in("agentsuited", Some(app.path()), Some(&path)), Some(exe(app.path())));
        assert_eq!(find_in("agentsuited", None, None), None);
    }

    #[test]
    fn sse_events_across_chunks() {
        let mut sse = Sse::default();
        assert!(sse.push(b": ping\n\ndata: {\"a\"").is_empty());
        assert_eq!(sse.push(b":1}\r\n\r\ndata: x\ndata: y\n\n"), ["{\"a\":1}", "x\ny"]);
    }

    #[test]
    fn the_token_goes_only_to_a_daemon_holding_the_lock() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        std::fs::write(paths::token(home), "tok\n").unwrap();
        std::fs::write(paths::daemon_addr(home), "127.0.0.1:7878").unwrap();
        assert_eq!(conn(home), None, "no lock file: no daemon ever ran here");
        let lock = std::fs::File::create(paths::lock(home)).unwrap();
        assert_eq!(conn(home), None, "lock free: daemon.addr is stale");
        assert!(!paths::daemon_addr(home).exists(), "the stale daemon.addr is removed");
        std::fs::write(paths::daemon_addr(home), "127.0.0.1:7878").unwrap();
        lock.try_lock().unwrap();
        assert_eq!(conn(home), Some(("127.0.0.1:7878".to_owned(), "tok".to_owned())));
    }

    #[test]
    fn log_tail_reads_the_last_lines() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("log");
        assert!(tail_lines(&file, 5).is_empty());
        std::fs::write(&file, "a\nb\nc\n").unwrap();
        assert_eq!(tail_lines(&file, 2), ["b", "c"]);
        assert_eq!(tail_lines(&file, 9), ["a", "b", "c"]);
    }
}
