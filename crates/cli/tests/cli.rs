//! `agentsuite` against a real daemon in a temp home: the owner's token from the home (one
//! session reused across commands), lines by default and JSON with `--json`, files through stdin,
//! tasks, webhooks, keys, an API key's own view, live events, and errors that end with `fix:`.

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use agentsuite_tests::DaemonGuard;
use serde_json::Value;

fn cli(home: &Path, args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_agentsuite"));
    // --home first, and AGENTSUITE_HOME too: after a `--` it would be a word, not the home.
    c.arg("--home").arg(home).args(args).env("AGENTSUITE_HOME", home);
    c.env_remove("AGENTSUITE_TOKEN").env_remove("AGENTSUITE_URL").env_remove("AGENTSUITE_SESSION");
    c
}

fn run(home: &Path, args: &[&str]) -> Output {
    cli(home, args).stdin(Stdio::null()).output().unwrap()
}

/// stdout of a command that must succeed.
fn ok(home: &Path, args: &[&str]) -> String {
    let out = run(home, args);
    assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

fn json(home: &Path, args: &[&str]) -> Value {
    let mut a = args.to_vec();
    a.push("--json");
    serde_json::from_str(&ok(home, &a)).unwrap()
}

#[test]
fn the_cli_drives_the_brain() {
    let d = DaemonGuard::start("hash");
    let h = d.home.as_path();

    let out = ok(h, &["remember", "The staging DB is reset every Sunday", "--tags", "staging,ops", "--kind", "fact"]);
    assert!(out.starts_with("created m"), "{out}");
    let id = out.trim().rsplit(' ').next().unwrap().to_string();
    assert!(ok(h, &["search", "staging reset"]).contains(&id));
    assert_eq!(json(h, &["get", &id])["tags"], serde_json::json!(["staging", "ops"]));
    let session = std::fs::read_to_string(h.join("cli-session")).unwrap();
    assert!(session.starts_with("cli s"), "{session}");
    ok(h, &["search", "anything"]);
    assert_eq!(std::fs::read_to_string(h.join("cli-session")).unwrap(), session, "one session for the owner's commands");

    let t = json(h, &["tasks", "create", "Rotate the keys", "--priority", "2"]);
    let k = t["id"].as_str().unwrap().to_string();
    assert!(ok(h, &["tasks", "claim", &k]).contains("claimed by cli"));
    assert!(ok(h, &["tasks"]).contains(&format!("{k}  [in_progress] p2  Rotate the keys")));
    ok(h, &["tasks", "done", &k]);
    assert!(ok(h, &["tasks", "list", "--status", "done"]).contains(&k));

    let write = || {
        let mut w = cli(h, &["files", "write", "demo", "notes/plan.md"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        w.stdin.take().unwrap().write_all(b"# Plan\nship the CLI\n").unwrap();
        w.wait_with_output().unwrap()
    };
    // The cli agent asks for files:demo; the human approves it from the CLI too.
    let asked = String::from_utf8(write().stderr).unwrap();
    assert!(asked.contains("Approval a1 waits for the human"), "{asked}");
    assert!(ok(h, &["approvals"]).contains("a1  pending  scope  files:demo for cli"));
    assert!(ok(h, &["approvals", "approve", "a1", "--note", "ok for the test"]).contains("a1 approved"));
    let w = write();
    assert!(w.status.success(), "{}", String::from_utf8_lossy(&w.stderr));
    assert_eq!(ok(h, &["files", "read", "demo", "notes/plan.md"]), "# Plan\nship the CLI\n");
    assert!(ok(h, &["files", "list", "demo", "notes"]).contains("notes/plan.md"));
    assert!(ok(h, &["files", "search", "demo", "CLI"]).starts_with("notes/plan.md:2"));
    let again = run(h, &["files", "write", "demo", "notes/plan.md", "-"]);
    assert_eq!(again.status.code(), Some(1), "a second create is a conflict");
    let err = String::from_utf8_lossy(&again.stderr);
    assert!(err.starts_with("agentsuite: ") && err.contains("\nfix: "), "{err}");

    let hook = ok(h, &["webhooks", "create", "http://127.0.0.1:9/hook", "--events", "task.created"]);
    assert!(hook.contains("secret: whsec_"), "{hook}");
    assert!(ok(h, &["webhooks"]).contains("http://127.0.0.1:9/hook  [task.created]"));

    let key = json(h, &["keys", "create", "ci", "--scopes", "brain:read"]);
    let secret = key["secret"].as_str().unwrap().to_string();
    assert!(ok(h, &["keys", "list"]).contains("api_key  ci  active"));
    let as_key = |args: &[&str]| {
        let mut a = args.to_vec();
        a.extend(["--token", secret.as_str()]);
        run(h, &a)
    };
    let found = as_key(&["search", "staging"]);
    assert!(String::from_utf8_lossy(&found.stdout).contains(&id), "{}", String::from_utf8_lossy(&found.stderr));
    let refused = as_key(&["keys", "list"]);
    assert!(String::from_utf8_lossy(&refused.stderr).contains("this computer's own token"));
    assert!(String::from_utf8_lossy(&as_key(&["webhooks"]).stdout).contains("no webhooks"), "a key sees only its own hooks");

    // Live events: one JSON object per line. A saved session the daemon forgot (it restarted)
    // breaks neither events nor the next command.
    std::fs::write(h.join("cli-session"), "cli s999").unwrap();
    let mut follow = cli(h, &["events", "--types", "task.created", "--json"]).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
    std::thread::sleep(Duration::from_millis(700));
    let t2 = json(h, &["tasks", "create", "Watch me"]);
    let mut line = String::new();
    BufReader::new(follow.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let _ = follow.kill();
    let _ = follow.wait();
    let ev: Value = serde_json::from_str(&line).unwrap();
    assert_eq!((ev["type"].as_str(), ev["item"].as_str()), (Some("task.created"), t2["id"].as_str()), "{line}");

    assert!(ok(h, &["call", "brain_get", &format!(r#"{{"id":"{id}"}}"#)]).contains("Sunday"));
    assert!(ok(h, &["help", "brain_search"]).contains("# brain_search"));
    let usage = run(h, &["tasks", "frobnicate"]);
    assert_eq!(usage.status.code(), Some(2));
}

/// `env exec` leaves the command its own `--flags` and exits with the command's code, so
/// `agentsuite env exec py pytest && deploy` stops when the tests fail. Needs Python 3 (a venv).
#[test]
fn env_exec_exits_with_the_commands_code() {
    let home = agentsuite_tests::temp_home("hash");
    let cfg = agentsuite_core::paths::config(home.path());
    let text = std::fs::read_to_string(&cfg).unwrap() + "[envs]\nruntime = \"venv\"\ntimeout_secs = 60\n";
    std::fs::write(&cfg, text).unwrap();
    std::fs::create_dir_all(agentsuite_core::paths::workspaces(home.path()).join("demo")).unwrap();
    let d = DaemonGuard::start_in(&agentsuite_tests::bins(false).daemon, home.path());
    let h = d.home.as_path();
    ok(h, &["search", "anything"]); // the cli agent exists from here on
    let grant = serde_json::json!({"grant": ["env:exec", "files:demo"]});
    let rt = tokio::runtime::Runtime::new().unwrap();
    let r = rt.block_on(reqwest::Client::new().post(format!("http://{}/api/agents/cli/scopes", d.addr)).bearer_auth(&d.token).json(&grant).send()).unwrap();
    assert!(r.status().is_success(), "{}", r.status());
    let runtime = json(h, &["env", "list"])["runtime"].as_str().unwrap_or_default().to_string();
    if runtime.starts_with("none") {
        return eprintln!("skipped: {runtime} (needs Python 3 or uv on PATH)");
    }
    let made = json(h, &["env", "create", "py"]);
    ok(h, &["env", "job", made["job"].as_str().unwrap()]);

    let exec = |args: &[&str]| {
        let mut a = vec!["env", "exec", "py", "--project", "demo"];
        a.extend(args);
        run(h, &a)
    };
    let failed = exec(&["python", "-c", "import sys; print('boom'); sys.exit(3)"]);
    let out = String::from_utf8_lossy(&failed.stdout);
    assert_eq!(failed.status.code(), Some(3), "{out}{}", String::from_utf8_lossy(&failed.stderr));
    assert!(out.contains("boom") && out.contains("exit code 3"), "{out}");
    let flags = exec(&["--json", "--", "python", "-c", "import sys; print(sys.argv[1:])", "--verbose", "--json"]);
    let v: Value = serde_json::from_slice(&flags.stdout).unwrap();
    assert_eq!((flags.status.code(), v["state"].as_str(), v["exit_code"].as_i64()), (Some(0), Some("done"), Some(0)), "{v}");
    assert!(v["output"].as_str().unwrap().contains("['--verbose', '--json']"), "{v}");
    let missing = exec(&["no_such_program_xyz", "arg"]);
    assert_eq!(missing.status.code(), Some(1), "{}", String::from_utf8_lossy(&missing.stdout));
    let taught = exec(&["pip", "install", "--upgrade", "numpy"]);
    assert_eq!(taught.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&taught.stderr).contains("a command's own --flags go after --"));
}
