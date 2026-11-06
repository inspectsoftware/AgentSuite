//! `browser`: bookmarks and history of the Chromium-family browsers (Chrome, Edge, Brave,
//! Chromium, Vivaldi) and Firefox, read-only. Browsers keep their databases open and locked, so
//! each read works on a copy in a temp folder that is deleted after; the live files are never
//! opened. Safari is left out: its files need Full Disk Access.

use std::path::{Path, PathBuf};

use atoma_core::{Error, Result};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Chromium,
    Firefox,
}

/// One browser profile found on this computer (or named in `[connectors] browser_profiles`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    /// chrome, edge, brave, chromium, vivaldi or firefox.
    pub browser: String,
    /// The profile folder's name (`Default`, `Profile 1`, `abcd.default-release`).
    pub name: String,
    pub dir: PathBuf,
    pub kind: Kind,
}

impl Profile {
    /// `{browser, profile}` for the overview.
    pub fn to_json(&self) -> Value {
        json!({"browser": self.browser, "profile": self.name})
    }

    /// What `dir` holds, if it is a profile: places.sqlite (Firefox) or Bookmarks/History.
    pub fn at(dir: &Path) -> Option<Profile> {
        let kind = if dir.join("places.sqlite").is_file() {
            Kind::Firefox
        } else if dir.join("Bookmarks").is_file() || dir.join("History").is_file() {
            Kind::Chromium
        } else {
            return None;
        };
        let lower = dir.to_string_lossy().to_lowercase();
        let browser = match kind {
            Kind::Firefox => "firefox",
            _ if lower.contains("edge") => "edge",
            _ if lower.contains("brave") => "brave",
            _ if lower.contains("vivaldi") => "vivaldi",
            _ if lower.contains("chrome") => "chrome",
            _ => "chromium",
        };
        let name = dir.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        Some(Profile { browser: browser.into(), name, dir: dir.to_path_buf(), kind })
    }
}

/// Where each browser keeps its profiles on this OS: `(Chromium-family roots, Firefox roots)`.
fn roots() -> (Vec<PathBuf>, Vec<PathBuf>) {
    let (mut chromium, mut firefox) = (Vec::new(), Vec::new());
    if cfg!(windows) {
        if let Some(l) = dirs::data_local_dir() {
            for p in ["Google/Chrome/User Data", "Microsoft/Edge/User Data", "BraveSoftware/Brave-Browser/User Data", "Chromium/User Data", "Vivaldi/User Data"] {
                chromium.push(l.join(p));
            }
        }
        if let Some(r) = dirs::data_dir() {
            firefox.push(r.join("Mozilla/Firefox/Profiles"));
        }
    } else if cfg!(target_os = "macos") {
        if let Some(a) = dirs::data_dir() {
            for p in ["Google/Chrome", "Microsoft Edge", "BraveSoftware/Brave-Browser", "Chromium", "Vivaldi"] {
                chromium.push(a.join(p));
            }
            firefox.push(a.join("Firefox/Profiles"));
        }
    } else {
        if let Some(c) = dirs::config_dir() {
            for p in ["google-chrome", "microsoft-edge", "BraveSoftware/Brave-Browser", "chromium", "vivaldi"] {
                chromium.push(c.join(p));
            }
        }
        if let Some(h) = dirs::home_dir() {
            firefox.push(h.join(".mozilla/firefox"));
            firefox.push(h.join("snap/firefox/common/.mozilla/firefox"));
        }
    }
    (chromium, firefox)
}

/// The profiles to read: `configured` folders when any, else every profile found.
pub fn profiles(configured: &[String]) -> Vec<Profile> {
    if !configured.is_empty() {
        return configured.iter().filter_map(|d| Profile::at(Path::new(d))).collect();
    }
    let (chromium, firefox) = roots();
    let mut out = Vec::new();
    for root in chromium.iter().chain(&firefox) {
        let Ok(rd) = std::fs::read_dir(root) else { continue };
        let mut found: Vec<Profile> = rd.flatten().filter_map(|e| Profile::at(&e.path())).collect();
        found.sort_by(|a, b| a.name.cmp(&b.name));
        out.extend(found);
    }
    out
}

/// Opens a read-only copy of `db` (with its `-wal` / `-journal`) inside `tmp`.
fn copy_open(db: &Path, tmp: &Path) -> Result<Connection> {
    let name = db.file_name().unwrap_or_default();
    let to = tmp.join(name);
    std::fs::copy(db, &to).map_err(|e| Error::internal(format!("cannot copy {}: {e}", db.display())).fix("retry; close the browser if it keeps failing"))?;
    for side in ["-wal", "-journal"] {
        let mut s = db.as_os_str().to_owned();
        s.push(side);
        let mut t = to.as_os_str().to_owned();
        t.push(side);
        if Path::new(&s).is_file() {
            let _ = std::fs::copy(&s, &t);
        }
    }
    // Read-write on the copy, so SQLite may replay its WAL or journal.
    Connection::open_with_flags(&to, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX)
        .map_err(|e| Error::internal(format!("cannot open the copy of {}: {e}", db.display())))
}

/// One bookmark or history entry.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub title: String,
    pub url: String,
    pub folder: Option<String>,
    pub visited: Option<DateTime<Utc>>,
    pub visits: Option<i64>,
    pub browser: String,
}

impl Entry {
    pub fn to_json(&self) -> Value {
        let mut o = json!({"title": self.title, "url": self.url, "browser": self.browser});
        if let Some(f) = &self.folder {
            o["folder"] = f.clone().into();
        }
        if let Some(t) = self.visited {
            o["visited"] = atoma_core::fmt_ts(t).into();
        }
        if let Some(n) = self.visits {
            o["visits"] = n.into();
        }
        o
    }

    fn matches(&self, words: &[String]) -> bool {
        let hay = format!("{} {} {}", self.title, self.url, self.folder.as_deref().unwrap_or("")).to_lowercase();
        words.iter().all(|w| hay.contains(w))
    }
}

fn words(query: Option<&str>) -> Vec<String> {
    query.unwrap_or_default().split_whitespace().map(str::to_lowercase).collect()
}

/// Every bookmark of profile `p`.
fn bookmarks_of(p: &Profile) -> Result<Vec<Entry>> {
    match p.kind {
        Kind::Chromium => {
            let path = p.dir.join("Bookmarks");
            let Ok(text) = std::fs::read_to_string(&path) else { return Ok(Vec::new()) };
            let v: Value = serde_json::from_str(&text).map_err(|e| Error::internal(format!("{} is not bookmarks JSON: {e}", path.display())))?;
            let mut out = Vec::new();
            fn walk(n: &Value, folder: &str, browser: &str, out: &mut Vec<Entry>) {
                match n["type"].as_str() {
                    Some("url") => out.push(Entry {
                        title: n["name"].as_str().unwrap_or_default().to_string(),
                        url: n["url"].as_str().unwrap_or_default().to_string(),
                        folder: Some(folder.to_string()).filter(|f| !f.is_empty()),
                        visited: None,
                        visits: None,
                        browser: browser.to_string(),
                    }),
                    _ => {
                        let name = n["name"].as_str().unwrap_or_default();
                        let sub = if folder.is_empty() { name.to_string() } else { format!("{folder}/{name}") };
                        for c in n["children"].as_array().into_iter().flatten() {
                            walk(c, &sub, browser, out);
                        }
                    }
                }
            }
            for root in v["roots"].as_object().into_iter().flat_map(|m| m.values()) {
                if root.is_object() {
                    walk(root, "", &p.browser, &mut out);
                }
            }
            Ok(out)
        }
        Kind::Firefox => {
            let tmp = tempfile::tempdir()?;
            let c = copy_open(&p.dir.join("places.sqlite"), tmp.path())?;
            let mut st = c
                .prepare(
                    "SELECT coalesce(b.title, ''), p.url, coalesce((SELECT title FROM moz_bookmarks f WHERE f.id = b.parent), '')
                     FROM moz_bookmarks b JOIN moz_places p ON p.id = b.fk WHERE b.type = 1 AND p.url NOT LIKE 'place:%'",
                )
                .map_err(sql)?;
            st.query_map([], |r| {
                Ok(Entry { title: r.get(0)?, url: r.get(1)?, folder: Some(r.get::<_, String>(2)?).filter(|f| !f.is_empty()), visited: None, visits: None, browser: p.browser.clone() })
            })
            .and_then(|r| r.collect::<rusqlite::Result<Vec<_>>>())
            .map_err(sql)
        }
    }
}

fn sql(e: rusqlite::Error) -> Error {
    Error::internal(format!("browser database: {e}"))
}

/// Microseconds since 1601-01-01 (Chromium's clock) since the Unix epoch.
const WEBKIT_EPOCH_US: i64 = 11_644_473_600_000_000;

/// History entries of profile `p` visited since `since`, newest first, at most `limit`, matching
/// every word (in SQL, so a long history is not loaded whole).
fn history_of(p: &Profile, since: DateTime<Utc>, words: &[String], limit: usize) -> Result<Vec<Entry>> {
    let tmp = tempfile::tempdir()?;
    let (db, q, offset) = match p.kind {
        Kind::Chromium => (
            p.dir.join("History"),
            "SELECT coalesce(title, ''), url, visit_count, last_visit_time FROM urls WHERE last_visit_time >= ?1",
            WEBKIT_EPOCH_US,
        ),
        Kind::Firefox => (
            p.dir.join("places.sqlite"),
            "SELECT coalesce(title, ''), url, visit_count, last_visit_date FROM moz_places WHERE last_visit_date >= ?1",
            0,
        ),
    };
    if !db.is_file() {
        return Ok(Vec::new());
    }
    let c = copy_open(&db, tmp.path())?;
    let mut sql_text = q.to_string();
    for i in 0..words.len() {
        sql_text += &format!(" AND (lower(coalesce(title, '')) LIKE ?{n} ESCAPE '\\' OR lower(url) LIKE ?{n} ESCAPE '\\')", n = i + 3);
    }
    sql_text += " ORDER BY 4 DESC LIMIT ?2";
    let mut params: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(since.timestamp_micros() + offset), Box::new(limit as i64)];
    for w in words {
        params.push(Box::new(format!("%{}%", w.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"))));
    }
    let mut st = c.prepare(&sql_text).map_err(sql)?;
    st.query_map(rusqlite::params_from_iter(params.iter().map(|b| b.as_ref())), |r| {
        let at: i64 = r.get(3)?;
        Ok(Entry {
            title: r.get(0)?,
            url: r.get(1)?,
            folder: None,
            visited: DateTime::from_timestamp_micros(at - offset),
            visits: r.get(2)?,
            browser: p.browser.clone(),
        })
    })
    .and_then(|r| r.collect::<rusqlite::Result<Vec<_>>>())
    .map_err(sql)
}

fn none_found(configured: &[String]) -> Error {
    let what = if configured.is_empty() { "no Chrome, Edge, Brave, Chromium, Vivaldi or Firefox profile was found on this computer" } else { "none of [connectors] browser_profiles is a browser profile folder" };
    Error::not_found(what).fix("ask the human to add the profile folder in the Atoma app (Settings > Connectors)")
}

/// `{"bookmarks": [...], "more": n?}`: bookmarks matching every word of `query`, by title.
pub fn bookmarks(configured: &[String], query: Option<&str>, limit: usize) -> Result<Value> {
    let ps = profiles(configured);
    if ps.is_empty() {
        return Err(none_found(configured));
    }
    let w = words(query);
    let mut all = Vec::new();
    for p in &ps {
        all.extend(bookmarks_of(p)?.into_iter().filter(|e| e.matches(&w)));
    }
    all.sort_by_key(|e| e.title.to_lowercase());
    all.dedup_by(|a, b| a.url == b.url);
    let more = all.len().saturating_sub(limit);
    let mut out = json!({"bookmarks": all.iter().take(limit).map(Entry::to_json).collect::<Vec<_>>()});
    if more > 0 {
        out["more"] = more.into();
    }
    Ok(out)
}

/// `{"history": [...]}`: pages visited since `since` matching every word, newest first.
pub fn history(configured: &[String], query: Option<&str>, since: DateTime<Utc>, limit: usize) -> Result<Value> {
    let ps = profiles(configured);
    if ps.is_empty() {
        return Err(none_found(configured));
    }
    let w = words(query);
    let mut all = Vec::new();
    for p in &ps {
        all.extend(history_of(p, since, &w, limit)?);
    }
    all.sort_by_key(|e| std::cmp::Reverse(e.visited));
    all.truncate(limit);
    Ok(json!({"history": all.iter().map(Entry::to_json).collect::<Vec<_>>()}))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A Chrome-like and a Firefox-like profile under `root`, as the browsers write them.
    pub(crate) fn fake_profiles(root: &Path) -> Vec<String> {
        let chrome = root.join("Google/Chrome/User Data/Default");
        std::fs::create_dir_all(&chrome).unwrap();
        let bm = json!({"roots": {
            "bookmark_bar": {"type": "folder", "name": "Bookmarks bar", "children": [
                {"type": "url", "name": "Rust docs", "url": "https://doc.rust-lang.org/"},
                {"type": "folder", "name": "Dev", "children": [{"type": "url", "name": "Atoma repo", "url": "https://github.com/inspectsoftware/Atoma"}]}
            ]},
            "other": {"type": "folder", "name": "Other", "children": []},
            "sync_transaction_version": "1"
        }});
        std::fs::write(chrome.join("Bookmarks"), bm.to_string()).unwrap();
        let c = Connection::open(chrome.join("History")).unwrap();
        c.execute_batch("CREATE TABLE urls(id INTEGER PRIMARY KEY, url TEXT, title TEXT, visit_count INTEGER, last_visit_time INTEGER);").unwrap();
        let now = Utc::now().timestamp_micros() + WEBKIT_EPOCH_US;
        let old = now - 30 * 86_400 * 1_000_000;
        c.execute("INSERT INTO urls(url, title, visit_count, last_visit_time) VALUES ('https://example.com/a', 'Release notes 100%', 3, ?1), ('https://old.example.com', 'Old page', 1, ?2)", [now, old]).unwrap();
        drop(c);

        let ff = root.join("Mozilla/Firefox/Profiles/abcd.default-release");
        std::fs::create_dir_all(&ff).unwrap();
        let c = Connection::open(ff.join("places.sqlite")).unwrap();
        c.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE moz_places(id INTEGER PRIMARY KEY, url TEXT, title TEXT, visit_count INTEGER, last_visit_date INTEGER);
             CREATE TABLE moz_bookmarks(id INTEGER PRIMARY KEY, type INTEGER, fk INTEGER, parent INTEGER, title TEXT);
             INSERT INTO moz_bookmarks VALUES (1, 2, NULL, 0, 'toolbar');",
        )
        .unwrap();
        let now = Utc::now().timestamp_micros();
        c.execute("INSERT INTO moz_places VALUES (1, 'https://developer.mozilla.org/', 'MDN Web Docs', 9, ?1)", [now - 1_000_000]).unwrap();
        c.execute("INSERT INTO moz_bookmarks VALUES (2, 1, 1, 1, 'MDN')", []).unwrap();
        // Left open with the WAL unmerged, as a running Firefox leaves it.
        std::mem::forget(c);
        vec![chrome.display().to_string(), ff.display().to_string()]
    }

    #[test]
    fn reads_chromium_and_firefox_from_copies() {
        let dir = tempfile::tempdir().unwrap();
        let ps = fake_profiles(dir.path());
        let found = profiles(&ps);
        assert_eq!(found.iter().map(|p| (p.browser.as_str(), p.kind)).collect::<Vec<_>>(), [("chrome", Kind::Chromium), ("firefox", Kind::Firefox)]);

        let b = bookmarks(&ps, None, 10).unwrap();
        let titles: Vec<&str> = b["bookmarks"].as_array().unwrap().iter().map(|e| e["title"].as_str().unwrap()).collect();
        assert_eq!(titles, ["Atoma repo", "MDN", "Rust docs"], "{b}");
        assert_eq!(b["bookmarks"][0]["folder"], "Bookmarks bar/Dev");
        assert_eq!(b["bookmarks"][1]["folder"], "toolbar");
        assert_eq!(bookmarks(&ps, Some("rust"), 10).unwrap()["bookmarks"].as_array().unwrap().len(), 1);
        assert_eq!(bookmarks(&ps, None, 1).unwrap()["more"], 2);

        let week = Utc::now() - chrono::Duration::days(7);
        let h = history(&ps, None, week, 10).unwrap();
        let urls: Vec<&str> = h["history"].as_array().unwrap().iter().map(|e| e["url"].as_str().unwrap()).collect();
        assert_eq!(urls, ["https://example.com/a", "https://developer.mozilla.org/"], "newest first, the old one left out: {h}");
        assert_eq!(h["history"][0]["visits"], 3);
        // LIKE wildcards in a query are literal.
        assert_eq!(history(&ps, Some("100%"), week, 10).unwrap()["history"].as_array().unwrap().len(), 1);
        assert_eq!(history(&ps, Some("10_%"), week, 10).unwrap()["history"].as_array().unwrap().len(), 0);
        assert!(bookmarks(&[dir.path().display().to_string()], None, 5).unwrap_err().fix.is_some());
    }
}
