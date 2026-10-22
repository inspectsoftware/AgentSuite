//! `docs/TOOLS.md` is generated from the brain's tool docs and schemas. This test fails when the
//! file is stale; `UPDATE_TOOLS_MD=1 cargo test -p agentsuite-tests --test tools_md` rewrites it.

use std::path::Path;

use agentsuite_brain::{ResourceDoc, prompts, resource_templates, resources, tools};
use serde_json::Value;

/// Type of one schema property, e.g. `string`, `integer 1-5`, `string[]`, `(string | object)[]`.
fn type_of(p: &Value) -> String {
    if let Some(any) = p["anyOf"].as_array() {
        return format!("({})", any.iter().map(type_of).collect::<Vec<_>>().join(" \\| "));
    }
    let t = p["type"].as_str().unwrap_or("any");
    let mut s = match t {
        "array" => format!("{}[]", type_of(&p["items"])),
        _ => t.to_string(),
    };
    if let Some(e) = p["enum"].as_array() {
        s += &format!(": {}", e.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "));
    }
    if let (Some(lo), Some(hi)) = (p["minimum"].as_i64(), p["maximum"].as_i64()) {
        s += &format!(" {lo}-{hi}");
    }
    s
}

/// The object schema inside a property, if it is an object or a list of objects.
fn object_of(p: &Value) -> Option<&Value> {
    let item = if p["type"] == "array" { &p["items"] } else { p };
    match item["anyOf"].as_array() {
        Some(any) => any.iter().find(|s| s["type"] == "object"),
        None => (item["type"] == "object").then_some(item),
    }
}

/// Table rows for an object schema's properties; nested objects get `parent[].child` rows.
fn rows(schema: &Value, prefix: &str, out: &mut String) {
    let required: Vec<&str> = schema["required"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    let Some(props) = schema["properties"].as_object() else { return };
    let mut props: Vec<_> = props.iter().collect();
    props.sort_by_key(|(name, _)| !required.contains(&name.as_str()));
    for (name, p) in props {
        let desc = p["description"].as_str().unwrap_or_default().replace('|', "\\|");
        let req = if required.contains(&name.as_str()) { "yes" } else { "" };
        out.push_str(&format!("| `{prefix}{name}` | {} | {req} | {desc} |\n", type_of(p)));
        if let Some(obj) = object_of(p) {
            let sub = if p["type"] == "array" { format!("{prefix}{name}[].") } else { format!("{prefix}{name}.") };
            rows(obj, &sub, out);
        }
    }
}

/// Demotes Markdown headings by one level so tool help nests under the tool's heading.
fn nest(help: &str) -> String {
    help.lines().map(|l| if l.starts_with('#') { format!("#{l}") } else { l.to_string() }).collect::<Vec<_>>().join("\n")
}

fn resource_rows(list: &[ResourceDoc]) -> String {
    list.iter().map(|r| format!("| `{}` | {} | {} |\n", r.uri, r.mime_type, r.description)).collect()
}

fn render() -> String {
    let tools = tools();
    let mut md = String::from(
        "# AgentSuite tools\n\n\
         Generated from the tool docs and JSON schemas in `crates/brain/src/docs.rs` by `tests/tests/tools_md.rs`. \
         Do not edit by hand; regenerate with `UPDATE_TOOLS_MD=1 cargo test -p agentsuite-tests --test tools_md`.\n\n\
         Wire names use underscores; the spec's dotted names map 1:1 and are accepted too (`brain.search` = `brain_search`). \
         Every tool except `session_start` and `suite_help` needs an open session. Errors are tool results with `isError: true` \
         and the text `<what went wrong>\\nfix: <exact call>`.\n\n",
    );
    md += "| Tool | Spec name | Read-only | Destructive |\n| --- | --- | --- | --- |\n";
    for t in &tools {
        md += &format!("| [`{0}`](#{0}) | `{1}` | {2} | {3} |\n", t.name, t.name.replacen('_', ".", 1), yes(t.read_only), yes(t.destructive));
    }
    for t in &tools {
        md += &format!("\n## {}\n\n**{}** · spec name `{}`\n\n{}\n\n", t.name, t.title, t.name.replacen('_', ".", 1), t.description);
        md += "| Argument | Type | Required | Description |\n| --- | --- | --- | --- |\n";
        rows(&t.input_schema, "", &mut md);
        md += &format!("\n{}\n", nest(t.help).trim_end());
    }
    md += "\n## Resources\n\n| URI | Type | Description |\n| --- | --- | --- |\n";
    md += &resource_rows(&resources());
    md += "\nTemplates (`{id}` is an entity id like `e7`, or a name; URL-encode spaces as `%20`):\n\n| URI | Type | Description |\n| --- | --- | --- |\n";
    md += &resource_rows(&resource_templates());
    md += "\n## Prompts\n\n| Prompt | Arguments | Description |\n| --- | --- | --- |\n";
    for p in prompts() {
        let args: Vec<String> = p.args.iter().map(|(n, d, req)| format!("`{n}`{}: {d}", if *req { " (required)" } else { "" })).collect();
        md += &format!("| `{}` | {} | {} |\n", p.name, if args.is_empty() { "none".into() } else { args.join("; ") }, p.description);
    }
    md
}

fn yes(b: bool) -> &'static str {
    if b { "yes" } else { "no" }
}

#[test]
fn tools_md_is_current() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../docs/TOOLS.md");
    let want = render();
    if std::env::var_os("UPDATE_TOOLS_MD").is_some_and(|v| v == "1") {
        std::fs::write(&path, &want).unwrap();
        return;
    }
    let have = std::fs::read_to_string(&path).unwrap_or_default().replace("\r\n", "\n");
    assert!(have == want, "docs/TOOLS.md is stale; regenerate it: UPDATE_TOOLS_MD=1 cargo test -p agentsuite-tests --test tools_md");
}
