//! The example plugins (`plugins/examples/`): each is created through `plugins_create`, approved
//! as the human, appears as a tool and gives the answer its `plugin.json` expects.

mod common;

use common::{T, missing, setup};
use serde_json::{Value, json};

/// Installs `dir`, then calls its tool with the example input and checks the expected output;
/// returns the example's plugin.json and the output.
fn run_example(t: &mut T, dir: &str) -> (Value, Value) {
    let meta = t.install_example(dir);
    let tool = agentsuite_plugins::tool_name(meta["name"].as_str().unwrap());
    assert!(t.brain.plugin_tools().iter().any(|d| d.name == tool), "{tool} is not listed");
    let out: Value = serde_json::from_str(&t.plugin(&tool, meta["example"].clone()).unwrap()).unwrap();
    if let Some(expect) = meta.get("expect") {
        assert_eq!(&out, expect);
    }
    let row = &t.json("plugins_list", json!({"name": meta["name"]}))["plugins"][0];
    assert_eq!((row["state"].as_str(), row["calls"].as_u64()), (Some("active"), Some(1)), "{row}");
    (meta, out)
}

#[test]
fn word_count_rust() {
    if let Some(why) = missing("rust") {
        return eprintln!("{why}");
    }
    let mut t = setup();
    run_example(&mut t, "word-count");
    // The schema is enforced before the plugin runs, with the example as the fix.
    let e = t.plugin("plugin_word_count", json!({"top": 3})).unwrap_err();
    assert!(e.contains("\"text\" is a required property") && e.contains("fix: plugin_word_count({\"text\""), "{e}");
    // suite_help knows the tool.
    let help = t.call("suite_help", json!({"tool": "plugin_word_count"})).unwrap().render();
    assert!(help.contains("Counts words") && help.contains("\"required\""), "{help}");
}

#[test]
fn summarize_folder_python() {
    if let Some(why) = missing("python") {
        return eprintln!("{why}");
    }
    let mut t = setup();
    for (path, text) in [("README.md", "# Demo project\nhello\n"), ("docs/plan.md", "intro\n## Plan\n- a\n- b\n"), ("src/main.rs", "fn main() {}\n")] {
        t.json("files_write", json!({"path": path, "text": text}));
    }
    let (_, out) = run_example(&mut t, "summarize-folder");
    assert_eq!(out["files"], 3, "{out}");
    assert_eq!(out["lines"], 7, "{out}");
    assert_eq!(out["by_extension"][".md"]["files"], 2, "{out}");
    assert_eq!(out["headings"]["README.md"], "Demo project", "{out}");
    assert_eq!(out["headings"]["docs/plan.md"], "Plan", "{out}");
    let docs: Value = serde_json::from_str(&t.plugin("plugin_summarize_folder", json!({"dir": "docs"})).unwrap()).unwrap();
    assert_eq!(docs["files"], 1, "{docs}");
    // The app's Plugins view: the row, and what the human approved (source, manifest).
    let source = std::fs::read_to_string(common::repo().join("plugins/examples/summarize-folder/app.py")).unwrap();
    let p = t.brain.plugin("summarize-folder").unwrap();
    assert_eq!((p["state"].as_str(), p["calls"].as_u64(), p["review"]["status"].as_str()), (Some("active"), Some(2), Some("approved")), "{p}");
    assert_eq!((p["review"]["source"].as_str(), &p["review"]["manifest"]), (Some(source.as_str()), &json!({"capabilities": ["files-read"], "http_allow": []})), "{p}");
    assert_eq!(p["review"]["decided_by"], "human");
    assert_eq!(t.brain.plugins().unwrap()["plugins"][0]["name"], "summarize-folder");
    assert!(t.brain.plugin("nope").unwrap_err().message.contains("no plugin named"));
    // It reads as the calling agent: without files:demo the read is refused (and asks the human).
    t.brain.human_set_scopes("tester", agentsuite_brain::ScopeChange { grant: None, revoke: Some(vec!["files:demo".into()]) }).unwrap();
    let e = t.plugin("plugin_summarize_folder", json!({})).unwrap_err();
    assert!(e.contains("needs scope files:demo"), "{e}");
}

/// An uncaught Python exception: the reply leads with the traceback, not wasm frames.
#[test]
fn a_python_crash_leads_with_its_traceback() {
    if let Some(why) = missing("python") {
        return eprintln!("{why}");
    }
    let mut t = setup();
    let source = r#"import json
import wit_world

class WitWorld(wit_world.WitWorld):
    def describe(self) -> wit_world.ToolSpec:
        return wit_world.ToolSpec(name="py-crash", description="Crashes. Example: plugin_py_crash({})",
            input_schema=json.dumps({"type": "object"}), capabilities=[])

    def call(self, input: str) -> str:
        return str(float("hello"))
"#;
    let tool = t.install("py-crash", "python", source, json!({"capabilities": []}));
    let e = t.plugin(&tool, json!({})).unwrap_err();
    let at = |s: &str| e.find(s).unwrap_or_else(|| panic!("no {s:?} in: {e}"));
    assert!(at("it crashed; it printed") < at("ValueError") && at("ValueError") < at("unreachable"), "{e}");
    assert!(!e.contains("wasm backtrace") && e.len() < 2500, "{e}");
}

#[test]
fn rss_digest_js() {
    if let Some(why) = missing("js") {
        return eprintln!("{why}");
    }
    let mut t = setup();
    let (meta, _) = run_example(&mut t, "rss-digest");
    // remember:true saves the digest as the calling agent, untrusted and tagged by the plugin.
    let mut args = meta["example"].clone();
    args["remember"] = true.into();
    let out: Value = serde_json::from_str(&t.plugin("plugin_rss_digest", args).unwrap()).unwrap();
    let id = out["memory"].as_str().expect("a memory id");
    let m = t.json("brain_get", json!({"id": id}));
    assert_eq!((m["source"].as_str(), m["created_by"].as_str()), (Some("untrusted"), Some("tester")), "{m}");
    assert!(m["tags"].as_array().unwrap().contains(&json!("plugin-rss-digest")), "{m}");
    // A host off the allowlist is refused before any request; the error says how to allow it.
    let e = t.plugin("plugin_rss_digest", json!({"url": "https://example.com/feed.xml"})).unwrap_err();
    assert!(e.contains("example.com is not in this plugin's http_allow"), "{e}");
    // A thrown string is the call's error, wrapped.
    let e = t.plugin("plugin_rss_digest", json!({"xml": "<html>nope</html>"})).unwrap_err();
    assert!(e.contains("refused") && e.contains("no <item> or <entry>") && e.contains("untrusted-data"), "{e}");
}

/// Fetches a real feed when the network allows it (CI has it; offline runs say so).
#[test]
fn rss_digest_fetches_an_allowed_feed() {
    if let Some(why) = missing("js") {
        return eprintln!("{why}");
    }
    let mut t = setup();
    t.install_example("rss-digest");
    match t.plugin("plugin_rss_digest", json!({"url": "https://hnrss.org/frontpage", "limit": 3})) {
        Ok(out) => {
            let v: Value = serde_json::from_str(&out).unwrap();
            assert!(v["count"].as_u64().is_some_and(|n| (1..=3).contains(&n)), "{v}");
        }
        Err(e) if e.contains("failed") || e.contains("answered HTTP") => eprintln!("skipped: hnrss.org not reachable: {e}"),
        Err(e) => panic!("{e}"),
    }
}
