//! The fallback without containers: venvs made by `uv` (when on PATH) or `python -m venv`, and
//! commands run as plain child processes. Nothing is isolated: a job sees the network and every
//! file this user can open. The environment is cleared down to what programs need, so the
//! daemon's own variables (tokens) never reach a job.

use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

use crate::{Built, Cmd, Env, Exec, Outcome, Runtime, Spec, State, Stop, Tx, bounded, command, out, which};

/// How venvs get made here.
#[derive(Debug, Clone)]
pub(crate) enum Tool {
    Uv(PathBuf),
    /// A Python on PATH and its version (`3.14.6`).
    Python(PathBuf, String),
}

impl Tool {
    pub fn runtime(&self) -> Runtime {
        match self {
            Self::Uv(_) => Runtime::Uv,
            Self::Python(..) => Runtime::Venv,
        }
    }
}

/// `uv` on PATH, else a Python that has `venv`.
pub(crate) fn detect() -> Result<Tool, String> {
    if let Some(uv) = which("uv") {
        return Ok(Tool::Uv(uv));
    }
    let names: &[&str] = if cfg!(windows) { &["python"] } else { &["python3", "python"] };
    for n in names {
        if let Some(p) = which(n)
            && let Some(v) = version(&p)
        {
            return Ok(Tool::Python(p, v));
        }
    }
    Err("neither uv nor a Python with venv is on PATH: install Docker Desktop (sandboxed), uv (https://docs.astral.sh/uv/) or Python 3".into())
}

/// `3.14.6` when `python` runs and has the `venv` module.
fn version(python: &Path) -> Option<String> {
    let o = command(python)
        .args(["-c", "import sys, venv; print('%d.%d.%d' % sys.version_info[:3])"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let v = String::from_utf8_lossy(&o.stdout).trim().to_string();
    (o.status.success() && !v.is_empty()).then_some(v)
}

/// The venv's own interpreter.
pub(crate) fn python_in(dir: &Path) -> PathBuf {
    if cfg!(windows) { dir.join("Scripts").join("python.exe") } else { dir.join("bin").join("python") }
}

/// Builds the venv at `dir` (replacing what a failed creation left there) and installs the
/// packages.
pub(crate) async fn create(tool: &Tool, spec: &Spec, dir: &Path, limit: Duration, stop: &mut Stop, tx: &Tx) -> Outcome {
    if dir.exists()
        && let Err(e) = std::fs::remove_dir_all(dir)
    {
        return Outcome::failed(format!("cannot clear {}: {e}; close programs using it, then retry", dir.display()));
    }
    if let Some(parent) = dir.parent()
        && let Err(e) = std::fs::create_dir_all(parent)
    {
        return Outcome::failed(format!("cannot create {}: {e}", parent.display()));
    }
    let python = python_in(dir);
    let (make, install) = match tool {
        Tool::Uv(uv) => {
            let mut make = command(uv);
            // Run beside the venvs, so uv finds no project of the daemon's working folder.
            make.current_dir(dir.parent().unwrap_or(dir)).arg("venv");
            if let Some(v) = &spec.python {
                make.args(["--python", v]);
            }
            make.arg(dir);
            let mut install = command(uv);
            install.args(["pip", "install", "--python"]).arg(&python).args(&spec.packages);
            (make, install)
        }
        Tool::Python(py, found) => {
            if let Some(want) = &spec.python
                && !(found == want || found.starts_with(&format!("{want}.")))
            {
                let other = if cfg!(windows) { String::new() } else { format!(" (python{want} is not on PATH either)") };
                return Outcome::failed(format!(
                    "python_version {want} asked, but the Python on PATH is {found}{other}; omit python_version, install that version, or install uv or Docker"
                ));
            }
            let mut make = command(py);
            make.args(["-m", "venv"]).arg(dir);
            let mut install = command(&python);
            install.args(["-m", "pip", "install", "--disable-pip-version-check", "--no-input"]).args(&spec.packages);
            (make, install)
        }
    };
    let deadline = tokio::time::Instant::now() + limit;
    let mut steps = vec![make];
    if !spec.packages.is_empty() {
        steps.push(install);
    }
    for mut step in steps {
        clean_env(&mut step, true);
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        let (state, code, error) = run(step, None, left, stop, tx).await;
        if state != State::Done || code != Some(0) {
            let error = error.unwrap_or_else(|| match state {
                State::Timeout => "creating the venv took too long".into(),
                _ => format!("creating the venv failed (exit {}): see its output", code.map_or("?".into(), |c| c.to_string())),
            });
            return Outcome { state: if state == State::Timeout { State::Timeout } else { State::Failed }, exit_code: code, error: Some(error), built: None };
        }
    }
    let found = version(&python);
    Outcome {
        state: State::Done,
        exit_code: Some(0),
        error: None,
        built: Some(Built { runtime: tool.runtime(), reference: dir.to_string_lossy().into_owned(), image: None, python: found, size: Some(dir_size(dir)) }),
    }
}

/// Runs one command with the venv first on PATH, in the workspace.
pub(crate) async fn exec(env: &Env, e: &Exec, stop: &mut Stop, tx: &Tx) -> Outcome {
    let dir = PathBuf::from(&env.reference);
    let bin = python_in(&dir).parent().map(Path::to_path_buf).unwrap_or_default();
    if !bin.is_dir() {
        return Outcome::failed(format!("the venv of '{}' is gone ({}); create it again with env_create", env.name, dir.display()));
    }
    let mut cmd = match &e.cmd {
        Cmd::Argv(argv) => {
            // Resolved here, on the venv's PATH: Command::new would look on the daemon's.
            let prog = &argv[0];
            let found = if Path::new(prog).components().count() > 1 { None } else { which_in(&bin, prog) };
            let mut c = command(found.unwrap_or_else(|| PathBuf::from(prog)));
            c.args(&argv[1..]);
            c
        }
        Cmd::Shell(s) => shell(s),
    };
    clean_env(&mut cmd, false);
    let path = std::env::var_os("PATH").unwrap_or_default();
    let path = std::env::join_paths(std::iter::once(bin.clone()).chain(std::env::split_paths(&path))).unwrap_or(path);
    cmd.env("PATH", path).env("VIRTUAL_ENV", &dir).env("WORK", &e.work).current_dir(e.work.join(&e.cwd));
    cmd.envs(e.vars.iter().map(|(k, v)| (k, v)));
    let (state, exit_code, error) = run(cmd, e.stdin.clone(), e.timeout, stop, tx).await;
    Outcome { state, exit_code, error, built: None }
}

/// `prog` in the venv's bin folder, else on PATH.
fn which_in(bin: &Path, prog: &str) -> Option<PathBuf> {
    let exe = if cfg!(windows) && Path::new(prog).extension().is_none() { format!("{prog}.exe") } else { prog.to_string() };
    let p = bin.join(exe);
    if p.is_file() { Some(p) } else { which(prog) }
}

#[cfg(windows)]
fn shell(s: &str) -> std::process::Command {
    use std::os::windows::process::CommandExt;
    let mut c = command("cmd.exe");
    // /S: cmd strips the outer quotes and keeps everything inside as written.
    c.args(["/D", "/S", "/C"]).raw_arg(format!("\"{s}\""));
    c
}

#[cfg(not(windows))]
fn shell(s: &str) -> std::process::Command {
    let mut c = command("/bin/sh");
    c.args(["-c", s]);
    c
}

/// Clears the environment down to what programs need to run (and, for creating venvs, to reach
/// a package index through the user's proxy or mirror settings).
fn clean_env(c: &mut std::process::Command, creating: bool) {
    const KEEP: &[&str] = &[
        "PATH", "PATHEXT", "SYSTEMROOT", "SYSTEMDRIVE", "WINDIR", "COMSPEC", "TEMP", "TMP", "TMPDIR", "HOME", "USERPROFILE",
        "LOCALAPPDATA", "APPDATA", "LANG", "LC_ALL", "LC_CTYPE", "TZ", "PROCESSOR_ARCHITECTURE", "NUMBER_OF_PROCESSORS",
    ];
    const NETWORK: &[&str] = &[
        "HTTP_PROXY", "HTTPS_PROXY", "NO_PROXY", "http_proxy", "https_proxy", "no_proxy", "PIP_INDEX_URL", "PIP_EXTRA_INDEX_URL",
        "PIP_CERT", "SSL_CERT_FILE", "REQUESTS_CA_BUNDLE", "UV_INDEX_URL", "UV_DEFAULT_INDEX", "UV_PYTHON_INSTALL_DIR", "UV_CACHE_DIR",
    ];
    c.env_clear();
    for k in KEEP.iter().chain(if creating { NETWORK } else { &[] }) {
        if let Some(v) = std::env::var_os(k) {
            c.env(k, v);
        }
    }
    c.env("PYTHONUNBUFFERED", "1").env("PYTHONIOENCODING", "utf-8");
}

/// Runs `cmd`, streaming its output, killing its whole process tree at `limit` or when the
/// daemon stops. Returns how it ended, its exit code and, when it did not run to its end, why.
pub(crate) async fn run(mut cmd: std::process::Command, stdin: Option<String>, limit: Duration, stop: &mut Stop, tx: &Tx) -> (State, Option<i64>, Option<String>) {
    cmd.stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    let what = cmd.get_program().to_string_lossy().into_owned();
    let mut child = match tokio::process::Command::from(cmd).kill_on_drop(true).spawn() {
        Ok(c) => c,
        Err(e) => return (State::Failed, None, Some(format!("cannot run {what}: {e}"))),
    };
    let pid = child.id();
    if let (Some(text), Some(mut w)) = (stdin, child.stdin.take()) {
        tokio::spawn(async move {
            let _ = w.write_all(text.as_bytes()).await;
            // Dropping it closes the pipe: the program reads end of input.
        });
    }
    let readers = [
        child.stdout.take().map(|r| tokio::spawn(pump(r, false, tx.clone()))),
        child.stderr.take().map(|r| tokio::spawn(pump(r, true, tx.clone()))),
    ];
    let mut cut = None;
    let status = match bounded(limit, stop, child.wait()).await {
        Ok(Ok(s)) => Some(s),
        Ok(Err(e)) => return (State::Failed, None, Some(format!("waiting for {what} failed: {e}"))),
        Err(c) => {
            kill_tree(pid).await;
            let _ = child.kill().await;
            cut = Some(c);
            child.wait().await.ok()
        }
    };
    // Output still buffered gets a moment; a background process holding the pipes open does not
    // keep the job running.
    for r in readers.into_iter().flatten() {
        let abort = r.abort_handle();
        if tokio::time::timeout(Duration::from_secs(2), r).await.is_err() {
            abort.abort();
        }
    }
    // ponytail: on Windows a background process the job left behind outlives it (taskkill /T
    // needs the parent alive); a Job Object would end those too.
    if cfg!(unix) {
        kill_tree(pid).await;
    }
    let code = status.and_then(exit_code);
    match (cut, status) {
        (Some(c), _) => (c.state(), code, c.error()),
        (None, Some(s)) if code.is_none() => (State::Done, None, Some(format!("{what} was killed ({s})"))),
        _ => (State::Done, code, None),
    }
}

fn exit_code(s: ExitStatus) -> Option<i64> {
    s.code().map(i64::from)
}

async fn pump(mut r: impl AsyncRead + Unpin, err: bool, tx: Tx) {
    let mut buf = vec![0u8; 8192];
    while let Ok(n) = r.read(&mut buf).await {
        if n == 0 || !out(&tx, err, &buf[..n]).await {
            break;
        }
    }
}

/// Kills `pid` and everything it started.
async fn kill_tree(pid: Option<u32>) {
    let Some(pid) = pid else { return };
    let mut c = if cfg!(windows) {
        let mut c = command("taskkill");
        c.args(["/T", "/F", "/PID", &pid.to_string()]);
        c
    } else {
        // The job leads its own process group (process_group(0)).
        let mut c = command("kill");
        c.args(["-KILL", "--", &format!("-{pid}")]);
        c
    };
    c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    let _ = tokio::process::Command::from(c).status().await;
}

/// Bytes under `dir` (links not followed).
fn dir_size(dir: &Path) -> u64 {
    let mut total = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            match e.file_type() {
                Ok(t) if t.is_dir() => stack.push(e.path()),
                Ok(t) if t.is_file() => total += e.metadata().map(|m| m.len()).unwrap_or(0),
                _ => {}
            }
        }
    }
    total
}
