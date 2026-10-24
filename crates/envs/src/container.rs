//! Docker or Podman through `bollard`. An environment is an image: the base image, plus a
//! committed layer with its packages when it has any (installed in a setup container that has
//! network but no host folder). Every job runs in a fresh container of that image: no network
//! unless the env was approved for it, only the workspace mounted at `/work`, CPU, memory and
//! process limits, no capabilities, a non-root user; removed when it ends. Every container and
//! image the suite makes carries `agentsuite.home` and `agentsuite.env` labels, and it only ever
//! lists, kills or removes containers by those labels.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use bollard::Docker;
use bollard::container::LogOutput;
use bollard::models::{ContainerConfig, ContainerCreateBody, HostConfig, Mount, MountType};
use bollard::query_parameters::{
    AttachContainerOptions, CommitContainerOptions, CreateContainerOptions, CreateImageOptions, KillContainerOptions, ListContainersOptions,
    RemoveContainerOptions, RemoveImageOptions,
};
use futures::StreamExt;
use tokio::io::AsyncWriteExt;

use crate::{Built, Cmd, Cut, Env, Exec, Outcome, Runtime, Spec, State, Stop, Tx, bounded, out};

/// How long an engine has to answer before it counts as absent.
const PING: Duration = Duration::from_secs(2);
const DEFAULT_PYTHON: &str = "3.12";

/// The first engine that answers and runs Linux containers, and notes on any that answered but
/// do not (Windows containers).
pub(crate) async fn detect() -> (Option<(Runtime, Docker)>, Vec<String>) {
    let mut notes = Vec::new();
    for addr in candidates() {
        let docker = match connect(&addr) {
            Some(d) => d,
            None => continue,
        };
        let Ok(Ok(v)) = tokio::time::timeout(PING, docker.version()).await else { continue };
        if v.os.as_deref().is_some_and(|os| os != "linux") {
            notes.push(format!("the engine at {addr} runs {} containers; environments need Linux containers", v.os.unwrap_or_default()));
            continue;
        }
        let podman = v.components.unwrap_or_default().iter().any(|c| c.name.to_lowercase().contains("podman"));
        tracing::info!("environments: {} at {addr}", if podman { "podman" } else { "docker" });
        return (Some((if podman { Runtime::Podman } else { Runtime::Docker }, docker)), notes);
    }
    (None, notes)
}

/// Where engines listen: `DOCKER_HOST`, Docker's default, then Podman's.
fn candidates() -> Vec<String> {
    let mut v: Vec<String> = std::env::var("DOCKER_HOST").into_iter().filter(|h| !h.is_empty()).collect();
    if cfg!(windows) {
        v.push("npipe:////./pipe/docker_engine".into());
        v.push("npipe:////./pipe/podman-machine-default".into());
    } else {
        v.push("unix:///var/run/docker.sock".into());
        let home = std::env::var("HOME").unwrap_or_default();
        let run = std::env::var("XDG_RUNTIME_DIR").unwrap_or_default();
        for p in [format!("{home}/.docker/run/docker.sock"), format!("{run}/docker.sock"), format!("{run}/podman/podman.sock")] {
            if !p.starts_with('/') || p.starts_with("//") {
                continue;
            }
            v.push(format!("unix://{p}"));
        }
        v.push("unix:///run/podman/podman.sock".into());
    }
    v
}

fn connect(addr: &str) -> Option<Docker> {
    let d = if addr.starts_with("unix://") || addr.starts_with("npipe://") {
        Docker::connect_with_socket(addr, 120, bollard::API_DEFAULT_VERSION)
    } else {
        Docker::connect_with_host(addr)
    };
    d.ok()
}

pub(crate) fn labels(home_id: &str, env: &str, job: i64) -> HashMap<String, String> {
    HashMap::from([
        ("agentsuite.home".into(), home_id.to_string()),
        ("agentsuite.env".into(), env.to_string()),
        ("agentsuite.job".into(), format!("j{job}")),
    ])
}

/// Removes this home's job containers that no running job owns (left by a daemon that died).
pub(crate) async fn sweep(docker: &Docker, home_id: &str, live: &HashSet<i64>) {
    let filters = HashMap::from([("label".to_string(), vec![format!("agentsuite.home={home_id}")])]);
    let list = docker.list_containers(Some(ListContainersOptions { all: true, filters: Some(filters), ..Default::default() })).await;
    for c in list.unwrap_or_default() {
        let job = c.labels.as_ref().and_then(|l| l.get("agentsuite.job")).and_then(|j| j.strip_prefix('j')?.parse::<i64>().ok());
        if job.is_some_and(|j| live.contains(&j)) {
            continue;
        }
        if let Some(id) = c.id {
            tracing::info!("removing leftover environment container {id}");
            let _ = docker.remove_container(&id, Some(RemoveContainerOptions { force: true, ..Default::default() })).await;
        }
    }
}

/// Removes `image` (one the suite committed, `agentsuite/<env>:<home>`); already gone is fine.
pub(crate) async fn remove_image(docker: &Docker, image: &str) -> Result<(), String> {
    match docker.remove_image(image, Some(RemoveImageOptions { force: true, ..Default::default() }), None).await {
        Ok(_) | Err(bollard::errors::Error::DockerResponseServerError { status_code: 404, .. }) => Ok(()),
        Err(e) => Err(format!("removing image {image} failed: {e}")),
    }
}

/// Resource limits from `[envs]`.
#[derive(Clone, Copy)]
pub(crate) struct Limits {
    nano_cpus: i64,
    memory: i64,
}

impl Limits {
    pub fn of(cfg: &crate::Config) -> Self {
        Self { nano_cpus: (cfg.cpus * 1e9) as i64, memory: (cfg.memory_mb as i64) << 20 }
    }
}

/// One container run.
struct Run<'a> {
    image: &'a str,
    cmd: Vec<String>,
    env: Vec<String>,
    /// Non-root `uid:gid` for jobs; `None` (root) for the setup container.
    user: Option<String>,
    work: Option<&'a Path>,
    cwd: String,
    network: bool,
    stdin: Option<String>,
    timeout: Duration,
    labels: HashMap<String, String>,
    limits: Limits,
    /// Leave the container when done (the setup container is committed first).
    keep: bool,
}

/// Pulls the base image, installs the packages in a setup container and commits that as
/// `image` (`agentsuite/<name>:<home id>`), all within one [`crate::CREATE_TIMEOUT`] and
/// cut short by a stop at every step.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn create(docker: &Docker, runtime: Runtime, spec: &Spec, image: &str, labels: HashMap<String, String>, limits: Limits, stop: &mut Stop, tx: &Tx) -> Outcome {
    let deadline = tokio::time::Instant::now() + crate::CREATE_TIMEOUT;
    let left = || deadline.saturating_duration_since(tokio::time::Instant::now());
    let cut = |c: Cut, step: &str| Outcome {
        state: c.state(),
        exit_code: None,
        error: Some(c.error().unwrap_or_else(|| {
            format!("{step} went past the {} min a creation may take: retry with a smaller image or fewer packages", crate::CREATE_TIMEOUT.as_secs() / 60)
        })),
        built: None,
    };
    // The engine answers a commit or a removal only once it is done, minutes for gigabytes of
    // packages: the connection's per-request limit would cut it.
    let slow = docker.clone().with_timeout(crate::CREATE_TIMEOUT);
    let python = spec.python.clone().or_else(|| spec.image.is_none().then(|| DEFAULT_PYTHON.to_string()));
    let base = spec.image.clone().unwrap_or_else(|| format!("python:{}-slim", python.as_deref().unwrap_or(DEFAULT_PYTHON)));
    match bounded(left(), stop, pull(docker, &base, tx)).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return Outcome::failed(e),
        Err(c) => return cut(c, "pulling the image"),
    }
    let reference = if spec.packages.is_empty() {
        base.clone()
    } else {
        let mut cmd: Vec<String> = ["python", "-m", "pip", "install", "--no-cache-dir", "--disable-pip-version-check", "--no-input"].map(String::from).into();
        cmd.extend(spec.packages.iter().cloned());
        let run = Run {
            image: &base,
            cmd,
            env: vec!["PYTHONUNBUFFERED=1".into()],
            user: None,
            work: None,
            cwd: "/".into(),
            network: true,
            stdin: None,
            timeout: left(),
            labels: labels.clone(),
            limits,
            keep: true,
        };
        let (id, state, code, error) = match run_container(docker, run, stop, tx).await {
            Ok(r) => r,
            Err(e) => return Outcome::failed(e),
        };
        let remove = || slow.remove_container(&id, Some(RemoveContainerOptions { force: true, ..Default::default() }));
        if state != State::Done || code != Some(0) {
            let _ = remove().await;
            let error = error.unwrap_or_else(|| match state {
                State::Timeout => "installing the packages took too long".to_string(),
                _ => format!("installing the packages failed (pip exit {}): see its output", code.map_or("?".into(), |c| c.to_string())),
            });
            return Outcome { state: if state == State::Timeout { State::Timeout } else { State::Failed }, exit_code: code, error: Some(error), built: None };
        }
        let (repo, tag) = image.rsplit_once(':').unwrap_or((image, "latest"));
        // It has exited: nothing to pause.
        let opts = CommitContainerOptions { container: Some(id.clone()), repo: Some(repo.into()), tag: Some(tag.into()), pause: false, ..Default::default() };
        let committed = bounded(left(), stop, slow.commit_container(opts, ContainerConfig { labels: Some(labels), ..Default::default() })).await;
        let _ = remove().await;
        match committed {
            Ok(Ok(_)) => image.to_string(),
            Ok(Err(e)) => return Outcome::failed(format!("saving the environment's image failed: {e}")),
            Err(c) => return cut(c, "saving the environment's image"),
        }
    };
    let size = docker.inspect_image(&reference).await.ok().and_then(|i| i.size).map(|s| s as u64);
    let built = Built { runtime, reference, image: Some(base), python, size };
    Outcome { state: State::Done, exit_code: Some(0), error: None, built: Some(built) }
}

/// `image` locally, pulled first when missing (its progress, without the byte counters).
async fn pull(docker: &Docker, image: &str, tx: &Tx) -> Result<(), String> {
    if docker.inspect_image(image).await.is_ok() {
        return Ok(());
    }
    let named = if image.rsplit('/').next().is_some_and(|last| last.contains(':') || last.contains('@')) { image.to_string() } else { format!("{image}:latest") };
    out(tx, false, format!("pulling {named}\n")).await;
    let mut s = docker.create_image(Some(CreateImageOptions { from_image: Some(named.clone()), ..Default::default() }), None, None);
    while let Some(item) = s.next().await {
        match item {
            Ok(info) => {
                let status = info.status.unwrap_or_default();
                if !status.is_empty() && !["Downloading", "Extracting", "Waiting", "Verifying Checksum"].contains(&status.as_str()) {
                    let id = info.id.map(|i| format!("{i}: ")).unwrap_or_default();
                    out(tx, false, format!("{id}{status}\n")).await;
                }
            }
            Err(e) => return Err(format!("pulling {named} failed: {e}; check the image name (e.g. python:3.12-slim) and the network")),
        }
    }
    Ok(())
}

/// One job in a fresh container of the env's image.
pub(crate) async fn exec(docker: &Docker, env: &Env, e: &Exec, labels: HashMap<String, String>, limits: Limits, stop: &mut Stop, tx: &Tx) -> Outcome {
    let cmd = match &e.cmd {
        Cmd::Shell(s) => vec!["/bin/sh".into(), "-c".into(), s.clone()],
        Cmd::Argv(a) => a.clone(),
    };
    let mut vars: Vec<String> = ["HOME=/tmp", "WORK=/work", "PYTHONUNBUFFERED=1", "PYTHONIOENCODING=utf-8"].map(String::from).into();
    vars.extend(e.vars.iter().map(|(k, v)| format!("{k}={v}")));
    let cwd = if e.cwd.is_empty() { "/work".to_string() } else { format!("/work/{}", e.cwd) };
    let run = Run {
        image: &env.reference,
        cmd,
        env: vars,
        user: Some(user_of(&e.work)),
        work: Some(&e.work),
        cwd,
        network: env.network,
        stdin: e.stdin.clone(),
        timeout: e.timeout,
        labels,
        limits,
        keep: false,
    };
    match run_container(docker, run, stop, tx).await {
        Ok((_, state, exit_code, error)) => Outcome { state, exit_code, error, built: None },
        Err(err) => Outcome::failed(err),
    }
}

/// The user jobs run as: the owner of the workspace on Unix (files they write stay the user's),
/// a plain uid elsewhere; never root.
fn user_of(work: &Path) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let Ok(m) = std::fs::metadata(work)
            && m.uid() != 0
        {
            return format!("{}:{}", m.uid(), m.gid());
        }
        "65534:65534".into()
    }
    #[cfg(not(unix))]
    {
        let _ = work;
        "1000:1000".into()
    }
}

/// Creates, attaches to and starts a container, streams its output until it ends, its `timeout`
/// or the daemon stopping (then kills it), and removes it unless `keep`. Returns its id, how it
/// ended, its exit code and why it was cut short.
async fn run_container(docker: &Docker, r: Run<'_>, stop: &mut Stop, tx: &Tx) -> Result<(String, State, Option<i64>, Option<String>), String> {
    let stdin = r.stdin.is_some();
    let host = HostConfig {
        network_mode: Some(if r.network { "bridge" } else { "none" }.into()),
        mounts: r.work.map(|w| {
            vec![Mount { target: Some("/work".into()), source: Some(w.to_string_lossy().into_owned()), typ: Some(MountType::BIND), read_only: Some(false), ..Default::default() }]
        }),
        nano_cpus: Some(r.limits.nano_cpus),
        memory: Some(r.limits.memory),
        memory_swap: Some(r.limits.memory),
        pids_limit: Some(512),
        // The setup container keeps root's capabilities: pip may need them in system folders.
        cap_drop: r.user.is_some().then(|| vec!["ALL".into()]),
        security_opt: Some(vec!["no-new-privileges".into()]),
        ..Default::default()
    };
    let body = ContainerCreateBody {
        image: Some(r.image.to_string()),
        cmd: Some(r.cmd),
        env: Some(r.env),
        user: r.user,
        working_dir: Some(r.cwd),
        labels: Some(r.labels),
        open_stdin: Some(stdin),
        stdin_once: Some(stdin),
        attach_stdin: Some(stdin),
        attach_stdout: Some(true),
        attach_stderr: Some(true),
        tty: Some(false),
        host_config: Some(host),
        ..Default::default()
    };
    let created = docker.create_container(None::<CreateContainerOptions>, body).await.map_err(|e| format!("the container could not be created: {e}"))?;
    let id = created.id;
    let remove = |id: String| async move {
        let _ = docker.remove_container(&id, Some(RemoveContainerOptions { force: true, ..Default::default() })).await;
    };
    let opts = AttachContainerOptions { stream: true, stdout: true, stderr: true, stdin, logs: true, ..Default::default() };
    let attached = match docker.attach_container(&id, Some(opts)).await {
        Ok(a) => a,
        Err(e) => {
            remove(id).await;
            return Err(format!("attaching to the container failed: {e}"));
        }
    };
    if let Err(e) = docker.start_container(&id, None).await {
        remove(id).await;
        return Err(format!("the container did not start: {e}"));
    }
    let mut input = attached.input;
    if let Some(text) = r.stdin {
        tokio::spawn(async move {
            let _ = input.write_all(text.as_bytes()).await;
            let _ = input.shutdown().await;
        });
    }
    let mut output = attached.output;
    let ran = bounded(r.timeout, stop, async {
        while let Some(item) = output.next().await {
            let (err, data) = match item {
                Ok(LogOutput::StdErr { message }) => (true, message),
                Ok(LogOutput::StdOut { message } | LogOutput::Console { message }) => (false, message),
                Ok(LogOutput::StdIn { .. }) => continue,
                Err(_) => break,
            };
            if !out(tx, err, data.to_vec()).await {
                break;
            }
        }
        let mut wait = docker.wait_container(&id, None);
        match wait.next().await {
            Some(Ok(w)) => Some(w.status_code),
            Some(Err(bollard::errors::Error::DockerContainerWaitError { code, .. })) => Some(code),
            _ => None,
        }
    })
    .await;
    let (state, code, error) = match ran {
        Ok(code) => (State::Done, code, None),
        Err(cut) => {
            let _ = docker.kill_container(&id, Some(KillContainerOptions { signal: "KILL".into() })).await;
            (cut.state(), None, cut.error())
        }
    };
    if !r.keep {
        remove(id.clone()).await;
    }
    Ok((id, state, code, error))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite};

    /// A fake engine on a private pipe or socket: no image is local, and a pull prints one line,
    /// then hangs.
    async fn fake_engine() -> Docker {
        #[cfg(windows)]
        let addr = {
            use tokio::net::windows::named_pipe::ServerOptions;
            let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
            let name = format!("agentsuite-envs-test-{}-{nanos}", std::process::id());
            let path = format!(r"\\.\pipe\{name}");
            let mut server = ServerOptions::new().first_pipe_instance(true).create(&path).unwrap();
            tokio::spawn(async move {
                while server.connect().await.is_ok() {
                    let next = ServerOptions::new().create(&path).unwrap();
                    tokio::spawn(serve(std::mem::replace(&mut server, next)));
                }
            });
            format!("npipe:////./pipe/{name}")
        };
        #[cfg(unix)]
        let addr = {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("engine.sock");
            let listener = tokio::net::UnixListener::bind(&path).unwrap();
            tokio::spawn(async move {
                // The folder goes when the test's runtime drops this task.
                let _dir = dir;
                while let Ok((s, _)) = listener.accept().await {
                    tokio::spawn(serve(s));
                }
            });
            format!("unix://{}", path.display())
        };
        connect(&addr).expect("connect to the fake engine")
    }

    async fn serve(mut s: impl AsyncRead + AsyncWrite + Unpin) {
        let mut req = Vec::new();
        let mut buf = [0u8; 4096];
        while !req.windows(4).any(|w| w == b"\r\n\r\n") {
            match s.read(&mut buf).await {
                Ok(0) | Err(_) => return,
                Ok(n) => req.extend_from_slice(&buf[..n]),
            }
        }
        let line = String::from_utf8_lossy(&req).lines().next().unwrap_or_default().to_string();
        if line.contains("/images/create") {
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{\"status\":\"Pulling from library/node\"}\r\n").await;
            let _ = s.flush().await;
            tokio::time::sleep(Duration::from_secs(60)).await;
        } else {
            let body = r#"{"message":"No such image"}"#;
            let head = format!("HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
            let _ = s.write_all(format!("{head}{body}").as_bytes()).await;
        }
    }

    #[tokio::test]
    async fn stop_ends_a_pull() {
        let docker = fake_engine().await;
        let (stopper, mut stop) = tokio::sync::watch::channel(None);
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        let spec = Spec { name: "node".into(), image: Some("node:22".into()), python: None, packages: vec![] };
        let limits = Limits { nano_cpus: 1, memory: 1 };
        let stopping = async {
            // Once the engine is pulling, the human presses Stop.
            while let Some(crate::Event::Out { data, .. }) = rx.recv().await {
                if data.starts_with(b"Pulling") {
                    break;
                }
            }
            stopper.send_replace(Some("the human stopped it"));
        };
        let job = async { tokio::join!(create(&docker, Runtime::Docker, &spec, "agentsuite/node:t", HashMap::new(), limits, &mut stop, &tx), stopping).0 };
        let o = tokio::time::timeout(Duration::from_secs(10), job).await.expect("Stop ends the pull");
        assert_eq!(o.state, State::Failed);
        assert!(o.built.is_none());
        assert!(o.error.unwrap_or_default().contains("the human stopped it"));
    }
}
