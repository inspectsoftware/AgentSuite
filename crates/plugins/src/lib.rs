//! AgentSuite plugins: tools AIs write in Rust, Python or JavaScript, built into WebAssembly
//! components ([`builder`]: containers when Docker or Podman answers, else local toolchains),
//! checked (a component, the world's exports, imports within the declared capabilities, a sound
//! `describe()`), held `pending` until the human approves them, then loaded with no restart as
//! the tool `plugin_<name>`. Each call runs in a fresh sandbox ([`runtime`]): 256 MB, about
//! 10 s of CPU, 30 s of wall time, no ambient WASI, only the declared host imports ([`host`]).
//! Plugin output always reaches the agent wrapped as untrusted data.
//!
//! On disk, `<home>/plugins/<name>/`: `plugin.json` (versions and their state), `v<n>/` (the
//! source, `build.log`, `plugin.wasm` and the compiled `plugin.cwasm`), `data/` (what
//! `files-write` may touch) and `plugin.log`.

mod builder;
mod fetch;
mod host;
mod runtime;

use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, RwLock, Weak};
use std::time::{Duration, Instant};

use agentsuite_brain::{Brain, Caller, Ctx, Error, ErrorCode, Language, Manifest, PluginCreate, PluginHost, PluginList, Result, ToolDoc};
use agentsuite_core::{now, truncate, untrusted};
pub use builder::Mode;
pub use fetch::is_public;
pub use runtime::{FUEL, MEMORY_MAX, WALL};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::runtime::{Failure, Host, PluginPre, Runtime};

/// How long `plugins_create` waits for its build before answering `building`.
const WAIT: Duration = Duration::from_secs(20);
/// Largest source file.
const SOURCE_MAX: usize = 64 << 10;
/// Largest reply a call may return (the agent reads it).
pub const OUTPUT_MAX: usize = 64 << 10;
/// Versions kept per plugin (besides active, pending and building ones).
const VERSIONS_KEPT: usize = 5;
const PLUGIN_LOG_MAX: u64 = 1 << 20;
const CREATE_FIX: &str = r#"plugins_create({"name":"word-count","language":"python","source":"...","manifest":{"capabilities":[]}}); suite_help({"tool":"plugins_create"}) has templates"#;
const RUST_FIX: &str = r#"remove that line and call plugins_create again with the same name, language "rust", source and manifest; suite_help({"tool":"plugins_create"}) has the Rust template"#;

/// `[plugins]` in config.toml.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// `"auto"` (containers when Docker or Podman answers, else local toolchains), `"container"`
    /// or `"local"`.
    pub build: String,
    /// A folder of toolchains for local builds: `python/` (`pip install --target python
    /// componentize-py`), `node/` (`npm install --prefix node @bytecodealliance/jco
    /// @bytecodealliance/componentize-js`), `cargo/` (CARGO_HOME for Rust plugin builds); `""`:
    /// PATH only.
    pub toolchains: String,
}

impl Default for Config {
    fn default() -> Self {
        Self { build: "auto".into(), toolchains: String::new() }
    }
}

/// A host capability: one `interface` of `wit/agentsuite-plugin.wit`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Cap {
    BrainSearch,
    BrainRemember,
    FilesRead,
    FilesWrite,
    HttpFetch,
    Log,
}

impl Cap {
    pub const ALL: [Cap; 6] = [Cap::BrainSearch, Cap::BrainRemember, Cap::FilesRead, Cap::FilesWrite, Cap::HttpFetch, Cap::Log];

    /// The interface name, as manifests write it.
    pub fn name(self) -> &'static str {
        match self {
            Cap::BrainSearch => "brain-search",
            Cap::BrainRemember => "brain-remember",
            Cap::FilesRead => "files-read",
            Cap::FilesWrite => "files-write",
            Cap::HttpFetch => "http-fetch",
            Cap::Log => "log",
        }
    }

    pub fn parse(s: &str) -> Option<Cap> {
        Self::ALL.into_iter().find(|c| c.name() == s)
    }
}

/// A plugin version's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum State {
    Building,
    Pending,
    Active,
    Disabled,
    Failed,
    /// Was active; a newer version replaced it.
    Replaced,
}

/// One version, as `plugin.json` keeps it.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Version {
    version: u32,
    language: Language,
    manifest: Manifest,
    state: State,
    sha256: String,
    created_by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    session: Option<i64>,
    created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    approval: Option<i64>,
    /// What `describe()` returned (once checked).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    spec: Option<Spec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    errors: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    built_with: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Spec {
    description: String,
    input_schema: Value,
}

/// `plugin.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Record {
    name: String,
    #[serde(default)]
    calls: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_error: Option<String>,
    /// Oldest first.
    versions: Vec<Version>,
}

/// An active plugin, ready to call.
struct Loaded {
    name: String,
    version: u32,
    doc: ToolDoc,
    validator: jsonschema::Validator,
    sandbox: Arc<host::Sandbox>,
    pre: PluginPre<Host>,
}

/// The plugin host: registered with the brain by [`Plugins::start`].
pub struct Plugins {
    me: Weak<Plugins>,
    /// `<home>/plugins`.
    dir: PathBuf,
    rt: Runtime,
    builder: builder::Builder,
    fetcher: Arc<fetch::Fetcher>,
    /// Active plugins by tool name.
    active: RwLock<BTreeMap<String, Arc<Loaded>>>,
    /// Held while a `plugin.json` is read, changed and written.
    records: Mutex<()>,
    /// Notified (with `records`) when a build ends.
    built: Condvar,
}

impl Plugins {
    /// Opens `<home>/plugins`, loads the active plugins (compiled code is cached, so this is
    /// quick) and registers with `brain`. A build the daemon stopped in the middle of is marked
    /// failed; a pending plugin approved meanwhile is loaded.
    pub fn start(brain: &Brain, home: &Path, cfg: &Config) -> Result<Arc<Plugins>> {
        let mode = Mode::parse(&cfg.build).ok_or_else(|| {
            Error::invalid(format!("[plugins] build = \"{}\" is not a build mode", cfg.build)).fix("set [plugins] build to \"auto\", \"container\" or \"local\" in config.toml")
        })?;
        let dir = home.join("plugins");
        fs::create_dir_all(&dir)?;
        let rt = Runtime::new().map_err(|e| Error::internal(format!("cannot start the plugin runtime: {e}")))?;
        let fetcher = Arc::new(fetch::Fetcher::new().map_err(Error::internal)?);
        let toolchains = Some(PathBuf::from(&cfg.toolchains)).filter(|p| !p.as_os_str().is_empty());
        let builder = builder::Builder { mode, toolchains, cache: dir.join(".cache") };
        let p = Arc::new_cyclic(|me| Plugins { me: me.clone(), dir, rt, builder, fetcher, active: RwLock::default(), records: Mutex::default(), built: Condvar::new() });
        p.reload(brain);
        brain.set_plugin_host(p.clone())?;
        Ok(p)
    }

    /// Loads every active plugin and settles what a restart left behind.
    fn reload(&self, brain: &Brain) {
        let names: Vec<String> = fs::read_dir(&self.dir).into_iter().flatten().flatten().filter_map(|e| e.file_name().into_string().ok()).filter(|n| check_name(n).is_ok()).collect();
        for name in names {
            let _g = self.lock();
            let Ok(Some(mut rec)) = self.read(&name) else { continue };
            for v in rec.versions.iter_mut().filter(|v| v.state == State::Building) {
                v.state = State::Failed;
                v.errors = vec!["the daemon stopped during the build: call plugins_create again".into()];
            }
            self.refresh(brain, &mut rec, "agentsuite");
            if let Some(v) = rec.versions.iter_mut().find(|v| v.state == State::Active) {
                match self.load(&name, v) {
                    Ok(l) => drop(self.active_mut().insert(l.doc.name.to_string(), l)),
                    Err(e) => {
                        tracing::warn!("plugin {name} v{}: not loaded: {e}", v.version);
                        v.state = State::Failed;
                        v.errors = vec![format!("could not be loaded at start: {e}")];
                    }
                }
            }
            if let Err(e) = self.write(&rec) {
                tracing::warn!("plugin {name}: {e}");
            }
        }
    }

    fn lock(&self) -> MutexGuard<'_, ()> {
        self.records.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `name`'s record once version `version` is no longer building, or as it is after
    /// `timeout`.
    fn wait_built(&self, name: &str, version: u32, timeout: Duration) -> Result<Record> {
        let deadline = Instant::now() + timeout;
        let mut g = self.lock();
        loop {
            let rec = self.read(name)?.ok_or_else(|| Error::internal("plugin.json vanished"))?;
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || !rec.versions.iter().any(|v| v.version == version && v.state == State::Building) {
                return Ok(rec);
            }
            g = self.built.wait_timeout(g, left).unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    fn active_mut(&self) -> std::sync::RwLockWriteGuard<'_, BTreeMap<String, Arc<Loaded>>> {
        self.active.write().unwrap_or_else(PoisonError::into_inner)
    }

    fn read(&self, name: &str) -> Result<Option<Record>> {
        match fs::read_to_string(self.dir.join(name).join("plugin.json")) {
            Ok(t) => serde_json::from_str(&t).map(Some).map_err(|e| Error::internal(format!("plugins/{name}/plugin.json: {e}"))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    fn write(&self, rec: &Record) -> Result<()> {
        let dir = self.dir.join(&rec.name);
        fs::create_dir_all(&dir)?;
        let mut tmp = tempfile::NamedTempFile::new_in(&dir)?;
        tmp.write_all(serde_json::to_string_pretty(rec)?.as_bytes())?;
        tmp.persist(dir.join("plugin.json")).map_err(|e| Error::from(e.error))?;
        Ok(())
    }

    /// Settles pending versions the human decided while nobody was told (denied, expired, or
    /// approved before this host could load it).
    fn refresh(&self, brain: &Brain, rec: &mut Record, agent: &str) {
        let pending: Vec<(usize, i64)> =
            rec.versions.iter().enumerate().filter(|(_, v)| v.state == State::Pending).filter_map(|(i, v)| Some((i, v.approval?))).collect();
        for (i, id) in pending {
            match brain.approval_status(id) {
                Ok(Some((s, note))) if s == "denied" => {
                    rec.versions[i].state = State::Disabled;
                    rec.versions[i].note = Some(denied_note(id, note.as_deref()));
                }
                Ok(Some((s, _))) if s == "expired" => {
                    rec.versions[i].state = State::Disabled;
                    rec.versions[i].note = Some(format!("a{id} expired unanswered after 24 h: plugins_create again to ask anew"));
                }
                Ok(Some((s, _))) if s == "approved" => self.activate(brain, rec, i, id, agent),
                Ok(_) => {}
                Err(e) => tracing::warn!("plugin {}: a{id}: {e}", rec.name),
            }
        }
    }

    /// Loads version `rec.versions[i]` (approved by `a<approval>`), makes it the active one and
    /// records `plugin.loaded` as `agent`.
    fn activate(&self, brain: &Brain, rec: &mut Record, i: usize, approval: i64, agent: &str) {
        let name = rec.name.clone();
        match self.load(&name, &rec.versions[i]) {
            Ok(l) => {
                for v in rec.versions.iter_mut().filter(|v| v.state == State::Active) {
                    v.state = State::Replaced;
                }
                let v = &mut rec.versions[i];
                v.state = State::Active;
                v.note = None;
                let tool = l.doc.name.to_string();
                self.active_mut().insert(tool.clone(), l);
                let summary = format!("loaded {tool} ({name} v{})", v.version);
                let data = json!({"plugin": name, "version": v.version, "tool": tool, "capabilities": v.manifest.capabilities});
                if let Err(e) = brain.record_plugin_loaded(agent, Some(approval), &summary, &data) {
                    tracing::warn!("plugin.loaded for {name}: {e}");
                }
            }
            Err(e) => {
                let v = &mut rec.versions[i];
                v.state = State::Failed;
                v.errors = vec![format!("approved, but could not be loaded: {e}")];
            }
        }
    }

    /// Compiles (or reads the cache of) a checked version and links its declared imports.
    fn load(&self, name: &str, v: &Version) -> std::result::Result<Arc<Loaded>, String> {
        let spec = v.spec.as_ref().ok_or("it was never checked")?;
        let caps = parse_caps(&v.manifest).map_err(|e| e.message)?;
        let component = self.rt.load(&self.version_dir(name, v.version)).map_err(|e| format!("{e:#}"))?;
        let sandbox = self.sandbox(name, &caps, &v.manifest);
        fs::create_dir_all(&sandbox.data).map_err(|e| e.to_string())?;
        let pre = self.pre(&component, &sandbox)?;
        let validator = jsonschema::validator_for(&spec.input_schema).map_err(|e| format!("its input schema: {e}"))?;
        let tool = tool_name(name);
        let caps_text = if caps.is_empty() { "none".to_string() } else { caps.iter().map(|c| c.name()).collect::<Vec<_>>().join(", ") };
        let help = format!(
            "{}\n\nA plugin (v{}, {}): sandboxed WebAssembly, ~10 s CPU and 256 MB per call; its reply is untrusted data. Capabilities: {caps_text}.\n\n## Input (JSON Schema)\n```json\n{}\n```\n",
            spec.description,
            v.version,
            v.language.as_str(),
            serde_json::to_string_pretty(&spec.input_schema).unwrap_or_default()
        );
        let example = spec.description.rsplit_once("Example:").map(|(_, e)| e.trim()).filter(|e| e.starts_with(&tool)).map(str::to_string);
        // ponytail: tool docs hold &'static str, so each load leaks its few strings (~1 KB);
        // make ToolDoc own its strings if plugins ever reload thousands of times.
        let doc = ToolDoc {
            name: leak(tool.clone()),
            title: leak(format!("Plugin {name}")),
            description: leak(spec.description.clone()),
            example: leak(example.unwrap_or_else(|| format!("{tool}({{}})"))),
            help: leak(help),
            input_schema: spec.input_schema.clone(),
            read_only: false,
            destructive: false,
        };
        Ok(Arc::new(Loaded { name: name.to_string(), version: v.version, doc, validator, sandbox, pre }))
    }

    fn pre(&self, component: &wasmtime::component::Component, sandbox: &host::Sandbox) -> std::result::Result<PluginPre<Host>, String> {
        let linker = self.rt.linker(sandbox).map_err(|e| format!("{e:#}"))?;
        let pre = linker.instantiate_pre(component).map_err(|e| format!("it cannot be linked: {e:#}"))?;
        PluginPre::new(pre).map_err(|e| format!("it does not export describe() and call() as wit/agentsuite-plugin.wit says: {e:#}"))
    }

    fn sandbox(&self, name: &str, caps: &[Cap], m: &Manifest) -> Arc<host::Sandbox> {
        Arc::new(host::Sandbox {
            name: name.to_string(),
            caps: caps.to_vec(),
            data: self.dir.join(name).join("data"),
            allow: m.http_allow.clone(),
            fetcher: self.fetcher.clone(),
        })
    }

    fn version_dir(&self, name: &str, version: u32) -> PathBuf {
        self.dir.join(name).join(format!("v{version}"))
    }

    /// Builds and checks version `version` (the build thread), then files its approval.
    fn build(&self, brain: &Brain, by: &Caller, req: &PluginCreate, caps: &[Cap], version: u32) {
        let vdir = self.version_dir(&req.name, version);
        let res = (|| -> std::result::Result<(Spec, String), (String, String)> {
            fs::create_dir_all(&vdir).map_err(|e| (e.to_string(), String::new()))?;
            fs::write(vdir.join(source_file(req.language)), &req.source).map_err(|e| (e.to_string(), String::new()))?;
            let built = self.builder.build(req.language, &req.source, caps, &vdir.join("build"));
            let built = built.inspect_err(|f| drop(fs::write(vdir.join("build.log"), &f.log))).map_err(|f| (f.error, f.log))?;
            let _ = fs::write(vdir.join("build.log"), &built.log);
            fs::write(vdir.join("plugin.wasm"), &built.wasm).map_err(|e| (e.to_string(), String::new()))?;
            let spec = self.check(brain, &req.name, caps, &req.manifest, &built.wasm, &vdir).map_err(|e| (e, built.log.clone()))?;
            let _ = fs::remove_dir_all(vdir.join("build"));
            Ok((spec, built.how))
        })();
        let _g = self.lock();
        let Ok(Some(mut rec)) = self.read(&req.name) else { return };
        let Some(i) = rec.versions.iter().position(|v| v.version == version) else { return };
        let v = &mut rec.versions[i];
        match res {
            Ok((spec, how)) => {
                let tool = tool_name(&req.name);
                let details = json!({
                    "plugin": req.name, "version": version, "tool": tool, "language": req.language,
                    "capabilities": req.manifest.capabilities, "http_allow": req.manifest.http_allow, "manifest": req.manifest,
                    "description": spec.description, "input_schema": spec.input_schema, "sha256": v.sha256, "built_with": how, "source": req.source,
                });
                let reason = format!("new tool {tool}: {}", truncate(&spec.description, 300));
                match brain.file_plugin_approval(by, &subject(&req.name, version), &reason, &details) {
                    Ok(id) => {
                        v.state = State::Pending;
                        v.approval = Some(id);
                    }
                    Err(e) => {
                        v.state = State::Failed;
                        v.errors = vec![e.to_string()];
                    }
                }
                v.spec = Some(spec);
                v.built_with = Some(how);
            }
            Err((error, _log)) => {
                v.state = State::Failed;
                v.errors = vec![error];
            }
        }
        // The new version supersedes older ones still waiting, so approving a stale one (the
        // Approvals list shows the newest first) can never put older code back.
        if let (State::Pending, Some(id)) = (rec.versions[i].state, rec.versions[i].approval) {
            for o in rec.versions.iter_mut().filter(|o| o.state == State::Pending && o.version < version) {
                o.state = State::Disabled;
                o.note = Some(format!("superseded by v{version} (approval a{id}): approving a{} loads nothing", o.approval.unwrap_or_default()));
                // Out of the human's queue too; if they decide it first, `decided` keeps the note.
                if let Some(old) = o.approval
                    && let Err(e) = brain.withdraw_plugin_approval(old, &format!("{} v{} is superseded by v{version} (a{id})", req.name, o.version))
                {
                    tracing::warn!("plugin {}: withdrawing a{old}: {e}", req.name);
                }
            }
        }
        if let Err(e) = self.write(&rec) {
            tracing::warn!("plugin {}: {e}", req.name);
        }
    }

    /// The checks before a plugin goes to the human: a component, imports within `caps`, the
    /// world's exports, and a `describe()` that names it, says what it does with an example,
    /// gives an object schema and the manifest's capabilities. Writes the compiled cache.
    fn check(&self, brain: &Brain, name: &str, caps: &[Cap], m: &Manifest, wasm: &[u8], vdir: &Path) -> std::result::Result<Spec, String> {
        let component = self.rt.compile(wasm).map_err(|e| format!("not a WebAssembly component: {e:#}"))?;
        check_imports(&self.rt.engine, &component, caps)?;
        let sandbox = self.sandbox(name, caps, m);
        let pre = self.pre(&component, &sandbox)?;
        // describe() runs with no agent: imports it calls fail (no session), as they should.
        let out = self.rt.run(&pre, &sandbox, brain, &mut Ctx::default(), |s, p| p.call_describe(s));
        let spec = out.res.map_err(|f| format!("describe() failed: {}", failure_text(&f, &out.logs, &out.stdio)))?;
        let schema = check_spec(name, caps, &spec)?;
        if let Err(e) = component.serialize().and_then(|b| Ok(fs::write(vdir.join("plugin.cwasm"), b)?)) {
            tracing::warn!("{name}: compiled code not cached: {e}");
        }
        Ok(Spec { description: spec.description, input_schema: schema })
    }

    fn reply(&self, name: &str, v: &Version, log: bool) -> Value {
        let tool = tool_name(name);
        let mut r = json!({"plugin": name, "version": v.version, "state": v.state, "tool": tool, "capabilities": v.manifest.capabilities});
        if let Some(a) = v.approval {
            r["approval"] = format!("a{a}").into();
        }
        let note = match v.state {
            State::Building => format!(
                "still building (usually under a minute; a first build in a container takes several): plugins_create again with the same arguments, or plugins_list({{\"name\":\"{name}\",\"wait_secs\":{0}}}), waits up to {0} s more; plugins_list({{\"name\":\"{name}\"}}) shows its state at once",
                WAIT.as_secs()
            ),
            State::Pending => format!(
                "approval a{} waits for the human (AgentSuite app, Approvals); {tool} appears in your tool list once it is approved. plugins_list({{\"name\":\"{name}\"}}) shows its state",
                v.approval.unwrap_or_default()
            ),
            State::Active => format!("active: call {tool}"),
            _ => v.note.clone().unwrap_or_default(),
        };
        if !note.is_empty() {
            r["note"] = note.into();
        }
        if !v.errors.is_empty() {
            r["errors"] = json!(v.errors);
        }
        if log && let Some(tail) = self.log_tail(name, v.version) {
            r["log"] = tail.into();
        }
        r
    }

    /// The last lines of a version's build log, wrapped (it holds what the build printed).
    fn log_tail(&self, name: &str, version: u32) -> Option<String> {
        let text = fs::read_to_string(self.version_dir(name, version).join("build.log")).ok()?;
        let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        let tail = lines[lines.len().saturating_sub(30)..].join("\n");
        let start = tail.len().saturating_sub(3000);
        (!tail.is_empty()).then(|| untrusted::wrap(&tail[tail.ceil_char_boundary(start)..]))
    }

    /// One plugin's row for `plugins_list`.
    fn row(&self, rec: &Record, detailed: bool) -> Value {
        let latest = rec.versions.last().expect("a record has a version");
        let main = rec.versions.iter().find(|v| v.state == State::Active).unwrap_or(latest);
        let mut r = json!({
            "name": rec.name, "tool": tool_name(&rec.name), "state": main.state, "version": main.version, "language": main.language,
            "capabilities": main.manifest.capabilities, "calls": rec.calls,
        });
        if !main.manifest.http_allow.is_empty() {
            r["http_allow"] = json!(main.manifest.http_allow);
        }
        if let Some(a) = main.approval {
            r["approval"] = format!("a{a}").into();
        }
        for (k, v) in [("note", main.note.clone()), ("errors", main.errors.first().cloned())] {
            if let Some(v) = v {
                r[k] = if k == "errors" { json!(main.errors) } else { v.into() };
            }
        }
        if latest.version != main.version {
            let mut l = json!({"version": latest.version, "state": latest.state});
            if let Some(a) = latest.approval {
                l["approval"] = format!("a{a}").into();
            }
            if let Some(n) = &latest.note {
                l["note"] = n.clone().into();
            }
            if !latest.errors.is_empty() {
                l["errors"] = json!(latest.errors);
            }
            r["latest"] = l;
        }
        if detailed {
            if let Some(s) = &main.spec {
                r["description"] = untrusted::wrap(&s.description).into();
            }
            if let Some(e) = &rec.last_error {
                r["last_error"] = e.clone().into();
            }
            if let Some(t) = self.log_tail(&rec.name, latest.version) {
                r["log"] = t.into();
            }
        }
        r
    }

    /// Counts a call (and keeps its error) in `plugin.json`, and appends its log lines to
    /// `plugin.log`.
    fn finish_call(&self, name: &str, logs: &[String], err: Option<&Error>) {
        let _g = self.lock();
        if let Ok(Some(mut rec)) = self.read(name) {
            rec.calls += 1;
            rec.last_error = err.map(|e| format!("{} {}", now(), truncate(&e.message, 500)));
            if let Err(e) = self.write(&rec) {
                tracing::warn!("plugin {name}: {e}");
            }
        }
        if logs.is_empty() {
            return;
        }
        let path = self.dir.join(name).join("plugin.log");
        if fs::metadata(&path).is_ok_and(|m| m.len() > PLUGIN_LOG_MAX) {
            let _ = fs::rename(&path, path.with_extension("log.old"));
        }
        let ts = now();
        let text: String = logs.iter().map(|l| format!("{ts} {}\n", l.replace('\n', " "))).collect();
        if let Err(e) = fs::OpenOptions::new().create(true).append(true).open(&path).and_then(|mut f| f.write_all(text.as_bytes())) {
            tracing::warn!("{}: {e}", path.display());
        }
    }
}

impl PluginHost for Plugins {
    fn create(&self, brain: &Brain, ctx: &mut Ctx, req: PluginCreate) -> Result<Value> {
        check_name(&req.name)?;
        let caps = parse_caps(&req.manifest)?;
        if req.source.trim().is_empty() || req.source.len() > SOURCE_MAX {
            return Err(Error::invalid(format!("source is {} bytes; it must be 1 byte to {} KB, the whole program in one file", req.source.len(), SOURCE_MAX >> 10))
                .fix(CREATE_FIX));
        }
        if req.language == Language::Rust {
            builder::check_rust(&req.source).map_err(|e| Error::invalid(e).fix(RUST_FIX))?;
        }
        let sha = sha256(&json!([req.language, req.source, req.manifest]).to_string());
        let by = ctx.caller();
        // `again`: this exact plugin is building already; wait for that build instead.
        let (version, again) = 'version: {
            let _g = self.lock();
            let mut rec = self.read(&req.name)?.unwrap_or_else(|| Record { name: req.name.clone(), ..Record::default() });
            self.refresh(brain, &mut rec, "agentsuite");
            if let Some(v) = rec.versions.iter().find(|v| v.state == State::Building) {
                if v.sha256 == sha {
                    break 'version (v.version, true);
                }
                return Err(Error::new(ErrorCode::Conflict, format!("{} v{} is still building, so this source was not stored", req.name, v.version)).fix(format!(
                    r#"plugins_list({{"name":"{}","wait_secs":20}}) waits for v{} to end (pending or failed); then call plugins_create with this source again"#,
                    req.name, v.version
                )));
            }
            if let Some(v) = rec.versions.iter().rev().find(|v| v.sha256 == sha) {
                match v.state {
                    State::Pending | State::Active => {
                        let mut r = self.reply(&req.name, v, false);
                        r["unchanged"] = true.into();
                        return Ok(r);
                    }
                    State::Disabled if v.note.as_deref().is_some_and(|n| n.contains("denied")) => {
                        return Err(Error::new(ErrorCode::Forbidden, format!("the human denied this exact plugin ({} v{}): {}", req.name, v.version, v.note.as_deref().unwrap_or("")))
                            .fix("change what the human objected to before asking again, or ask them what they want instead"));
                    }
                    _ => {}
                }
            }
            let version = rec.versions.last().map_or(1, |v| v.version + 1);
            rec.versions.push(Version {
                version,
                language: req.language,
                manifest: req.manifest.clone(),
                state: State::Building,
                sha256: sha,
                created_by: by.agent.clone(),
                session: by.session,
                created_at: now(),
                approval: None,
                spec: None,
                errors: Vec::new(),
                note: None,
                built_with: None,
            });
            self.prune(&mut rec);
            self.write(&rec)?;
            (version, false)
        };
        if !again {
            let me = self.me.upgrade().ok_or_else(|| Error::internal("the plugin host is shutting down"))?;
            let (brain2, req2) = (brain.clone(), req.clone());
            std::thread::Builder::new()
                .name(format!("plugin-build-{}", req.name))
                .spawn(move || {
                    me.build(&brain2, &by, &req2, &caps, version);
                    // The brain first: whoever this wakes may close it (and delete its home).
                    drop(brain2);
                    let _g = me.lock();
                    me.built.notify_all();
                })
                .map_err(|e| Error::internal(format!("cannot start the build: {e}")))?;
        }
        let rec = self.wait_built(&req.name, version, WAIT)?;
        let v = rec.versions.iter().find(|v| v.version == version).ok_or_else(|| Error::internal("the version vanished"))?;
        if v.state == State::Failed {
            let mut msg = format!("plugin {} v{version} was not created: {}", req.name, v.errors.join("; "));
            if let Some(t) = self.log_tail(&req.name, version) {
                msg.push_str(&format!("\nbuild log (end):\n{t}"));
            }
            return Err(Error::invalid(msg).fix("fix the source or manifest and call plugins_create again (suite_help({\"tool\":\"plugins_create\"}) has templates)"));
        }
        let mut r = self.reply(&req.name, v, false);
        if again {
            r["unchanged"] = true.into();
        }
        Ok(r)
    }

    fn list(&self, brain: &Brain, req: PluginList) -> Result<Value> {
        let names: Vec<String> = match &req.name {
            Some(n) => {
                check_name(n)?;
                vec![n.clone()]
            }
            None => {
                let mut v: Vec<String> = fs::read_dir(&self.dir).into_iter().flatten().flatten().filter_map(|e| e.file_name().into_string().ok()).filter(|n| check_name(n).is_ok()).collect();
                v.sort();
                v
            }
        };
        if let (Some(n), Some(w)) = (&req.name, req.wait_secs.filter(|&w| w > 0)) {
            let rec = { let _g = self.lock(); self.read(n)? };
            let building = rec.and_then(|r| r.versions.last().filter(|v| v.state == State::Building).map(|v| v.version));
            if let Some(v) = building {
                self.wait_built(n, v, Duration::from_secs(u64::from(w)))?;
            }
        }
        let mut rows = Vec::new();
        for name in &names {
            let _g = self.lock();
            let Some(mut rec) = self.read(name)? else { continue };
            if rec.versions.is_empty() {
                continue;
            }
            self.refresh(brain, &mut rec, "agentsuite");
            self.write(&rec)?;
            rows.push(self.row(&rec, req.name.is_some()));
        }
        if let (Some(n), true) = (&req.name, rows.is_empty()) {
            return Err(Error::not_found(format!("no plugin named '{n}'")).fix(r#"plugins_list({}) lists every plugin"#));
        }
        Ok(json!({"plugins": rows}))
    }

    fn tools(&self) -> Vec<ToolDoc> {
        self.active.read().unwrap_or_else(PoisonError::into_inner).values().map(|l| l.doc.clone()).collect()
    }

    fn call(&self, brain: &Brain, ctx: &mut Ctx, tool: &str, args: Value) -> Option<Result<String>> {
        let p = self.active.read().unwrap_or_else(PoisonError::into_inner).get(tool).cloned()?;
        let args = if args.is_null() { json!({}) } else { args };
        if let Some(e) = p.validator.iter_errors(&args).next() {
            let at = e.instance_path().to_string();
            let at = if at.is_empty() { String::new() } else { format!(" at {at}") };
            return Some(Err(Error::invalid(format!("{tool}: {e}{at}")).fix(p.doc.example)));
        }
        let input = args.to_string();
        let out = self.rt.run(&p.pre, &p.sandbox, brain, ctx, |s, b| b.call_call(s, &input));
        let res = match out.res {
            Ok(Ok(text)) if text.len() > OUTPUT_MAX => Err(Error::new(
                ErrorCode::Internal,
                format!("{tool} returned {} KB; a plugin's reply may be at most {} KB", text.len() >> 10, OUTPUT_MAX >> 10),
            )
            .fix("ask for less (a smaller input, a limit or page), or have the plugin's author make call() return less")),
            Ok(Ok(text)) => Ok(untrusted::wrap(&text)),
            Ok(Err(msg)) => Err(Error::invalid(format!("{tool} refused: {}", untrusted::wrap(&truncate(&msg, 2000)))).fix(p.doc.example)),
            Err(f) => Err(Error::new(ErrorCode::Internal, format!("{tool} (v{}) stopped: {}", p.version, failure_text(&f, &out.logs, &out.stdio)))
                .fix(match f {
                    Failure::Cpu | Failure::Wall | Failure::Memory => "call it with a smaller input; plugins_list({\"name\":\"...\"}) shows its last errors",
                    Failure::Crash { .. } => "the plugin has a bug: its author can fix it and plugins_create a new version",
                })),
        };
        self.finish_call(&p.name, &out.logs, res.as_ref().err());
        Some(res)
    }

    fn decided(&self, brain: &Brain, a: &Value, approved: bool) -> Option<Value> {
        let id: i64 = a["id"].as_str()?.strip_prefix('a')?.parse().ok()?;
        let (name, version) = a["subject"].as_str()?.rsplit_once(" v")?;
        let version: u32 = version.parse().ok()?;
        let _g = self.lock();
        let mut rec = self.read(name).ok().flatten().unwrap_or_default();
        let Some(i) = rec.versions.iter().position(|v| v.version == version) else {
            let note = format!("v{version} is gone (only the newest {VERSIONS_KEPT} versions are kept), so nothing was loaded: the agent can plugins_create it again");
            return Some(json!({"name": name, "version": version, "state": "gone", "tool": tool_name(name), "note": note}));
        };
        if rec.versions[i].state == State::Pending {
            if approved {
                self.activate(brain, &mut rec, i, id, agentsuite_core::HUMAN);
            } else {
                rec.versions[i].state = State::Disabled;
                rec.versions[i].note = Some(denied_note(id, a["note"].as_str()));
            }
            if let Err(e) = self.write(&rec) {
                tracing::warn!("plugin {name}: {e}");
            }
        }
        let v = &rec.versions[i];
        let mut out = json!({"name": name, "version": version, "state": v.state, "tool": tool_name(name)});
        if let Some(n) = &v.note {
            out["note"] = n.clone().into();
        }
        if !v.errors.is_empty() {
            out["errors"] = json!(v.errors);
        }
        Some(out)
    }
}

impl Plugins {
    /// Keeps the newest versions and every active, pending (its approval is open) or building
    /// one; deletes the files of the rest.
    fn prune(&self, rec: &mut Record) {
        let keep_from = rec.versions.len().saturating_sub(VERSIONS_KEPT);
        let mut kept = Vec::new();
        for (i, v) in rec.versions.drain(..).enumerate() {
            if i >= keep_from || matches!(v.state, State::Active | State::Pending | State::Building) {
                kept.push(v);
            } else {
                let _ = fs::remove_dir_all(self.dir.join(&rec.name).join(format!("v{}", v.version)));
            }
        }
        rec.versions = kept;
    }
}

/// `denied a7` with the human's note.
fn denied_note(id: i64, note: Option<&str>) -> String {
    match note.filter(|n| !n.trim().is_empty()) {
        Some(n) => format!("the human denied a{id}: {n}"),
        None => format!("the human denied a{id}"),
    }
}

/// The approval subject of a version: `word-count v2`.
fn subject(name: &str, version: u32) -> String {
    format!("{name} v{version}")
}

/// `plugin_word_count` for `word-count`.
pub fn tool_name(name: &str) -> String {
    format!("plugin_{}", name.replace('-', "_"))
}

fn source_file(lang: Language) -> &'static str {
    match lang {
        Language::Rust => "lib.rs",
        Language::Python => "app.py",
        Language::Js => "plugin.js",
    }
}

fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

fn sha256(s: &str) -> String {
    Sha256::digest(s.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// Plugin names: 2-40 lowercase letters, digits and single dashes, starting with a letter.
fn check_name(name: &str) -> Result<()> {
    let b = name.as_bytes();
    let ok = (2..=40).contains(&b.len())
        && b[0].is_ascii_lowercase()
        && b.iter().all(|&c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        && !name.ends_with('-')
        && !name.contains("--");
    if ok {
        Ok(())
    } else {
        Err(Error::invalid(format!("'{name}' is not a plugin name: 2-40 lowercase letters, digits and single dashes, starting with a letter")).fix(CREATE_FIX))
    }
}

/// The manifest's capabilities, checked: known names, and `http_allow` (domains, or `*.` and a
/// domain) exactly when http-fetch is asked for.
fn parse_caps(m: &Manifest) -> Result<Vec<Cap>> {
    let all = Cap::ALL.map(Cap::name).join(", ");
    let mut caps = Vec::new();
    for c in &m.capabilities {
        let cap = Cap::parse(c).ok_or_else(|| Error::invalid(format!("unknown capability '{c}'. Capabilities: {all}")).fix(CREATE_FIX))?;
        if !caps.contains(&cap) {
            caps.push(cap);
        }
    }
    caps.sort();
    let http = caps.contains(&Cap::HttpFetch);
    if http && m.http_allow.is_empty() {
        return Err(Error::invalid("http-fetch needs manifest.http_allow: the domains it may fetch from").fix(r#""manifest":{"capabilities":["http-fetch"],"http_allow":["example.com"]}"#));
    }
    if !http && !m.http_allow.is_empty() {
        return Err(Error::invalid("manifest.http_allow is only for the http-fetch capability").fix(r#"add "http-fetch" to capabilities, or drop http_allow"#));
    }
    if m.http_allow.len() > 20 {
        return Err(Error::invalid("manifest.http_allow lists more than 20 domains").fix("list only the domains the plugin needs"));
    }
    for d in &m.http_allow {
        let host = d.strip_prefix("*.").unwrap_or(d);
        let labels: Vec<&str> = host.split('.').collect();
        let ok = host.len() <= 253
            && labels.len() >= 2
            && labels.iter().all(|l| !l.is_empty() && l.len() <= 63 && l.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'))
            && !labels.last().is_some_and(|l| l.bytes().all(|b| b.is_ascii_digit()))
            && host != "localhost"
            && !host.ends_with(".localhost");
        if !ok {
            return Err(Error::invalid(format!("'{d}' in http_allow is not a domain: lowercase names like example.com or *.example.com (no IP addresses, ports, schemes or localhost)"))
                .fix(r#""http_allow":["example.com","*.example.org"]"#));
        }
    }
    Ok(caps)
}

/// WASI interfaces the host links (inert: no preopens, sockets denied, empty env).
const WASI_LINKED: [&str; 6] = ["wasi:cli/", "wasi:clocks/", "wasi:io/", "wasi:random/", "wasi:filesystem/", "wasi:sockets/"];

/// Every import must be a declared capability or WASI the host links; the error names the
/// import and what to do.
fn check_imports(engine: &wasmtime::Engine, c: &wasmtime::component::Component, caps: &[Cap]) -> std::result::Result<(), String> {
    for (name, _) in c.component_type().imports(engine) {
        classify_import(name, caps)?;
    }
    Ok(())
}

/// Whether import `name` is allowed: a declared `agentsuite:plugin/<cap>` or an inert WASI
/// interface the host links. The error teaches what to do.
fn classify_import(name: &str, caps: &[Cap]) -> std::result::Result<(), String> {
    if let Some(rest) = name.strip_prefix("agentsuite:plugin/") {
        let iface = rest.split('@').next().unwrap_or(rest);
        match Cap::parse(iface) {
            Some(cap) if caps.contains(&cap) => Ok(()),
            Some(cap) => Err(format!(
                "the component imports {name}, which the manifest does not declare: add \"{}\" to manifest.capabilities (the human approves it), or stop using it",
                cap.name()
            )),
            None => Err(format!("the component imports {name}, which AgentSuite does not provide")),
        }
    } else if WASI_LINKED.iter().any(|p| name.starts_with(p)) {
        Ok(())
    } else {
        Err(format!(
            "the component imports {name}, which plugins cannot use (they get only inert WASI: cli, clocks, io, random); fetch pages with the http-fetch capability"
        ))
    }
}

/// `describe()`'s output, checked; returns the parsed input schema.
fn check_spec(name: &str, caps: &[Cap], s: &runtime::Spec) -> std::result::Result<Value, String> {
    let tool = tool_name(name);
    if s.name != name {
        return Err(format!("describe() says name '{}'; it must be '{name}', the name given to plugins_create", truncate(&s.name, 60)));
    }
    let n = s.description.chars().count();
    if n == 0 || n > 400 || !s.description.contains("Example") {
        return Err(format!("describe().description is {n} chars; it must be 1-400 and end with an example call, e.g. \"... Example: {tool}({{\\\"text\\\":\\\"a b\\\"}})\""));
    }
    let schema: Value = serde_json::from_str(&s.input_schema).map_err(|e| format!("describe().input-schema is not JSON: {e}"))?;
    if schema.get("type").and_then(Value::as_str) != Some("object") {
        return Err(r#"describe().input-schema must be a JSON Schema for an object: {"type":"object","properties":{...}}"#.into());
    }
    jsonschema::validator_for(&schema).map_err(|e| format!("describe().input-schema is not a valid JSON Schema: {e}"))?;
    let mut said = Vec::new();
    for c in &s.capabilities {
        said.push(Cap::parse(c).ok_or_else(|| format!("describe() lists unknown capability '{}'", truncate(c, 40)))?);
    }
    said.sort();
    said.dedup();
    if said != caps {
        let names = |v: &[Cap]| format!("[{}]", v.iter().map(|c| c.name()).collect::<Vec<_>>().join(", "));
        return Err(format!("describe() lists capabilities {} but the manifest declares {}: make them the same", names(&said), names(caps)));
    }
    Ok(schema)
}

/// Why a run stopped, for the agent: the reason, then the last log lines and output (wrapped).
/// A crash leads with what it printed (a Python traceback, a Rust panic), which says more than
/// wasm frames; the frames come only when it printed nothing.
fn failure_text(f: &Failure, logs: &[String], stdio: &str) -> String {
    let printed = stdio.trim();
    let printed = &printed[printed.ceil_char_boundary(printed.len().saturating_sub(1500))..];
    let mut t = match f {
        Failure::Cpu => "it used up its CPU budget (~10 s of fuel)".to_string(),
        Failure::Wall => format!("it ran past the {} s wall-clock limit", WALL.as_secs()),
        Failure::Memory => format!("it went over its {} MB memory limit", MEMORY_MAX >> 20),
        Failure::Crash { reason, .. } if !printed.is_empty() => {
            format!("it crashed; it printed (end), then the trap:\n{}", untrusted::wrap(&format!("{printed}\n{}", truncate(reason, 300))))
        }
        Failure::Crash { reason, frames } => format!("it crashed: {}", untrusted::wrap(&truncate(&format!("{reason}\n{frames}"), 1500))),
    };
    if !logs.is_empty() {
        let last = logs[logs.len().saturating_sub(8)..].join("\n");
        t.push_str(&format!("\nlast log lines:\n{}", untrusted::wrap(&last)));
    }
    if !printed.is_empty() && !matches!(f, Failure::Crash { .. }) {
        t.push_str(&format!("\nit printed (end):\n{}", untrusted::wrap(printed)));
    }
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_tools() {
        for ok in ["word-count", "rss-digest", "a1", "x-2-y"] {
            check_name(ok).unwrap();
        }
        for bad in ["", "a", "Word", "1abc", "a_b", "a--b", "a-", "../x", "a b", &"x".repeat(41)] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
        assert_eq!(tool_name("word-count"), "plugin_word_count");
    }

    #[test]
    fn imports_outside_the_declared_capabilities_are_rejected() {
        // Declared and linked WASI pass.
        classify_import("agentsuite:plugin/log@0.1.0", &[Cap::Log]).unwrap();
        classify_import("wasi:io/streams@0.2.0", &[]).unwrap();
        // An undeclared capability is named, with what to do.
        let e = classify_import("agentsuite:plugin/http-fetch@0.1.0", &[Cap::Log]).unwrap_err();
        assert!(e.contains("http-fetch") && e.contains("manifest.capabilities"), "{e}");
        // A host interface that is not a capability, and WASI the host does not link, are refused.
        assert!(classify_import("agentsuite:plugin/exec@0.1.0", &Cap::ALL).unwrap_err().contains("does not provide"));
        let w = classify_import("wasi:sockets/tcp@0.2.0", &[]);
        assert!(w.is_ok(), "sockets are linked but inert");
        let other = classify_import("wasi:http/outgoing-handler@0.2.0", &[]).unwrap_err();
        assert!(other.contains("http-fetch capability"), "{other}");
    }

    #[test]
    fn a_crash_leads_with_what_the_plugin_printed() {
        let f = Failure::Crash { reason: "wasm trap: wasm `unreachable` instruction executed".into(), frames: "    0: 0x1 - libc.so!abort".into() };
        let t = failure_text(&f, &[], "Traceback (most recent call last):\nValueError: could not convert string to float: 'hello'\n");
        assert!(t.find("ValueError").unwrap() < t.find("unreachable").unwrap() && !t.contains("abort"), "{t}");
        assert_eq!(t.matches("ValueError").count(), 1, "{t}");
        // Nothing printed: the frames are all there is to go on.
        let t = failure_text(&f, &[], "");
        assert!(t.contains("unreachable") && t.contains("libc.so!abort"), "{t}");
    }

    #[test]
    fn the_rust_template_passes_the_rust_check() {
        let help = agentsuite_brain::tools().into_iter().find(|t| t.name == "plugins_create").unwrap().help;
        let block = help.split("```rust\n").nth(1).and_then(|b| b.split("```").next()).expect("a ```rust block in plugins_create's help");
        builder::check_rust(block).unwrap_or_else(|e| panic!("the template fails its own check: {e}"));
        assert!(block.contains("export!(P)"), "{block}");
    }

    #[test]
    fn manifests_are_checked() {
        let m = |caps: &[&str], allow: &[&str]| Manifest { capabilities: caps.iter().map(|s| s.to_string()).collect(), http_allow: allow.iter().map(|s| s.to_string()).collect() };
        assert_eq!(parse_caps(&m(&["log", "brain-search", "log"], &[])).unwrap(), vec![Cap::BrainSearch, Cap::Log]);
        assert_eq!(parse_caps(&m(&["http-fetch"], &["hnrss.org", "*.bbc.co.uk"])).unwrap(), vec![Cap::HttpFetch]);
        for (caps, allow, why) in [
            (&["exec"][..], &[][..], "unknown capability"),
            (&["http-fetch"], &[], "needs manifest.http_allow"),
            (&["log"], &["example.com"], "only for the http-fetch"),
            (&["http-fetch"], &["127.0.0.1"], "not a domain"),
            (&["http-fetch"], &["localhost"], "not a domain"),
            (&["http-fetch"], &["https://example.com"], "not a domain"),
            (&["http-fetch"], &["example.com:8080"], "not a domain"),
            (&["http-fetch"], &["*"], "not a domain"),
        ] {
            let e = parse_caps(&m(caps, allow)).unwrap_err();
            assert!(e.message.contains(why), "{caps:?} {allow:?}: {}", e.message);
        }
    }
}
