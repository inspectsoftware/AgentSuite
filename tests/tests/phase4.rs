//! PHASE4's done checks on one real daemon (temp home), with a model that speaks raw JSON-RPC
//! through the `agentsuite-mcp` shim (no MCP library): it creates a Python env, runs code and
//! reads the full log with files_read; a network env waits for the human; it writes each
//! example plugin through plugins_create, the human approves over `/api`, and the same
//! connected session gets `notifications/tools/list_changed`, lists `plugin_<name>` and calls
//! it. Meanwhile a webhook delivery to a failing listener is signed, retried on the daemon's own
//! schedule (1 min) and visible in both deliveries routes.
//!
//! Venvs (`[envs] runtime = "venv"`) and the project-local plugin toolchains (`.tools`, see
//! docs/PLUGINS.md); each part skips, printing why, when Python or a toolchain is missing.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agentsuite_tests::{DaemonGuard, bins};
use reqwest::Method;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

/// A model on stdio: JSON-RPC lines to and from the shim.
struct Raw {
    _child: tokio::process::Child,
    stdin: tokio::process::ChildStdin,
    out: mpsc::UnboundedReceiver<Value>,
    /// Server messages that were not the awaited reply (notifications).
    notes: Vec<Value>,
    id: u64,
}

impl Raw {
    async fn start(home: &Path) -> Raw {
        let b = bins(false);
        let mut child = tokio::process::Command::new(&b.shim)
            .env("AGENTSUITE_HOME", home)
            .env("AGENTSUITE_DAEMON_BIN", &b.daemon)
            .env_remove("AGENTSUITE_TOKEN")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .expect("spawn agentsuite-mcp");
        let (tx, out) = mpsc::unbounded_channel();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        tokio::spawn(async move {
            while let Ok(Some(l)) = lines.next_line().await {
                let v = serde_json::from_str(&l).unwrap_or_else(|e| panic!("shim wrote a line that is not JSON ({e}): {l}"));
                if tx.send(v).is_err() {
                    break;
                }
            }
        });
        let stdin = child.stdin.take().unwrap();
        let mut raw = Raw { _child: child, stdin, out, notes: Vec::new(), id: 0 };
        let init = raw
            .request("initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "raw-jsonrpc", "version": "1"}}))
            .await;
        assert_eq!(init["result"]["capabilities"]["tools"]["listChanged"], true, "{init}");
        raw.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).await;
        raw
    }

    async fn send(&mut self, v: &Value) {
        self.stdin.write_all(format!("{v}\n").as_bytes()).await.unwrap();
        self.stdin.flush().await.unwrap();
    }

    async fn next(&mut self, limit: Duration) -> Option<Value> {
        tokio::time::timeout(limit, self.out.recv()).await.ok().map(|v| v.expect("the shim closed stdout"))
    }

    async fn request(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        let id = self.id;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})).await;
        loop {
            let v = self.next(Duration::from_secs(120)).await.unwrap_or_else(|| panic!("no reply to {method} in 120 s"));
            if v["id"] == id {
                return v;
            }
            self.notes.push(v);
        }
    }

    /// tools/call: `(isError, text)`.
    async fn call(&mut self, tool: &str, args: Value) -> (bool, String) {
        let r = self.request("tools/call", json!({"name": tool, "arguments": args})).await;
        let res = &r["result"];
        assert!(res.is_object(), "{tool}: {r}");
        let text = res["content"].as_array().unwrap().iter().filter_map(|c| c["text"].as_str()).collect::<Vec<_>>().join("\n");
        (res["isError"] == true, text)
    }

    async fn json(&mut self, tool: &str, args: Value) -> Value {
        let (err, text) = self.call(tool, args).await;
        assert!(!err, "{tool} failed: {text}");
        serde_json::from_str(&text).unwrap_or_else(|e| panic!("{tool} reply is not JSON ({e}): {text}"))
    }

    async fn tools(&mut self) -> Vec<String> {
        let r = self.request("tools/list", json!({})).await;
        r["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap().to_string()).collect()
    }

    /// Waits up to `limit` for notification `method` (taking it from those already seen).
    async fn notified(&mut self, method: &str, limit: Duration) -> bool {
        if let Some(i) = self.notes.iter().position(|n| n["method"] == method) {
            self.notes.remove(i);
            return true;
        }
        let until = Instant::now() + limit;
        while let Some(v) = self.next(until.saturating_duration_since(Instant::now())).await {
            if v["method"] == method {
                return true;
            }
            self.notes.push(v);
        }
        false
    }

    /// Calls `tool`; when the human must approve something first, approves it over `/api` (as
    /// the app does) and calls again. Returns the final JSON reply.
    async fn approved(&mut self, d: &DaemonGuard, tool: &str, args: Value, needs: &str) -> Value {
        let (err, text) = self.call(tool, args.clone()).await;
        assert!(err && text.contains(needs), "{tool} should wait for the human ({needs}): {text}");
        approve(d, &approval_in(&text)).await;
        self.json(tool, args).await
    }

    /// Polls a job (`env_exec({job})`) until it is no longer running.
    async fn finish(&mut self, mut r: Value) -> Value {
        let until = Instant::now() + Duration::from_secs(600);
        while r["state"] == "running" {
            assert!(Instant::now() < until, "job still running: {r}");
            r = self.json("env_exec", json!({"job": r["job"]})).await;
        }
        r
    }
}

/// `a3` from `... Approval a3 waits ...`.
fn approval_in(text: &str) -> String {
    let rest = text.split("Approval ").nth(1).unwrap_or_else(|| panic!("no approval named in: {text}"));
    rest.split(|c: char| !c.is_ascii_alphanumeric()).next().unwrap().to_string()
}

async fn req(d: &DaemonGuard, method: Method, path: &str, token: &str, body: Option<Value>) -> (u16, Value) {
    let mut r = reqwest::Client::new().request(method, format!("http://{}{path}", d.addr)).bearer_auth(token);
    if let Some(b) = body {
        r = r.json(&b);
    }
    let resp = r.send().await.unwrap();
    let status = resp.status().as_u16();
    let text = resp.text().await.unwrap();
    (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

/// The human approves `id` (`POST /api/approvals/{id}/approve`); returns the decision.
async fn approve(d: &DaemonGuard, id: &str) -> Value {
    let (status, v) = req(d, Method::POST, &format!("/api/approvals/{id}/approve"), &d.token, None).await;
    assert_eq!(status, 200, "{v}");
    v
}

fn unwrap_untrusted(s: &str) -> String {
    let open = agentsuite_core::untrusted::OPEN;
    let close = agentsuite_core::untrusted::CLOSE;
    let inner = s.strip_prefix(open).and_then(|s| s.strip_suffix(close)).unwrap_or_else(|| panic!("not wrapped as untrusted: {s}"));
    inner.trim().replace('\r', "")
}

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf()
}

/// Why `lang`'s plugins cannot be built here, if they cannot (same rule as the plugin tests).
fn no_toolchain(lang: &str) -> Option<&'static str> {
    let tools = repo().join(".tools");
    let ok = match lang {
        "rust" => std::process::Command::new("rustc")
            .args(["--print", "target-libdir", "--target", "wasm32-wasip2"])
            .output()
            .is_ok_and(|o| o.status.success() && Path::new(String::from_utf8_lossy(&o.stdout).trim()).is_dir()),
        "python" => tools.join("python/componentize_py").is_dir(),
        _ => tools.join("node/node_modules/@bytecodealliance/jco/dist/jco.js").is_file(),
    };
    (!ok).then_some(match lang {
        "rust" => "rustup target add wasm32-wasip2",
        "python" => "pip install --target .tools/python componentize-py",
        _ => "npm install --prefix .tools/node @bytecodealliance/jco @bytecodealliance/componentize-js",
    })
}

/// One HTTP request a webhook receiver got.
struct Got {
    headers: Vec<(String, String)>,
    body: String,
}

impl Got {
    fn header(&self, name: &str) -> &str {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map_or("", |(_, v)| v.as_str())
    }
}

/// A webhook receiver on 127.0.0.1 that answers 500 to the first request and 200 after.
async fn failing_once_listener() -> (Arc<Mutex<Vec<Got>>>, u16) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let got: Arc<Mutex<Vec<Got>>> = Arc::default();
    let g = got.clone();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            let head_end = loop {
                let n = s.read(&mut chunk).await.unwrap_or(0);
                if n == 0 {
                    break None;
                }
                buf.extend_from_slice(&chunk[..n]);
                if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break Some(i);
                }
            };
            let Some(head_end) = head_end else { continue };
            let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
            let headers: Vec<(String, String)> =
                head.lines().skip(1).filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim().to_string(), v.trim().to_string())).collect();
            let len: usize = headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("content-length")).and_then(|(_, v)| v.parse().ok()).unwrap_or(0);
            while buf.len() < head_end + 4 + len {
                let n = s.read(&mut chunk).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
            }
            let body = String::from_utf8_lossy(&buf[head_end + 4..]).to_string();
            let first = {
                let mut g = g.lock().unwrap();
                g.push(Got { headers, body });
                g.len() == 1
            };
            let status = if first { "500 Internal Server Error" } else { "200 OK" };
            let _ = s.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await;
            let _ = s.shutdown().await;
        }
    });
    (got, port)
}

async fn wait_for(what: &str, limit: Duration, mut f: impl FnMut() -> bool) {
    let until = Instant::now() + limit;
    while !f() {
        assert!(Instant::now() < until, "timed out after {limit:?} waiting for {what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The newest delivery on `path` once `ready` holds for it (within 10 s).
async fn delivery(d: &DaemonGuard, path: &str, key: &str, ready: impl Fn(&Value) -> bool) -> Value {
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        let v = req(d, Method::GET, path, key, None).await.1["deliveries"][0].clone();
        if ready(&v) {
            return v;
        }
        assert!(Instant::now() < until, "delivery not as expected: {v}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn check_signature(g: &Got, secret: &str) {
    let want = format!("sha256={}", agentsuite_webhooks::sign(secret.as_bytes(), g.body.as_bytes()));
    assert_eq!(g.header("X-AgentSuite-Signature"), want, "signature over the exact body");
}

#[tokio::test(flavor = "multi_thread")]
async fn phase4_done_checks_on_a_real_daemon() {
    let started = Instant::now();
    let home = agentsuite_tests::temp_home("hash");
    let cfg = std::fs::read_to_string(agentsuite_core::paths::config(home.path())).unwrap();
    let tools = repo().join(".tools").to_string_lossy().replace('\\', "/");
    let extra = format!("[envs]\nruntime = \"venv\"\ntimeout_secs = 60\n[plugins]\nbuild = \"local\"\ntoolchains = \"{tools}\"\n");
    std::fs::write(agentsuite_core::paths::config(home.path()), format!("{cfg}{extra}")).unwrap();
    let d = DaemonGuard::start_in(&bins(false).daemon, home.path());

    // Webhooks first, so the daemon's 1-minute retry falls while the plugins build.
    let (status, key) = req(&d, Method::POST, "/api/credentials", &d.token, Some(json!({"kind": "api_key", "name": "hooks", "scopes": ["brain:read"]}))).await;
    assert_eq!(status, 200, "{key}");
    let key = key["secret"].as_str().unwrap().to_string();
    let (got, port) = failing_once_listener().await;
    let (status, hook) =
        req(&d, Method::POST, "/v1/webhooks", &key, Some(json!({"url": format!("http://127.0.0.1:{port}/hook"), "events": ["task.created"]}))).await;
    assert!(matches!(status, 200 | 201), "{hook}");
    let (hook_id, secret) = (hook["id"].as_str().unwrap().to_string(), hook["secret"].as_str().unwrap().to_string());
    let (status, task) = req(&d, Method::POST, "/api/tasks", &d.token, Some(json!({"title": "Review the phase 4 plugins"}))).await;
    assert_eq!(status, 200, "{task}");
    wait_for("the first webhook try", Duration::from_secs(10), || !got.lock().unwrap().is_empty()).await;
    let first_try = Instant::now();
    {
        let g = &got.lock().unwrap()[0];
        check_signature(g, &secret);
        assert_eq!((g.header("X-AgentSuite-Event"), g.header("X-AgentSuite-Hook")), ("task.created", hook_id.as_str()));
        let body: Value = serde_json::from_str(&g.body).unwrap();
        assert_eq!((body["type"].as_str(), body["hook"].as_str()), (Some("task.created"), Some(hook_id.as_str())), "{body}");
        assert!(body.to_string().contains(task["id"].as_str().unwrap()), "{body}");
    }
    let deliveries = format!("/v1/webhooks/{hook_id}/deliveries");
    let failed = delivery(&d, &deliveries, &key, |v| v["attempts"] == 1).await;
    assert_eq!((failed["state"].as_str(), failed["status"].as_i64()), (Some("pending"), Some(500)), "{failed}");
    let next = chrono::DateTime::parse_from_rfc3339(failed["next_attempt_at"].as_str().unwrap()).unwrap();
    let last = chrono::DateTime::parse_from_rfc3339(failed["last_attempt_at"].as_str().unwrap()).unwrap();
    assert!((55..=65).contains(&(next - last).num_seconds()), "the 2nd try is due 1 min after the 1st: {failed}");

    // The model, connected once through the shim for the whole test.
    let mut m = Raw::start(home.path()).await;
    let before = m.tools().await;
    assert!(before.iter().any(|t| t == "env_create") && before.iter().any(|t| t == "plugins_create"), "{before:?}");
    assert!(!before.iter().any(|t| t.starts_with("plugin_")), "{before:?}");
    let brief = m.call("session_start", json!({"agent_name": "raw-model", "model": "m", "project": "demo"})).await.1;
    let envs_line = brief.lines().find(|l| l.starts_with("Environments: ")).unwrap_or_else(|| panic!("{brief}")).to_string();

    if envs_line.starts_with("Environments: none") {
        eprintln!("env part skipped: {envs_line} (needs Python 3 with venv, or uv, on PATH)");
    } else {
        // env_create: env:exec waits for the human; approved, the retry builds it.
        let made = m.approved(&d, "env_create", json!({"name": "py"}), "needs scope env:exec").await;
        let made = if made["state"] == "running" {
            m.finish(made).await;
            m.json("env_create", json!({"name": "py"})).await
        } else {
            made
        };
        assert_eq!(made["state"], "ready", "{made}");
        // env_exec: the workspace needs the human too; then the output is head + tail and the
        // log is complete.
        let code = "import sys\nfor i in range(5000): print('row', i)\nprint('to stderr', file=sys.stderr)\nsys.exit(3)";
        let r = m.approved(&d, "env_exec", json!({"name": "py", "cmd": ["python", "-c", code]}), "needs scope files:demo").await;
        let r = m.finish(r).await;
        assert_eq!((r["state"].as_str(), r["exit_code"].as_i64()), (Some("done"), Some(3)), "a non-zero exit is still a finished job: {r}");
        let out = unwrap_untrusted(r["output"].as_str().unwrap());
        assert!(out.contains("row 0\n") && out.contains("to stderr") && !out.contains("row 2500\n") && out.len() < 4500, "head + tail only: {} bytes", out.len());
        let log = m.json("files_read", json!({"path": r["log"], "limit": 100000})).await;
        let log = unwrap_untrusted(log["text"].as_str().unwrap());
        assert!(log.contains("row 0\n") && log.contains("row 2500\n") && log.contains("row 4999\n") && log.contains("to stderr"), "the full log");

        // A network env files an env_network approval; nothing is built until the human says yes.
        let (err, text) = m.call("env_create", json!({"name": "net", "network": true})).await;
        assert!(err && text.contains("network access"), "{text}");
        let id = approval_in(&text);
        let (_, pending) = req(&d, Method::GET, "/api/approvals?status=pending", &d.token, None).await;
        let a = pending["approvals"].as_array().unwrap().iter().find(|a| a["id"] == id.as_str()).cloned().unwrap_or_default();
        assert_eq!((a["kind"].as_str(), a["subject"].as_str()), (Some("env_network"), Some("net")), "{pending}");
        let listed = m.json("env_list", json!({})).await;
        assert!(!listed.to_string().contains("\"net\""), "{listed}");
        approve(&d, &id).await;
        let net = m.json("env_create", json!({"name": "net", "network": true})).await;
        let net = if net["state"] == "running" {
            m.finish(net).await;
            m.json("env_create", json!({"name": "net", "network": true})).await
        } else {
            net
        };
        assert_eq!((net["state"].as_str(), net["network"].as_bool()), (Some("ready"), Some(true)), "{net}");
    }

    // Plugins: each example through plugins_create, approved by the human over /api; the
    // connected session hears tools/list_changed, lists the tool and calls it.
    let mut scope_asked = false;
    for dir in ["word-count", "summarize-folder", "rss-digest"] {
        let base = repo().join("plugins/examples").join(dir);
        let meta: Value = serde_json::from_str(&std::fs::read_to_string(base.join("plugin.json")).unwrap()).unwrap();
        let lang = meta["language"].as_str().unwrap();
        if let Some(fix) = no_toolchain(lang) {
            eprintln!("{dir} skipped: no {lang} plugin toolchain ({fix})");
            continue;
        }
        let name = meta["name"].as_str().unwrap();
        let source = std::fs::read_to_string(base.join(meta["source"].as_str().unwrap())).unwrap();
        let args = json!({"name": name, "language": lang, "source": source, "manifest": meta["manifest"]});
        let built = Instant::now();
        let mut v = if scope_asked { m.json("plugins_create", args).await } else { m.approved(&d, "plugins_create", args, "needs scope plugins:create").await };
        scope_asked = true;
        while v["state"] == "building" {
            assert!(built.elapsed() < Duration::from_secs(600), "{name} still building");
            tokio::time::sleep(Duration::from_millis(500)).await;
            let row = m.json("plugins_list", json!({"name": name})).await["plugins"][0].clone();
            v = row.get("latest").cloned().unwrap_or(row);
        }
        assert_eq!(v["state"], "pending", "{name}: {v}");
        let tool = format!("plugin_{}", name.replace('-', "_"));
        assert!(!m.tools().await.contains(&tool), "{tool} is listed before the human approved it");
        m.notes.retain(|n| n["method"] != "notifications/tools/list_changed");
        let approved = Instant::now();
        let decided = approve(&d, v["approval"].as_str().unwrap()).await;
        assert_eq!(decided["plugin"]["state"], "active", "{decided}");
        assert!(m.notified("notifications/tools/list_changed", Duration::from_secs(10)).await, "no tools/list_changed for {name}");
        assert!(m.tools().await.contains(&tool), "{tool} is not listed after tools/list_changed");
        eprintln!("{name}: built in {:.1} s, listed {} ms after approval", (built.elapsed() - approved.elapsed()).as_secs_f64(), approved.elapsed().as_millis());
        if dir == "summarize-folder" {
            for (path, text) in [("README.md", "# Demo project\nhello\n"), ("docs/plan.md", "intro\n## Plan\n- a\n")] {
                m.json("files_write", json!({"path": path, "text": text})).await;
            }
        }
        let (err, text) = m.call(&tool, meta["example"].clone()).await;
        assert!(!err, "{tool}: {text}");
        let out: Value = serde_json::from_str(&unwrap_untrusted(&text)).unwrap();
        match meta.get("expect") {
            Some(want) => assert_eq!(&out, want, "{tool}"),
            None => assert_eq!(out["headings"]["README.md"], "Demo project", "{out}"),
        }
    }

    // The human's one-command install (plugins/examples/install.mjs) with this home's token.
    if no_toolchain("rust").is_none() {
        let out = std::process::Command::new("node")
            .arg(repo().join("plugins/examples/install.mjs"))
            .arg("word-count")
            .env("AGENTSUITE_HOME", home.path())
            .env_remove("AGENTSUITE_URL")
            .env_remove("AGENTSUITE_TOKEN")
            .output();
        match out {
            Ok(o) => {
                let text = String::from_utf8_lossy(&o.stdout).to_string() + &String::from_utf8_lossy(&o.stderr);
                assert!(o.status.success() && (text.contains("word-count v1: active") || text.contains("word-count v2: approve a")), "install.mjs: {text}");
            }
            Err(e) => eprintln!("install.mjs skipped: no node ({e})"),
        }
    }

    // The webhook's 2nd try came by itself on the 1-minute schedule and was delivered.
    wait_for("the scheduled retry", Duration::from_secs(90).saturating_sub(first_try.elapsed()).max(Duration::from_secs(5)), || got.lock().unwrap().len() >= 2).await;
    {
        let g = got.lock().unwrap();
        check_signature(&g[1], &secret);
        assert_eq!(g[0].header("X-AgentSuite-Delivery"), g[1].header("X-AgentSuite-Delivery"), "a retry is the same delivery");
        assert_eq!(g[0].body, g[1].body, "a retry sends the same body");
    }
    let done = delivery(&d, &deliveries, &key, |v| v["state"] == "delivered").await;
    assert_eq!((done["attempts"].as_i64(), done["status"].as_i64()), (Some(2), Some(200)), "{done}");
    let (_, app) = req(&d, Method::GET, &format!("/api/webhooks/{hook_id}/deliveries"), &d.token, None).await;
    assert_eq!(app["deliveries"][0]["state"], "delivered", "the app sees it too: {app}");
    eprintln!("phase 4 done checks: {:.1} s", started.elapsed().as_secs_f64());
}
