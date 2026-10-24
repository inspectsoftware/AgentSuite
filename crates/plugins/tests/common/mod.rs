//! Helpers for the plugin tests: a temp brain with the plugin host, building with the
//! project-local toolchains in `<repo>/.tools` (or PATH); tests skip, saying why, when the
//! toolchain for their language is missing.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use agentsuite_brain::{Brain, Ctx, Reply, ScopeChange};
use agentsuite_plugins::{Config, Plugins};
use serde_json::{Value, json};

pub fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().and_then(Path::parent).unwrap().to_path_buf()
}

pub fn toolchains() -> PathBuf {
    repo().join(".tools")
}

fn on_path(name: &str) -> bool {
    let exts = if cfg!(windows) { vec![".exe", ".cmd"] } else { vec![""] };
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| exts.iter().any(|e| d.join(format!("{name}{e}")).is_file())))
}

/// `None` when `lang` can be built here, else why not (the test prints it and returns).
pub fn missing(lang: &str) -> Option<String> {
    let tc = toolchains();
    let ok = match lang {
        "rust" => {
            on_path("cargo")
                && std::process::Command::new("rustc")
                    .args(["--print", "target-libdir", "--target", "wasm32-wasip2"])
                    .output()
                    .is_ok_and(|o| o.status.success() && Path::new(String::from_utf8_lossy(&o.stdout).trim()).is_dir())
        }
        "python" => tc.join("python/componentize_py").is_dir() || on_path("componentize-py"),
        _ => tc.join("node/node_modules/@bytecodealliance/jco/dist/jco.js").is_file() || on_path("jco"),
    };
    (!ok).then(|| {
        format!(
            "skipped: no {lang} plugin toolchain (rust: rustup target add wasm32-wasip2; python: pip install --target .tools/python componentize-py; js: npm install --prefix .tools/node @bytecodealliance/jco @bytecodealliance/componentize-js)"
        )
    })
}

/// A brain in a temp home with the plugin host (local builds), and one agent in a session on
/// project `demo` holding plugins:create and files:demo.
pub struct T {
    pub brain: Brain,
    pub plugins: Arc<Plugins>,
    pub ctx: Ctx,
    /// Last, so it is deleted after the brain closes its files.
    pub home: tempfile::TempDir,
}

pub fn setup() -> T {
    let home = tempfile::tempdir().unwrap();
    let cfg = agentsuite_brain::Config { embedding_model: "hash".into(), writes_per_minute: 1000, ..Default::default() };
    let brain = Brain::open(home.path(), cfg).unwrap();
    let plugins = Plugins::start(&brain, home.path(), &Config { build: "local".into(), toolchains: toolchains().to_string_lossy().into_owned() }).unwrap();
    let mut ctx = Ctx::new(Some("plugin-tests/1".into()));
    brain.call(&mut ctx, "session_start", json!({"agent_name": "tester", "model": "test", "project": "demo"})).unwrap();
    brain.human_set_scopes("tester", ScopeChange { grant: Some(vec!["plugins:create".into(), "files:demo".into()]), revoke: None }).unwrap();
    T { brain, plugins, ctx, home }
}

impl T {
    pub fn call(&mut self, tool: &str, args: Value) -> agentsuite_brain::Result<Reply> {
        self.brain.call(&mut self.ctx, tool, args)
    }

    pub fn json(&mut self, tool: &str, args: Value) -> Value {
        match self.call(tool, args).unwrap_or_else(|e| panic!("{tool}: {e}")) {
            Reply::Json(v) => v,
            Reply::Text(t) => panic!("{tool} answered text: {t}"),
        }
    }

    /// plugins_create, then waits (polling plugins_list) until the build is done; returns the
    /// plugin's row, or the error text of a failed build.
    pub fn create(&mut self, name: &str, language: &str, source: &str, manifest: Value) -> Result<Value, String> {
        let args = json!({"name": name, "language": language, "source": source, "manifest": manifest});
        let first = match self.call("plugins_create", args) {
            Ok(Reply::Json(v)) => v,
            Ok(Reply::Text(t)) => panic!("text: {t}"),
            Err(e) => return Err(e.to_string()),
        };
        let deadline = Instant::now() + Duration::from_secs(600);
        let mut v = first;
        while v["state"] == "building" {
            assert!(Instant::now() < deadline, "the build of {name} did not finish");
            let asked = Instant::now();
            let row = self.json("plugins_list", json!({"name": name, "wait_secs": 20}))["plugins"][0].clone();
            let row_v = row.get("latest").unwrap_or(&row);
            assert!(row_v["state"] != "building" || asked.elapsed() >= Duration::from_secs(19), "wait_secs 20 answered building after {:?}", asked.elapsed());
            v = row.get("latest").cloned().unwrap_or(row);
            if v["state"] == "failed" {
                return Err(v["errors"].to_string());
            }
        }
        Ok(v)
    }

    /// Creates a plugin from raw source and approves it as the human; returns its tool name.
    pub fn install(&mut self, name: &str, language: &str, source: &str, manifest: Value) -> String {
        let v = self.create(name, language, source, manifest).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(v["state"], "pending", "{name}: {v}");
        let d = self.brain.human_decide_approval(v["approval"].as_str().unwrap(), true, None).unwrap();
        assert_eq!(d["plugin"]["state"], "active", "{name}: {d}");
        agentsuite_plugins::tool_name(name)
    }

    /// Creates the example in `plugins/examples/<dir>` and approves it as the human.
    pub fn install_example(&mut self, dir: &str) -> Value {
        let base = repo().join("plugins/examples").join(dir);
        let meta: Value = serde_json::from_str(&std::fs::read_to_string(base.join("plugin.json")).unwrap()).unwrap();
        let source = std::fs::read_to_string(base.join(meta["source"].as_str().unwrap())).unwrap();
        let name = meta["name"].as_str().unwrap();
        let v = self.create(name, meta["language"].as_str().unwrap(), &source, meta["manifest"].clone()).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(v["state"], "pending", "{v}");
        let decided = self.brain.human_decide_approval(v["approval"].as_str().unwrap(), true, None).unwrap();
        assert_eq!(decided["plugin"]["state"], "active", "{decided}");
        meta
    }

    /// Calls a plugin tool; Ok is the reply with the untrusted wrapper taken off.
    pub fn plugin(&mut self, tool: &str, args: Value) -> Result<String, String> {
        match self.call(tool, args) {
            Ok(Reply::Text(t)) => Ok(unwrap(&t)),
            Ok(Reply::Json(v)) => panic!("{tool} answered JSON: {v}"),
            Err(e) => Err(e.to_string()),
        }
    }
}

/// The text inside an untrusted wrapper.
pub fn unwrap(t: &str) -> String {
    let inner = t.strip_prefix(agentsuite_core::untrusted::OPEN).and_then(|t| t.strip_suffix(agentsuite_core::untrusted::CLOSE));
    let inner = inner.unwrap_or_else(|| panic!("not wrapped as untrusted: {t}"));
    inner.trim_matches('\n').to_string()
}

/// Wraps a `call()` body in a plugin that declares `caps`.
pub fn plugin(name: &str, caps: &[&str], body: &str) -> String {
    let caps_vec = caps.iter().map(|c| format!("{c:?}.into()")).collect::<Vec<_>>().join(", ");
    format!(
        r##"struct P;
impl Guest for P {{
    fn describe() -> ToolSpec {{
        ToolSpec {{
            name: "{name}".into(),
            description: "Test plugin. Example: plugin_{under}({{}})".into(),
            input_schema: r#"{{"type":"object"}}"#.into(),
            capabilities: vec![{caps_vec}],
        }}
    }}
    fn call(_input: String) -> Result<String, String> {{
        {body}
    }}
}}
export!(P);
"##,
        under = name.replace('-', "_"),
    )
}
