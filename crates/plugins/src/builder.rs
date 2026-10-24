//! Builds one plugin's source into a component. In a container when Docker or Podman answers
//! (an image per language, built once from `template/*.Dockerfile` and cached by a hash of what
//! went into it; builds run with `--network none`), else with toolchains on this computer: the
//! configured toolchain folder first (`python/` from `pip --target`, `node/` from `npm install`,
//! `cargo/` as CARGO_HOME), then PATH. Local builds get a scrubbed environment and the Rust
//! source a check against compile-time reads of the host (`include_str!`, `env!`, `#[path]`).

use std::ffi::OsString;
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use agentsuite_brain::Language;
use sha2::{Digest, Sha256};

use crate::Cap;

/// The plugin interface, as committed.
pub(crate) const WIT: &str = include_str!("../../../wit/agentsuite-plugin.wit");
const CARGO_TOML: &str = include_str!("../template/Cargo.toml");
const CARGO_LOCK: &str = include_str!("../template/Cargo.lock");
const RUST_DOCKERFILE: &str = include_str!("../template/rust.Dockerfile");
const PYTHON_DOCKERFILE: &str = include_str!("../template/python.Dockerfile");
const JS_DOCKERFILE: &str = include_str!("../template/js.Dockerfile");
/// What the build puts before a Rust plugin's source, on the same line so line numbers match.
const RUST_PRELUDE: &str = r#"wit_bindgen::generate!({ world: "plugin", path: "wit" }); "#;

/// Longest one plugin build may take, and one image build.
const BUILD_TIMEOUT: Duration = Duration::from_secs(600);
const IMAGE_TIMEOUT: Duration = Duration::from_secs(1800);
/// Most build output kept: the head and the tail of it.
const LOG_MAX: usize = 256 << 10;

/// How plugins are built: `[plugins] build` in config.toml.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Containers when an engine answers, else local toolchains.
    Auto,
    Container,
    Local,
}

impl Mode {
    pub fn parse(s: &str) -> Option<Mode> {
        match s {
            "auto" | "" => Some(Mode::Auto),
            "container" => Some(Mode::Container),
            "local" => Some(Mode::Local),
            _ => None,
        }
    }
}

/// Where builds run and keep their caches.
pub(crate) struct Builder {
    pub mode: Mode,
    /// The project-local toolchain folder, if configured.
    pub toolchains: Option<PathBuf>,
    /// `<home>/plugins/.cache`: the Rust target folder and image contexts.
    pub cache: PathBuf,
}

/// A finished build.
pub(crate) struct Built {
    pub wasm: Vec<u8>,
    /// How it was built (`docker`, `local cargo`, ...), for the log and the reply.
    pub how: String,
    pub log: String,
}

/// A failed build: what to tell the agent, and the output.
pub(crate) struct Failed {
    pub error: String,
    pub log: String,
}

impl Builder {
    /// Builds `source` in `dir` (emptied first) against the world with `caps`' imports only.
    pub fn build(&self, lang: Language, source: &str, caps: &[Cap], dir: &Path) -> Result<Built, Failed> {
        let fail = |error: String| Failed { error, log: String::new() };
        if lang == Language::Rust {
            check_rust(source).map_err(fail)?;
        }
        let _ = fs::remove_dir_all(dir);
        prepare(lang, source, caps, dir).map_err(|e| fail(format!("cannot write the build folder {}: {e}", dir.display())))?;
        let engine = match self.mode {
            Mode::Local => None,
            Mode::Auto => container_engine(),
            Mode::Container => Some(container_engine().ok_or_else(|| {
                fail("no container engine answers (docker or podman): start Docker Desktop or Podman, or set [plugins] build = \"auto\" in config.toml to use local toolchains".into())
            })?),
        };
        let mut log = Log::default();
        let res = match &engine {
            Some(e) => self.in_container(e, lang, dir, &mut log),
            None => self.locally(lang, dir, &mut log),
        };
        let out = res.and_then(|how| {
            let wasm = fs::read(dir.join("plugin.wasm")).map_err(|e| format!("the build ran but left no plugin.wasm ({e})"))?;
            Ok(Built { wasm, how, log: String::new() })
        });
        match out {
            Ok(b) => Ok(Built { log: log.text(), ..b }),
            Err(error) => Err(Failed { error, log: log.text() }),
        }
    }

    /// Runs the language's toolchain from the toolchain folder or PATH.
    fn locally(&self, lang: Language, dir: &Path, log: &mut Log) -> Result<String, String> {
        let tc = self.toolchains.as_deref().map(plain);
        let tc = tc.as_deref();
        match lang {
            Language::Rust => {
                let cargo = which("cargo").ok_or("no toolchain for rust: install Rust (https://rustup.rs), then rustup target add wasm32-wasip2; or start Docker/Podman")?;
                let target = self.cache.join("rust-target");
                fs::create_dir_all(&target).map_err(|e| e.to_string())?;
                let mut c = command(&cargo, dir);
                c.args(["build", "--release", "--locked", "--target", "wasm32-wasip2"]).env("CARGO_TARGET_DIR", &target).env("CARGO_TERM_COLOR", "never");
                if let Some(home) = tc.map(|t| t.join("cargo")).filter(|h| h.is_dir()) {
                    c.env("CARGO_HOME", home);
                }
                if !wasip2_installed(dir) {
                    return Err("the wasm32-wasip2 target is missing: rustup target add wasm32-wasip2 (or start Docker/Podman)".into());
                }
                // Every plugin crate is `plugin`, so builds sharing the target folder take turns,
                // across daemons too, until their output is copied out.
                let lock = fs::File::create(target.join(".agentsuite-build.lock")).map_err(|e| e.to_string())?;
                lock.lock().map_err(|e| format!("cannot lock the Rust build folder: {e}"))?;
                run(&mut c, BUILD_TIMEOUT, log).map_err(|e| format!("cargo build failed: {e}"))?;
                fs::copy(target.join("wasm32-wasip2/release/plugin.wasm"), dir.join("plugin.wasm")).map_err(|e| format!("no plugin.wasm from cargo: {e}"))?;
                Ok("local cargo (wasm32-wasip2)".into())
            }
            Language::Python => {
                let args = ["-d", "wit/plugin.wit", "-w", "plugin", "componentize", "-p", "app", "app", "-o", "plugin.wasm"];
                let mut c = match tc.map(|t| t.join("python")).filter(|p| p.join("componentize_py").is_dir()) {
                    Some(lib) => {
                        let py = which("python").or_else(|| which("python3")).ok_or("no python on PATH to run componentize-py with")?;
                        let mut c = command(&py, dir);
                        let boot = format!(
                            "import sys; sys.path.insert(0, {:?}); import componentize_py; sys.argv = ['componentize-py'] + sys.argv[1:]; componentize_py.script()",
                            lib.to_string_lossy()
                        );
                        c.args(["-I", "-c", &boot]);
                        c
                    }
                    None => command(
                        &which("componentize-py").ok_or("no toolchain for python: pip install componentize-py (or start Docker/Podman)")?,
                        dir,
                    ),
                };
                c.args(args);
                run(&mut c, BUILD_TIMEOUT, log).map_err(|e| format!("componentize-py failed: {e}"))?;
                Ok("local componentize-py".into())
            }
            Language::Js => {
                let args = ["componentize", "plugin.js", "--wit", "wit/plugin.wit", "--world-name", "plugin", "--disable", "all", "-o", "plugin.wasm"];
                let jco = tc.map(|t| t.join("node/node_modules/@bytecodealliance/jco/dist/jco.js")).filter(|p| p.is_file());
                let mut c = match jco {
                    Some(js) => {
                        let mut c = command(&which("node").ok_or("no node on PATH to run jco with")?, dir);
                        c.arg(js);
                        c
                    }
                    None => command(
                        &which("jco").ok_or("no toolchain for js: npm install -g @bytecodealliance/jco @bytecodealliance/componentize-js (or start Docker/Podman)")?,
                        dir,
                    ),
                };
                c.args(args);
                run(&mut c, BUILD_TIMEOUT, log).map_err(|e| format!("jco componentize failed: {e}"))?;
                Ok("local jco".into())
            }
        }
    }

    /// Runs the build in the language's image: no network, the build folder at /build, limits.
    fn in_container(&self, e: &ContainerEngine, lang: Language, dir: &Path, log: &mut Log) -> Result<String, String> {
        let image = self.image(e, lang, log)?;
        let mut c = command(&e.cli, dir);
        let name = container_name();
        c.args(["run", "--rm", "--name", &name, "--network", "none", "--memory", "2g", "--cpus", "2", "--pids-limit", "512", "--cap-drop", "ALL"]);
        c.args(["--security-opt", "no-new-privileges", "--label", "agentsuite.plugin-build=1", "-e", "HOME=/tmp", "-w", "/build", "-v"]);
        c.arg(format!("{}:/build", dir.display()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            if let Ok(m) = fs::metadata(dir) {
                c.args(["--user", &format!("{}:{}", m.uid(), m.gid())]);
            }
        }
        let script = match lang {
            Language::Rust => {
                c.args(["-v", "agentsuite-plugin-cargo-target:/cache", "-e", "CARGO_TARGET_DIR=/cache/target"]);
                "flock /cache/.lock sh -c 'cargo build --release --locked --offline --target wasm32-wasip2 && cp /cache/target/wasm32-wasip2/release/plugin.wasm /build/plugin.wasm'"
            }
            Language::Python => "componentize-py -d wit/plugin.wit -w plugin componentize -p app app -o plugin.wasm",
            Language::Js => "jco componentize plugin.js --wit wit/plugin.wit --world-name plugin --disable all -o plugin.wasm",
        };
        c.args([image.as_str(), "sh", "-c", script]);
        run_container(e, &mut c, &name, BUILD_TIMEOUT, log).map_err(|err| format!("the {} build failed: {err}", e.name))?;
        Ok(format!("{} ({image})", e.name))
    }

    /// The language's build image, built now if missing (minutes, once).
    fn image(&self, e: &ContainerEngine, lang: Language, log: &mut Log) -> Result<String, String> {
        let (dockerfile, extra): (&str, &[(&str, &str)]) = match lang {
            Language::Rust => (RUST_DOCKERFILE, &[("Cargo.toml", CARGO_TOML), ("Cargo.lock", CARGO_LOCK)]),
            Language::Python => (PYTHON_DOCKERFILE, &[]),
            Language::Js => (JS_DOCKERFILE, &[]),
        };
        let mut h = Sha256::new();
        h.update(dockerfile);
        for (name, text) in extra {
            h.update(name);
            h.update(text);
        }
        let hash: String = h.finalize().iter().take(6).map(|b| format!("{b:02x}")).collect();
        let tag = format!("agentsuite-plugin-build-{}:{hash}", lang.as_str());
        let mut inspect = command(&e.cli, &self.cache);
        inspect.args(["image", "inspect", &tag]);
        if run(&mut inspect, Duration::from_secs(30), &mut Log::default()).is_ok() {
            return Ok(tag);
        }
        // One image build at a time (a second build would only wait for the same layers).
        static BUILDING: Mutex<()> = Mutex::new(());
        let _one = BUILDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let ctx = self.cache.join("images").join(lang.as_str());
        fs::create_dir_all(&ctx).map_err(|e| e.to_string())?;
        fs::write(ctx.join("Dockerfile"), dockerfile).map_err(|e| e.to_string())?;
        for (name, text) in extra {
            fs::write(ctx.join(name), text).map_err(|e| e.to_string())?;
        }
        log.push(&format!("building image {tag} (once)\n"));
        let mut b = command(&e.cli, &ctx);
        b.args(["build", "-t", &tag, "."]);
        run(&mut b, IMAGE_TIMEOUT, log).map_err(|err| format!("building the image {tag} failed: {err}"))?;
        Ok(tag)
    }
}

/// Writes the build folder: the world with only `caps` imported, and the source where the
/// language's toolchain expects it.
fn prepare(lang: Language, source: &str, caps: &[Cap], dir: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dir.join("wit"))?;
    fs::write(dir.join("wit/plugin.wit"), world_for(caps))?;
    match lang {
        Language::Rust => {
            fs::create_dir_all(dir.join("src"))?;
            fs::write(dir.join("Cargo.toml"), CARGO_TOML)?;
            fs::write(dir.join("Cargo.lock"), CARGO_LOCK)?;
            fs::write(dir.join("src/lib.rs"), format!("{RUST_PRELUDE}{source}"))
        }
        Language::Python => {
            fs::create_dir_all(dir.join("app"))?;
            fs::write(dir.join("app/app.py"), source)
        }
        Language::Js => fs::write(dir.join("plugin.js"), source),
    }
}

/// The committed WIT with the `import` lines of capabilities not in `caps` dropped.
pub(crate) fn world_for(caps: &[Cap]) -> String {
    let mut out = String::new();
    for line in WIT.lines() {
        let import = line.trim().strip_prefix("import ").and_then(|r| r.strip_suffix(';'));
        if import.is_none_or(|i| caps.iter().any(|c| c.name() == i)) {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

/// Refuses Rust that would read the host at compile time (a local build compiles it on this
/// computer): `include!`, `include_str!`, `include_bytes!`, `env!`, `option_env!`, inline
/// assembly, `#[path]`, and `wit_bindgen::generate!` (the build adds it, reading only `wit/`).
/// Comments and string literals are skipped.
pub(crate) fn check_rust(source: &str) -> Result<(), String> {
    const DENIED: [&str; 9] = ["include", "include_str", "include_bytes", "env", "option_env", "asm", "global_asm", "naked_asm", "generate"];
    let b = source.as_bytes();
    let mut i = 0;
    let mut prev_hash_bracket = false;
    while i < b.len() {
        let c = b[i];
        if b[i..].starts_with(b"//") {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if b[i..].starts_with(b"/*") {
            let mut depth = 0;
            while i < b.len() {
                if b[i..].starts_with(b"/*") {
                    depth += 1;
                    i += 2;
                } else if b[i..].starts_with(b"*/") {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    i += 1;
                }
            }
        } else if c == b'"' || ((c == b'r' || c == b'b') && raw_or_byte_string(&b[i..]).is_some()) {
            i += string_len(&b[i..]);
            prev_hash_bracket = false;
        } else if c == b'\'' {
            // A char literal ('x', '\'', '\u{..}') or a lifetime ('a): skip the literal only.
            let escaped = b.get(i + 1) == Some(&b'\\');
            let from = if escaped { i + 3 } else { i + 1 };
            let end = b.get(from..).and_then(|r| r.iter().take(12).position(|&x| x == b'\'')).map(|p| from + p);
            i = match end {
                Some(e) if escaped || std::str::from_utf8(&b[i + 1..e]).is_ok_and(|s| s.chars().count() == 1) => e + 1,
                _ => i + 1,
            };
        } else if c.is_ascii_alphabetic() || c == b'_' {
            let start = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            let word = &source[start..i];
            if DENIED.contains(&word) {
                let what = if word == "generate" {
                    "leave out wit_bindgen::generate!: the build puts generate!({ world: \"plugin\", path: \"wit\" }) before your source".to_string()
                } else {
                    format!("'{word}' could read this computer at compile time, so plugin source may not use it (nor include!, include_str!, include_bytes!, env!, option_env!, asm!, #[path]); rename the identifier if it is yours")
                };
                return Err(format!("source line {}: {what}", source[..start].lines().count().max(1)));
            }
            if prev_hash_bracket && word == "path" {
                return Err(format!("source line {}: #[path] could read another file of this computer; keep the plugin in one file", source[..start].lines().count().max(1)));
            }
            prev_hash_bracket = false;
            continue;
        } else if c == b'[' && i > 0 && (b[i - 1] == b'#' || (b[i - 1] == b'!' && i > 1 && b[i - 2] == b'#')) {
            prev_hash_bracket = true;
        } else if !c.is_ascii_whitespace() {
            prev_hash_bracket = false;
        }
        i += 1;
    }
    Ok(())
}

/// `Some(hashes)` when `b` starts a raw (`r"`, `r#"`, `br"`) or byte (`b"`) string.
fn raw_or_byte_string(b: &[u8]) -> Option<usize> {
    let rest = b.strip_prefix(b"b").unwrap_or(b);
    if rest.first() == Some(&b'"') && rest.len() < b.len() {
        return Some(0);
    }
    let rest = rest.strip_prefix(b"r")?;
    let hashes = rest.iter().take_while(|&&x| x == b'#').count();
    (rest.get(hashes) == Some(&b'"')).then_some(hashes)
}

/// Length of the string literal at the start of `b` (normal, byte, raw).
fn string_len(b: &[u8]) -> usize {
    let prefix = b.iter().take_while(|&&x| x == b'b' || x == b'r').count();
    match b[..prefix].contains(&b'r') {
        true => {
            let hashes = b[prefix..].iter().take_while(|&&x| x == b'#').count();
            let close: Vec<u8> = std::iter::once(b'"').chain(std::iter::repeat_n(b'#', hashes)).collect();
            let body = prefix + hashes + 1;
            b[body..].windows(close.len()).position(|w| w == close.as_slice()).map_or(b.len(), |p| body + p + close.len())
        }
        false => {
            let mut i = prefix + 1;
            while i < b.len() {
                match b[i] {
                    b'\\' => i += 2,
                    b'"' => return i + 1,
                    _ => i += 1,
                }
            }
            b.len()
        }
    }
}

/// `path` without Windows' `\\?\` prefix (from `canonicalize`), which node cannot open.
fn plain(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC") => PathBuf::from(rest),
        _ => path.to_path_buf(),
    }
}

/// Whether rustc has the wasm32-wasip2 standard library.
fn wasip2_installed(dir: &Path) -> bool {
    let Some(rustc) = which("rustc") else { return false };
    let mut c = command(&rustc, dir);
    c.args(["--print", "target-libdir", "--target", "wasm32-wasip2"]);
    let mut log = Log::default();
    run(&mut c, Duration::from_secs(30), &mut log).is_ok() && Path::new(log.text().trim()).is_dir()
}

/// A container CLI whose engine answered.
#[derive(Debug, Clone)]
pub(crate) struct ContainerEngine {
    pub name: &'static str,
    pub cli: PathBuf,
}

/// Docker or Podman, when its CLI is on PATH and its engine answers (checked at most once a
/// minute).
pub(crate) fn container_engine() -> Option<ContainerEngine> {
    static SEEN: Mutex<Option<(Instant, Option<ContainerEngine>)>> = Mutex::new(None);
    let mut seen = SEEN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((at, e)) = seen.as_ref()
        && at.elapsed() < Duration::from_secs(60)
    {
        return e.clone();
    }
    let found = ["docker", "podman"].into_iter().find_map(|name| {
        let cli = which(name)?;
        let mut c = command(&cli, &std::env::temp_dir());
        c.args(["version", "--format", "{{.Server.Version}}"]);
        let mut log = Log::default();
        let ok = run(&mut c, Duration::from_secs(10), &mut log).is_ok() && !log.text().trim().is_empty();
        ok.then_some(ContainerEngine { name, cli })
    });
    *seen = Some((Instant::now(), found.clone()));
    found
}

/// `program` in `dir` with a scrubbed environment (what toolchains need to run, nothing else:
/// no tokens or keys of the daemon's), no window on Windows, no stdin.
fn command(program: &Path, dir: &Path) -> Command {
    const KEEP: [&str; 20] = [
        "PATH", "PATHEXT", "SYSTEMROOT", "SYSTEMDRIVE", "WINDIR", "COMSPEC", "TEMP", "TMP", "TMPDIR", "HOME", "USERPROFILE", "LOCALAPPDATA",
        "APPDATA", "PROGRAMDATA", "RUSTUP_HOME", "RUSTUP_TOOLCHAIN", "CARGO_HOME", "NUMBER_OF_PROCESSORS", "PROCESSOR_ARCHITECTURE", "LANG",
    ];
    let mut c = Command::new(program);
    c.current_dir(dir).env_clear().stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    for (k, v) in std::env::vars_os() {
        if KEEP.iter().any(|keep| k.eq_ignore_ascii_case(keep)) {
            c.env(k, v);
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    c
}

/// A container name no other build uses, across daemons and restarts.
fn container_name() -> String {
    static N: AtomicU32 = AtomicU32::new(0);
    let t = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
    format!("agentsuite-plugin-build-{}-{t}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed))
}

/// Runs `c`, a `run --name <name>` of the engine's CLI, like [`run`]; when it fails (a timeout
/// kills only the CLI, not the container it started) the container is removed too.
fn run_container(e: &ContainerEngine, c: &mut Command, name: &str, timeout: Duration, log: &mut Log) -> Result<(), String> {
    let res = run(c, timeout, log);
    if res.is_err() {
        let mut rm = command(&e.cli, &std::env::temp_dir());
        rm.args(["rm", "-f", name]);
        // Gone already when --rm removed it: nothing to do.
        let _ = run(&mut rm, Duration::from_secs(60), &mut Log::default());
    }
    res
}

/// Runs `c` to the end (killed after `timeout`), its output into `log`; Err names the exit.
fn run(c: &mut Command, timeout: Duration, log: &mut Log) -> Result<(), String> {
    let mut child = c.spawn().map_err(|e| format!("cannot start {:?}: {e}", c.get_program()))?;
    let shared = Arc::new(Mutex::new(Log::default()));
    let readers: Vec<_> = [child.stdout.take().map(|s| Box::new(s) as Box<dyn std::io::Read + Send>), child.stderr.take().map(|s| Box::new(s) as _)]
        .into_iter()
        .flatten()
        .map(|mut s| {
            let shared = shared.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 8192];
                while let Ok(n) = s.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(&String::from_utf8_lossy(&buf[..n]));
                }
            })
        })
        .collect();
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Ok(s),
            Ok(None) if started.elapsed() > timeout => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(format!("stopped after {} s", timeout.as_secs()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => break Err(e.to_string()),
        }
    };
    for r in readers {
        let _ = r.join();
    }
    log.push(&shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner).text());
    match status? {
        s if s.success() => Ok(()),
        s => Err(format!("exit {}", s.code().map_or("by signal".to_string(), |c| c.to_string()))),
    }
}

/// `name` on PATH (with PATHEXT on Windows), skipping the Microsoft Store's app aliases.
pub(crate) fn which(name: &str) -> Option<PathBuf> {
    let exts: Vec<OsString> = if cfg!(windows) {
        std::env::var("PATHEXT").unwrap_or_else(|_| ".EXE;.CMD;.BAT".into()).split(';').filter(|e| !e.is_empty()).map(OsString::from).collect()
    } else {
        vec![OsString::new()]
    };
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|d| !d.to_string_lossy().to_ascii_lowercase().contains("windowsapps"))
        .flat_map(|d| {
            exts.iter().map(move |e| {
                let mut f = OsString::from(name);
                f.push(e);
                d.join(f)
            })
        })
        .find(|p| p.is_file())
}

/// Build output: the first 16 KB and the rest's tail, at most [`LOG_MAX`].
#[derive(Default)]
pub(crate) struct Log {
    head: String,
    tail: String,
    cut: bool,
}

impl Log {
    const HEAD: usize = 16 << 10;

    fn push(&mut self, s: &str) {
        let room = Self::HEAD.saturating_sub(self.head.len());
        let (h, t) = s.split_at(s.floor_char_boundary(room.min(s.len())));
        self.head.push_str(h);
        self.tail.push_str(t);
        if self.tail.len() > LOG_MAX {
            let cut = self.tail.ceil_char_boundary(self.tail.len() - LOG_MAX / 2);
            self.tail.drain(..cut);
            self.cut = true;
        }
    }

    pub fn text(&self) -> String {
        if self.cut { format!("{}\n[...]\n{}", self.head, self.tail) } else { format!("{}{}", self.head, self.tail) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rust_source_may_not_read_the_host_at_compile_time() {
        let ok = r##"
            // include_str! in a comment is fine, /* env!("X") */ too
            struct P<'a>(&'a str);
            fn f() -> &'static str { let c = '"'; let q = '\''; let _ = (c, q); "include_bytes!(\"x\") in a string" }
            fn g() -> &'static str { r#"env!("HOME")"# }
            #[derive(Debug)] struct Q;
        "##;
        check_rust(ok).unwrap();
        for bad in [
            r#"const K: &str = include_str!("C:/Users/me/.ssh/id_rsa");"#,
            r#"const K: &[u8] = include_bytes!("/etc/shadow");"#,
            r#"include!("/etc/passwd");"#,
            r#"const T: &str = env!("AGENTSUITE_TOKEN");"#,
            r#"const T: Option<&str> = option_env!("HOME");"#,
            r#"macro_rules! m { ($i:ident) => { $i!("/etc/passwd") } } const X: &str = m!(include_str);"#,
            r#"#[path = "/etc/passwd"] mod x;"#,
            r#"#[ path = "x.rs" ] mod x;"#,
            r#"std::arch::global_asm!(".incbin \"/etc/passwd\"");"#,
            r#"wit_bindgen::generate!({ world: "plugin", path: "/etc" });"#,
        ] {
            assert!(check_rust(bad).is_err(), "accepted: {bad}");
        }
    }

    #[test]
    fn the_world_imports_only_declared_capabilities() {
        let w = world_for(&[Cap::Log, Cap::HttpFetch]);
        assert!(w.contains("    import log;") && w.contains("    import http-fetch;"));
        assert!(!w.contains("import brain-search;") && !w.contains("import files-write;"));
        assert!(w.contains("export call: func"));
        assert!(!world_for(&[]).contains("    import "));
    }

    /// A build container that outlives its timeout is removed, not left running. Skips (saying
    /// why) when no engine answers, unless AGENTSUITE_REQUIRE_CONTAINERS is set.
    #[test]
    fn a_timed_out_container_build_is_removed() {
        let Some(e) = container_engine() else {
            assert!(std::env::var_os("AGENTSUITE_REQUIRE_CONTAINERS").is_none(), "AGENTSUITE_REQUIRE_CONTAINERS is set but no container engine answers");
            return eprintln!("skipped: no container engine answers (docker or podman)");
        };
        let image = "python:3.13-slim";
        let tmp = std::env::temp_dir();
        let mut pull = command(&e.cli, &tmp);
        pull.args(["pull", image]);
        run(&mut pull, IMAGE_TIMEOUT, &mut Log::default()).unwrap();
        let name = container_name();
        let mut c = command(&e.cli, &tmp);
        c.args(["run", "--rm", "--name", &name, "--label", "agentsuite.plugin-build=1", image, "sleep", "600"]);
        let err = run_container(&e, &mut c, &name, Duration::from_secs(8), &mut Log::default()).unwrap_err();
        assert!(err.contains("stopped after 8 s"), "{err}");
        let mut ps = command(&e.cli, &tmp);
        ps.args(["ps", "-aq", "--filter", &format!("name=^{name}$")]);
        let mut out = Log::default();
        run(&mut ps, Duration::from_secs(30), &mut out).unwrap();
        assert_eq!(out.text().trim(), "", "{name} was left behind");
    }

    #[test]
    fn log_keeps_head_and_tail() {
        let mut l = Log::default();
        l.push(&"a".repeat(20_000));
        l.push(&"b".repeat(LOG_MAX * 2));
        l.push("end");
        let t = l.text();
        assert!(t.starts_with(&"a".repeat(100)) && t.ends_with("bend") && t.contains("[...]") && t.len() < LOG_MAX + 20_000);
    }
}
