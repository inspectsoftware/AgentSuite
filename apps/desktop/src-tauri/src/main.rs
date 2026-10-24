//! `AgentSuite.exe`, the desktop app. The webview reaches the daemon only through the commands
//! below. With `--start-daemon`, `--connect-claude-desktop`, `--connect-claude-code`,
//! `--disconnect-claude-desktop` or `--disconnect-claude-code` (used by the installer and at
//! sign-in) it does those jobs without a window and exits 0, or 1 on failure. The disconnects
//! remove only registrations that run this install's shim.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![allow(non_snake_case)] // the binary is AgentSuite.exe

mod autostart;
mod claude;
mod daemon;
mod folders;

use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use daemon::{Failure, Link};
use serde_json::{Value, json};
use tauri::{AppHandle, Manager, State};
use tokio::sync::Notify;

type Res<T> = Result<T, Failure>;

struct Shared {
    http: reqwest::Client,
    link: Arc<Mutex<Link>>,
    /// Wakes the event bridge after the daemon was started or stopped from here.
    wake: Arc<Notify>,
}

fn main() -> ExitCode {
    let flags: Vec<String> = std::env::args().skip(1).collect();
    if !flags.is_empty() {
        return run_flags(&flags);
    }
    let http = match reqwest::Client::builder().no_proxy().connect_timeout(Duration::from_secs(2)).build() {
        Ok(http) => http,
        Err(e) => {
            eprintln!("AgentSuite: cannot create an HTTP client: {e}");
            return ExitCode::FAILURE;
        }
    };
    let shared = Shared { http, link: Arc::default(), wake: Arc::default() };
    let app = tauri::Builder::default()
        // A second launch (desktop icon, Start menu) brings this window forward instead.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(w) = app.get_webview_window("main") {
                let _ = w.unminimize();
                let _ = w.set_focus();
            }
        }))
        .manage(shared)
        .setup(|app| {
            let s = app.state::<Shared>();
            tauri::async_runtime::spawn(daemon::bridge(app.handle().clone(), s.http.clone(), s.link.clone(), s.wake.clone()));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            api,
            app_info,
            daemon_start,
            daemon_stop,
            daemon_link,
            run_cli,
            read_log,
            open_path,
            copy_auth_header,
            claude_desktop_status,
            claude_desktop_connect,
            claude_desktop_disconnect,
            claude_code_status,
            claude_code_connect,
            claude_code_disconnect,
            autostart_get,
            autostart_set,
            check_folder,
            pick_folder,
        ])
        .run(tauri::generate_context!());
    match app {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("AgentSuite: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Installer and sign-in jobs, done without a window.
fn run_flags(flags: &[String]) -> ExitCode {
    let mut ok = true;
    for flag in flags {
        let done = match flag.as_str() {
            "--start-daemon" => daemon::start().map(|addr| format!("agentsuited is running at {addr}")),
            "--connect-claude-desktop" => claude::desktop_connect(),
            "--connect-claude-code" => claude::code_connect(),
            "--disconnect-claude-desktop" => claude::desktop_disconnect_own(),
            "--disconnect-claude-code" => claude::code_disconnect_own(),
            other => Err(Failure::new(
                format!("unknown argument '{other}'"),
                "use --start-daemon, --connect-claude-desktop, --connect-claude-code, --disconnect-claude-desktop or --disconnect-claude-code, or no argument for the app",
            )),
        };
        match done {
            Ok(msg) => println!("{msg}"),
            Err(e) => {
                eprintln!("AgentSuite: {e}");
                ok = false;
            }
        }
    }
    if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

/// Runs blocking work (processes, files) off the async runtime.
async fn blocking<T: Send + 'static>(job: impl FnOnce() -> Res<T> + Send + 'static) -> Res<T> {
    tauri::async_runtime::spawn_blocking(job).await.unwrap_or_else(|e| Err(Failure::new(format!("the task failed: {e}"), "try again")))
}

#[tauri::command]
async fn api(state: State<'_, Shared>, method: String, path: String, body: Option<Value>) -> Res<Value> {
    daemon::api(&state.http, &method, &path, body).await
}

/// The data folder and app version, known without a daemon.
#[tauri::command]
fn app_info() -> Value {
    json!({ "home": agentsuite_core::paths::home(), "version": env!("CARGO_PKG_VERSION") })
}

#[tauri::command]
async fn daemon_start(state: State<'_, Shared>) -> Res<String> {
    let started = blocking(daemon::start).await;
    state.wake.notify_one();
    started
}

#[tauri::command]
async fn daemon_stop(state: State<'_, Shared>) -> Res<String> {
    let stopped = blocking(daemon::stop).await;
    state.wake.notify_one();
    stopped
}

#[tauri::command]
fn daemon_link(state: State<'_, Shared>) -> Link {
    *state.link.lock().unwrap_or_else(|e| e.into_inner())
}

#[tauri::command]
async fn run_cli(app: AppHandle, id: u32, args: Vec<String>) -> Res<i32> {
    blocking(move || daemon::run_cli(&app, id, &args)).await
}

#[tauri::command]
async fn read_log(lines: Option<usize>) -> Res<daemon::LogTail> {
    blocking(move || Ok(daemon::read_log(lines.unwrap_or(300)))).await
}

#[tauri::command]
fn open_path(path: Option<String>) -> Res<()> {
    daemon::open_path(path)
}

#[tauri::command]
async fn copy_auth_header() -> Res<()> {
    blocking(daemon::copy_auth_header).await
}

#[tauri::command]
async fn claude_desktop_status() -> Res<claude::DesktopStatus> {
    blocking(|| Ok(claude::desktop_status())).await
}

#[tauri::command]
async fn claude_desktop_connect() -> Res<String> {
    blocking(claude::desktop_connect).await
}

#[tauri::command]
async fn claude_desktop_disconnect() -> Res<String> {
    blocking(claude::desktop_disconnect).await
}

#[tauri::command]
async fn claude_code_status() -> Res<claude::CodeStatus> {
    blocking(|| Ok(claude::code_status())).await
}

#[tauri::command]
async fn claude_code_connect() -> Res<String> {
    blocking(claude::code_connect).await
}

#[tauri::command]
async fn claude_code_disconnect() -> Res<String> {
    blocking(claude::code_disconnect).await
}

#[tauri::command]
fn autostart_get() -> Res<bool> {
    autostart::get()
}

#[tauri::command]
fn autostart_set(enabled: bool) -> Res<()> {
    autostart::set(enabled)
}

/// A folder for `[watcher] folders`, checked: its full path, or why it cannot be watched.
#[tauri::command]
async fn check_folder(path: String) -> Res<String> {
    blocking(move || folders::check(&path, &agentsuite_core::paths::home())).await
}

/// The shell's folder picker over the app's window; `null` when the human cancels.
#[tauri::command]
async fn pick_folder(window: tauri::WebviewWindow) -> Res<Option<String>> {
    #[cfg(windows)]
    let owner = window.hwnd().ok().map(|h| h.0 as isize);
    #[cfg(not(windows))]
    let owner = {
        let _ = window;
        None
    };
    blocking(move || folders::pick(owner)).await
}
