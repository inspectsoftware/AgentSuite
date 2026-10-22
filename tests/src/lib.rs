//! Shared helpers for the end-to-end, conformance and security tests and the perf bench: build
//! the binaries once, run `agentsuited` in a temp home, and connect real MCP clients over HTTP or
//! through the `agentsuite-mcp` stdio shim.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use rmcp::model::{CallToolRequestParams, ClientCapabilities, ClientConfig, Implementation};
use rmcp::service::RunningService;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::transport::{StreamableHttpClientTransport, TokioChildProcess};
use rmcp::{RoleClient, ServiceExt};
use serde_json::Value;
use tempfile::TempDir;

/// A connected MCP client.
pub type Client = RunningService<RoleClient, ClientConfig>;

/// Paths of the built `agentsuited` and `agentsuite-mcp`.
pub struct Bins {
    pub daemon: PathBuf,
    pub shim: PathBuf,
}

/// Builds the daemon and the shim once per process (debug, or release when asked) and returns
/// where cargo put them.
///
/// They build into `<target dir>/agentsuite-bins` (the target dir this test binary runs from, so
/// `CARGO_TARGET_DIR` and `build.target-dir` are honoured). A build of only these two packages
/// unifies dependency features differently from the enclosing `cargo test`, and sharing one
/// target dir made the two builds recompile rmcp, reqwest and the brain for each other on
/// every run (~40 s each way).
pub fn bins(release: bool) -> &'static Bins {
    static DEBUG: OnceLock<Bins> = OnceLock::new();
    static RELEASE: OnceLock<Bins> = OnceLock::new();
    let cell = if release { &RELEASE } else { &DEBUG };
    cell.get_or_init(|| {
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| env!("CARGO").into());
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../Cargo.toml");
        // <target>/<profile>/deps/<this test>
        let exe = std::env::current_exe().expect("test executable path");
        let target = exe.ancestors().nth(3).expect("test binary lives in <target>/<profile>/deps");
        let mut cmd = Command::new(cargo);
        cmd.args(["build", "-p", "agentsuite-daemon", "-p", "agentsuite-shim", "--message-format=json", "--manifest-path"]);
        cmd.arg(manifest).arg("--target-dir").arg(target.join("agentsuite-bins"));
        if release {
            cmd.arg("--release");
        }
        let out = cmd.stderr(Stdio::piped()).output().expect("run cargo build");
        assert!(out.status.success(), "cargo build failed:\n{}", String::from_utf8_lossy(&out.stderr));
        let exe = |name: &str| -> PathBuf {
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                .filter(|m| m["reason"] == "compiler-artifact" && m["target"]["name"] == name)
                .find_map(|m| m["executable"].as_str().map(PathBuf::from))
                .unwrap_or_else(|| panic!("cargo build did not report the {name} executable"))
        };
        Bins { daemon: exe("agentsuited"), shim: exe("agentsuite-mcp") }
    })
}

/// A temp home whose `config.toml` binds a free loopback port and uses embedding `model`
/// (`"hash"` keeps tests offline and deterministic).
pub fn temp_home(model: &str) -> TempDir {
    let home = tempfile::tempdir().expect("temp home");
    write_config(home.path(), model);
    home
}

pub fn write_config(home: &Path, model: &str) {
    let cfg = format!("[server]\nbind = \"127.0.0.1:0\"\n[embedding]\nmodel = \"{model}\"\n");
    std::fs::write(agentsuite_core::paths::config(home), cfg).expect("write config.toml");
}

/// A running `agentsuited`, killed (and waited for) on drop.
pub struct DaemonGuard {
    child: Child,
    pub home: PathBuf,
    /// `ip:port` from `daemon.addr`.
    pub addr: String,
    pub token: String,
    _temp: Option<TempDir>,
}

impl DaemonGuard {
    /// The debug daemon in a fresh temp home (see [`temp_home`]).
    pub fn start(model: &str) -> Self {
        let temp = temp_home(model);
        let mut d = Self::start_in(&bins(false).daemon, temp.path());
        d._temp = Some(temp);
        d
    }

    /// `daemon` on an existing home; returns once `daemon.addr` is written (the port is bound).
    pub fn start_in(daemon: &Path, home: &Path) -> Self {
        let _ = std::fs::remove_file(agentsuite_core::paths::daemon_addr(home));
        let mut child = spawn_daemon(daemon, home);
        let addr = wait_for_addr(home, Duration::from_secs(30), || {
            if let Ok(Some(status)) = child.try_wait() {
                panic!("agentsuited exited ({status}):\n{}", read_log(home));
            }
        });
        let token = std::fs::read_to_string(agentsuite_core::paths::token(home)).expect("daemon.token").trim().to_string();
        Self { child, home: home.to_path_buf(), addr, token, _temp: None }
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Waits up to `limit` for the daemon to exit on its own (e.g. after `agentsuited stop`).
    pub fn wait_exit(&mut self, limit: Duration) -> Option<ExitStatus> {
        let until = Instant::now() + limit;
        loop {
            if let Some(status) = self.child.try_wait().expect("daemon status") {
                return Some(status);
            }
            if Instant::now() >= until {
                return None;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// `http://ip:port/mcp`.
    pub fn url(&self) -> String {
        format!("http://{}/mcp", self.addr)
    }

    pub fn health(&self) -> Value {
        health(&self.addr).expect("/health answers")
    }

    pub fn db(&self) -> PathBuf {
        agentsuite_core::paths::db(&self.home)
    }

    /// An MCP client over Streamable HTTP with the bearer token; `name` is its clientInfo name.
    pub async fn http_client(&self, name: &str) -> Client {
        let cfg = StreamableHttpClientTransportConfig::with_uri(self.url()).auth_header(self.token.clone());
        client_info(name).serve(StreamableHttpClientTransport::from_config(cfg)).await.expect("MCP over HTTP connects")
    }
}

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Spawns `agentsuited` on `home`, output to `<home>/daemon.log`, log filters cleared.
pub fn spawn_daemon(daemon: &Path, home: &Path) -> Child {
    let log = std::fs::File::create(home.join("daemon.log")).expect("daemon.log");
    Command::new(daemon)
        .env("AGENTSUITE_HOME", home)
        .env_remove("AGENTSUITE_LOG")
        .env_remove("RUST_LOG")
        .stdin(Stdio::null())
        .stdout(log.try_clone().expect("log handle"))
        .stderr(log)
        .spawn()
        .expect("spawn agentsuited")
}

/// `agentsuited ARGS` (the debug build) for `home`, log filters cleared, ready to run.
pub fn agentsuited(home: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(&bins(false).daemon);
    cmd.args(args).env("AGENTSUITE_HOME", home).env_remove("AGENTSUITE_LOG").env_remove("RUST_LOG").stdin(Stdio::null());
    cmd
}

/// Polls `<home>/daemon.addr` until it is non-empty; `check` runs between polls (e.g. to fail
/// fast when the process died).
pub fn wait_for_addr(home: &Path, limit: Duration, mut check: impl FnMut()) -> String {
    let file = agentsuite_core::paths::daemon_addr(home);
    let until = Instant::now() + limit;
    loop {
        if let Ok(a) = std::fs::read_to_string(&file)
            && !a.trim().is_empty()
        {
            return a.trim().to_string();
        }
        check();
        assert!(Instant::now() < until, "no daemon.addr after {limit:?}:\n{}", read_log(home));
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn read_log(home: &Path) -> String {
    std::fs::read_to_string(home.join("daemon.log")).unwrap_or_default()
}

/// `GET /health` on `addr` (plain HTTP/1.1 over a std socket, no runtime needed).
pub fn health(addr: &str) -> Option<Value> {
    let mut s = TcpStream::connect(addr).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    write!(s, "GET /health HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n").ok()?;
    let mut buf = String::new();
    s.read_to_string(&mut buf).ok()?;
    serde_json::from_str(buf.split_once("\r\n\r\n")?.1).ok()
}

/// An MCP client that runs `agentsuite-mcp` with `AGENTSUITE_HOME=home`. The shim may start a
/// daemon only from the freshly built debug binary (`AGENTSUITE_DAEMON_BIN`), never from PATH.
pub async fn shim_client(home: &Path, name: &str) -> Client {
    let b = bins(false);
    let mut cmd = tokio::process::Command::new(&b.shim);
    cmd.env("AGENTSUITE_HOME", home).env("AGENTSUITE_DAEMON_BIN", &b.daemon).env_remove("AGENTSUITE_TOKEN");
    let (transport, _) = TokioChildProcess::builder(cmd).stderr(Stdio::null()).spawn().expect("spawn agentsuite-mcp");
    client_info(name).serve(transport).await.expect("MCP through the shim connects")
}

fn client_info(name: &str) -> ClientConfig {
    ClientConfig::new(ClientCapabilities::default(), Implementation::new(name, "1.0"))
}

/// Calls a tool; returns `(is_error, text)`. Protocol-level failures panic.
pub async fn call_tool(c: &Client, tool: &str, args: Value) -> (bool, String) {
    let Value::Object(args) = args else { panic!("tool args must be a JSON object") };
    let r = c
        .call_tool(CallToolRequestParams::new(tool.to_string()).with_arguments(args))
        .await
        .unwrap_or_else(|e| panic!("{tool}: protocol error {e}"));
    let text = r.content.iter().filter_map(|c| c.as_text()).map(|t| t.text.as_str()).collect::<Vec<_>>().join("\n");
    (r.is_error == Some(true), text)
}

/// Calls a tool that must succeed and returns its text.
pub async fn ok(c: &Client, tool: &str, args: Value) -> String {
    let (err, text) = call_tool(c, tool, args).await;
    assert!(!err, "{tool} failed: {text}");
    text
}

/// Calls a tool that must succeed and returns its JSON reply.
pub async fn ok_json(c: &Client, tool: &str, args: Value) -> Value {
    let text = ok(c, tool, args).await;
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{tool} reply is not JSON ({e}): {text}"))
}

/// Kills process `pid` and waits up to 10 s for it to be gone.
pub fn kill_pid(pid: u32) {
    use sysinfo::{Pid, ProcessesToUpdate, System};
    let pid = Pid::from_u32(pid);
    let mut sys = System::new();
    sys.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
    if let Some(p) = sys.process(pid) {
        p.kill();
    }
    let until = Instant::now() + Duration::from_secs(10);
    while Instant::now() < until {
        sys.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
        if sys.process(pid).is_none() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Copies directory `src` into `dst` recursively.
pub fn copy_dir(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).unwrap();
    for e in std::fs::read_dir(src).unwrap().flatten() {
        let to = dst.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &to);
        } else {
            std::fs::copy(e.path(), to).unwrap();
        }
    }
}

/// Resident set size of process `pid` in bytes.
pub fn rss(pid: u32) -> u64 {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
    let pid = Pid::from_u32(pid);
    let mut sys = System::new();
    sys.refresh_processes_specifics(ProcessesToUpdate::Some(&[pid]), true, ProcessRefreshKind::nothing().with_memory());
    sys.process(pid).map_or(0, |p| p.memory())
}
