//! `terminal`: one command line on this computer's shell, PowerShell on Windows and `sh -c`
//! elsewhere. Nothing here asks the human: the brain runs a command only after its approval.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use atoma_core::{Error, Result};
use atoma_envs::Capture;

/// Longest command line.
pub const CMD_MAX: usize = 4000;

/// What a command did.
#[derive(Debug)]
pub struct Ran {
    /// None when it was killed (timeout) or ended by a signal.
    pub exit_code: Option<i32>,
    /// stdout and stderr as they came, the first 1 KB and the last 3 KB when longer.
    pub output: String,
    pub bytes: u64,
    pub timed_out: bool,
    pub ms: u64,
}

/// The shell and its arguments for `cmd`.
pub fn shell(cmd: &str) -> Command {
    if cfg!(windows) {
        let mut c = Command::new("powershell.exe");
        c.args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", cmd]);
        c
    } else {
        let mut c = Command::new("sh");
        c.args(["-c", cmd]);
        c
    }
}

/// What the human sees as the shell in approvals and the overview.
pub fn shell_name() -> &'static str {
    if cfg!(windows) { "PowerShell" } else { "sh" }
}

/// Runs `cmd` in `cwd` with no stdin, killing it (and what it started) after `timeout`.
pub fn run(cmd: &str, cwd: &Path, timeout: Duration) -> Result<Ran> {
    if !cwd.is_dir() {
        return Err(Error::invalid(format!("cwd '{}' is not a folder on this computer", cwd.display())).fix("pass an absolute folder that exists, or leave cwd out for the home folder"));
    }
    let mut c = shell(cmd);
    c.current_dir(cwd).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: the daemon may run without a console of its own.
        c.creation_flags(0x0800_0000);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Its own process group, so a timeout ends what it started too.
        c.process_group(0);
    }
    let started = Instant::now();
    let mut child = c.spawn().map_err(|e| Error::internal(format!("cannot start {}: {e}", shell_name())).fix("check that the shell is installed and on PATH"))?;
    let cap = Arc::new(Mutex::new(Capture::default()));
    let readers: Vec<_> = [child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>), child.stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>)]
        .into_iter()
        .flatten()
        .map(|mut r| {
            let cap = cap.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 8192];
                while let Ok(n) = r.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    cap.lock().unwrap_or_else(PoisonError::into_inner).push(&buf[..n]);
                }
            })
        })
        .collect();
    let mut timed_out = false;
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break Some(s);
        }
        if started.elapsed() >= timeout {
            timed_out = true;
            kill_tree(&mut child);
            break child.wait().ok();
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    for r in readers {
        let _ = r.join();
    }
    let cap = cap.lock().unwrap_or_else(PoisonError::into_inner);
    Ok(Ran {
        exit_code: if timed_out { None } else { status.and_then(|s| s.code()) },
        output: cap.text(),
        bytes: cap.bytes(),
        timed_out,
        ms: started.elapsed().as_millis() as u64,
    })
}

fn kill_tree(child: &mut std::process::Child) {
    let pid = child.id().to_string();
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = Command::new("taskkill").args(["/T", "/F", "/PID", &pid]).creation_flags(0x0800_0000).stdout(Stdio::null()).stderr(Stdio::null()).status();
    }
    #[cfg(unix)]
    {
        let _ = Command::new("kill").args(["-9", &format!("-{pid}")]).stdout(Stdio::null()).stderr(Stdio::null()).status();
    }
    let _ = child.kill();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_captures_and_times_out() {
        let dir = tempfile::tempdir().unwrap();
        let r = run("echo hello; exit 3", dir.path(), Duration::from_secs(60)).unwrap();
        assert_eq!(r.exit_code, Some(3), "{r:?}");
        assert!(r.output.contains("hello") && !r.timed_out, "{r:?}");
        let sleep = if cfg!(windows) { "Start-Sleep -Seconds 30" } else { "sleep 30" };
        let r = run(sleep, dir.path(), Duration::from_millis(1500)).unwrap();
        assert!(r.timed_out && r.exit_code.is_none() && r.ms < 20_000, "{r:?}");
        assert!(run("echo x", &dir.path().join("nope"), Duration::from_secs(5)).unwrap_err().fix.is_some());
    }
}
