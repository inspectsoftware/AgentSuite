//! `plugins_create`, `plugins_list` and the `plugin_<name>` tools. The brain parses the
//! arguments, checks the session, scope and write limit and records each call like any tool;
//! building, approving, loading and running plugins is the [`PluginHost`]'s
//! (`agentsuite-plugins`), which the daemon registers with [`Brain::set_plugin_host`]. Without
//! one (in-process tests) the tools say so.

use std::sync::Arc;

use agentsuite_core::{Error, ErrorCode, ItemId, Result};
use agentsuite_perms::approvals::{self, Filed};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::docs::{self, ToolDoc};
use crate::util::{self, Who};
use crate::{Brain, Ctx, Reply, access};

pub(crate) const CREATE_EXAMPLE: &str = r#"plugins_create({"name":"word-count","language":"python","source":"import json\nimport wit_world\n...","manifest":{"capabilities":[]}})"#;
pub(crate) const LIST_EXAMPLE: &str = r#"plugins_list({"name":"word-count"})"#;

/// `plugins_create`'s arguments.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PluginCreate {
    /// 2-40 lowercase letters, digits and dashes, starting with a letter; the tool is plugin_<name> with _ for -.
    pub name: String,
    /// rust, python or js.
    pub language: Language,
    /// The whole program, one file: src/lib.rs (rust), app.py (python) or plugin.js (js); max 64 KB.
    pub source: String,
    /// What it may use: {"capabilities":["log","http-fetch"],"http_allow":["example.com"]}.
    pub manifest: Manifest,
}

/// A plugin's source language.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    Rust,
    Python,
    Js,
}

impl Language {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::Python => "python",
            Self::Js => "js",
        }
    }
}

/// What a plugin asks the human for.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// Host imports it uses: brain-search, brain-remember, files-read, files-write, http-fetch, log. [] for none.
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// Domains http-fetch may reach: "example.com" or "*.example.com" (its subdomains). Required with http-fetch.
    #[serde(default)]
    pub http_allow: Vec<String>,
}

/// `plugins_list`'s arguments.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PluginList {
    /// One plugin, with its errors and build log tail; default: every plugin.
    pub name: Option<String>,
    /// With name: waits up to this many seconds (0-20, default 0) while its newest version builds.
    #[schemars(range(min = 0, max = 20))]
    pub wait_secs: Option<u32>,
}

/// Who asked for a plugin: what its build, finished in the background, files the approval as.
#[derive(Debug, Clone, PartialEq)]
pub struct Caller {
    pub agent: String,
    pub session: Option<i64>,
    pub project: Option<i64>,
}

impl Ctx {
    /// The agent, session and project this context acts as, for work that outlives the call.
    pub fn caller(&self) -> Caller {
        Caller { agent: self.agent_id.clone().unwrap_or_default(), session: self.session_id, project: self.project_id }
    }
}

/// What runs plugins (`agentsuite-plugins`). Every method is called inside `Brain::call` after
/// its checks (session, scope, write limit), except [`PluginHost::decided`], which the human's
/// approval decision calls, and [`PluginHost::tools`], which tool lists call.
pub trait PluginHost: Send + Sync + 'static {
    /// `plugins_create`: build, validate, file the approval; the reply is the plugin's state.
    fn create(&self, brain: &Brain, ctx: &mut Ctx, req: PluginCreate) -> Result<Value>;
    /// `plugins_list`.
    fn list(&self, brain: &Brain, req: PluginList) -> Result<Value>;
    /// The active plugins' tools (`plugin_<name>`), for tools/list and `suite_help`.
    fn tools(&self) -> Vec<ToolDoc>;
    /// Runs plugin tool `tool` (`plugin_word_count`) for `ctx`'s agent; `None` when no active
    /// plugin has that tool. The text is the reply as the agent reads it.
    fn call(&self, brain: &Brain, ctx: &mut Ctx, tool: &str, args: Value) -> Option<Result<String>>;
    /// The human approved or denied plugin approval `approval` (`{id, subject, agent, ...}` as
    /// [`Brain::human_decide_approval`] answers); what it returns joins that answer as `plugin`.
    fn decided(&self, brain: &Brain, approval: &Value, approved: bool) -> Option<Value>;
}

/// Whether `tool` names a plugin's tool (`plugin_<name>`; `plugins_*` are the brain's).
pub(crate) fn is_plugin_tool(tool: &str) -> bool {
    tool.starts_with("plugin_")
}

impl Brain {
    /// Registers what runs plugins; once per brain (a second host is refused).
    pub fn set_plugin_host(&self, host: Arc<dyn PluginHost>) -> Result<()> {
        self.0.plugins.set(host).map_err(|_| Error::internal("a plugin host is already registered"))
    }

    pub(crate) fn plugin_host(&self) -> Result<&Arc<dyn PluginHost>> {
        self.0.plugins.get().ok_or_else(|| {
            Error::internal("plugins are not available here: the daemon (agentsuited) runs them").fix("call this tool on a running agentsuited")
        })
    }

    /// The active plugins' tools, to list after [`crate::mcp_tools`].
    pub fn plugin_tools(&self) -> Vec<ToolDoc> {
        self.0.plugins.get().map(|h| h.tools()).unwrap_or_default()
    }

    /// Like [`Brain::call`], without the nudge or the human's-question hint: for host functions
    /// that call a tool on an agent's behalf (a plugin's imports), whose replies the agent never
    /// reads. Scopes, write limit, provenance, audit, timeline and live events all apply.
    pub fn call_inner(&self, ctx: &mut Ctx, tool: &str, args: Value) -> Result<Reply> {
        let tool = tool.replace('.', "_");
        let audit_args = crate::audit::redact(&args);
        self.traced(ctx, &tool, audit_args, false, |b, ctx| b.run(ctx, &tool, args))
    }

    /// Files a `plugin` approval as `by` (a build that finished after its call returned):
    /// `subject` is `<name> v<version>`, `details` what the human reviews (source, manifest,
    /// capabilities). Returns the approval id; refuses with a teaching error when the human denied
    /// the same request in the last 24 h or the agent has too many waiting.
    pub fn file_plugin_approval(&self, by: &Caller, subject: &str, reason: &str, details: &Value) -> Result<i64> {
        let ctx = Ctx { agent_id: Some(by.agent.clone()), session_id: by.session, project_id: by.project, ..Ctx::default() };
        match self.request_approval(&ctx, approvals::PLUGIN, subject, reason, Some(details))? {
            Filed::Denied(id) => Err(Error::new(ErrorCode::Forbidden, format!("the human denied plugin {subject} (a{id}) in the last 24 h"))
                .fix("change the plugin before asking again, or ask the human what they want instead")),
            f => Ok(f.id()),
        }
    }

    /// Withdraws pending plugin approval `a<id>` that a newer version made moot, so the human's
    /// queue drops it: `expired` with `note`, recorded as `approval.decided` by `agentsuite`.
    /// False when it was no longer pending (the human decided it meanwhile).
    pub fn withdraw_plugin_approval(&self, id: i64, note: &str) -> Result<bool> {
        let who = Who { agent: "agentsuite".into(), session: None };
        self.write(|tx| {
            if !approvals::withdraw(tx, id, &who.agent, note)? {
                return Ok(false);
            }
            let data = serde_json::json!({"status": "expired", "note": note});
            util::event(tx, &who, "approval.decided", Some(ItemId::Approval(id)), None, &format!("withdrew a{id}: {note}"), Some(&data))?;
            Ok(true)
        })
    }

    /// `(status, note)` of approval `a<id>`: pending, approved, denied or expired.
    pub fn approval_status(&self, id: i64) -> Result<Option<(String, Option<String>)>> {
        let a = self.0.store.read(|c| approvals::get(c, id))?;
        Ok(a.map(|a| (a["status"].as_str().unwrap_or_default().to_string(), a["note"].as_str().map(String::from))))
    }

    /// Every plugin's `plugins_list` row, for the app's Plugins view: `{"plugins":[...]}`.
    pub fn plugins(&self) -> Result<Value> {
        self.plugin_host()?.clone().list(self, PluginList::default())
    }

    /// One plugin for the app: its detailed `plugins_list` row (errors, build log tail) plus
    /// `review`, what the approval of that version shows the human (`source`, `manifest`,
    /// `capabilities`, `http_allow`, `description`, `input_schema`, `sha256`, `built_with`, and
    /// the approval's `approval`, `status`, `decided_by`, `decided_at`); `latest` gets its own
    /// when a newer version waits. `review` is null for a version that never reached the human
    /// (a failed build). Source and description are the plugin author's text: untrusted.
    pub fn plugin(&self, name: &str) -> Result<Value> {
        let host = self.plugin_host()?.clone();
        let mut row = host.list(self, PluginList { name: Some(name.trim().to_string()), wait_secs: None })?["plugins"][0].take();
        let review = |v: &Value| -> Result<Value> {
            let Some(id) = v["approval"].as_str().and_then(|a| a.strip_prefix('a')).and_then(|n| n.parse::<i64>().ok()) else { return Ok(Value::Null) };
            Ok(match self.0.store.read(|c| approvals::get(c, id))? {
                Some(a) => {
                    let mut d = if a["details"].is_object() { a["details"].clone() } else { serde_json::json!({}) };
                    for k in ["status", "decided_by", "decided_at", "created_at"] {
                        d[k] = a[k].clone();
                    }
                    d["approval"] = a["id"].clone();
                    d
                }
                None => Value::Null,
            })
        };
        row["review"] = review(&row)?;
        if row["latest"].is_object() {
            row["latest"]["review"] = review(&row["latest"])?;
        }
        Ok(row)
    }

    /// Records `plugin.loaded` (sent live like every event; MCP sessions then send
    /// `notifications/tools/list_changed`) as `agent`: the human whose approval loaded it, or
    /// `agentsuite` when the daemon reloads one.
    pub fn record_plugin_loaded(&self, agent: &str, approval: Option<i64>, summary: &str, data: &Value) -> Result<()> {
        let who = Who { agent: agent.to_string(), session: None };
        self.write(|tx| util::event(tx, &who, "plugin.loaded", approval.map(ItemId::Approval), None, summary, Some(data)).map(drop))
    }
}

/// `plugins_create`.
pub(crate) fn create(b: &Brain, ctx: &mut Ctx, r: PluginCreate) -> Result<(Reply, String)> {
    let summary = format!("plugins_create {} ({})", r.name, r.language.as_str());
    let host = b.plugin_host()?.clone();
    Ok((Reply::Json(host.create(b, ctx, r)?), summary))
}

/// Longest `plugins_list` `wait_secs`.
const WAIT_MAX: u32 = 20;

/// `plugins_list`.
pub(crate) fn list(b: &Brain, r: PluginList) -> Result<(Reply, String)> {
    if let Some(w) = r.wait_secs.filter(|&w| w > WAIT_MAX || (w > 0 && r.name.is_none())) {
        let fix = format!(r#"plugins_list({{"name":"{}","wait_secs":{WAIT_MAX}}})"#, r.name.as_deref().unwrap_or("word-count"));
        let why = if w > WAIT_MAX { format!("wait_secs {w} is over {WAIT_MAX}: call again while it says building") } else { "wait_secs waits for one plugin's build: pass its name too".into() };
        return Err(Error::invalid(why).fix(fix));
    }
    let host = b.plugin_host()?.clone();
    Ok((Reply::Json(host.list(b, r)?), "plugins_list".into()))
}

/// A `plugin_<name>` call: the agent's session, `brain:read` and its write limit (a call may
/// write, fetch and burn CPU), then the plugin.
pub(crate) fn call(b: &Brain, ctx: &mut Ctx, tool: &str, args: Value) -> Result<(Reply, String)> {
    access::check_agent(ctx, ctx.agent_id.as_deref())?;
    b.require_session(ctx)?;
    b.require_scope(ctx, tool, "brain:read")?;
    b.rate_limit(ctx.agent_id.as_deref().unwrap_or_default())?;
    let host = b.plugin_host()?.clone();
    match host.call(b, ctx, tool, args) {
        Some(res) => res.map(|text| (Reply::Text(text), format!("{tool} ok"))),
        None => Err(Error::not_found(format!("no active plugin has the tool '{tool}'"))
            .fix(r#"plugins_list({}) shows every plugin and its state (a pending one waits for the human's approval)"#)),
    }
}

/// `suite_help`, which also knows the active plugins' tools.
pub(crate) fn help(b: &Brain, r: docs::Help) -> Result<(Reply, String)> {
    let name = r.tool.as_deref().map(|t| t.trim().replace(['.', '-'], "_")).filter(|t| is_plugin_tool(t));
    if let Some(t) = name.and_then(|n| b.plugin_tools().into_iter().find(|t| t.name == n)) {
        return Ok((Reply::Text(format!("# {} ({})\n{}", t.name, t.title, t.help)), "suite_help".into()));
    }
    docs::help(r).map(|t| (Reply::Text(t), String::from("suite_help")))
}

pub(crate) const HELP_CREATE: &str = r##"Writes a new tool for every agent of this brain: a WebAssembly component built from one source file, run sandboxed (256 MB, ~10 s CPU, 30 s wall per call; no files, network or environment beyond the capabilities below). Needs scope plugins:create. The build runs here; the reply comes within 20 s with `state`: `pending` (approval `a7` waits for the human, who sees the source, manifest and capabilities), `failed` (`errors` and the build log's tail say why: fix and call again) or `building` (call plugins_create again with the same arguments to wait up to 20 s more, or `plugins_list({"name":...,"wait_secs":20})`; `plugins_list({"name":...})` answers at once). A different source while a version builds is refused (conflict): wait for that build, then send it. Once the human approves, `plugin_<name>` (dashes become `_`) appears in every client's tool list without a restart. Calling plugins_create again with the same name builds the next version; the old one stays active until the new one is approved.

## Parameters
- `name` (required): 2-40 chars, lowercase letters, digits and dashes, starting with a letter.
- `language` (required): `rust` (src/lib.rs; crates: wit-bindgen, serde, serde_json), `python` (app.py; the standard library), `js` (plugin.js; one ES module, no imports but the host's).
- `source` (required, ≤ 64 KB): the whole file. Rust may not use include!, include_str!, include_bytes!, env!, option_env! or #[path].
- `manifest` (required): `capabilities` (the host imports it uses; [] for none) and `http_allow` (domains for http-fetch).

## The interface (wit/agentsuite-plugin.wit, package agentsuite:plugin@0.1.0)
Exports: `describe() -> tool-spec {name, description, input-schema, capabilities}` and `call(input: string) -> result<string, string>`. `name` must equal the plugin's name; `description` ≤ 400 chars ending with an example (`Example: plugin_word_count({"text":"a b"})`); `input-schema` a JSON Schema object (the call's arguments are checked against it); `capabilities` the manifest's. `call` gets the arguments as JSON and returns JSON (or text); its error is a message for the agent.
Capabilities (imports): `brain-search.search(query, limit) -> result<string,string>` (brain_search's JSON, as the calling agent) · `brain-remember.remember(title, text, tags) -> result<string,string>` (memory id; saved untrusted, tagged plugin-<name>) · `files-read.list-files(dir) -> result<list<string>,string>`, `files-read.read(path) -> result<list<u8>,string>` (the calling agent's project workspace, its files:<project> scope) · `files-write.write(path, data) -> result<_,string>`, `files-write.read(path)` (the plugin's own folder only) · `http-fetch.fetch(url) -> result<response{status, content-type, body}, string>` (HTTPS GET of http_allow hosts; never this computer or a private network) · `log.log(message)` (plugin.log; the last lines come back when a call fails).

## Rust (src/lib.rs)
The build puts `wit_bindgen::generate!({ world: "plugin", path: "wit" });` before your source: leave it out and use `Guest`, `ToolSpec` and `export!` as below.
```rust
struct P;
impl Guest for P {
    fn describe() -> ToolSpec {
        ToolSpec { name: "word-count".into(), description: "Counts words. Example: plugin_word_count({\"text\":\"a b\"})".into(),
            input_schema: r#"{"type":"object","properties":{"text":{"type":"string"}},"required":["text"]}"#.into(), capabilities: vec![] }
    }
    fn call(input: String) -> Result<String, String> {
        let v: serde_json::Value = serde_json::from_str(&input).map_err(|e| e.to_string())?;
        Ok(serde_json::json!({"words": v["text"].as_str().unwrap_or("").split_whitespace().count()}).to_string())
    }
}
export!(P);
```
Imports: `agentsuite::plugin::log::log("...")`, `agentsuite::plugin::http_fetch::fetch(url)`.

## Python (app.py)
```python
import json
import wit_world
from componentize_py_types import Err

class WitWorld(wit_world.WitWorld):
    def describe(self) -> wit_world.ToolSpec:
        return wit_world.ToolSpec(name="word-count", description="Counts words. Example: plugin_word_count({\"text\":\"a b\"})",
            input_schema=json.dumps({"type": "object", "properties": {"text": {"type": "string"}}}), capabilities=[])

    def call(self, input: str) -> str:
        args = json.loads(input)
        if "text" not in args:
            raise Err("text is required")
        return json.dumps({"words": len(args["text"].split())})
```
Imports: `from wit_world.imports import log, files_read` then `log.log("...")`, `files_read.list_files("")`; a host error raises `Err` (its `.value` is the message).

## JavaScript (plugin.js)
```js
import { log } from 'agentsuite:plugin/log@0.1.0';
export function describe() {
  return { name: 'word-count', description: 'Counts words. Example: plugin_word_count({"text":"a b"})',
    inputSchema: JSON.stringify({ type: 'object', properties: { text: { type: 'string' } } }), capabilities: ['log'] };
}
export function call(input) {
  const { text = '' } = JSON.parse(input);
  log(`counting ${text.length} chars`);
  return JSON.stringify({ words: text.split(/\s+/).filter(Boolean).length });
}
```
A thrown string (or Error) becomes the call's error; host errors throw too.

## Response
`{"plugin":"word-count","version":1,"state":"pending","tool":"plugin_word_count","approval":"a7","capabilities":[],"note":"..."}`; `failed` adds `errors` and `log` (the build's last lines, untrusted).

## Examples
- `plugins_create({"name":"word-count","language":"python","source":"<app.py>","manifest":{"capabilities":[]}})`
- `plugins_create({"name":"rss-digest","language":"js","source":"<plugin.js>","manifest":{"capabilities":["http-fetch","log"],"http_allow":["hnrss.org"]}})`

## Common errors
- `needs scope plugins:create`: an approval waits for the human; retry once it is granted.
- `imports agentsuite:plugin/http-fetch, which the manifest does not declare`: add it to capabilities (and http_allow).
- `describe() says name 'x'`: return the plugin's own name, and a description with an example.
- `no toolchain for python`: the daemon builds in Docker/Podman when one runs, else with componentize-py, jco or cargo + the wasm32-wasip2 target on PATH; the error names what to install.
"##;

pub(crate) const HELP_LIST: &str = r#"Every plugin of this brain, newest first, with what an agent needs to use or fix it.

## Parameters
- `name`: one plugin; adds its build log tail and the last call error.
- `wait_secs` (with `name`, 0-20, default 0): wait this long while its newest version builds; the reply comes as soon as the build ends.

## Response
`{"plugins":[{"name":"word-count","tool":"plugin_word_count","state":"active","version":2,"language":"rust","capabilities":["log"],"calls":12,"approval":"a7"}]}`. `state`: `building`, `pending` (approval `a7` waits for the human), `active` (the tool works), `disabled` (the human denied it, or it expired unanswered: `note` says which), `failed` (build, checks or load failed: `errors`). While a newer version waits or failed, `latest` shows it and `state`/`version` stay the active one's.

## Examples
- `plugins_list({})`
- `plugins_list({"name":"word-count"})`
- `plugins_list({"name":"word-count","wait_secs":20})` (after plugins_create answered `building`)
"#;
