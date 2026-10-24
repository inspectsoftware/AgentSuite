//! Project workspaces: `files_read`, `files_write`, `files_list`, `files_search` over
//! `<home>/workspaces/<project-slug>/`. Every path is checked before it touches the disk (relative,
//! no `..`, no drive letters, streams or Windows device names, and its real location, links
//! resolved, stays inside the root). Writes never clobber (etag = sha256, `if_match`), keep the
//! previous content in `file_versions` and index text for search. File text is untrusted data:
//! it is always returned wrapped, whoever wrote it.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};

use agentsuite_core::{Error, ErrorCode, ItemId, Result, fmt_ts, now, paths, slug, truncate, untrusted};
use agentsuite_store::{Store, db_err, rusqlite};
use base64::prelude::{BASE64_STANDARD, Engine};
use rusqlite::{Connection, OptionalExtension, params};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::docs::Req;
use crate::util::{self, Who};
use crate::{Brain, Ctx, Reply, search};

pub(crate) const READ_EXAMPLE: &str = r#"files_read({"path":"notes/plan.md"})"#;
pub(crate) const WRITE_EXAMPLE: &str = r##"files_write({"path":"notes/plan.md","text":"# Plan\n- ship v1\n"})"##;
pub(crate) const LIST_EXAMPLE: &str = r#"files_list({"dir":"src","glob":"*.rs"})"#;
pub(crate) const SEARCH_EXAMPLE: &str = r#"files_search({"query":"retry backoff","glob":"src/**"})"#;

/// Longest relative path, in chars (leaves room under Windows' 260 for the root).
const PATH_MAX: usize = 240;
/// Largest file a workspace holds, `files_read` reads or a device transfer carries.
pub const FILE_MAX: u64 = 10 * 1024 * 1024;
/// Most bytes one `files_write` carries (MCP messages stay reasonable); `/v1` bodies may carry a
/// whole file (`Ctx::allow_large_writes`).
const WRITE_MAX: usize = 1024 * 1024;
/// Text files up to this size are full-text indexed.
const FTS_MAX: usize = 1024 * 1024;
const READ_DEFAULT: usize = 8_000;
const READ_MAX: usize = 64_000;
/// Most raw bytes of a binary file per `files_read` (64 KB as base64).
const BINARY_MAX: usize = 48 * 1024;
// ponytail: whole previous contents, so a 10 MB log appended to often keeps ~100 MB; store
// deltas for appends if that shows up.
const VERSIONS_KEPT: i64 = 10;
/// Most entries one listing or index pass walks.
// ponytail: a walk per files_search/glob listing, capped; the watcher keeps big trees current.
const WALK_MAX: usize = 10_000;
/// Suffix of the temp file a write renames into place; never listed or indexed.
pub(crate) const TMP: &str = ".agentsuite-tmp";
/// Most files, and bytes, one indexing transaction takes: a big pass lets other writers in
/// between.
const CHUNK_FILES: usize = 64;
const CHUNK_BYTES: usize = 8 * 1024 * 1024;
/// What `highlight()` puts around matched words in `files_search` (private-use characters, not
/// found in ordinary text).
const MARK: char = '\u{E000}';
const MARK_END: char = '\u{E001}';

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Read {
    /// Path inside the workspace, e.g. "src/main.rs".
    pub path: String,
    /// Project id (e7) or name; default: the session's project.
    pub project: Option<String>,
    /// Start here: a char offset (text) or byte offset (binary), from next_offset.
    pub offset: Option<u64>,
    /// Chars to return, default 8000, max 64000 (binary: bytes, max 49152).
    #[schemars(range(min = 1, max = 64000))]
    pub limit: Option<u32>,
    /// An older version files_write kept (the version its reply gave); default: the file now.
    pub version: Option<i64>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Write {
    /// Path inside the workspace; folders are created as needed.
    pub path: String,
    /// The content as text (max 1 MB).
    pub text: Option<String>,
    /// Or the content as base64, for binary files.
    pub base64: Option<String>,
    /// Project id (e7) or name; default: the session's project.
    pub project: Option<String>,
    /// create (fails if it exists; default without if_match), overwrite (default with if_match) or append.
    pub mode: Option<Mode>,
    /// The etag files_read returned: the write fails if the file changed since.
    pub if_match: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Mode {
    Create,
    Overwrite,
    Append,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct List {
    /// Project id (e7) or name; default: the session's project.
    pub project: Option<String>,
    /// Folder to list; default: the workspace root.
    pub dir: Option<String>,
    /// Lists recursively: "*.rs" matches file names at any depth, "src/**/*.ts" paths under dir.
    pub glob: Option<String>,
    /// Default 50, max 200.
    #[schemars(range(min = 1, max = 200))]
    pub limit: Option<u32>,
    /// next_cursor from the previous page.
    pub cursor: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Search {
    /// Words to find in file text and paths.
    pub query: String,
    /// Project id (e7) or name; default: the session's project.
    pub project: Option<String>,
    /// Only files whose path matches, e.g. "src/**" or "*.md".
    pub glob: Option<String>,
    /// Default 10, max 50.
    #[schemars(range(min = 1, max = 50))]
    pub limit: Option<u32>,
}

/// One project's workspace: its slug (the `files:<slug>` scope and folder name), the project
/// entity when there is one, and its root folder (created on the first write).
pub(crate) struct Workspace {
    pub slug: String,
    entity: Option<i64>,
    pub root: PathBuf,
}

/// The workspace a `files_*` request names, resolved once per call, so the scope check and the
/// I/O use the same folder whatever is renamed meanwhile. `None` for other tools.
pub(crate) fn workspace_of(b: &Brain, ctx: &Ctx, req: &Req) -> Result<Option<Workspace>> {
    let (project, tool) = match req {
        Req::FilesRead(r) => (r.project.as_deref(), "files_read"),
        Req::FilesWrite(r) => (r.project.as_deref(), "files_write"),
        Req::FilesList(r) => (r.project.as_deref(), "files_list"),
        Req::FilesSearch(r) => (r.project.as_deref(), "files_search"),
        _ => return Ok(None),
    };
    workspace(b, ctx, project, tool).map(Some)
}

/// `tool`'s call naming `project`, with the other arguments it needs, for fixes.
fn with_project(tool: &str, project: &str) -> String {
    let args = match tool {
        "files_list" => "",
        "files_search" => r#""query":"...","#,
        "env_exec" => r#""name":"...","cmd":"...","#,
        _ => r#""path":"...","#,
    };
    format!(r#"{tool}({{{args}"project":"{project}"}})"#)
}

/// Resolves the workspace a files call names: `project` (an entity id, or a name, which need
/// not be an entity yet), else the session's project. Reads need an existing project (an
/// entity or a folder), so a typo is not found instead of filing a scope request.
pub(crate) fn workspace(b: &Brain, ctx: &Ctx, project: Option<&str>, tool: &str) -> Result<Workspace> {
    let (name, entity) = b.0.store.read(|c| match project.map(str::trim) {
        Some(p) if p.parse::<ItemId>().is_ok() => util::resolve_entity(c, p).map(|(id, n)| (n, Some(id))),
        Some(p) if !p.is_empty() => Ok(match util::find_entity(c, p)? {
            Some((id, n)) => (n, Some(id)),
            None => (p.to_string(), None),
        }),
        Some(_) => Err(Error::invalid("project is empty").fix(with_project(tool, "webapp"))),
        None => match ctx.project_id {
            Some(id) => util::resolve_entity(c, &format!("e{id}")).map(|(id, n)| (n, Some(id))),
            None => Err(Error::invalid(format!("{tool} needs a project: this session has none and no project was passed"))
                .fix(format!(r#"{}, or session_start with "project""#, with_project(tool, "<project name or id>")))),
        },
    })?;
    let slug = slug(&name);
    if slug.is_empty() {
        return Err(Error::invalid(format!("project '{name}' has no letters or digits for a folder name")).fix(r#"pass a project like "webapp""#));
    }
    let root = paths::workspaces(&b.0.home).join(&slug);
    if entity.is_none() && tool != "files_write" && !root.is_dir() {
        return Err(Error::not_found(format!("no project '{name}': no project entity or workspace folder has that name"))
            .fix(r#"brain_search({"query":"...","kinds":["project"]}) finds the project's name"#));
    }
    Ok(Workspace { slug, entity, root })
}

/// Checks and normalizes a workspace-relative path: `/` and `\` both separate, empty and `.`
/// parts drop out. Anything that could leave the root or alias another file on Windows is
/// refused. Returns the path with `/` separators.
pub(crate) fn clean_path(p: &str, example: &str) -> Result<String> {
    let bad = |why: String| {
        Error::invalid(format!("path '{}' {why}", truncate(&p.escape_debug().to_string(), 80)))
            .fix(format!("use a plain relative path like \"notes/plan.md\": {example}"))
    };
    if p.chars().any(char::is_control) {
        return Err(bad("contains NUL or control characters".into()));
    }
    let norm = p.replace('\\', "/");
    if norm.starts_with('/') {
        return Err(bad("is absolute (or UNC); paths are relative to the project workspace".into()));
    }
    if norm.contains(':') {
        return Err(bad("contains ':' (drive letters and alternate data streams are not allowed)".into()));
    }
    let mut parts = Vec::new();
    for s in norm.split('/') {
        match s {
            "" | "." => continue,
            ".." => return Err(bad("contains '..'; paths must stay inside the workspace".into())),
            _ => {}
        }
        if s.ends_with('.') || s.ends_with(' ') {
            return Err(bad(format!("has a name ending in a dot or space ('{s}'); Windows drops those, so it would alias another file")));
        }
        if s.contains(['<', '>', '"', '|', '?', '*']) {
            return Err(bad("contains one of < > \" | ? *".into()));
        }
        if reserved(s) {
            return Err(bad(format!("uses the Windows device name '{s}'")));
        }
        parts.push(s);
    }
    if parts.is_empty() {
        return Err(bad("names no file".into()));
    }
    let out = parts.join("/");
    let n = out.chars().count();
    if n > PATH_MAX {
        return Err(bad(format!("is {n} chars; max {PATH_MAX}")));
    }
    Ok(out)
}

/// Windows device names (`CON`, `nul.txt`, `COM¹`...): opening one reaches a device, not a file.
fn reserved(seg: &str) -> bool {
    let stem = seg.split('.').next().unwrap_or(seg).trim_end().to_ascii_uppercase();
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$") {
        return true;
    }
    let num = stem.strip_prefix("COM").or_else(|| stem.strip_prefix("LPT"));
    num.is_some_and(|n| n.chars().count() == 1 && n.chars().all(|c| c.is_ascii_digit() || "¹²³".contains(c)))
}

/// The real location of `rel` under `root` (which exists): links and junctions in every
/// existing part are resolved, and the result must stay inside the root. Returns the full path
/// and the path relative to the root as the disk spells it (case on Windows), so one file has
/// one index key.
fn locate(root: &Path, rel: &str) -> Result<(PathBuf, String)> {
    let root = fs::canonicalize(root)?;
    let mut real = root.clone();
    let mut rest: Vec<&str> = Vec::new();
    for part in rel.split('/') {
        let next = real.join(part);
        if rest.is_empty() && fs::symlink_metadata(&next).is_ok() {
            real = fs::canonicalize(&next).map_err(|e| {
                Error::invalid(format!("'{rel}' goes through a link that cannot be followed ({e})")).fix("use a path without that link: files_list({}) shows the workspace")
            })?;
            if !real.starts_with(&root) {
                return Err(Error::new(ErrorCode::Forbidden, format!("'{rel}' leads outside the project workspace (through a link or junction)"))
                    .fix("use a path inside the workspace: files_list({}) shows it"));
            }
        } else {
            rest.push(part);
        }
    }
    let mut on_disk: Vec<String> = real.strip_prefix(&root).unwrap_or(Path::new("")).components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    on_disk.extend(rest.iter().map(|s| s.to_string()));
    let full = rest.iter().fold(real, |p, s| p.join(s));
    Ok((full, on_disk.join("/")))
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// Text means valid UTF-8 without NUL bytes; anything else is read and written as base64.
fn is_text(bytes: &[u8]) -> bool {
    !bytes.contains(&0) && std::str::from_utf8(bytes).is_ok()
}

pub(crate) fn mtime(m: &fs::Metadata) -> String {
    m.modified().map(|t| fmt_ts(t.into())).unwrap_or_default()
}

/// `2026-10-23T14:30:05Z`: second precision is plenty for a model.
fn short_ts(ts: &str) -> String {
    format!("{}Z", ts.get(..19).unwrap_or(ts))
}

fn io_err(what: &str, rel: &str) -> impl FnOnce(std::io::Error) -> Error {
    let msg = format!("cannot {what} '{rel}'");
    move |e| Error::internal(format!("{msg}: {e}")).fix("check the file is not open in another program, then retry")
}

fn not_found(ws: &Workspace, rel: &str) -> Error {
    let dir = rel.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
    Error::not_found(format!("no file '{rel}' in workspace '{}'", ws.slug))
        .fix(format!(r#"files_list({{"project":"{}","dir":"{dir}"}}) shows what is there"#, ws.slug))
}

pub(crate) fn read(b: &Brain, r: Read, ws: Workspace) -> Result<(Reply, String)> {
    let rel = clean_path(&r.path, READ_EXAMPLE)?;
    if let Some(v) = r.version {
        return read_version(b, &ws, &rel, v, &r);
    }
    if !ws.root.is_dir() {
        return Err(not_found(&ws, &rel));
    }
    let (full, rel) = locate(&ws.root, &rel)?;
    let meta = fs::metadata(&full).map_err(|_| not_found(&ws, &rel))?;
    if meta.is_dir() {
        return Err(Error::invalid(format!("'{rel}' is a folder")).fix(format!(r#"files_list({{"project":"{}","dir":"{rel}"}})"#, ws.slug)));
    }
    if meta.len() > FILE_MAX {
        return Err(Error::invalid(format!("'{rel}' is {} bytes; files_read reads files up to 10 MB", meta.len()))
            .fix(format!(r#"files_search({{"query":"...","project":"{}"}}) finds lines in indexed text files"#, ws.slug)));
    }
    let bytes = fs::read(&full).map_err(io_err("read", &rel))?;
    let out = page(json!({"path": rel}), bytes, &r);
    Ok((Reply::Json(out), format!("files_read {}/{rel}", ws.slug)))
}

/// `files_read` of a version `files_write` kept, paged like the file, with who replaced it when.
fn read_version(b: &Brain, ws: &Workspace, rel: &str, v: i64, r: &Read) -> Result<(Reply, String)> {
    // The disk's spelling while the folder is there; a deleted file keeps the one asked for.
    let rel = if ws.root.is_dir() { locate(&ws.root, rel)?.1 } else { rel.to_string() };
    type Row = (Vec<u8>, String, String);
    let (row, kept) = b.0.store.read(|c| {
        let row: Option<Row> = c
            .query_row(
                "SELECT content, changed_by, changed_at FROM file_versions WHERE project = ?1 AND path = ?2 AND version = ?3",
                params![ws.slug, rel, v],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(db_err)?;
        let kept: (Option<i64>, Option<i64>) = c
            .query_row("SELECT min(version), max(version) FROM file_versions WHERE project = ?1 AND path = ?2", params![ws.slug, rel], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .map_err(db_err)?;
        Ok((row, kept))
    })?;
    let Some((content, by, at)) = row else {
        let kept = match kept {
            (Some(lo), Some(hi)) => format!("versions {lo}-{hi} are kept"),
            _ => "no older versions are kept".to_string(),
        };
        return Err(Error::not_found(format!("'{rel}' has no stored version {v}: {kept}, and the current content is not one of them"))
            .fix(format!(r#"files_read({{"path":"{rel}","project":"{}"}}) reads the current content"#, ws.slug)));
    };
    let out = page(json!({"path": rel, "version": v, "replaced_by": by, "replaced_at": short_ts(&at)}), content, r);
    Ok((Reply::Json(out), format!("files_read {}/{rel} v{v}", ws.slug)))
}

/// `out` plus the content's `etag` and `size` and one page of it: `text` (wrapped as untrusted
/// data) or `base64`, and `next_offset` while more is left.
fn page(mut out: Value, bytes: Vec<u8>, r: &Read) -> Value {
    let size = bytes.len();
    out["etag"] = sha256_hex(&bytes).into();
    out["size"] = size.into();
    let offset = r.offset.unwrap_or(0) as usize;
    if is_text(&bytes) {
        let text = String::from_utf8(bytes).expect("checked utf-8");
        let limit = r.limit.map_or(READ_DEFAULT, |l| l as usize).clamp(1, READ_MAX);
        let mut chars = text.chars().skip(offset);
        let page: String = chars.by_ref().take(limit).collect();
        if chars.next().is_some() {
            out["next_offset"] = (offset + limit).into();
        }
        out["text"] = untrusted::wrap(&page).into();
    } else {
        let limit = r.limit.map_or(BINARY_MAX, |l| l as usize).clamp(1, BINARY_MAX);
        let page = bytes.get(offset..).unwrap_or_default();
        let page = &page[..page.len().min(limit)];
        if offset + page.len() < size {
            out["next_offset"] = (offset + page.len()).into();
        }
        out["base64"] = BASE64_STANDARD.encode(page).into();
    }
    out
}

pub(crate) fn write(b: &Brain, ctx: &Ctx, r: Write, ws: Workspace) -> Result<(Reply, String)> {
    let rel = clean_path(&r.path, WRITE_EXAMPLE)?;
    let data = match (r.text, r.base64) {
        (Some(t), None) => t.into_bytes(),
        (None, Some(s)) => BASE64_STANDARD
            .decode(s.trim())
            .map_err(|e| Error::invalid(format!("base64 does not decode: {e}")).fix(r#"files_write({"path":"logo.png","base64":"iVBORw0KGgo..."})"#))?,
        _ => return Err(Error::invalid("pass exactly one of text or base64").fix(WRITE_EXAMPLE)),
    };
    // Past 10 MB the file limit below refuses it.
    if data.len() > WRITE_MAX && !ctx.large_writes {
        return Err(Error::invalid(format!("content is {} bytes; one files_write takes at most 1 MB", data.len()))
            .fix(format!(r#"write the first 1 MB, then files_write({{"path":"{rel}","text":"<rest>","mode":"append"}})"#)));
    }
    let if_match = r.if_match.as_deref().map(str::trim).filter(|s| !s.is_empty());
    // An etag says "replace what I read".
    let mode = r.mode.unwrap_or(if if_match.is_some() { Mode::Overwrite } else { Mode::Create });
    let replace = format!(r#"files_write({{"path":"{rel}","project":"{}","text":"...","if_match":"<etag>"}})"#, ws.slug);
    if mode == Mode::Create && if_match.is_some() {
        return Err(Error::invalid("if_match is for replacing a file; mode create only makes new ones").fix(replace));
    }
    fs::create_dir_all(&ws.root).map_err(io_err("create the workspace for", &rel))?;
    let who = Who::of(ctx);
    let reread = format!(r#"files_read({{"path":"{rel}","project":"{}"}})"#, ws.slug);
    // The check, the versions and the rename all happen under the writer lock, so two writers
    // with the same etag cannot both win.
    let (rel, etag, size, version) = b.write(|tx| {
        let (full, rel) = locate(&ws.root, &rel)?;
        let old = match fs::metadata(&full) {
            Ok(m) if m.is_dir() => return Err(Error::invalid(format!("'{rel}' is a folder")).fix(WRITE_EXAMPLE)),
            Ok(m) if m.len() > FILE_MAX => return Err(Error::invalid(format!("'{rel}' is {} bytes, over the 10 MB limit", m.len())).fix("write a new file instead")),
            Ok(_) => Some(fs::read(&full).map_err(io_err("read", &rel))?),
            Err(e) if matches!(e.kind(), ErrorKind::NotFound) => None,
            Err(e) => return Err(io_err("read", &rel)(e)),
        };
        let old_etag = old.as_deref().map(sha256_hex);
        let conflict = |msg: String| Error::new(ErrorCode::Conflict, msg).fix(format!("{reread}, then retry with its etag as if_match"));
        match (mode, &old_etag, if_match) {
            (Mode::Create, Some(_), _) => {
                return Err(Error::new(ErrorCode::Conflict, format!("'{rel}' already exists; mode create never replaces a file"))
                    .fix(format!("{reread}, then {replace}")));
            }
            (Mode::Overwrite, Some(_), None) => {
                return Err(conflict(format!("'{rel}' exists; overwriting needs if_match (its etag), so no one's change is lost")));
            }
            (_, Some(have), Some(want)) if have != want => {
                return Err(conflict(format!("'{rel}' changed since you read it (etag {}…, you passed {}…)", &have[..12], truncate(want, 12))));
            }
            (_, None, Some(_)) => return Err(conflict(format!("'{rel}' no longer exists (you passed if_match for it)"))),
            _ => {}
        }
        let size = data.len() + if mode == Mode::Append { old.as_ref().map_or(0, Vec::len) } else { 0 };
        if size as u64 > FILE_MAX {
            return Err(Error::invalid(format!("'{rel}' would be {size} bytes; files are capped at 10 MB")).fix("start a new file"));
        }
        let version = keep_version(tx, &ws.slug, &rel, old.as_deref(), &who)?;
        let new = match (mode, old) {
            (Mode::Append, Some(mut o)) => {
                o.extend_from_slice(&data);
                o
            }
            _ => data,
        };
        let etag = sha256_hex(&new);
        // Last, so a failed rename rolls the index and versions back with it.
        put(&full, &new).map_err(io_err("write", &rel))?;
        let modified = fs::metadata(&full).map(|m| mtime(&m)).unwrap_or_else(|_| now());
        index(tx, &ws.slug, &rel, &new, &etag, &modified)?;
        let kb = match new.len() {
            n if n < 1024 => format!("{n} B"),
            n if n < 1024 * 1024 => format!("{:.1} KB", n as f64 / 1024.0),
            n => format!("{:.1} MB", n as f64 / (1024.0 * 1024.0)),
        };
        util::event(
            tx,
            &who,
            "file.written",
            None,
            ws.entity,
            &format!("wrote {}/{rel} ({kb}, v{version})", ws.slug),
            Some(&json!({"project": ws.slug, "path": rel, "etag": etag, "size": new.len(), "version": version})),
        )?;
        Ok((rel, etag, new.len(), version))
    })?;
    let summary = format!("files_write {}/{rel} v{version}", ws.slug);
    Ok((Reply::Json(json!({"path": rel, "etag": etag, "size": size, "version": version})), summary))
}

/// Keeps `old`, the content a change replaces (when the file existed), as the next of the
/// file's last 10 versions. Returns the version number the new content gets.
fn keep_version(tx: &Connection, project: &str, rel: &str, old: Option<&[u8]>, who: &Who) -> Result<i64> {
    let last: i64 = tx
        .query_row("SELECT coalesce(max(version), 0) FROM file_versions WHERE project = ?1 AND path = ?2", params![project, rel], |r| r.get(0))
        .map_err(db_err)?;
    let Some(content) = old else { return Ok(last + 1) };
    tx.execute(
        "INSERT INTO file_versions(project, path, version, sha256, content, changed_by, session_id, changed_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![project, rel, last + 1, sha256_hex(content), content, who.agent, who.session, now()],
    )
    .map_err(db_err)?;
    tx.execute("DELETE FROM file_versions WHERE project = ?1 AND path = ?2 AND version <= ?3", params![project, rel, last + 1 - VERSIONS_KEPT])
        .map_err(db_err)?;
    Ok(last + 2)
}

/// Writes `bytes` to `full` through a fresh, unguessable temp file beside it (opened with
/// create_new, so a link planted there is never written through), renamed into place. Dropped
/// unpersisted, the temp file deletes itself.
fn put(full: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = full.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let prefix = format!(".{}.", full.file_name().unwrap_or_default().to_string_lossy());
    let mut tmp = tempfile::Builder::new().prefix(&prefix).suffix(TMP).tempfile_in(dir)?;
    tmp.write_all(bytes)?;
    tmp.persist(full).map(drop).map_err(|e| e.error)
}

/// Records one file's current content in `files_index` and (text up to 1 MB) `files_fts`. The
/// FTS row shares the index row's rowid, so replacing it is a key lookup.
pub(crate) fn index(c: &Connection, project: &str, rel: &str, bytes: &[u8], sha: &str, modified: &str) -> Result<()> {
    let text = is_text(bytes);
    let rowid: i64 = c
        .query_row(
            "INSERT INTO files_index(project, path, size, mtime, sha256, is_text, indexed_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(project, path) DO UPDATE SET size = excluded.size, mtime = excluded.mtime, sha256 = excluded.sha256,
               is_text = excluded.is_text, indexed_at = excluded.indexed_at
             RETURNING rowid",
            params![project, rel, bytes.len() as i64, modified, sha, text, now()],
            |r| r.get(0),
        )
        .map_err(db_err)?;
    c.execute("DELETE FROM files_fts WHERE rowid = ?1", [rowid]).map_err(db_err)?;
    if text && bytes.len() <= FTS_MAX {
        let content = std::str::from_utf8(bytes).expect("checked utf-8");
        c.execute("INSERT INTO files_fts(rowid, project, path, content) VALUES (?1, ?2, ?3, ?4)", params![rowid, project, rel, content])
            .map_err(db_err)?;
    }
    Ok(())
}

/// One file or folder under a walk's base: path relative to the workspace root.
struct Entry {
    path: String,
    kind: &'static str,
    size: u64,
    modified: String,
}

/// Folders a recursive walk skips, as the watcher does: hidden ones (`.git`) and `node_modules`,
/// someone else's bookkeeping that would eat the walk's budget and crowd search results.
pub(crate) fn skipped_dir(name: &str) -> bool {
    name.starts_with('.') || name == "node_modules"
}

/// Entries under `base` (whose root-relative path is `prefix`), sorted by path: one level, or
/// every file below with `recursive` (but not in [`skipped_dir`]s; their folders too with
/// `dirs`). Links are listed, never followed. `true` when the walk stopped after `max` entries.
fn walk(base: &Path, prefix: &str, recursive: bool, dirs_too: bool, max: usize) -> (Vec<Entry>, bool) {
    let mut out = Vec::new();
    let mut dirs = vec![(base.to_path_buf(), prefix.to_string())];
    let mut seen = 0;
    while let Some((dir, rel)) = dirs.pop() {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            seen += 1;
            if seen > max {
                out.sort_by(|a: &Entry, b| a.path.cmp(&b.path));
                return (out, true);
            }
            let name = e.file_name().to_string_lossy().into_owned();
            if name.ends_with(TMP) {
                continue;
            }
            let skip = skipped_dir(&name);
            let path = if rel.is_empty() { name } else { format!("{rel}/{name}") };
            let Ok(meta) = fs::symlink_metadata(e.path()) else { continue };
            let ft = meta.file_type();
            // Junctions count as links too (std reports name-surrogate reparse points as symlinks).
            let kind = if ft.is_symlink() { "link" } else if ft.is_dir() { "dir" } else { "file" };
            if recursive && kind == "dir" {
                if !skip {
                    if dirs_too {
                        out.push(Entry { path: path.clone(), kind, size: 0, modified: mtime(&meta) });
                    }
                    dirs.push((e.path(), path));
                }
                continue;
            }
            if recursive && kind != "file" {
                continue;
            }
            out.push(Entry { path, kind, size: if kind == "file" { meta.len() } else { 0 }, modified: mtime(&meta) });
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    (out, false)
}

pub(crate) fn list(r: List, ws: Workspace) -> Result<(Reply, String)> {
    let dir = match r.dir.as_deref().filter(|d| !matches!(*d, "" | "." | "/" | "./")) {
        Some(d) => Some(clean_path(d, LIST_EXAMPLE)?),
        None => None,
    };
    let glob = r.glob.as_deref().map(Glob::new).transpose()?;
    let limit = r.limit.unwrap_or(50).clamp(1, 200) as usize;
    let offset = cursor(r.cursor.as_deref())?;
    if !ws.root.is_dir() {
        return Ok((Reply::Json(json!({"entries": []})), format!("files_list {} (empty)", ws.slug)));
    }
    let (base, prefix) = match &dir {
        Some(d) => locate(&ws.root, d)?,
        None => (fs::canonicalize(&ws.root)?, String::new()),
    };
    if !base.is_dir() {
        return Err(Error::not_found(format!("no folder '{prefix}' in workspace '{}'", ws.slug))
            .fix(format!(r#"files_list({{"project":"{}"}}) lists the root"#, ws.slug)));
    }
    let (mut entries, cut) = walk(&base, &prefix, glob.is_some(), false, WALK_MAX);
    if let Some(g) = &glob {
        let skip = if prefix.is_empty() { 0 } else { prefix.len() + 1 };
        entries.retain(|e| g.matches(&e.path[skip..]));
    }
    let total = entries.len();
    let page: Vec<Value> = entries
        .iter()
        .skip(offset)
        .take(limit)
        .map(|e| {
            let mut o = Map::new();
            o.insert("path".into(), e.path.clone().into());
            o.insert("kind".into(), e.kind.into());
            if e.kind == "file" {
                o.insert("size".into(), e.size.into());
            }
            o.insert("modified".into(), short_ts(&e.modified).into());
            Value::Object(o)
        })
        .collect();
    let n = page.len();
    let mut out = json!({"entries": page});
    if offset + n < total {
        out["next_cursor"] = format!("o{}", offset + n).into();
    }
    if cut {
        out["note"] = format!("stopped after {WALK_MAX} entries; list a narrower dir").into();
    }
    Ok((Reply::Json(out), format!("files_list {} -> {n} entries", ws.slug)))
}

fn cursor(c: Option<&str>) -> Result<usize> {
    match c {
        None => Ok(0),
        Some(c) => c.strip_prefix('o').and_then(|n| n.parse().ok()).ok_or_else(|| {
            Error::invalid(format!("cursor '{c}' was not issued by this tool; pass next_cursor from the previous response")).fix(LIST_EXAMPLE)
        }),
    }
}

pub(crate) fn search(b: &Brain, r: Search, ws: Workspace) -> Result<(Reply, String)> {
    let terms = search::terms(&r.query);
    if terms.is_empty() {
        return Err(Error::invalid("query has no searchable words").fix(SEARCH_EXAMPLE));
    }
    let glob = r.glob.as_deref().map(Glob::new).transpose()?;
    let limit = r.limit.unwrap_or(10).clamp(1, 50) as usize;
    if !ws.root.is_dir() {
        return Ok((Reply::Json(json!({"hits": []})), format!("files_search {} (empty)", ws.slug)));
    }
    let cut = sync_index(b, &ws)?;
    let fts = terms.iter().map(|t| format!("\"{t}\"")).collect::<Vec<_>>().join(" OR ");
    let keep = |p: &str| glob.as_ref().is_none_or(|g| g.matches(p));
    let hits = b.0.store.read(|c| {
        let mut st = c
            .prepare_cached("SELECT rowid, path FROM files_fts WHERE files_fts MATCH ?1 AND project = ?2 ORDER BY bm25(files_fts, 0, 4, 1)")
            .map_err(db_err)?;
        let ranked: Vec<(i64, String)> = st
            .query_map(params![fts, ws.slug], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(db_err)?
            .collect::<rusqlite::Result<_>>()
            .map_err(db_err)?;
        let mut hits = Vec::new();
        for (rowid, path) in ranked.into_iter().filter(|(_, p)| keep(p)).take(limit) {
            // FTS5 marks the words it matched (stems included), so the hit line is the one it
            // matched best, not the first that happens to contain a query word.
            let (content, marked): (String, String) = c
                .query_row(
                    "SELECT content, highlight(files_fts, 2, char(57344), char(57345)) FROM files_fts WHERE files_fts MATCH ?1 AND rowid = ?2",
                    params![fts, rowid],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .map_err(db_err)?;
            let mut o = Map::new();
            o.insert("path".into(), path.into());
            if let Some((n, line, offset, word)) = best_line(&content, &marked) {
                o.insert("line".into(), n.into());
                o.insert("offset".into(), offset.into());
                o.insert("snippet".into(), untrusted::wrap(&truncate(&search::snippet(&line, &[word]), 160)).into());
            }
            hits.push(Value::Object(o));
        }
        // Binary files are not in files_fts: match their paths.
        if hits.len() < limit {
            let mut st = c.prepare_cached("SELECT path FROM files_index WHERE project = ?1 AND is_text = 0 ORDER BY path").map_err(db_err)?;
            let paths = st.query_map([&ws.slug], |r| r.get::<_, String>(0)).map_err(db_err)?;
            for p in paths {
                let p = p.map_err(db_err)?;
                let lower = p.to_lowercase();
                if keep(&p) && terms.iter().any(|t| lower.contains(t.as_str())) {
                    hits.push(json!({"path": p}));
                    if hits.len() == limit {
                        break;
                    }
                }
            }
        }
        Ok(hits)
    })?;
    let n = hits.len();
    let mut out = json!({"hits": hits});
    if cut {
        out["note"] = format!("the workspace has over {WALK_MAX} entries; files beyond them were not indexed").into();
    }
    Ok((Reply::Json(out), format!("files_search {} -> {n} hits", ws.slug)))
}

/// The line FTS5 matched best (most marked words, the first on a tie) in `marked`, `content`
/// with its matches marked: `(line number from 1, its text, the char offset where it starts
/// (files_read's offset), the first word matched in it)`. `None` when only the path matched.
fn best_line(content: &str, marked: &str) -> Option<(usize, String, usize, String)> {
    let (n, line, _) = marked.lines().enumerate().map(|(n, l)| (n, l, l.matches(MARK).count())).filter(|l| l.2 > 0).min_by_key(|&(n, _, k)| (Reverse(k), n))?;
    let word = line.split(MARK).nth(1)?.split(MARK_END).next()?.to_lowercase();
    let text = line.chars().filter(|c| !matches!(*c, MARK | MARK_END)).collect();
    // split_inclusive keeps "\r\n" whole, so the count matches files_read's chars.
    let offset = content.split_inclusive('\n').take(n).map(|l| l.chars().count()).sum();
    Some((n + 1, text, offset, word))
}

/// Brings `files_index`/`files_fts` up to date with the disk for one workspace: files whose
/// size or mtime changed are read again, vanished ones dropped. Writes through `files_write`
/// are already current; this catches what changed while nothing watched. `true` when the
/// workspace was too big to walk whole.
fn sync_index(b: &Brain, ws: &Workspace) -> Result<bool> {
    let root = fs::canonicalize(&ws.root)?;
    let (files, cut) = walk(&root, "", true, false, WALK_MAX);
    let known: Vec<(String, i64, String)> = b.0.store.read(|c| {
        let mut st = c.prepare_cached("SELECT path, size, mtime FROM files_index WHERE project = ?1").map_err(db_err)?;
        st.query_map([&ws.slug], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).map_err(db_err)?.collect::<rusqlite::Result<_>>().map_err(db_err)
    })?;
    let on_disk: HashMap<&str, &Entry> = files.iter().map(|e| (e.path.as_str(), e)).collect();
    let gone: Vec<&str> = if cut { Vec::new() } else { known.iter().filter(|(p, ..)| !on_disk.contains_key(p.as_str())).map(|(p, ..)| p.as_str()).collect() };
    let fresh: HashSet<(&str, i64, &str)> = known.iter().map(|(p, s, m)| (p.as_str(), *s, m.as_str())).collect();
    let stale = files
        .iter()
        .filter(|e| e.size <= FILE_MAX && clean_path(&e.path, "").is_ok() && !fresh.contains(&(e.path.as_str(), e.size as i64, e.modified.as_str())));
    if !gone.is_empty() {
        b.write(|tx| {
            for p in gone {
                // files_write may have created it after the walk passed: it is still there.
                if fs::symlink_metadata(root.join(p)).is_ok() {
                    continue;
                }
                tx.execute(
                    "DELETE FROM files_fts WHERE rowid = (SELECT rowid FROM files_index WHERE project = ?1 AND path = ?2)",
                    params![ws.slug, p],
                )
                .map_err(db_err)?;
                tx.execute("DELETE FROM files_index WHERE project = ?1 AND path = ?2", params![ws.slug, p]).map_err(db_err)?;
            }
            Ok(())
        })?;
    }
    index_all(&b.0.store, &ws.slug, &root, stale.filter_map(|e| Snapshot::take(&root, &e.path)))?;
    Ok(cut)
}

/// A file's content, read outside the writer lock, with the size and mtime it had then.
pub(crate) struct Snapshot {
    pub rel: String,
    pub bytes: Vec<u8>,
    pub sha: String,
    size: u64,
    modified: String,
}

impl Snapshot {
    /// `rel` under `root` now; `None` unless it is a file of at most 10 MB that can be read.
    pub fn take(root: &Path, rel: &str) -> Option<Self> {
        let m = fs::metadata(root.join(rel)).ok().filter(|m| m.is_file() && m.len() <= FILE_MAX)?;
        let bytes = fs::read(root.join(rel)).ok()?;
        Some(Self { rel: rel.to_string(), sha: sha256_hex(&bytes), bytes, size: m.len(), modified: mtime(&m) })
    }

    /// Whether the file still is what was read: same size and mtime.
    fn current(&self, root: &Path) -> bool {
        fs::metadata(root.join(&self.rel)).is_ok_and(|m| m.len() == self.size && mtime(&m) == self.modified)
    }
}

/// Indexes `snaps` in transactions of at most 64 files or 8 MB, reading the next ones outside
/// the writer lock, so a big pass never stalls other writers for long. A file that changed
/// since it was read is left to whatever changed it (a files_write indexes its own write) or
/// the next pass. Returns the paths it indexed.
pub(crate) fn index_all(store: &Store, project: &str, root: &Path, snaps: impl IntoIterator<Item = Snapshot>) -> Result<Vec<String>> {
    let mut snaps = snaps.into_iter().peekable();
    let mut done = Vec::new();
    while snaps.peek().is_some() {
        let (mut chunk, mut bytes) = (Vec::new(), 0);
        while chunk.len() < CHUNK_FILES && bytes < CHUNK_BYTES {
            let Some(s) = snaps.next() else { break };
            bytes += s.bytes.len();
            chunk.push(s);
        }
        store.write(|tx| {
            for s in chunk.iter().filter(|s| s.current(root)) {
                index(tx, project, &s.rel, &s.bytes, &s.sha, &s.modified)?;
                done.push(s.rel.clone());
            }
            Ok(())
        })?;
    }
    Ok(done)
}

/// A file of a project workspace as a device transfer (`agentsuited export`/`import`) carries it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceFile {
    /// The workspace folder: the project's slug.
    pub project: String,
    /// Relative to the workspace, `/`-separated.
    pub path: String,
    pub size: u64,
}

/// The files of every workspace under `home`, sorted by project and path: those a device
/// transfer carries, and those it leaves behind (over 10 MB, or a name no workspace path may
/// have). As for `files_search`, links are never followed and hidden folders, `node_modules`
/// and temp files are skipped; a folder whose name is no project slug is no workspace.
pub fn workspace_files(home: &Path) -> (Vec<WorkspaceFile>, Vec<WorkspaceFile>) {
    let (mut carried, mut left) = (Vec::new(), Vec::new());
    for project in workspace_dirs(home) {
        for e in walk(&paths::workspaces(home).join(&project), "", true, false, usize::MAX).0 {
            let f = WorkspaceFile { project: project.clone(), path: e.path, size: e.size };
            if f.size <= FILE_MAX && clean_path(&f.path, "").is_ok_and(|p| p == f.path) { carried.push(f) } else { left.push(f) }
        }
    }
    (carried, left)
}

/// The folders under `<home>/workspaces` named as project slugs (folders, not links), sorted.
fn workspace_dirs(home: &Path) -> Vec<String> {
    let mut out: Vec<String> = fs::read_dir(paths::workspaces(home))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| slug(n) == *n)
        .collect();
    out.sort();
    out
}

/// Makes the workspaces under `home` hold an export's files: `files` (from [`workspace_files`]
/// on the other device, each with its sha256), whose content `content` reads. Local files it
/// does not list are removed and changed ones replaced, what they held first kept as a file
/// version (by `human`, who runs the import); files that never travel stay as they are. Writes
/// go through a temp file, never through a link, and never leave a workspace. Then
/// `files_index` is rebuilt ([`reindex_workspaces`]). Returns (written, removed).
pub fn replace_workspaces(
    store: &Store,
    home: &Path,
    files: &[(WorkspaceFile, String)],
    content: impl Fn(&WorkspaceFile) -> Result<Vec<u8>>,
) -> Result<(usize, usize)> {
    let again = "export it again on the device it came from, then import that";
    let failed = |what: &str, f: &WorkspaceFile| {
        let msg = format!("cannot {what} workspace file {}/{}", f.project, f.path);
        move |e: std::io::Error| Error::internal(format!("{msg}: {e}")).fix("close the program holding it, then run the same command again")
    };
    // Every path checked, links resolved, before anything changes.
    let mut plan = Vec::with_capacity(files.len());
    for (f, sha) in files {
        if f.project.is_empty() || slug(&f.project) != f.project || f.size > FILE_MAX || clean_path(&f.path, "").map_or(true, |p| p != f.path) {
            return Err(Error::invalid(format!("the export lists '{}/{}', which is not a workspace file", f.project, f.path)).fix(again));
        }
        let root = paths::workspaces(home).join(&f.project);
        fs::create_dir_all(&root).map_err(failed("create the folder of", f))?;
        let (full, rel) = locate(&root, &f.path)?;
        plan.push((f, sha, full, rel));
    }
    let human = Who::human();
    // As the disk spells them, so a name differing only in case (one file on Windows) stays.
    let wanted: HashSet<(&str, &str)> = plan.iter().map(|(f, _, _, rel)| (f.project.as_str(), rel.as_str())).collect();
    let gone: Vec<WorkspaceFile> = workspace_files(home).0.into_iter().filter(|f| !wanted.contains(&(f.project.as_str(), f.path.as_str()))).collect();
    for f in &gone {
        // A path from the walk above, which follows no link.
        let full = paths::workspaces(home).join(&f.project).join(&f.path);
        let Ok(old) = fs::read(&full) else { continue };
        store.write(|tx| keep_version(tx, &f.project, &f.path, Some(&old), &human))?;
        fs::remove_file(&full).map_err(failed("remove", f))?;
    }
    let mut written = 0;
    for (f, sha, full, rel) in plan {
        let old = fs::read(&full).ok();
        if old.as_deref().is_some_and(|o| sha256_hex(o) == *sha) {
            continue;
        }
        let bytes = content(f)?;
        if sha256_hex(&bytes) != *sha {
            return Err(Error::invalid(format!("workspace file {}/{} does not match the export's listing", f.project, f.path)).fix(again));
        }
        store.write(|tx| keep_version(tx, &f.project, &rel, old.as_deref(), &human))?;
        put(&full, &bytes).map_err(failed("write", f))?;
        written += 1;
    }
    reindex_workspaces(store, home)?;
    Ok((written, gone.len()))
}

/// Rebuilds `files_index` and `files_fts` from the disk for every workspace under `home`, as
/// `files_search` would find them: after an import or restore put another brain over them.
/// Returns how many files it indexed.
pub fn reindex_workspaces(store: &Store, home: &Path) -> Result<usize> {
    store.write(|tx| tx.execute_batch("DELETE FROM files_fts; DELETE FROM files_index;").map_err(db_err))?;
    let mut n = 0;
    for project in workspace_dirs(home) {
        let root = paths::workspaces(home).join(&project);
        let (entries, _) = walk(&root, "", true, false, usize::MAX);
        let snaps = entries.into_iter().filter(|e| e.size <= FILE_MAX && clean_path(&e.path, "").is_ok()).filter_map(|e| Snapshot::take(&root, &e.path));
        n += index_all(store, &project, &root, snaps)?.len();
    }
    Ok(n)
}

/// A glob over `/`-separated paths, case-insensitive: `*` and `?` stay within one folder, `**`
/// crosses folders. A pattern without `/` matches file names at any depth.
pub(crate) struct Glob {
    pat: Vec<char>,
    name_only: bool,
}

impl Glob {
    pub fn new(p: &str) -> Result<Self> {
        let p = p.trim().replace('\\', "/");
        let n = p.chars().count();
        if n == 0 || n > 200 {
            return Err(Error::invalid("glob must be 1-200 chars, e.g. \"*.rs\" or \"src/**/*.ts\"").fix(LIST_EXAMPLE));
        }
        let p = p.trim_start_matches("./").to_lowercase();
        Ok(Self { name_only: !p.contains('/'), pat: p.chars().collect() })
    }

    pub fn matches(&self, path: &str) -> bool {
        let path = path.to_lowercase();
        let s = if self.name_only { path.rsplit('/').next().unwrap_or(&path) } else { &path };
        glob_match(&self.pat, &s.chars().collect::<Vec<_>>())
    }
}

/// Whether `p` matches all of `s`. A table of "p[i..] matches s[j..]" filled from the end
/// settles each state once, O(|p|·|s|): trying every split for every `*` is exponential on
/// patterns like `*a*a*a*b`.
fn glob_match(p: &[char], s: &[char]) -> bool {
    let w = s.len() + 1;
    let mut m = vec![false; (p.len() + 1) * w];
    m[p.len() * w + s.len()] = true;
    let at = |m: &[bool], i: usize, j: usize| m[i * w + j];
    for i in (0..p.len()).rev() {
        // For `**`: whether p[i + 2..] matches s[k..] for some k >= j.
        let mut any = false;
        for j in (0..w).rev() {
            let v = match p[i] {
                '*' if p.get(i + 1) == Some(&'*') => {
                    any |= at(&m, i + 2, j);
                    // `**/` also matches no folder at all.
                    any || (p.get(i + 2) == Some(&'/') && at(&m, i + 3, j))
                }
                '*' => at(&m, i + 1, j) || (j < s.len() && s[j] != '/' && at(&m, i, j + 1)),
                '?' => j < s.len() && s[j] != '/' && at(&m, i + 1, j + 1),
                c => j < s.len() && s[j] == c && at(&m, i + 1, j + 1),
            };
            m[i * w + j] = v;
        }
    }
    m[0]
}


/// Query of `GET /api/files`.
#[derive(Debug, Default, serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileQuery {
    /// Part of a file path: the matching files of every workspace instead of the workspaces.
    pub query: Option<String>,
    /// With `query`: 1-200, default 50.
    pub limit: Option<u32>,
}

/// Query of `GET /api/files/{project}/{*path}`.
#[derive(Debug, Default, serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileVersion {
    /// A kept older version instead of the file now.
    pub version: Option<i64>,
}

/// Most bytes of one file the human's API returns (the app previews; the file may be 10 MB).
const PREVIEW_MAX: usize = 2 * 1024 * 1024;

/// The human's side of a workspace: a project id, name or slug, as the app's routes name it.
fn human_workspace(b: &Brain, project: &str, write: bool) -> Result<Workspace> {
    let tool = if write { "files_write" } else { "files_list" };
    workspace(b, &Ctx::default(), Some(project), tool).map_err(|e| e.fix("GET /api/files lists the workspaces"))
}

/// A path the app sent, checked like an agent's.
fn human_path(p: &str) -> Result<String> {
    clean_path(p, "").map_err(|e| e.fix("pick the file from GET /api/files/{project}"))
}

/// `{text}` (UTF-8 without NUL) or `{base64}`, cut at [`PREVIEW_MAX`] bytes (`truncated`).
fn preview(mut out: Value, bytes: &[u8]) -> Value {
    let cut = bytes.len() > PREVIEW_MAX;
    let mut page = &bytes[..bytes.len().min(PREVIEW_MAX)];
    out["is_text"] = is_text(bytes).into();
    if is_text(bytes) {
        // Back to a char boundary.
        while std::str::from_utf8(page).is_err() {
            page = &page[..page.len() - 1];
        }
        out["text"] = std::str::from_utf8(page).unwrap_or_default().into();
    } else {
        out["base64"] = BASE64_STANDARD.encode(page).into();
    }
    out["truncated"] = cut.into();
    out
}

impl Brain {
    /// Without `query`: `{workspaces: [{project, entity: {id, name} | null, root, files,
    /// bytes}]}`, every workspace folder (counts from the index, which the watcher keeps
    /// current). With it: `{files: [{project, path, size}]}`, indexed files whose path holds it.
    pub fn workspaces(&self, q: FileQuery) -> Result<Value> {
        if let Some(query) = q.query.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let limit = crate::human::limit(q.limit, 50, 200);
            let like = crate::human::like_pattern(query);
            let files = self.0.store.read(|c| {
                let mut st = c
                    .prepare_cached("SELECT project, path, size FROM files_index WHERE path LIKE ?1 ESCAPE '\\' ORDER BY project, path LIMIT ?2")
                    .map_err(db_err)?;
                let rows = st.query_map(params![like, limit], |r| {
                    Ok(json!({"project": r.get::<_, String>(0)?, "path": r.get::<_, String>(1)?, "size": r.get::<_, i64>(2)?}))
                });
                rows.and_then(|r| r.collect::<rusqlite::Result<Vec<_>>>()).map_err(db_err)
            })?;
            return Ok(json!({"files": files}));
        }
        let dirs = workspace_dirs(&self.0.home);
        let out = self.0.store.read(|c| {
            let mut st = c.prepare_cached("SELECT project, count(*), coalesce(sum(size), 0) FROM files_index GROUP BY project").map_err(db_err)?;
            let counts: HashMap<String, (i64, i64)> =
                st.query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?)))).and_then(|r| r.collect()).map_err(db_err)?;
            let mut st = c.prepare_cached("SELECT id, name FROM entities WHERE kind = 'project' AND deleted_at IS NULL ORDER BY id DESC").map_err(db_err)?;
            let projects: HashMap<String, (i64, String)> = st
                .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
                .and_then(|r| r.collect::<rusqlite::Result<Vec<_>>>())
                .map_err(db_err)?
                .into_iter()
                .map(|(id, name)| (slug(&name), (id, name)))
                .collect();
            Ok(dirs
                .iter()
                .map(|d| {
                    let (files, bytes) = counts.get(d).copied().unwrap_or_default();
                    let entity = projects.get(d).map_or(Value::Null, |(id, name)| json!({"id": format!("e{id}"), "name": name}));
                    json!({"project": d, "entity": entity, "root": paths::workspaces(&self.0.home).join(d), "files": files, "bytes": bytes})
                })
                .collect::<Vec<_>>())
        })?;
        Ok(json!({"workspaces": out}))
    }

    /// One workspace as a tree: `{project, entity, root, entries: [{path, kind: file | dir |
    /// link, size?, modified}], truncated}`, sorted by path, every level (hidden folders and
    /// `node_modules` skipped, links listed but not followed, at most 10,000 entries). A project
    /// with no folder yet has no entries.
    pub fn workspace_tree(&self, project: &str) -> Result<Value> {
        let ws = human_workspace(self, project, false)?;
        let entity = match ws.entity {
            Some(id) => self.0.store.read(|c| util::resolve_entity(c, &format!("e{id}"))).map(|(id, name)| json!({"id": format!("e{id}"), "name": name}))?,
            None => Value::Null,
        };
        let (entries, cut) = if ws.root.is_dir() { walk(&fs::canonicalize(&ws.root)?, "", true, true, WALK_MAX) } else { (Vec::new(), false) };
        let entries: Vec<Value> = entries
            .into_iter()
            .map(|e| {
                let mut o = json!({"path": e.path, "kind": e.kind, "modified": e.modified});
                if e.kind == "file" {
                    o["size"] = e.size.into();
                }
                o
            })
            .collect();
        Ok(json!({"project": ws.slug, "entity": entity, "root": ws.root, "entries": entries, "truncated": cut}))
    }

    /// One workspace file for the app's preview: `{project, path, size, etag, modified, version,
    /// is_text, text | base64, truncated, versions: [{version, size, sha256, replaced_by,
    /// replaced_at}]}` (newest first; `version` is the number the content now carries). With
    /// `version`: that kept version instead (`modified` absent; `replaced_by`, `replaced_at`).
    /// Raw content (the app renders it as text); at most 2 MB of it.
    pub fn workspace_file(&self, project: &str, path: &str, q: FileVersion) -> Result<Value> {
        let ws = human_workspace(self, project, false)?;
        let rel = human_path(path)?;
        let rel = if ws.root.is_dir() { locate(&ws.root, &rel)?.1 } else { rel };
        let versions: Vec<Value> = self.0.store.read(|c| {
            let mut st = c
                .prepare_cached(
                    "SELECT version, length(content), sha256, changed_by, changed_at FROM file_versions
                     WHERE project = ?1 AND path = ?2 ORDER BY version DESC",
                )
                .map_err(db_err)?;
            let rows = st.query_map(params![ws.slug, rel], |r| {
                Ok(json!({
                    "version": r.get::<_, i64>(0)?,
                    "size": r.get::<_, i64>(1)?,
                    "sha256": r.get::<_, String>(2)?,
                    "replaced_by": r.get::<_, String>(3)?,
                    "replaced_at": r.get::<_, String>(4)?,
                }))
            });
            rows.and_then(|r| r.collect::<rusqlite::Result<Vec<_>>>()).map_err(db_err)
        })?;
        let current = versions.first().and_then(|v| v["version"].as_i64()).unwrap_or(0) + 1;
        let head = json!({"project": ws.slug, "path": rel});
        let mut out = if let Some(v) = q.version {
            let row: Option<(Vec<u8>, String, String)> = self.0.store.read(|c| {
                c.query_row(
                    "SELECT content, changed_by, changed_at FROM file_versions WHERE project = ?1 AND path = ?2 AND version = ?3",
                    params![ws.slug, rel, v],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()
                .map_err(db_err)
            })?;
            let Some((content, by, at)) = row else {
                return Err(Error::not_found(format!("'{rel}' has no kept version {v}")).fix("pick a version from this file's versions list"));
            };
            let mut o = preview(head, &content);
            o["size"] = content.len().into();
            o["etag"] = sha256_hex(&content).into();
            o["version"] = v.into();
            o["replaced_by"] = by.into();
            o["replaced_at"] = at.into();
            o
        } else {
            let missing = || {
                let fix = if versions.is_empty() { "reload the tree" } else { "this file is gone; read a kept version with ?version=N, or restore one" };
                Error::not_found(format!("no file '{rel}' in workspace '{}'", ws.slug)).fix(fix)
            };
            let full = ws.root.join(&rel);
            let meta = fs::metadata(&full).ok().filter(|m| m.is_file()).ok_or_else(missing)?;
            if meta.len() > FILE_MAX {
                return Err(Error::invalid(format!("'{rel}' is {} bytes; the preview reads files up to 10 MB", meta.len())).fix("open the folder instead"));
            }
            let bytes = fs::read(&full).map_err(io_err("read", &rel))?;
            let mut o = preview(head, &bytes);
            o["size"] = bytes.len().into();
            o["etag"] = sha256_hex(&bytes).into();
            o["modified"] = mtime(&meta).into();
            o["version"] = current.into();
            o
        };
        out["versions"] = versions.into();
        Ok(out)
    }

    /// Writes kept version `version` of a workspace file back as its content, as the human (the
    /// content it replaces is kept as a version in turn; `file.written` by `human`): `{path,
    /// etag, size, version}`. A file deleted meanwhile is created again.
    pub fn human_restore_file(&self, project: &str, path: &str, version: i64) -> Result<Value> {
        let args = json!({"project": project, "path": path, "version": version});
        self.human("api.file.restore", args, |_| {
            let ws = human_workspace(self, project, true)?;
            let rel = human_path(path)?;
            let rel = if ws.root.is_dir() { locate(&ws.root, &rel)?.1 } else { rel };
            let old: Option<Vec<u8>> = self.0.store.read(|c| {
                c.query_row("SELECT content FROM file_versions WHERE project = ?1 AND path = ?2 AND version = ?3", params![ws.slug, rel, version], |r| r.get(0))
                    .optional()
                    .map_err(db_err)
            })?;
            let Some(old) = old else {
                return Err(Error::not_found(format!("'{rel}' has no kept version {version}")).fix(format!("pick a version from GET /api/files/{}/{rel}", ws.slug)));
            };
            let current = fs::read(ws.root.join(&rel)).ok();
            let w = Write {
                path: rel,
                text: None,
                base64: Some(BASE64_STANDARD.encode(&old)),
                project: None,
                mode: Some(if current.is_some() { Mode::Overwrite } else { Mode::Create }),
                if_match: current.as_deref().map(sha256_hex),
            };
            let mut ctx = Ctx { agent_id: Some(agentsuite_core::HUMAN.into()), ..Ctx::default() };
            ctx.allow_large_writes();
            match write(self, &ctx, w, ws)?.0 {
                Reply::Json(v) => Ok(v),
                Reply::Text(t) => Ok(Value::String(t)),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_normalize_or_are_refused() {
        assert_eq!(clean_path("src\\a.rs", "").unwrap(), "src/a.rs");
        assert_eq!(clean_path("./src//b/./c.txt", "").unwrap(), "src/b/c.txt");
        assert_eq!(clean_path("con-notes.md", "").unwrap(), "con-notes.md");
        assert_eq!(clean_path("COM10.txt", "").unwrap(), "COM10.txt");
        assert_eq!(clean_path("a.b/.hidden", "").unwrap(), "a.b/.hidden");
        for bad in [
            "", ".", "./", "..", "../x", "a/../../x", "a/..", "/etc/passwd", "\\\\server\\share\\x", "//server/share", "\\\\?\\C:\\x",
            "C:\\x", "C:x", "c:/x", "a.txt:stream", "a.txt::$DATA", "CON", "con.txt", "a/NUL/b", "aux.tar.gz", "COM1", "lpt9.log",
            "COM¹", "conin$", "x.", "x ", "dir./y", "a\0b", "a\nb", "a\tb", "a*b", "a?b", "a|b", "a<b", "a\"b",
        ] {
            assert!(clean_path(bad, "").is_err(), "{bad:?} must be refused");
        }
        assert!(clean_path(&"a/".repeat(120), "").is_ok_and(|p| p.len() == 239));
        assert!(clean_path(&"x".repeat(241), "").is_err());
    }

    #[test]
    fn globs() {
        let m = |p: &str, s: &str| Glob::new(p).unwrap().matches(s);
        assert!(m("*.rs", "src/deep/a.rs") && m("*.RS", "A.rs") && !m("*.rs", "a.rsx"));
        assert!(m("src/*.rs", "src/a.rs") && !m("src/*.rs", "src/x/a.rs"));
        assert!(m("src/**/*.rs", "src/a.rs") && m("src/**/*.rs", "src/x/y/a.rs") && !m("src/**/*.rs", "lib/a.rs"));
        assert!(m("src/**", "src/x/y") && m("**/test?.md", "a/b/test1.md") && !m("**/test?.md", "a/test12.md"));
        assert!(m("**/*.md", "a.md") && m("a**/b", "ax/b") && !m("a**/b", "axb") && m("a*", "a") && !m("src/*", "src/a/b"));
        assert!(Glob::new("").is_err());
        // Backtracking took minutes here; the table takes microseconds.
        let started = std::time::Instant::now();
        assert!(!m(&format!("{}*b", "*a".repeat(40)), &"a".repeat(240)));
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
    }

    #[test]
    fn the_best_line_counts_marked_words() {
        let content = "// retry helpers\r\nfn x() {}\nfn retry_with_backoff() {}\n";
        let marked = "// \u{E000}retry\u{E001} helpers\r\nfn x() {}\nfn \u{E000}retry\u{E001}_with_\u{E000}backoff\u{E001}() {}\n";
        let (n, text, offset, word) = best_line(content, marked).unwrap();
        assert_eq!((n, text.as_str(), offset, word.as_str()), (3, "fn retry_with_backoff() {}", 28, "retry"));
        assert_eq!(content.chars().skip(offset).take(2).collect::<String>(), "fn");
        assert!(best_line("path only", "path only").is_none());
    }
}
