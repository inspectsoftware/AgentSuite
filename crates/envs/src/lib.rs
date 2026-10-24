//! Named environments for AgentSuite and the jobs that run in them. Docker or Podman (through
//! `bollard`, on the named pipe or Unix socket) give sandboxed containers: no network unless the
//! env was approved for it, only the project workspace mounted at `/work`, CPU, memory and time
//! limits, a non-root user, labels so only the suite's own containers are ever touched. Without
//! a container runtime, environments are venvs (`uv` when it is on PATH, else `python -m venv`),
//! which isolate nothing: callers say so wherever the runtime is named.
//!
//! The crate runs work and streams what it prints; the brain keeps the rows, logs and replies.
//! It owns a small tokio runtime of its own, so it works from any thread, async or not.

mod container;
mod output;
mod venv;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

pub use output::{Capture, Redactor};
use futures::FutureExt;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

/// `[envs]` in `config.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// `"auto"` (containers when Docker or Podman answers, else venvs), `"container"` or `"venv"`.
    pub runtime: String,
    /// CPUs one container job may use.
    pub cpus: f64,
    /// Memory one container job may use, in MB (no swap on top).
    pub memory_mb: u64,
    /// Longest a job may run, and the default for `env_exec`'s `timeout_secs`.
    pub timeout_secs: u64,
    /// OS keychain service the env secrets are stored under.
    pub keyring_service: String,
}

impl Default for Config {
    fn default() -> Self {
        Self { runtime: "auto".into(), cpus: 2.0, memory_mb: 2048, timeout_secs: 300, keyring_service: "agentsuite".into() }
    }
}

/// The runtimes, as stored with each environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Runtime {
    Docker,
    Podman,
    /// A venv made by `uv`.
    Uv,
    /// A venv made by `python -m venv`.
    Venv,
}

impl Runtime {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Docker => "docker",
            Self::Podman => "podman",
            Self::Uv => "uv",
            Self::Venv => "venv",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        [Self::Docker, Self::Podman, Self::Uv, Self::Venv].into_iter().find(|r| r.as_str() == s)
    }

    /// Docker or Podman: the only runtimes that sandbox anything.
    pub fn is_container(self) -> bool {
        matches!(self, Self::Docker | Self::Podman)
    }

    /// One phrase for the briefing and `env_list`.
    pub fn describe(self) -> &'static str {
        match self {
            Self::Docker => "docker (sandboxed containers)",
            Self::Podman => "podman (sandboxed containers)",
            Self::Uv => "uv venvs (not sandboxed: no network or file isolation)",
            Self::Venv => "python -m venv (not sandboxed: no network or file isolation)",
        }
    }
}

/// What to build.
#[derive(Debug, Clone)]
pub struct Spec {
    pub name: String,
    /// Container base image; `None`: `python:<python>-slim` (containers) or a venv.
    pub image: Option<String>,
    /// `3.12`; `None`: 3.12 in containers, the Python on PATH for venvs.
    pub python: Option<String>,
    /// pip requirements, installed once with network.
    pub packages: Vec<String>,
}

/// An environment that exists, as the brain stores it.
#[derive(Debug, Clone)]
pub struct Env {
    pub name: String,
    pub runtime: Runtime,
    /// The image jobs run (containers) or the venv folder.
    pub reference: String,
    pub network: bool,
}

/// A command: a shell string (`sh -c` in containers and on Unix, `cmd /C` for Windows venvs) or
/// an argv run without a shell.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum Cmd {
    Shell(String),
    Argv(Vec<String>),
}

/// One command to run in an [`Env`].
#[derive(Debug, Clone)]
pub struct Exec {
    pub cmd: Cmd,
    /// The project workspace on this computer: `/work` (containers) or the working folder.
    pub work: PathBuf,
    /// Folder under the workspace to run in, `/`-separated, `""` for its root.
    pub cwd: String,
    pub stdin: Option<String>,
    /// Extra environment variables (the env's secrets).
    pub vars: Vec<(String, String)>,
    pub timeout: Duration,
}

/// What a job does.
#[derive(Debug, Clone)]
pub enum Work {
    Create(Spec),
    Exec(Env, Exec),
}

/// How a job ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// It ran to the end (any exit code).
    Done,
    /// It could not run, or creating the env failed.
    Failed,
    /// Killed at its time limit.
    Timeout,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Timeout => "timeout",
        }
    }
}

/// A finished job.
#[derive(Debug, Clone)]
pub struct Outcome {
    pub state: State,
    pub exit_code: Option<i64>,
    /// What went wrong, for [`State::Failed`], with how to fix it.
    pub error: Option<String>,
    /// What a [`Work::Create`] built.
    pub built: Option<Built>,
}

impl Outcome {
    fn failed(error: impl Into<String>) -> Self {
        Self { state: State::Failed, exit_code: None, error: Some(error.into()), built: None }
    }
}

/// A new environment.
#[derive(Debug, Clone)]
pub struct Built {
    pub runtime: Runtime,
    pub reference: String,
    pub image: Option<String>,
    pub python: Option<String>,
    pub size: Option<u64>,
}

/// What a running job reports, in order; [`Event::End`] comes last.
#[derive(Debug)]
pub enum Event {
    /// Bytes it printed (`err`: on stderr).
    Out { err: bool, data: Vec<u8> },
    End(Outcome),
}

pub(crate) type Tx = mpsc::Sender<Event>;
/// Turns `Some(why)` when the job is to stop now (the daemon stops, or the human stopped it).
pub(crate) type Stop = tokio::sync::watch::Receiver<Option<&'static str>>;

/// Why a job was cut short.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Cut {
    Timeout,
    /// Why: "the daemon shut down while it ran", "the human stopped it".
    Stopped(&'static str),
}

impl Cut {
    fn state(self) -> State {
        match self {
            Self::Timeout => State::Timeout,
            Self::Stopped(_) => State::Failed,
        }
    }

    fn error(self) -> Option<String> {
        match self {
            Self::Timeout => None,
            Self::Stopped(why) => Some(format!("stopped: {why}; run it again")),
        }
    }
}

/// `fut`'s output, or why it was cut short: its time `limit`, or a stop (the daemon stopping,
/// the human).
pub(crate) async fn bounded<T>(limit: Duration, stop: &mut Stop, fut: impl Future<Output = T>) -> Result<T, Cut> {
    tokio::select! {
        v = fut => Ok(v),
        _ = tokio::time::sleep(limit) => Err(Cut::Timeout),
        stopped = stop.wait_for(Option::is_some).map(|r| r.ok().and_then(|s| *s)) => match stopped {
            Some(why) => Err(Cut::Stopped(why)),
            // The sender went with the job: nothing stops it any more.
            None => std::future::pending().await,
        },
    }
}

/// Longest a creation (image pull and package install) may take.
// ponytail: fixed; make it a setting if big images on slow links hit it.
const CREATE_TIMEOUT: Duration = Duration::from_secs(1800);
/// How long a detected runtime is trusted before it is looked for again (Docker may start or stop).
const DETECT_TTL: Duration = Duration::from_secs(60);

/// Environments of one AgentSuite home. Cheap to clone.
#[derive(Clone)]
pub struct Envs(Arc<Inner>);

struct Inner {
    home: PathBuf,
    cfg: Config,
    /// Labels this home's containers and names its images, so two homes on one engine never
    /// touch each other's.
    home_id: String,
    rt: OnceLock<tokio::runtime::Runtime>,
    detected: Mutex<Option<(Instant, Detected)>>,
    /// Jobs running now (`5` for j5), and what stops each.
    live: Mutex<HashMap<i64, tokio::sync::watch::Sender<Option<&'static str>>>>,
    swept: std::sync::atomic::AtomicBool,
}

impl Drop for Inner {
    fn drop(&mut self) {
        // Never blocks, so dropping the brain inside an async context is fine.
        if let Some(rt) = self.rt.take() {
            rt.shutdown_background();
        }
    }
}

/// What this computer offers, looked up at most once a minute.
#[derive(Clone)]
struct Detected {
    container: Option<(Runtime, bollard::Docker)>,
    venv: std::result::Result<venv::Tool, String>,
    /// Why engines that answered were not used (Windows containers).
    notes: Vec<String>,
}

impl Envs {
    /// Environments under `home` (`<home>/envs/` holds the venvs). Cheap: nothing is looked up
    /// until first used.
    pub fn new(home: &Path, cfg: Config) -> Self {
        use sha2::Digest;
        let canon = std::fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
        let hash = sha2::Sha256::digest(canon.to_string_lossy().as_bytes());
        let home_id = hash.iter().take(6).map(|b| format!("{b:02x}")).collect();
        Self(Arc::new(Inner {
            home: home.to_path_buf(),
            cfg,
            home_id,
            rt: OnceLock::new(),
            detected: Mutex::new(None),
            live: Mutex::default(),
            swept: Default::default(),
        }))
    }

    pub fn config(&self) -> &Config {
        &self.0.cfg
    }

    fn rt(&self) -> &tokio::runtime::Runtime {
        self.0.rt.get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_name("agentsuite-envs")
                .enable_all()
                .build()
                .expect("start the envs runtime")
        })
    }

    /// Runs `fut` on the envs runtime and waits for it from any thread (no `block_on`, which
    /// panics inside another runtime).
    fn wait<T: Send + 'static>(&self, fut: impl Future<Output = T> + Send + 'static) -> T {
        let (tx, rx) = std::sync::mpsc::channel();
        self.rt().spawn(async move {
            let _ = tx.send(fut.await);
        });
        rx.recv().expect("envs task finished")
    }

    fn detected(&self) -> Detected {
        let mut d = self.0.detected.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((at, found)) = d.as_ref()
            && at.elapsed() < DETECT_TTL
        {
            return found.clone();
        }
        let mode = self.0.cfg.runtime.clone();
        let (container, notes) = if mode == "venv" { (None, Vec::new()) } else { self.wait(container::detect()) };
        let venv = if mode == "container" { Err("[envs] runtime = \"container\" in config.toml".to_string()) } else { venv::detect() };
        let found = Detected { container, venv, notes };
        if let Some((_, docker)) = &found.container
            && !self.0.swept.swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            let (docker, home_id, live) = (docker.clone(), self.0.home_id.clone(), self.live());
            self.wait(async move { container::sweep(&docker, &home_id, &live).await });
        }
        *d = Some((Instant::now(), found.clone()));
        found
    }

    fn live(&self) -> HashSet<i64> {
        self.0.live.lock().unwrap_or_else(PoisonError::into_inner).keys().copied().collect()
    }

    /// The runtime new environments get, or why there is none (with how to get one).
    pub fn runtime(&self) -> std::result::Result<Runtime, String> {
        let d = self.detected();
        if let Some((r, _)) = &d.container {
            return Ok(*r);
        }
        let none = match self.0.cfg.runtime.as_str() {
            "container" => "no Docker or Podman engine answers, and config.toml [envs] runtime = \"container\" rules out venvs".to_string(),
            _ => match &d.venv {
                Ok(t) => return Ok(t.runtime()),
                Err(why) => format!("no Docker or Podman engine answers and {why}"),
            },
        };
        let notes = if d.notes.is_empty() { String::new() } else { format!(" ({})", d.notes.join("; ")) };
        Err(format!("{none}{notes}"))
    }

    /// Whether `env`'s venv or image is still there (a venv folder deleted by hand, an image
    /// `docker image prune -a` removed); `None` when that cannot be told now (no engine answers
    /// for a container env, or the engine failed to say).
    pub fn exists(&self, env: &Env) -> Option<bool> {
        if !env.runtime.is_container() {
            return Some(venv::python_in(Path::new(&env.reference)).is_file());
        }
        let (_, docker) = self.detected().container?;
        let image = env.reference.clone();
        self.wait(async move {
            match docker.inspect_image(&image).await {
                Ok(_) => Some(true),
                Err(bollard::errors::Error::DockerResponseServerError { status_code: 404, .. }) => Some(false),
                Err(_) => None,
            }
        })
    }

    /// The runtime in one phrase, for the briefing's header and `env_list`.
    pub fn describe(&self) -> String {
        match self.runtime() {
            Ok(r) => r.describe().to_string(),
            Err(why) => format!("none ({why})"),
        }
    }

    /// Starts job `id`: it runs on its own; what it prints and how it ends come on the returned
    /// channel ([`Event::End`] last). Never fails here: problems arrive as a failed outcome.
    pub fn start(&self, id: i64, work: Work) -> mpsc::Receiver<Event> {
        let (tx, rx) = mpsc::channel(256);
        let (stopper, mut stop) = tokio::sync::watch::channel(None);
        self.0.live.lock().unwrap_or_else(PoisonError::into_inner).insert(id, stopper);
        let d = self.detected();
        let me = self.clone();
        self.rt().spawn(async move {
            let outcome = me.run(id, work, d, &mut stop, &tx).await;
            me.0.live.lock().unwrap_or_else(PoisonError::into_inner).remove(&id);
            let _ = tx.send(Event::End(outcome)).await;
        });
        rx
    }

    /// Kills every running job and waits up to `wait` for them to end (daemon shutdown). Jobs
    /// started afterwards run as usual.
    pub fn stop_all(&self, wait: Duration) {
        for s in self.0.live.lock().unwrap_or_else(PoisonError::into_inner).values() {
            s.send_replace(Some("the daemon shut down while it ran"));
        }
        let until = Instant::now() + wait;
        while !self.live().is_empty() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Kills job `id` (the human pressed Stop); it ends `failed` with `why` as its error. False
    /// when it is not running.
    pub fn stop(&self, id: i64, why: &'static str) -> bool {
        self.0.live.lock().unwrap_or_else(PoisonError::into_inner).get(&id).is_some_and(|s| {
            s.send_replace(Some(why));
            true
        })
    }

    /// Removes what env `env` keeps on this computer: its venv folder, or the image the suite
    /// committed for it (never a base image it only pulled, which other programs may use).
    /// `Ok(Some(note))` when something was left, saying how to remove it.
    pub fn remove(&self, env: &Env) -> std::result::Result<Option<String>, String> {
        if env.runtime.is_container() {
            let ours = format!("agentsuite/{}:{}", env.name, self.0.home_id);
            let Some((_, docker)) = self.detected().container else {
                return Ok((env.reference == ours).then(|| format!("no Docker or Podman engine answers, so its image {ours} is still there: `docker rmi {ours}` removes it")));
            };
            return self.wait(async move { container::remove_image(&docker, &ours).await.map(|()| None) });
        }
        let dir = self.0.home.join("envs").join(&env.name);
        match std::fs::remove_dir_all(&dir) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("cannot remove {}: {e}; close programs using it, then retry", dir.display())),
            _ => Ok(None),
        }
    }

    async fn run(&self, id: i64, work: Work, d: Detected, stop: &mut Stop, tx: &Tx) -> Outcome {
        let labels = |env: &str| container::labels(&self.0.home_id, env, id);
        match work {
            Work::Create(spec) => match (&d.container, &d.venv) {
                (Some((runtime, docker)), _) => {
                    let image = format!("agentsuite/{}:{}", spec.name, self.0.home_id);
                    let limits = container::Limits::of(&self.0.cfg);
                    // It keeps to CREATE_TIMEOUT itself: dropping it here would leave the setup container running.
                    container::create(docker, *runtime, &spec, &image, labels(&spec.name), limits, stop, tx).await
                }
                (None, Ok(tool)) => {
                    if spec.image.is_some() {
                        return Outcome::failed(format!(
                            "image needs Docker or Podman, and none answers here (environments are {}); leave image out (a venv uses the Python on PATH)",
                            tool.runtime().describe()
                        ));
                    }
                    venv::create(tool, &spec, &self.0.home.join("envs").join(&spec.name), CREATE_TIMEOUT, stop, tx).await
                }
                (None, Err(why)) => Outcome::failed(format!("no runtime for environments: no Docker or Podman engine answers and {why}")),
            },
            Work::Exec(env, exec) if env.runtime.is_container() => match &d.container {
                Some((_, docker)) => container::exec(docker, &env, &exec, labels(&env.name), container::Limits::of(&self.0.cfg), stop, tx).await,
                None => Outcome::failed(format!(
                    "env '{}' is a {} container, but no Docker or Podman engine answers now: start it, then retry",
                    env.name,
                    env.runtime.as_str()
                )),
            },
            Work::Exec(env, exec) => venv::exec(&env, &exec, stop, tx).await,
        }
    }

    /// The secret `name` from the OS keychain, `None` when it is not there.
    pub fn secret(&self, name: &str) -> std::result::Result<Option<String>, String> {
        match self.entry(name)?.get_password() {
            Ok(v) => Ok(Some(v)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(format!("the OS keychain could not be read: {e}")),
        }
    }

    /// Stores secret `name` in the OS keychain.
    pub fn set_secret(&self, name: &str, value: &str) -> std::result::Result<(), String> {
        self.entry(name)?.set_password(value).map_err(|e| format!("the OS keychain refused it: {e}"))
    }

    /// Removes secret `name` from the OS keychain; `false` when it was not there.
    pub fn delete_secret(&self, name: &str) -> std::result::Result<bool, String> {
        match self.entry(name)?.delete_credential() {
            Ok(()) => Ok(true),
            Err(keyring::Error::NoEntry) => Ok(false),
            Err(e) => Err(format!("the OS keychain refused it: {e}")),
        }
    }

    fn entry(&self, name: &str) -> std::result::Result<keyring::Entry, String> {
        keyring::Entry::new(&self.0.cfg.keyring_service, name).map_err(|e| format!("no OS keychain is available: {e}"))
    }
}

/// Searches PATH for `name` (`.exe` on Windows), skipping the Microsoft Store's app aliases
/// (`WindowsApps\python.exe` opens the Store instead of running anything).
pub(crate) fn which(name: &str) -> Option<PathBuf> {
    let file = if cfg!(windows) { format!("{name}.exe") } else { name.to_string() };
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|d| !d.components().any(|c| c.as_os_str().eq_ignore_ascii_case("WindowsApps")))
        .map(|d| d.join(&file))
        .find(|p| p.is_file())
}

/// A [`std::process::Command`] that never opens a console window on Windows.
pub(crate) fn command(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    #[allow(unused_mut)]
    let mut c = std::process::Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    c
}

/// Sends what a job printed; `false` once nobody listens.
pub(crate) async fn out(tx: &Tx, err: bool, data: impl Into<Vec<u8>>) -> bool {
    tx.send(Event::Out { err, data: data.into() }).await.is_ok()
}
