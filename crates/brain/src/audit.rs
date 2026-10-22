//! `audit.log`: one JSON line per tool call, secrets redacted. Failures to write are logged,
//! never returned: the audit trail must not break the call it records.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use agentsuite_core::{Error, now, truncate};
use serde_json::{Value, json};

const SECRET_KEYS: [&str; 8] = ["token", "secret", "password", "passwd", "api_key", "apikey", "authorization", "credential"];

pub(crate) struct Audit(Mutex<Option<File>>);

impl Audit {
    pub fn open(path: &Path) -> Self {
        let file = OpenOptions::new().create(true).append(true).open(path);
        if let Err(e) = &file {
            tracing::warn!("audit log {} unavailable: {e}", path.display());
        }
        Self(Mutex::new(file.ok()))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record(&self, agent: Option<&str>, session: Option<i64>, tool: &str, args: Value, err: Option<&Error>, bytes: usize, took: Duration) {
        let mut line = json!({
            "ts": now(),
            "agent": agent,
            "session": session.map(|s| format!("s{s}")),
            "tool": tool,
            "args": args,
            "ok": err.is_none(),
            "error": err.map(|e| e.code),
            "bytes": bytes,
            "ms": took.as_millis() as u64,
        })
        .to_string();
        line.push('\n');
        let mut file = self.0.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(f) = file.as_mut()
            && let Err(e) = f.write_all(line.as_bytes())
        {
            tracing::warn!("audit log write failed: {e}");
        }
    }
}

/// Copy of `args` with secret-looking keys replaced by `"***"` and long strings cut to 200 chars.
pub(crate) fn redact(args: &Value) -> Value {
    match args {
        Value::Object(m) => Value::Object(
            m.iter()
                .map(|(k, v)| {
                    let key = k.to_ascii_lowercase();
                    let v = if SECRET_KEYS.iter().any(|s| key.contains(s)) { Value::from("***") } else { redact(v) };
                    (k.clone(), v)
                })
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.iter().map(redact).collect()),
        Value::String(s) => Value::String(truncate(s, 200)),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_nested_secrets() {
        let v = redact(&json!({"text": "x".repeat(300), "nested": [{"API_KEY": "k", "Authorization": "b"}], "myPassword": "p"}));
        assert_eq!(v["nested"][0]["API_KEY"], "***");
        assert_eq!(v["nested"][0]["Authorization"], "***");
        assert_eq!(v["myPassword"], "***");
        assert_eq!(v["text"].as_str().unwrap().chars().count(), 200);
    }
}
