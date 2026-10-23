//! The brain's `fix:` lines name MCP calls (`files_read({"path":"a.md","project":"demo"})`).
//! A REST client should be able to follow them as written, so each call becomes the `/v1`
//! request that does the same: the first route in [`OPS`] that can carry its arguments, else
//! `POST /v1/call/<tool>`.

use serde_json::{Map, Value};

use crate::{Body, Kind, OPS, Op, tool_doc};

/// `fix` with every embedded tool call rewritten as a `/v1` request. `session` fills the path
/// of `POST /v1/sessions/{id}/end`.
pub(crate) fn rest(fix: &str, session: Option<i64>) -> String {
    let mut out = String::with_capacity(fix.len());
    let mut i = 0;
    while let Some(c) = fix[i..].chars().next() {
        let word_start = !out.ends_with(|p: char| p.is_ascii_alphanumeric() || p == '_');
        if let Some((tool, args, len)) = word_start.then(|| call_at(&fix[i..])).flatten() {
            out += &request(tool, args, session);
            i += len;
        } else {
            out.push(c);
            i += c.len_utf8();
        }
    }
    out
}

/// `tool({...})` at the start of `s`: the tool, its arguments and the length of the call.
fn call_at(s: &str) -> Option<(&str, Map<String, Value>, usize)> {
    let name_len = s.find(|c: char| !(c.is_ascii_lowercase() || c == '_'))?;
    let tool = &s[..name_len];
    let rest = s[name_len..].strip_prefix('(')?;
    tool_doc(tool)?;
    let mut it = serde_json::Deserializer::from_str(rest).into_iter::<Map<String, Value>>();
    let args = it.next()?.ok()?;
    let used = it.byte_offset();
    let tail = &rest[used..];
    let pad = tail.len() - tail.trim_start().len();
    tail[pad..].starts_with(')').then_some((tool, args, name_len + 1 + used + pad + 1))
}

/// The `/v1` request that runs `tool` with `args`: `METHOD /path?query {body}`.
pub(crate) fn request(tool: &str, args: Map<String, Value>, session: Option<i64>) -> String {
    OPS.iter()
        .filter(|op| op.tool == tool && op.kind != Kind::Call)
        .find_map(|op| render(op, args.clone(), session))
        .unwrap_or_else(|| format!("POST /v1/call/{tool} {}", Value::Object(args)))
}

/// `op` carrying `args`, when it can: every path parameter given (an id of the right kind),
/// its fixed arguments matching, and everything else fitting its query or body.
fn render(op: &Op, mut a: Map<String, Value>, session: Option<i64>) -> Option<String> {
    if !op.fixed.is_empty() {
        let Ok(Value::Object(fixed)) = serde_json::from_str::<Value>(op.fixed) else { return None };
        for (k, v) in fixed {
            (a.remove(&k)? == v).then_some(())?;
        }
    }
    let mut path = String::new();
    for seg in op.path.split('/').skip(1) {
        path.push('/');
        let Some(name) = seg.strip_prefix('{').and_then(|s| s.strip_suffix('}')) else {
            path += seg;
            continue;
        };
        let name = name.trim_start_matches('*');
        let value = match (op.kind, name) {
            (Kind::SessionEnd, _) => session.map_or("<session>".into(), |s| format!("s{s}")),
            (_, "id") if op.id_list => match a.remove("ids")? {
                Value::Array(ids) if ids.len() == 1 => ids[0].as_str()?.to_string(),
                _ => return None,
            },
            _ => match a.remove(name)? {
                Value::String(s) => s,
                _ => return None,
            },
        };
        if let Some(kind) = op.id_kind
            && name == "id"
            && !value.starts_with(kind)
        {
            return None;
        }
        path += &path_value(name, &value);
    }
    // On a PUT, If-Match alone means replace.
    if op.body == Body::File && a.contains_key("if_match") && a.get("mode").is_some_and(|m| m == "overwrite") {
        a.remove("mode");
    }
    let mut query = Vec::new();
    for name in op.query {
        if let Some(v) = a.remove(*name) {
            let v = match v {
                Value::String(s) => s,
                Value::Array(items) => items.iter().map(|i| i.as_str().map_or_else(|| i.to_string(), String::from)).collect::<Vec<_>>().join(","),
                other => other.to_string(),
            };
            query.push(format!("{name}={}", encode(&v)));
        }
    }
    let mut out = format!("{} {path}", op.method);
    if !query.is_empty() {
        out += &format!("?{}", query.join("&"));
    }
    match op.body {
        Body::Args if a.keys().all(|k| !op.omit.contains(&k.as_str())) => {
            if !a.is_empty() {
                out += &format!(" {}", Value::Object(a));
            }
        }
        Body::Item(list) if a.len() == 1 => match a.remove(list)? {
            Value::Array(mut items) if items.len() == 1 => out += &format!(" {}", items.remove(0)),
            _ => return None,
        },
        Body::File => {
            let content = [a.remove("text"), a.remove("base64")].into_iter().flatten().count();
            let etag = a.remove("if_match");
            (content == 1 && a.is_empty()).then_some(())?;
            out += &match etag {
                None => " (body: the content)".to_string(),
                Some(Value::String(e)) => format!(" (body: the content; header If-Match: {e})"),
                Some(_) => return None,
            };
        }
        _ if a.is_empty() => {}
        _ => return None,
    }
    Some(out)
}

/// Path parameter `name` as it goes in a URL: encoded, but `path`'s slashes kept.
pub(crate) fn path_value(name: &str, value: &str) -> String {
    if name == "path" { value.split('/').map(encode).collect::<Vec<_>>().join("/") } else { encode(value) }
}

/// Percent-encodes what a URL path segment or query value cannot carry as is.
fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~,:*<>@".contains(&b) {
            out.push(b as char);
        } else {
            out += &format!("%{b:02X}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_calls_become_the_rest_requests_that_do_the_same() {
        let cases = [
            (r#"files_read({"path":"notes/a b.md","project":"demo"}), then retry with its etag as if_match"#,
             "GET /v1/files/demo/notes/a%20b.md, then retry with its etag as if_match"),
            (r#"session_start({"agent_name":"codex","model":"<your model id>"})"#, r#"POST /v1/sessions {"agent_name":"codex","model":"<your model id>"}"#),
            (r#"brain_get({"id":"a7"}) shows its status"#, r#"POST /v1/call/brain_get {"id":"a7"} shows its status"#),
            (r#"brain_get({"id":"k3","history":true})"#, "GET /v1/tasks/k3?history=true"),
            (r#"brain_search({"query":"x y","kinds":["project","topic"]})"#, "GET /v1/brain/search?query=x%20y&kinds=project,topic"),
            (r#"brain_forget({"ids":["m12"],"reason":"...","restore":true}) restores it"#, r#"POST /v1/memories/m12/restore {"reason":"..."} restores it"#),
            (r#"brain_forget({"ids":["e3"],"reason":"x"})"#, r#"POST /v1/call/brain_forget {"ids":["e3"],"reason":"x"}"#),
            (r#"tasks_claim({"id":"k1","release":true})"#, "DELETE /v1/tasks/k1/claim"),
            (r#"brain_link({"entities":[{"name":"x","kind":"project"}]}) creates it"#, r#"POST /v1/entities {"kind":"project","name":"x"} creates it"#),
            (r#"suite_help({}) lists every tool"#, "GET /v1/help lists every tool"),
            ("session_end({\"summary\":\"done\"})", r#"POST /v1/sessions/s4/end {"summary":"done"}"#),
            (r#"files_read({"path":"a.md","project":"demo"}), then files_write({"path":"a.md","project":"demo","text":"...","if_match":"<etag>"})"#,
             "GET /v1/files/demo/a.md, then PUT /v1/files/demo/a.md (body: the content; header If-Match: <etag>)"),
            (r#"files_write({"path":"a.md","project":"demo","text":"x","mode":"append"})"#, "PUT /v1/files/demo/a.md?mode=append (body: the content)"),
            (r#"files_write({"path":"logo.png","base64":"iVBO"})"#, r#"POST /v1/call/files_write {"base64":"iVBO","path":"logo.png"}"#),
            ("retry in 3s; xbrain_get({}) and brain_get(broken", "retry in 3s; xbrain_get({}) and brain_get(broken"),
        ];
        for (fix, want) in cases {
            assert_eq!(rest(fix, Some(4)), want, "{fix}");
        }
    }
}
