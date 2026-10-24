//! The host imports a plugin may declare. Brain and workspace imports go through
//! `Brain::call_inner` with the calling agent's context, so its scopes, write limit, audit and
//! timeline apply as if it had called the tool itself; `files-write` is the plugin's own folder;
//! `http-fetch` is [`crate::fetch`].

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use agentsuite_brain::Reply;
use agentsuite_core::untrusted;
use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;
use serde_json::{Value, json};

use crate::Cap;
use crate::fetch::Fetcher;
use crate::runtime::Host;
use crate::runtime::agentsuite::plugin::{brain_remember, brain_search, files_read, files_write, http_fetch, log};

/// Most bytes `files-read.read` returns, and one file of the plugin's folder may hold.
const READ_MAX: usize = 1 << 20;
const DATA_FILE_MAX: usize = 10 << 20;
const DATA_TOTAL_MAX: u64 = 50 << 20;

/// What one plugin may reach: its declared capabilities, its folder and its allowlist.
pub(crate) struct Sandbox {
    pub name: String,
    pub caps: Vec<Cap>,
    /// `<home>/plugins/<name>/data`.
    pub data: PathBuf,
    pub allow: Vec<String>,
    pub fetcher: Arc<Fetcher>,
}

impl Host {
    /// Calls `tool` as the calling agent; its error (with the fix line) becomes the plugin's.
    fn tool(&mut self, tool: &str, args: Value) -> Result<Value, String> {
        match self.brain.call_inner(&mut self.ctx, tool, args) {
            Ok(Reply::Json(v)) => Ok(v),
            Ok(Reply::Text(t)) => Ok(Value::String(t)),
            Err(e) => Err(e.to_string()),
        }
    }
}

impl brain_search::Host for Host {
    fn search(&mut self, query: String, limit: u32) -> Result<String, String> {
        self.tool("brain_search", json!({"query": query, "limit": limit.clamp(1, 25)})).map(|v| v.to_string())
    }
}

impl brain_remember::Host for Host {
    fn remember(&mut self, title: String, text: String, mut tags: Vec<String>) -> Result<String, String> {
        tags.push(format!("plugin-{}", self.sandbox.name));
        let mut args = json!({"text": text, "tags": tags, "untrusted": true});
        if !title.trim().is_empty() {
            args["title"] = title.into();
        }
        let v = self.tool("brain_remember", args)?;
        Ok(v["id"].as_str().unwrap_or_default().to_string())
    }
}

impl files_read::Host for Host {
    fn list_files(&mut self, dir: String) -> Result<Vec<String>, String> {
        let mut args = json!({"glob": "*", "limit": 200});
        if !dir.trim().is_empty() {
            args["dir"] = dir.into();
        }
        let v = self.tool("files_list", args)?;
        Ok(v["entries"].as_array().into_iter().flatten().filter(|e| e["kind"] == "file").filter_map(|e| e["path"].as_str().map(String::from)).collect())
    }

    fn read(&mut self, path: String) -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        let mut offset = 0u64;
        loop {
            let v = self.tool("files_read", json!({"path": path, "offset": offset, "limit": 64000}))?;
            if let Some(t) = v["text"].as_str() {
                let inner = t.strip_prefix(untrusted::OPEN).and_then(|t| t.strip_suffix(untrusted::CLOSE)).unwrap_or(t);
                out.extend_from_slice(inner.strip_prefix('\n').and_then(|t| t.strip_suffix('\n')).unwrap_or(inner).as_bytes());
            } else if let Some(b) = v["base64"].as_str() {
                out.extend(BASE64_STANDARD.decode(b).map_err(|e| format!("files_read sent bad base64: {e}"))?);
            }
            match v["next_offset"].as_u64() {
                Some(n) if out.len() < READ_MAX => offset = n,
                Some(_) => return Err(format!("{path} is over {} MB, the most files-read returns", READ_MAX >> 20)),
                None => return Ok(out),
            }
        }
    }
}

impl files_write::Host for Host {
    fn write(&mut self, path: String, data: Vec<u8>) -> Result<(), String> {
        let root = &self.sandbox.data;
        let full = data_path(root, &path)?;
        if data.len() > DATA_FILE_MAX {
            return Err(format!("{path}: {} bytes; a file of the plugin's folder holds at most {} MB", data.len(), DATA_FILE_MAX >> 20));
        }
        let old = fs::metadata(&full).map(|m| m.len()).unwrap_or(0);
        if folder_size(root).saturating_sub(old) + data.len() as u64 > DATA_TOTAL_MAX {
            return Err(format!("the plugin's folder would hold over {} MB", DATA_TOTAL_MAX >> 20));
        }
        let parent = full.parent().expect("data_path has a parent");
        fs::create_dir_all(parent).map_err(|e| format!("{path}: {e}"))?;
        inside(root, parent)?;
        let mut tmp = tempfile::NamedTempFile::new_in(parent).map_err(|e| format!("{path}: {e}"))?;
        tmp.write_all(&data).map_err(|e| format!("{path}: {e}"))?;
        tmp.persist(&full).map(drop).map_err(|e| format!("{path}: {}", e.error))
    }

    fn read(&mut self, path: String) -> Result<Vec<u8>, String> {
        let full = data_path(&self.sandbox.data, &path)?;
        if let Some(parent) = full.parent().filter(|p| p.exists()) {
            inside(&self.sandbox.data, parent)?;
        }
        fs::read(&full).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => format!("{path}: no such file in the plugin's folder"),
            _ => format!("{path}: {e}"),
        })
    }
}

impl http_fetch::Host for Host {
    fn fetch(&mut self, url: String) -> Result<http_fetch::Response, String> {
        let s = self.sandbox.clone();
        let res = s.fetcher.get(&url, &s.allow, self.deadline);
        self.push_log(&match &res {
            Ok(r) => format!("http-fetch {url}: {} ({} bytes)", r.status, r.body.len()),
            Err(e) => format!("http-fetch {url}: {e}"),
        });
        res
    }
}

impl log::Host for Host {
    fn log(&mut self, message: String) {
        self.push_log(&message);
    }
}

/// `root` joined with `rel`, a plain relative path: parts of letters, digits, `.`, `_` and `-`,
/// no `.`/`..` parts, no Windows device names, at most 200 chars. Existing parts that are links
/// are refused.
pub(crate) fn data_path(root: &Path, rel: &str) -> Result<PathBuf, String> {
    let refuse = |why: &str| Err(format!("'{rel}' is refused: {why}; use a relative path like cache/items.json inside the plugin's folder"));
    if rel.is_empty() || rel.len() > 200 {
        return refuse("empty or over 200 chars");
    }
    let mut full = root.to_path_buf();
    for part in rel.split(['/', '\\']) {
        if part.is_empty() || part == "." || part == ".." {
            return refuse("empty, . or .. parts");
        }
        if !part.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)) || part.ends_with('.') {
            return refuse("only letters, digits, '.', '_' and '-' in names, not ending in '.'");
        }
        let stem = part.split('.').next().unwrap_or_default().to_ascii_uppercase();
        let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
            || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.as_bytes()[3].is_ascii_digit());
        if device {
            return refuse("a Windows device name");
        }
        full.push(part);
        if fs::symlink_metadata(&full).is_ok_and(|m| m.file_type().is_symlink()) {
            return refuse("a link");
        }
    }
    Ok(full)
}

/// Fails unless `dir`, links resolved, is inside `root` (a junction planted by hand).
fn inside(root: &Path, dir: &Path) -> Result<(), String> {
    let (Ok(r), Ok(d)) = (fs::canonicalize(root), fs::canonicalize(dir)) else {
        return Err("the plugin's folder cannot be resolved".into());
    };
    if d.starts_with(&r) { Ok(()) } else { Err("that path leads out of the plugin's folder".into()) }
}

/// Bytes in the plugin's folder (links not followed).
fn folder_size(root: &Path) -> u64 {
    let mut total = 0;
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in fs::read_dir(&d).into_iter().flatten().flatten() {
            match e.file_type() {
                Ok(t) if t.is_dir() => stack.push(e.path()),
                Ok(t) if t.is_file() => total += e.metadata().map(|m| m.len()).unwrap_or(0),
                _ => {}
            }
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_paths_stay_inside() {
        let root = Path::new("/data");
        assert_eq!(data_path(root, "cache/a.json").unwrap(), Path::new("/data/cache/a.json"));
        for bad in [
            "", "..", "../brain.db", "a/../../b", "/etc/passwd", "C:/Windows/win.ini", "C:x", "\\\\server\\share", "a//b", "./a", "a/./b",
            "CON", "nul.txt", "com1", "LPT9.log", "a.", "a b", "a:stream", "x\0y", "\u{e9}t\u{e9}",
        ] {
            assert!(data_path(root, bad).is_err(), "{bad:?} was accepted");
        }
    }
}
