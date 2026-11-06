//! atoma: the Atoma command line, on the public REST API `/v1` (and the owner's
//! `/api/credentials` for `keys`). Human-readable lines by default, the API's JSON with `--json`.
//! The token comes from `--token`, `ATOMA_TOKEN`, or this computer's `daemon.token`; with
//! the owner's token it keeps one session per agent name in `<home>/cli-session`.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use atoma_core::paths;
use base64::prelude::{BASE64_STANDARD, Engine};
use futures::StreamExt;
use reqwest::{Method, StatusCode};
use serde_json::{Map, Value, json};

const USAGE: &str = "usage: atoma COMMAND [ARGS] [--json] [--token T] [--url URL] [--ca FILE] [--home DIR] [--agent NAME] [--session S]

The Atoma brain from the command line (REST API /v1 of the running atomad).

  search QUERY [--kinds fact,howto] [--tags a,b] [--entity E] [--limit N]
  remember TEXT|- [--kind K] [--title T] [--tags a,b] [--importance 1-5] [--entity E]
  get ID [--links] [--history] [--version N]          any id: m42 e7 k12 l3 t9 s5 a7 i30
  forget ID --reason WHY
  tasks [list] [--project P] [--status open,blocked] [--assignee A] [--mine] [--limit N]
  tasks create TITLE [--body B] [--priority 1-5] [--project P] [--assignee A]
  tasks update ID [--title T] [--body B] [--status S] [--priority N] [--assignee A] [--if-version N]
  tasks claim ID [--minutes N] [--takeover] | release ID | done ID
  files list PROJECT [DIR] [--glob G]
  files read PROJECT PATH [--out FILE]
  files write PROJECT PATH [FILE|-] [--if-match ETAG] [--append]
  files search PROJECT QUERY [--glob G]
  events [--types task.created,memory.created] [--project P]     follow live events (Ctrl+C ends)
  env list | env create NAME [--python 3.12 | --image IMG] [--packages a,b] [--network]
  env exec NAME [--cwd DIR] [--timeout SECS] [--project P] [--] CMD... | env job ID
              the command's own --flags go after --; one quoted word runs through the shell.
              Exits with the command's exit code (1 when it failed to run or timed out)
  plugins list | plugins create NAME --language rust|python|js --source FILE --manifest FILE
  keys list | keys create NAME --scopes brain:read,... [--expires DATE] [--rate N] | keys revoke ID
  approvals [list] [--status pending] | approvals approve|deny ID [--note TEXT]
  webhooks list | webhooks create URL --events task.created,... [--project P]
  webhooks delete ID | webhooks deliveries ID
  call TOOL [JSON]                                   any tool, e.g. call brain_get '{\"id\":\"l3\"}'
  help [TOOL]

  --json      print the API's JSON instead of lines (events: one JSON object per line)
  --token T   bearer token (default: $ATOMA_TOKEN, else <home>/daemon.token)
  --url URL   daemon (default: $ATOMA_URL, else <home>/daemon.addr, else http://127.0.0.1:7878)
  --ca FILE   trust this PEM certificate, e.g. remote access's tls/cert.pem (default: $ATOMA_CA)
  --home DIR  data directory (default: $ATOMA_HOME, else %APPDATA%\\Atoma or ~/.atoma)
  --agent N   with the owner's token: the agent name sessions run as (default: cli)
  --session S use this session (Atoma-Session header) instead of the CLI's own
  --          ends the flags: what follows are words, e.g. remember -- \"--verbose is on\"

Exit codes: 0 done, 1 the daemon refused (or a job failed, timed out or was lost), 2 a usage
error; env exec and env job exit with the command's own code when it is not 0.";

/// What a misread `env exec` flag teaches: the command's own flags go after `--`.
const EXEC_FLAGS: &str = ": a command's own --flags go after --, e.g. atoma env exec py --project demo -- pip install --upgrade numpy";

/// Flags that take no value.
const SWITCHES: &[&str] = &["json", "mine", "links", "history", "append", "network", "help", "takeover"];

/// A failure: the message, and the command or request that fixes it.
#[derive(Debug)]
struct Fail {
    msg: String,
    fix: Option<String>,
    /// 2: the command line was wrong.
    usage: bool,
}

impl Fail {
    fn usage(msg: impl Into<String>) -> Self {
        Self { msg: msg.into(), fix: None, usage: true }
    }

    fn new(msg: impl Into<String>, fix: impl Into<String>) -> Self {
        Self { msg: msg.into(), fix: Some(fix.into()), usage: false }
    }
}

type Res<T> = Result<T, Fail>;

/// The command line: words, then `--flag value` / `--switch`.
struct Args {
    words: Vec<String>,
    flags: HashMap<String, String>,
}

impl Args {
    /// Words and flags, in any order, until a bare `--`: every argument after it is a word, `--x`
    /// too (`env exec py -- pip install --upgrade numpy`).
    fn parse(it: impl Iterator<Item = String>) -> Res<Self> {
        let (mut words, mut flags) = (Vec::<String>::new(), HashMap::new());
        let mut it = it.peekable();
        while let Some(a) = it.next() {
            if a == "--" {
                words.extend(it.by_ref());
                break;
            }
            let Some(name) = a.strip_prefix("--").filter(|n| !n.is_empty()) else {
                words.push(a);
                continue;
            };
            let exec = words.len() >= 2 && words[0] == "env" && words[1] == "exec";
            let (name, value) = match name.split_once('=') {
                Some((n, v)) => (n.to_string(), v.to_string()),
                None if SWITCHES.contains(&name) => (name.to_string(), "true".into()),
                None => (name.to_string(), it.next().ok_or_else(|| Fail::usage(format!("--{name} needs a value{}", if exec { EXEC_FLAGS } else { "" })))?),
            };
            flags.insert(name, value);
        }
        Ok(Self { words, flags })
    }

    fn take(&mut self, name: &str) -> Option<String> {
        self.flags.remove(name)
    }

    fn on(&mut self, name: &str) -> bool {
        self.take(name).is_some_and(|v| v != "false")
    }

    /// Word `i` (after the command words), or a usage error naming `what`.
    fn word(&self, i: usize, what: &str) -> Res<String> {
        self.words.get(i).cloned().ok_or_else(|| Fail::usage(format!("missing {what}")))
    }

    /// Fails on any flag a command did not take.
    fn done(&self) -> Res<()> {
        match self.flags.keys().next() {
            Some(k) => Err(Fail::usage(format!("--{k} does not apply to this command"))),
            None => Ok(()),
        }
    }
}

fn main() -> ExitCode {
    let args = match Args::parse(std::env::args().skip(1)) {
        Ok(a) => a,
        Err(f) => return fail(f),
    };
    if args.words.is_empty() || args.words == ["help"] || args.flags.contains_key("help") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("tokio runtime");
    match rt.block_on(run(args)) {
        Ok(code) => ExitCode::from(code),
        Err(f) => fail(f),
    }
}

fn fail(f: Fail) -> ExitCode {
    eprintln!("atoma: {}", f.msg);
    if let Some(fix) = f.fix {
        eprintln!("fix: {fix}");
    }
    if f.usage {
        eprintln!("\n{USAGE}");
        return ExitCode::from(2);
    }
    ExitCode::FAILURE
}

/// The daemon and how to talk to it.
struct Client {
    http: reqwest::Client,
    base: String,
    token: String,
    home: PathBuf,
    /// The owner's token: `/v1` needs a session, opened as `agent`.
    owner: bool,
    agent: String,
    session: Option<String>,
    /// The session came from `--session`: never replaced.
    pinned: bool,
}

/// One answer: status and body (JSON, or the text as a JSON string).
struct Resp {
    status: StatusCode,
    body: Value,
}

impl Client {
    fn new(a: &mut Args) -> Res<Self> {
        let home = a.take("home").map(PathBuf::from).unwrap_or_else(paths::home);
        let token = match a.take("token").or_else(|| std::env::var("ATOMA_TOKEN").ok().filter(|t| !t.trim().is_empty())) {
            Some(t) => t.trim().to_string(),
            None => std::fs::read_to_string(paths::token(&home)).map(|t| t.trim().to_string()).map_err(|_| {
                Fail::new(
                    format!("no token: {} is not readable and ATOMA_TOKEN is not set", paths::token(&home).display()),
                    "start atomad on this computer, or pass --token as_key_… (an API key from the Atoma app, Settings > Agents & keys)",
                )
            })?,
        };
        let base = match a.take("url").or_else(|| std::env::var("ATOMA_URL").ok().filter(|u| !u.trim().is_empty())) {
            Some(u) => u.trim().trim_end_matches('/').to_string(),
            None => match std::fs::read_to_string(paths::daemon_addr(&home)) {
                Ok(addr) if !addr.trim().is_empty() => format!("http://{}", addr.trim()),
                _ => "http://127.0.0.1:7878".into(),
            },
        };
        let owner = !(token.starts_with("as_key_") || token.starts_with("as_agt_"));
        let agent = a.take("agent").or_else(|| std::env::var("ATOMA_AGENT").ok()).unwrap_or_else(|| "cli".into());
        let session = a.take("session").or_else(|| std::env::var("ATOMA_SESSION").ok().filter(|s| !s.trim().is_empty()));
        let mut http = reqwest::Client::builder().user_agent(concat!("atoma-cli/", env!("CARGO_PKG_VERSION")));
        // Remote access with a self-signed certificate: trust that one file.
        if let Some(ca) = a.take("ca").or_else(|| std::env::var("ATOMA_CA").ok().filter(|c| !c.trim().is_empty())) {
            let fix = "pass the cert.pem of the brain's tls/ folder (the Atoma app shows it under Settings > Remote access)";
            let pem = std::fs::read(ca.trim()).map_err(|e| Fail::new(format!("cannot read --ca {ca}: {e}"), fix))?;
            let cert = reqwest::Certificate::from_pem(&pem).map_err(|e| Fail::new(format!("--ca {ca} is not a PEM certificate: {e}"), fix))?;
            http = http.add_root_certificate(cert);
        }
        let http = http.build().map_err(|e| Fail::new(format!("no HTTP client: {e}"), "reinstall Atoma"))?;
        Ok(Self { http, base, token, home, owner, agent, pinned: session.is_some(), session })
    }

    fn session_file(&self) -> PathBuf {
        self.home.join("cli-session")
    }

    /// The owner's session for `agent`: the one `cli-session` names, else a new one.
    async fn ensure_session(&mut self, fresh: bool) -> Res<()> {
        if !self.owner || (self.session.is_some() && !fresh) {
            return Ok(());
        }
        if !fresh
            && let Ok(saved) = std::fs::read_to_string(self.session_file())
            && let Some((agent, sid)) = saved.trim().split_once(' ')
            && agent == self.agent
        {
            self.session = Some(sid.to_string());
            return Ok(());
        }
        let body = json!({"agent_name": self.agent, "model": "atoma-cli", "purpose": "atoma CLI"});
        let r = self.raw(Method::POST, "/v1/sessions", &[], Some(body.to_string().into_bytes()), None).await?;
        let sid = check(r)?.body["session"].as_str().unwrap_or_default().to_string();
        // Best effort: without the file the next command opens another session.
        let _ = std::fs::write(self.session_file(), format!("{} {sid}", self.agent));
        self.session = Some(sid);
        Ok(())
    }

    async fn raw(&self, method: Method, path: &str, query: &[(String, String)], body: Option<Vec<u8>>, if_match: Option<&str>) -> Res<Resp> {
        let mut r = self.http.request(method, format!("{}{path}{}", self.base, query_string(query))).bearer_auth(&self.token);
        if let Some(s) = self.session.as_deref().filter(|_| path.starts_with("/v1/") && path != "/v1/sessions") {
            r = r.header("Atoma-Session", s);
        }
        if let Some(e) = if_match {
            r = r.header("If-Match", format!("\"{e}\""));
        }
        if let Some(b) = body {
            let ctype = if path.starts_with("/v1/files/") { "application/octet-stream" } else { "application/json" };
            r = r.header("Content-Type", ctype).body(b);
        }
        let resp = r.send().await.map_err(|e| unreachable(&self.base, &e))?;
        let status = resp.status();
        let text = resp.text().await.map_err(|e| Fail::new(format!("reading the answer failed: {e}"), "retry"))?;
        Ok(Resp { status, body: serde_json::from_str(&text).unwrap_or(Value::String(text)) })
    }

    /// A `/v1` request in the CLI's session (reopened once when the daemon forgot it).
    async fn send(&mut self, method: Method, path: &str, query: &[(String, String)], body: Option<Vec<u8>>, if_match: Option<&str>) -> Res<Value> {
        self.ensure_session(false).await?;
        let r = self.raw(method.clone(), path, query, body.clone(), if_match).await?;
        let gone = r.status.is_client_error() && r.body["detail"].as_str().is_some_and(|d| d.contains("is not open on /v1") || d.starts_with("no session"));
        if gone && self.owner && !self.pinned {
            self.ensure_session(true).await?;
            return check(self.raw(method, path, query, body, if_match).await?).map(|r| r.body);
        }
        check(r).map(|r| r.body)
    }

    async fn get(&mut self, path: &str, query: &[(String, String)]) -> Res<Value> {
        self.send(Method::GET, path, query, None, None).await
    }

    async fn json(&mut self, method: Method, path: &str, body: Value) -> Res<Value> {
        self.send(method, path, &[], Some(body.to_string().into_bytes()), None).await
    }
}

/// `r` when it succeeded, else its problem as a [`Fail`].
fn check(r: Resp) -> Res<Resp> {
    if r.status.is_success() {
        return Ok(r);
    }
    let detail = r.body["detail"].as_str().or(r.body["error"].as_str()).map(String::from).unwrap_or_else(|| format!("{} {}", r.status, r.body));
    let fix = r.body["fix"].as_str().map(String::from);
    Err(Fail { msg: detail, fix, usage: false })
}

fn source(e: &(dyn std::error::Error + 'static)) -> String {
    let mut cause = e;
    while let Some(next) = cause.source() {
        cause = next;
    }
    cause.to_string()
}

/// The daemon at `base` did not answer: a refused certificate (remote access) says how to trust
/// it; anything else, how to start it or point elsewhere.
fn unreachable(base: &str, e: &reqwest::Error) -> Fail {
    let why = source(e);
    let fix = if why.to_lowercase().contains("certificate") {
        "pass --ca with the brain's tls/cert.pem (the Atoma app shows it under Settings > Remote access), or set ATOMA_CA"
    } else {
        "start it (atomad, or the Atoma app), or pass --url"
    };
    Fail::new(format!("cannot reach atomad at {base}: {why}"), fix)
}

/// `--name` values as query parameters (`--if-version` as `if_version`).
fn query(a: &mut Args, names: &[&str]) -> Vec<(String, String)> {
    names.iter().filter_map(|n| a.take(n).map(|v| (n.replace('-', "_"), v))).collect()
}

/// `--name` values as JSON body fields: numbers for `numeric`, lists for `lists`.
fn fields(a: &mut Args, names: &[&str], numeric: &[&str], lists: &[&str]) -> Res<Map<String, Value>> {
    let mut m = Map::new();
    for n in names {
        let Some(v) = a.take(n) else { continue };
        let key = n.replace('-', "_");
        let value = if numeric.contains(n) {
            Value::from(v.parse::<i64>().map_err(|_| Fail::usage(format!("--{n} needs a whole number, not '{v}'")))?)
        } else if lists.contains(n) {
            Value::from(v.split(',').map(str::trim).filter(|s| !s.is_empty()).collect::<Vec<_>>())
        } else {
            Value::from(v)
        };
        m.insert(key, value);
    }
    Ok(m)
}

/// Percent-encodes one path segment.
fn seg(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// `?a=1&b=2`, encoded; empty for no pairs.
fn query_string(q: &[(String, String)]) -> String {
    if q.is_empty() {
        return String::new();
    }
    format!("?{}", q.iter().map(|(k, v)| format!("{}={}", seg(k), seg(v))).collect::<Vec<_>>().join("&"))
}

/// A workspace path, each segment encoded and `/` kept.
fn file_path(p: &str) -> String {
    p.replace('\\', "/").split('/').map(seg).collect::<Vec<_>>().join("/")
}

/// Text from `arg`, or stdin when it is `-`.
fn text_arg(arg: &str) -> Res<String> {
    if arg != "-" {
        return Ok(arg.to_string());
    }
    let mut s = String::new();
    std::io::stdin().read_to_string(&mut s).map_err(|e| Fail::new(format!("reading stdin failed: {e}"), "pipe UTF-8 text in"))?;
    Ok(s)
}

/// Text inside the untrusted-data delimiters `/v1` wraps file text in.
fn unwrap_untrusted(t: &str) -> &str {
    let t = t.strip_prefix(atoma_core::untrusted::OPEN).map(|t| t.strip_prefix('\n').unwrap_or(t)).unwrap_or(t);
    t.strip_suffix(atoma_core::untrusted::CLOSE).map(|t| t.strip_suffix('\n').unwrap_or(t)).unwrap_or(t)
}

/// What a command prints: the JSON with `--json`, else its lines.
fn out(json_mode: bool, v: &Value, lines: impl FnOnce(&Value) -> String) {
    if json_mode {
        println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
    } else {
        let text = lines(v);
        if !text.is_empty() {
            println!("{}", text.trim_end());
        }
    }
}

fn s(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn pretty(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => serde_json::to_string_pretty(other).unwrap_or_default(),
    }
}

/// Runs one command; the exit code is 0 unless a job says otherwise (see [`job`]).
async fn run(mut a: Args) -> Res<u8> {
    let mut code = 0;
    let json_mode = a.on("json");
    let words: Vec<String> = a.words.clone();
    let cmd: Vec<&str> = words.iter().map(String::as_str).collect();
    let mut c = Client::new(&mut a)?;
    match cmd[..] {
        ["search", ..] => {
            let q = a.word(1, "the search query")?;
            let mut query = vec![("query".to_string(), q)];
            query.extend(self::query(&mut a, &["kinds", "tags", "entity", "agent", "since", "limit", "cursor"]));
            a.done()?;
            let v = c.get("/v1/brain/search", &query).await?;
            out(json_mode, &v, |v| {
                let mut o = String::new();
                for r in v["results"].as_array().into_iter().flatten() {
                    o += &format!("{}  {}{}\n", s(&r["id"]), s(&r["title"]), r["entity"].as_str().map(|e| format!("  ({e})")).unwrap_or_default());
                    if let Some(snip) = r["snippet"].as_str().filter(|x| !x.is_empty()) {
                        o += &format!("    {}\n", snip.replace('\n', " "));
                    }
                }
                if o.is_empty() { "no results".into() } else { o }
            });
        }
        ["remember", ..] => {
            let text = text_arg(&a.word(1, "the text to remember (or - for stdin)")?)?;
            let mut body = fields(&mut a, &["kind", "title", "tags", "importance", "entity"], &["importance"], &["tags"])?;
            body.insert("text".into(), text.into());
            a.done()?;
            let v = c.json(Method::POST, "/v1/memories", Value::Object(body)).await?;
            out(json_mode, &v, |v| format!("{} {}", s(&v["action"]), s(&v["id"])));
        }
        ["get", ..] => {
            let id = a.word(1, "an id, e.g. m42")?;
            let mut body = Map::new();
            body.insert("id".into(), id.clone().into());
            for flag in ["links", "history"] {
                if a.on(flag) {
                    body.insert(flag.into(), true.into());
                }
            }
            body.extend(fields(&mut a, &["version"], &["version"], &[])?);
            a.done()?;
            let v = c.json(Method::POST, "/v1/call/brain_get", Value::Object(body)).await?;
            out(json_mode, &v, pretty);
        }
        ["forget", ..] => {
            let id = a.word(1, "an id, e.g. m42")?;
            let reason = a.take("reason").ok_or_else(|| Fail::usage("forget needs --reason: say why, so the human can review it"))?;
            a.done()?;
            let v = c.json(Method::POST, "/v1/call/brain_forget", json!({"ids": [id], "reason": reason})).await?;
            out(json_mode, &v, |v| v["results"].as_array().into_iter().flatten().map(|r| format!("{}: {}\n", s(&r["id"]), s(&r["result"]))).collect());
        }
        ["tasks"] | ["tasks", "list"] => {
            let mut q = query(&mut a, &["project", "status", "assignee", "limit", "cursor"]);
            if a.on("mine") {
                q.push(("mine".into(), "true".into()));
            }
            a.done()?;
            let v = c.get("/v1/tasks", &q).await?;
            out(json_mode, &v, |v| {
                let rows: String = v["tasks"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|t| {
                        let who = [t["assignee"].as_str().map(|x| format!("@{x}")), t["claimed_by"].as_str().map(|x| format!("claimed by {x}"))];
                        let who: Vec<String> = who.into_iter().flatten().collect();
                        let who = if who.is_empty() { String::new() } else { format!("  ({})", who.join(", ")) };
                        format!("{}  [{}] p{}  {}{who}\n", s(&t["id"]), s(&t["status"]), s(&t["priority"]), s(&t["title"]))
                    })
                    .collect();
                if rows.is_empty() { "no tasks".into() } else { rows }
            });
        }
        ["tasks", "create", ..] => {
            let title = a.word(2, "the task's title")?;
            let mut body = fields(&mut a, &["body", "priority", "project", "assignee", "depends-on"], &["priority"], &["depends-on"])?;
            body.insert("title".into(), title.into());
            a.done()?;
            let v = c.json(Method::POST, "/v1/tasks", Value::Object(body)).await?;
            out(json_mode, &v, |v| format!("{} {} (version {})", s(&v["action"]), s(&v["id"]), s(&v["version"])));
        }
        ["tasks", verb @ ("update" | "done"), ..] => {
            let id = a.word(2, "a task id, e.g. k12")?;
            let mut body = fields(&mut a, &["title", "body", "status", "priority", "assignee", "project", "if-version"], &["priority", "if-version"], &[])?;
            if verb == "done" {
                body.insert("status".into(), "done".into());
            }
            a.done()?;
            let v = c.json(Method::PATCH, &format!("/v1/tasks/{}", seg(&id)), Value::Object(body)).await?;
            out(json_mode, &v, |v| format!("{} {} (version {})", s(&v["action"]), s(&v["id"]), s(&v["version"])));
        }
        ["tasks", "claim", ..] => {
            let id = a.word(2, "a task id, e.g. k12")?;
            let body = fields(&mut a, &["minutes"], &["minutes"], &[])?;
            let takeover = a.on("takeover");
            a.done()?;
            let mut body = Value::Object(body);
            if takeover {
                body["takeover"] = true.into();
            }
            let v = c.json(Method::POST, &format!("/v1/tasks/{}/claim", seg(&id)), body).await?;
            out(json_mode, &v, |v| format!("{} claimed by {} until {}", s(&v["id"]), s(&v["claimed_by"]), s(&v["expires_at"])));
        }
        ["tasks", "release", ..] => {
            let id = a.word(2, "a task id, e.g. k12")?;
            a.done()?;
            let v = c.send(Method::DELETE, &format!("/v1/tasks/{}/claim", seg(&id)), &[], None, None).await?;
            out(json_mode, &v, |v| format!("released {}", s(&v["id"])));
        }
        ["files", "list", ..] => {
            let project = a.word(2, "the project")?;
            let mut q = query(&mut a, &["glob", "limit", "cursor"]);
            if let Some(dir) = words.get(3) {
                q.push(("dir".into(), dir.clone()));
            }
            a.done()?;
            let v = c.get(&format!("/v1/files/{}", seg(&project)), &q).await?;
            out(json_mode, &v, |v| {
                v["entries"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|e| match e["kind"].as_str() {
                        Some("dir") => format!("{}/\n", s(&e["path"])),
                        _ => format!("{}  ({} bytes)\n", s(&e["path"]), s(&e["size"])),
                    })
                    .collect()
            });
        }
        ["files", "read", ..] => {
            let (project, path) = (a.word(2, "the project")?, a.word(3, "the file's path")?);
            let to = a.take("out");
            a.done()?;
            let url = format!("/v1/files/{}/{}", seg(&project), file_path(&path));
            let mut data: Vec<u8> = Vec::new();
            let mut offset: Option<i64> = None;
            let mut last;
            loop {
                let mut q = vec![("limit".to_string(), "64000".to_string())];
                if let Some(o) = offset {
                    q.push(("offset".into(), o.to_string()));
                }
                let v = c.get(&url, &q).await?;
                if let Some(t) = v["text"].as_str() {
                    data.extend_from_slice(unwrap_untrusted(t).as_bytes());
                } else if let Some(b) = v["base64"].as_str() {
                    data.extend(BASE64_STANDARD.decode(b).map_err(|e| Fail::new(format!("bad base64 from the daemon: {e}"), "retry"))?);
                }
                offset = v["next_offset"].as_i64();
                last = v;
                if offset.is_none() {
                    break;
                }
            }
            if json_mode {
                last["text"] = Value::Null;
                println!("{}", serde_json::to_string_pretty(&last).unwrap_or_default());
            } else if let Some(file) = to {
                std::fs::write(&file, &data).map_err(|e| Fail::new(format!("cannot write {file}: {e}"), "pass --out a writable path"))?;
                eprintln!("wrote {} bytes to {file} (etag {})", data.len(), s(&last["etag"]));
            } else {
                std::io::stdout().write_all(&data).map_err(|e| Fail::new(format!("writing stdout failed: {e}"), "retry"))?;
            }
        }
        ["files", "write", ..] => {
            let (project, path) = (a.word(2, "the project")?, a.word(3, "the file's path")?);
            let content = match words.get(4).map(String::as_str) {
                None | Some("-") => {
                    let mut b = Vec::new();
                    std::io::stdin().read_to_end(&mut b).map_err(|e| Fail::new(format!("reading stdin failed: {e}"), "pipe the content in"))?;
                    b
                }
                Some(f) => std::fs::read(f).map_err(|e| Fail::new(format!("cannot read {f}: {e}"), "pass a file that exists, or - for stdin"))?,
            };
            let etag = a.take("if-match");
            let q: Vec<(String, String)> = if a.on("append") { vec![("mode".into(), "append".into())] } else { vec![] };
            a.done()?;
            let url = format!("/v1/files/{}/{}", seg(&project), file_path(&path));
            let v = c.send(Method::PUT, &url, &q, Some(content), etag.as_deref()).await?;
            out(json_mode, &v, |v| format!("wrote {} ({} bytes, version {}, etag {})", s(&v["path"]), s(&v["size"]), s(&v["version"]), s(&v["etag"])));
        }
        ["files", "search", ..] => {
            let (project, q) = (a.word(2, "the project")?, a.word(3, "the search query")?);
            let mut query = vec![("query".to_string(), q)];
            query.extend(self::query(&mut a, &["glob", "limit"]));
            a.done()?;
            let v = c.get(&format!("/v1/files/{}/search", seg(&project)), &query).await?;
            out(json_mode, &v, |v| {
                v["hits"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|h| {
                        format!(
                            "{}:{}  {}\n",
                            s(&h["path"]),
                            s(&h["line"]),
                            unwrap_untrusted(h["snippet"].as_str().unwrap_or_default()).trim().replace('\n', " ")
                        )
                    })
                    .collect()
            });
        }
        ["events"] => {
            let q = query(&mut a, &["types", "project"]);
            a.done()?;
            events(&mut c, &q, json_mode).await?;
        }
        ["env", "list"] => {
            a.done()?;
            let v = c.json(Method::POST, "/v1/call/env_list", json!({})).await?;
            out(json_mode, &v, pretty);
        }
        ["env", "create", ..] => {
            let name = a.word(2, "the environment's name")?;
            let mut body = fields(&mut a, &["python", "image", "packages"], &[], &["packages"])?;
            if let Some(p) = body.remove("python") {
                body.insert("python_version".into(), p);
            }
            if a.on("network") {
                body.insert("network".into(), true.into());
            }
            body.insert("name".into(), name.into());
            a.done()?;
            let v = c.json(Method::POST, "/v1/call/env_create", Value::Object(body)).await?;
            out(json_mode, &v, pretty);
        }
        ["env", "exec", ..] => {
            let name = a.word(2, "the environment's name")?;
            let argv = words.get(3..).filter(|w| !w.is_empty()).ok_or_else(|| Fail::usage("missing the command to run"))?;
            // One word is a shell string ("python main.py" quoted); several run as argv, no shell.
            let cmd = if argv.len() == 1 { Value::from(argv[0].clone()) } else { Value::from(argv.to_vec()) };
            let mut body = fields(&mut a, &["cwd", "timeout", "project"], &["timeout"], &[])?;
            if let Some(t) = body.remove("timeout") {
                body.insert("timeout_secs".into(), t);
            }
            body.insert("name".into(), name.into());
            body.insert("cmd".into(), cmd);
            a.done().map_err(|f| Fail::usage(f.msg + EXEC_FLAGS))?;
            let v = c.json(Method::POST, "/v1/call/env_exec", Value::Object(body)).await?;
            code = job(&mut c, v, json_mode).await?;
        }
        ["env", "job", ..] => {
            let id = a.word(2, "a job id, e.g. j5")?;
            a.done()?;
            let v = c.json(Method::POST, "/v1/call/env_exec", json!({"job": id})).await?;
            code = job(&mut c, v, json_mode).await?;
        }
        ["plugins", "list"] => {
            a.done()?;
            let v = c.json(Method::POST, "/v1/call/plugins_list", json!({})).await?;
            out(json_mode, &v, pretty);
        }
        ["plugins", "create", ..] => {
            let name = a.word(2, "the plugin's name")?;
            let language = a.take("language").ok_or_else(|| Fail::usage("plugins create needs --language rust|python|js"))?;
            let read = |flag: &str, f: Option<String>| -> Res<String> {
                let f = f.ok_or_else(|| Fail::usage(format!("plugins create needs --{flag} FILE")))?;
                std::fs::read_to_string(&f).map_err(|e| Fail::new(format!("cannot read {f}: {e}"), format!("pass --{flag} a UTF-8 file that exists")))
            };
            let source = read("source", a.take("source"))?;
            let manifest = read("manifest", a.take("manifest"))?;
            a.done()?;
            // JSON as the tool takes it; anything else goes as text, for the daemon's error to explain.
            let manifest: Value = serde_json::from_str(&manifest).unwrap_or(Value::String(manifest));
            let v =
                c.json(Method::POST, "/v1/call/plugins_create", json!({"name": name, "language": language, "source": source, "manifest": manifest})).await?;
            code = job(&mut c, v, json_mode).await?;
        }
        ["keys", "list"] => {
            a.done()?;
            let v = owner_only(&c, c.raw(Method::GET, "/api/credentials", &[], None, None).await?)?;
            out(json_mode, &v, |v| {
                v["credentials"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|k| {
                        format!(
                            "{}  {}  {}  {}  {}  {}\n",
                            s(&k["id"]),
                            s(&k["kind"]),
                            s(&k["name"]),
                            s(&k["status"]),
                            s(&k["prefix"]),
                            k["scopes"].as_array().map(|x| x.iter().map(s).collect::<Vec<_>>().join(",")).unwrap_or_default()
                        )
                    })
                    .collect()
            });
        }
        ["keys", "create", ..] => {
            let name = a.word(2, "the key's name")?;
            let mut body = fields(&mut a, &["scopes", "expires", "rate"], &["rate"], &["scopes"])?;
            if let Some(e) = body.remove("expires") {
                body.insert("expires_at".into(), e);
            }
            if let Some(r) = body.remove("rate") {
                body.insert("rate_limit_per_min".into(), r);
            }
            body.insert("kind".into(), "api_key".into());
            body.insert("name".into(), name.into());
            a.done()?;
            let v = owner_only(&c, c.raw(Method::POST, "/api/credentials", &[], Some(Value::Object(body).to_string().into_bytes()), None).await?)?;
            out(json_mode, &v, |v| {
                format!("key {} ({}) for agent {}\nsecret: {}\n{}", s(&v["id"]), s(&v["name"]), s(&v["agent"]), s(&v["secret"]), s(&v["note"]))
            });
        }
        ["keys", "revoke", ..] => {
            let id = a.word(2, "the key's id (keys list shows it)")?;
            a.done()?;
            let v = owner_only(&c, c.raw(Method::POST, &format!("/api/credentials/{}/revoke", seg(&id)), &[], None, None).await?)?;
            out(json_mode, &v, |v| format!("{} {}", s(&v["status"]), s(&v["name"])));
        }
        ["approvals"] | ["approvals", "list"] => {
            let q = query(&mut a, &["status", "limit", "cursor"]);
            a.done()?;
            let v = owner_only(&c, c.raw(Method::GET, "/api/approvals", &q, None, None).await?)?;
            out(json_mode, &v, |v| {
                let rows: String = v["approvals"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|x| {
                        format!(
                            "{}  {}  {}  {} for {}{}\n",
                            s(&x["id"]),
                            s(&x["status"]),
                            s(&x["kind"]),
                            s(&x["subject"]),
                            s(&x["agent"]),
                            x["reason"].as_str().map(|r| format!(": {r}")).unwrap_or_default()
                        )
                    })
                    .collect();
                if rows.is_empty() { "no approvals".into() } else { rows }
            });
        }
        ["approvals", verb @ ("approve" | "deny"), ..] => {
            let id = a.word(2, "an approval id, e.g. a7")?;
            let note = a.take("note");
            a.done()?;
            let body = note.map(|n| json!({"note": n}).to_string().into_bytes());
            let v = owner_only(&c, c.raw(Method::POST, &format!("/api/approvals/{}/{verb}", seg(&id)), &[], body, None).await?)?;
            out(json_mode, &v, |v| format!("{} {}: {} for {}", s(&v["id"]), s(&v["status"]), s(&v["subject"]), s(&v["agent"])));
        }
        ["webhooks"] | ["webhooks", "list"] => {
            let q = query(&mut a, &["limit", "cursor"]);
            a.done()?;
            let v = c.get("/v1/webhooks", &q).await?;
            out(json_mode, &v, |v| {
                let rows: String = v["webhooks"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|h| {
                        let events = h["events"].as_array().map(|x| x.iter().map(s).collect::<Vec<_>>().join(",")).unwrap_or_default();
                        let last = h["last"]["state"].as_str().map(|st| format!(", last {st} {}", s(&h["last"]["error"]))).unwrap_or_default();
                        format!(
                            "{}  {}  [{events}]  delivered {}, failed {}, pending {}{}\n",
                            s(&h["id"]),
                            s(&h["url"]),
                            s(&h["delivered"]),
                            s(&h["failed"]),
                            s(&h["pending"]),
                            last.trim_end()
                        )
                    })
                    .collect();
                if rows.is_empty() { "no webhooks".into() } else { rows }
            });
        }
        ["webhooks", "create", ..] => {
            let url = a.word(2, "the URL events are POSTed to")?;
            let mut body = fields(&mut a, &["events", "project"], &[], &["events"])?;
            body.insert("url".into(), url.into());
            a.done()?;
            let v = c.json(Method::POST, "/v1/webhooks", Value::Object(body)).await?;
            out(json_mode, &v, |v| format!("created {} -> {}\nsecret: {}\n{}", s(&v["id"]), s(&v["url"]), s(&v["secret"]), s(&v["note"])));
        }
        ["webhooks", "delete", ..] => {
            let id = a.word(2, "a webhook id, e.g. w3")?;
            a.done()?;
            let v = c.send(Method::DELETE, &format!("/v1/webhooks/{}", seg(&id)), &[], None, None).await?;
            out(json_mode, &v, |v| format!("deleted {} ({} pending deliveries dropped)", s(&v["id"]), s(&v["pending_dropped"])));
        }
        ["webhooks", "deliveries", ..] => {
            let id = a.word(2, "a webhook id, e.g. w3")?;
            let q = query(&mut a, &["limit", "cursor"]);
            a.done()?;
            let v = c.get(&format!("/v1/webhooks/{}/deliveries", seg(&id)), &q).await?;
            out(json_mode, &v, |v| {
                let rows: String = v["deliveries"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|d| {
                        let status = d["status"].as_i64().map(|x| format!(" HTTP {x}")).unwrap_or_default();
                        let error = d["error"].as_str().map(|e| format!("  {e}")).unwrap_or_default();
                        format!("{}  {} {}  {} after {} tries{status}{error}\n", s(&d["id"]), s(&d["event"]), s(&d["type"]), s(&d["state"]), s(&d["attempts"]))
                    })
                    .collect();
                if rows.is_empty() { "no deliveries yet".into() } else { rows }
            });
        }
        ["call", ..] => {
            let tool = a.word(1, "a tool name, e.g. brain_get")?;
            let args = match words.get(2) {
                Some(j) => serde_json::from_str::<Value>(&text_arg(j)?).map_err(|e| Fail::usage(format!("the arguments are not JSON: {e}")))?,
                None => json!({}),
            };
            a.done()?;
            let v = c.json(Method::POST, &format!("/v1/call/{}", seg(&tool)), args).await?;
            out(json_mode, &v, pretty);
        }
        ["help", ..] => {
            a.done()?;
            let path = match words.get(1) {
                Some(t) => format!("/v1/help/{}", seg(t)),
                None => "/v1/help".into(),
            };
            let v = check(c.raw(Method::GET, &path, &[], None, None).await?)?.body;
            println!("{}", s(&v).trim_end());
        }
        _ => return Err(Fail::usage(format!("unknown command '{}'", words.join(" ")))),
    }
    Ok(code)
}

/// `/api` answers only the owner's token; say so plainly when a key was used.
fn owner_only(c: &Client, r: Resp) -> Res<Value> {
    if !c.owner && r.status == StatusCode::FORBIDDEN {
        return Err(Fail::new(
            "keys and approvals are the human's: they take this computer's own token, not an API key or agent token",
            "run it without --token and without ATOMA_TOKEN, on the computer running atomad",
        ));
    }
    check(r).map(|r| r.body)
}

/// Prints a job's reply (a running one is polled every 2 s until it ends) and returns the exit
/// code it means (see [`job_exit`]).
async fn job(c: &mut Client, mut v: Value, json_mode: bool) -> Res<u8> {
    while v["state"] == "running"
        && let Some(id) = v["job"].as_str().map(String::from)
    {
        if !json_mode {
            eprintln!("{id} is running…");
        }
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        v = c.json(Method::POST, "/v1/call/env_exec", json!({"job": id})).await?;
    }
    out(json_mode, &v, |v| match v["output"].as_str() {
        Some(o) => format!(
            "{}\n{}{}",
            unwrap_untrusted(o).trim_end(),
            v["exit_code"].as_i64().map(|c| format!("exit code {c}")).unwrap_or_else(|| format!("{} {}", s(&v["state"]), s(&v["error"])).trim_end().to_string()),
            v["log"].as_str().map(|l| format!(" (full log: {l})")).unwrap_or_default()
        ),
        None => pretty(v),
    });
    Ok(job_exit(&v))
}

/// A job's end as an exit code, for scripts (`atoma env exec py pytest && deploy`): the
/// command's own (1 when it does not fit 1-255), 1 when it failed, timed out or was lost.
fn job_exit(v: &Value) -> u8 {
    match (v["state"].as_str(), v["exit_code"].as_i64()) {
        (Some("failed" | "timeout" | "lost"), _) => 1,
        (_, Some(code)) if code != 0 => u8::try_from(code).unwrap_or(1),
        _ => 0,
    }
}

/// Follows `GET /v1/events` until the stream ends or Ctrl+C. It opens no session: the owner's
/// token needs none (so a saved one gone stale cannot break it), keys use their implicit one;
/// `--session` is sent when given.
async fn events(c: &mut Client, q: &[(String, String)], json_mode: bool) -> Res<()> {
    let mut r = c.http.get(format!("{}/v1/events{}", c.base, query_string(q))).bearer_auth(&c.token);
    if let Some(s) = &c.session {
        r = r.header("Atoma-Session", s);
    }
    let resp = r.send().await.map_err(|e| unreachable(&c.base, &e))?;
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return check(Resp { status, body: serde_json::from_str(&text).unwrap_or(Value::String(text)) }).map(drop);
    }
    let mut stream = resp.bytes_stream();
    let mut buf = String::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| Fail::new(format!("the event stream broke: {}", source(&e)), "run atoma events again"))?;
        buf += &String::from_utf8_lossy(&chunk).replace("\r\n", "\n");
        while let Some(end) = buf.find("\n\n") {
            let block: String = buf.drain(..end + 2).collect();
            let data: Vec<&str> = block.lines().filter_map(|l| l.strip_prefix("data:")).map(|d| d.strip_prefix(' ').unwrap_or(d)).collect();
            if data.is_empty() {
                continue;
            }
            let ev: Value = serde_json::from_str(&data.join("\n")).unwrap_or(Value::Null);
            if json_mode {
                println!("{ev}");
            } else {
                println!("{}  {}  {}  {}", s(&ev["ts"]), s(&ev["type"]), s(&ev["agent"]), s(&ev["summary"]));
            }
            let _ = std::io::stdout().flush();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &[&str]) -> Args {
        Args::parse(s.iter().map(|x| x.to_string())).unwrap_or_else(|f| panic!("{}", f.msg))
    }

    #[test]
    fn flags_and_words() {
        let mut a = args(&["tasks", "create", "Fix it", "--priority", "2", "--json", "--body=see logs"]);
        assert_eq!(a.words, ["tasks", "create", "Fix it"]);
        assert!(a.on("json"));
        let f = fields(&mut a, &["priority", "body"], &["priority"], &[]).unwrap();
        assert_eq!(Value::Object(f), json!({"priority": 2, "body": "see logs"}));
        a.done().unwrap();
        let mut a = args(&["x", "--limit", "x"]);
        assert!(fields(&mut a, &["limit"], &["limit"], &[]).is_err());
        assert!(args(&["x", "--bogus", "1"]).done().is_err());
        assert!(Args::parse(["x".to_string(), "--limit".to_string()].into_iter()).is_err());
    }

    #[test]
    fn a_command_keeps_its_own_flags() {
        let mut a = args(&["env", "exec", "py", "--project", "demo", "--", "pip", "install", "--upgrade", "numpy", "--json", "--"]);
        assert_eq!(a.words, ["env", "exec", "py", "pip", "install", "--upgrade", "numpy", "--json", "--"]);
        assert_eq!(a.take("project").as_deref(), Some("demo"));
        a.done().unwrap();
        assert_eq!(args(&["remember", "--", "--text"]).words, ["remember", "--text"]);
        // Without `--`, the error says where a command's own flags go.
        let e = Args::parse(["env", "exec", "py", "python", "main.py", "--verbose"].map(String::from).into_iter()).err().unwrap();
        assert!(e.usage && e.msg.starts_with("--verbose needs a value: a command's own --flags go after --"), "{}", e.msg);
        let mut a = args(&["tasks", "claim", "k1", "--takeover"]);
        assert!(a.words == ["tasks", "claim", "k1"] && a.on("takeover"));
        assert_eq!(args(&["tasks", "claim", "--takeover", "k1"]).words, ["tasks", "claim", "k1"]);
    }

    #[test]
    fn a_job_ends_as_an_exit_code() {
        let code = |v: Value| job_exit(&v);
        assert_eq!(code(json!({"state": "done", "exit_code": 0})), 0);
        assert_eq!(code(json!({"state": "done", "exit_code": 3})), 3);
        assert_eq!(code(json!({"state": "done", "exit_code": 256})), 1);
        assert_eq!(code(json!({"state": "done", "exit_code": -1073741819})), 1);
        for state in ["failed", "timeout", "lost"] {
            assert_eq!(code(json!({"state": state})), 1, "{state}");
        }
        assert_eq!(code(json!({"plugin": "word-count", "state": "pending"})), 0);
    }

    #[test]
    fn paths_are_encoded_per_segment() {
        assert_eq!(file_path("notes\\my plan.md"), "notes/my%20plan.md");
        assert_eq!(seg("a/b?c"), "a%2Fb%3Fc");
    }

    #[test]
    fn untrusted_wrappers_come_off() {
        let w = atoma_core::untrusted::wrap("line 1\nline 2");
        assert_eq!(unwrap_untrusted(&w), "line 1\nline 2");
        assert_eq!(unwrap_untrusted("plain"), "plain");
    }
}
