//! `git`: read-only views of the repositories the human listed in `[connectors] git_repos`.
//! Every git run disables what could execute code from a repo's config (fsmonitor, external
//! diff, textconv, pager) and never takes optional locks.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use atoma_core::{Error, Result};
use serde_json::{Value, json};

/// Longest patch text one reply carries; `offset` reads on.
pub const PATCH_MAX: usize = 6000;

/// `git <args>` in `repo`, safely: stdout on success, the error naming git's stderr otherwise.
fn git(repo: &Path, args: &[&str]) -> Result<String> {
    let mut c = Command::new("git");
    c.arg("-C").arg(repo);
    for kv in ["core.fsmonitor=false", "core.pager=cat", "diff.external=", "core.untrackedCache=false", "color.ui=false"] {
        c.args(["-c", kv]);
    }
    c.arg("--no-pager").args(args);
    c.env("GIT_TERMINAL_PROMPT", "0").env("GIT_OPTIONAL_LOCKS", "0").env_remove("GIT_EXTERNAL_DIFF").stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000);
    }
    let out = c.output().map_err(|e| Error::internal(format!("cannot run git: {e}")).fix("ask the human to install Git and put it on PATH"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(Error::invalid(format!("git {}: {}", args.first().unwrap_or(&""), err.trim())).fix(crate::GIT_EXAMPLE));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The configured repo `name` names: its folder name or its path; the only one when `name` is
/// None and one is configured.
pub fn resolve(repos: &[String], name: Option<&str>) -> Result<PathBuf> {
    let list = || repos.iter().map(|r| folder_name(Path::new(r))).collect::<Vec<_>>().join(", ");
    if repos.is_empty() {
        return Err(Error::invalid("no git repositories are set up for the git connector").fix("ask the human to add a repository folder in the Atoma app (Settings > Connectors)"));
    }
    let Some(name) = name.map(str::trim).filter(|n| !n.is_empty()) else {
        if let [one] = repos {
            return Ok(PathBuf::from(one));
        }
        return Err(Error::invalid(format!("which repo? {} are set up: {}", repos.len(), list()))
            .fix(format!(r#"connector({{"name":"git","action":"log","repo":"{}"}})"#, folder_name(Path::new(&repos[0])))));
    };
    let same = |r: &String| {
        let p = Path::new(r);
        folder_name(p).eq_ignore_ascii_case(name) || p == Path::new(name) || std::fs::canonicalize(p).ok().zip(std::fs::canonicalize(name).ok()).is_some_and(|(a, b)| a == b)
    };
    repos.iter().find(|r| same(r)).map(PathBuf::from).ok_or_else(|| {
        Error::not_found(format!("'{name}' is not one of the repos set up for the git connector ({})", list()))
            .fix(r#"connector({"name":"git","action":"repos"}) lists them; the human adds others in Settings > Connectors"#)
    })
}

fn folder_name(p: &Path) -> String {
    p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned())
}

/// A revision or range a model passed: no leading `-` (it would be an option), no spaces.
fn check_rev(rev: &str) -> Result<&str> {
    let ok = !rev.is_empty() && !rev.starts_with('-') && rev.len() <= 200 && rev.chars().all(|c| c.is_ascii_alphanumeric() || "~^._/@{}-:".contains(c));
    if ok { Ok(rev) } else { Err(Error::invalid(format!("'{rev}' is not a revision like HEAD~2, main..feature or a commit hash")).fix(crate::GIT_EXAMPLE)) }
}

fn check_path(path: &str) -> Result<&str> {
    if path.starts_with('-') || path.contains('\0') {
        return Err(Error::invalid(format!("'{path}' is not a path inside the repo")).fix(crate::GIT_EXAMPLE));
    }
    Ok(path)
}

/// `{"repos": [{name, path, branch, changed, last}]}`.
pub fn repos(repos: &[String]) -> Value {
    let rows: Vec<Value> = repos
        .iter()
        .map(|r| {
            let p = Path::new(r);
            let mut o = json!({"name": folder_name(p), "path": r});
            match git(p, &["status", "--porcelain=v1", "-b"]) {
                Ok(s) => {
                    let mut lines = s.lines();
                    o["branch"] = lines.next().map(branch_of).unwrap_or_default().into();
                    o["changed"] = lines.count().into();
                    if let Ok(l) = git(p, &["log", "-1", "--format=%h %aI %s"]) {
                        o["last"] = l.trim().to_string().into();
                    }
                }
                Err(e) => o["error"] = e.message.into(),
            }
            o
        })
        .collect();
    json!({"repos": rows})
}

/// `main` from `## main...origin/main [ahead 1]`.
fn branch_of(line: &str) -> String {
    let b = line.trim_start_matches("## ");
    let b = b.split("...").next().unwrap_or(b);
    b.split(' ').next().unwrap_or(b).to_string()
}

/// `{"repo", "branch", "upstream"?, "ahead"?, "behind"?, "changed": [{status, path}], "more"?}`,
/// at most `limit` changed files.
pub fn status(repo: &Path, limit: usize) -> Result<Value> {
    let s = git(repo, &["status", "--porcelain=v1", "-b"])?;
    let mut lines = s.lines();
    let head = lines.next().unwrap_or_default();
    let mut o = json!({"repo": folder_name(repo), "branch": branch_of(head)});
    if let Some((_, rest)) = head.split_once("...") {
        let upstream = rest.split(' ').next().unwrap_or(rest);
        o["upstream"] = upstream.into();
        for (key, word) in [("ahead", "ahead "), ("behind", "behind ")] {
            if let Some(n) = rest.split(word).nth(1).and_then(|t| t.trim_end_matches(']').split([',', ']']).next()).and_then(|n| n.trim().parse::<u32>().ok()) {
                o[key] = n.into();
            }
        }
    }
    let changed: Vec<Value> = lines.map(|l| json!({"status": l.get(..2).unwrap_or("").trim(), "path": l.get(3..).unwrap_or("")})).collect();
    if changed.len() > limit {
        o["more"] = (changed.len() - limit).into();
    }
    o["changed"] = changed.into_iter().take(limit).collect::<Vec<_>>().into();
    Ok(o)
}

/// `{"repo", "commits": [{hash, date, author, subject}]}`, newest first.
pub fn log(repo: &Path, rev: Option<&str>, path: Option<&str>, query: Option<&str>, limit: usize) -> Result<Value> {
    let n = format!("-n{limit}");
    let mut args = vec!["log", &n, "--format=%h%x1f%aI%x1f%an%x1f%s%x1e"];
    let grep;
    if let Some(q) = query.map(str::trim).filter(|q| !q.is_empty()) {
        grep = format!("--grep={q}");
        args.extend([grep.as_str(), "-i", "--fixed-strings"]);
    }
    if let Some(r) = rev {
        args.push(check_rev(r)?);
    }
    if let Some(p) = path {
        args.extend(["--", check_path(p)?]);
    }
    let out = git(repo, &args)?;
    let commits: Vec<Value> = out
        .split('\x1e')
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .map(|r| {
            let f: Vec<&str> = r.split('\x1f').collect();
            json!({"hash": f.first(), "date": f.get(1), "author": f.get(2), "subject": f.get(3)})
        })
        .collect();
    Ok(json!({"repo": folder_name(repo), "commits": commits}))
}

/// `{"stat"?, "patch", "next_offset"?}` of `args` (a `diff` or `show`): from `offset` (chars into
/// the patch) at most [`PATCH_MAX`] chars, and `next_offset` where the next page starts. The stat
/// comes with the first page only.
fn stat_and_patch(repo: &Path, args: &[&str], offset: usize) -> Result<Value> {
    let mut o = json!({});
    if offset == 0 {
        let mut stat_args = args.to_vec();
        stat_args.insert(1, "--stat");
        o["stat"] = git(repo, &stat_args)?.trim_end().into();
    }
    let mut patch_args = args.to_vec();
    patch_args.insert(1, "--patch");
    let patch = git(repo, &patch_args)?;
    let total = patch.chars().count();
    o["patch"] = patch.chars().skip(offset).take(PATCH_MAX).collect::<String>().into();
    if offset + PATCH_MAX < total {
        o["next_offset"] = (offset + PATCH_MAX).into();
        o["patch_chars"] = total.into();
    }
    Ok(o)
}

/// The working tree against HEAD, or `rev` (`HEAD~3`, `main..feature`).
pub fn diff(repo: &Path, rev: Option<&str>, path: Option<&str>, offset: usize) -> Result<Value> {
    let rev = check_rev(rev.unwrap_or("HEAD"))?;
    let mut args = vec!["diff", "--no-ext-diff", "--no-textconv", rev];
    if let Some(p) = path {
        args.extend(["--", check_path(p)?]);
    }
    let mut o = stat_and_patch(repo, &args, offset)?;
    o["repo"] = folder_name(repo).into();
    o["rev"] = rev.into();
    Ok(o)
}

/// One commit: hash, author, date, the whole message, its stat and patch (from `offset`).
pub fn show(repo: &Path, rev: &str, path: Option<&str>, offset: usize) -> Result<Value> {
    let rev = check_rev(rev)?;
    let head = git(repo, &["show", "-s", "--format=%H%x1f%an <%ae>%x1f%aI%x1f%B", rev])?;
    let f: Vec<&str> = head.splitn(4, '\x1f').collect();
    let mut args = vec!["show", "--format=", "--no-ext-diff", "--no-textconv", rev];
    if let Some(p) = path {
        args.extend(["--", check_path(p)?]);
    }
    let mut o = stat_and_patch(repo, &args, offset)?;
    o["repo"] = folder_name(repo).into();
    o["hash"] = f.first().copied().unwrap_or_default().into();
    o["author"] = f.get(1).copied().unwrap_or_default().into();
    o["date"] = f.get(2).copied().unwrap_or_default().into();
    o["message"] = f.get(3).copied().unwrap_or_default().trim().into();
    Ok(o)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(repo: &Path, args: &[&str]) {
        let ok = Command::new("git").arg("-C").arg(repo).args(args).stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap().success();
        assert!(ok, "git {args:?}");
    }

    #[test]
    fn reads_a_repo_and_refuses_options_as_revisions() {
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path().join("demo");
        std::fs::create_dir(&r).unwrap();
        sh(&r, &["init", "-q", "-b", "main"]);
        for kv in ["user.name=Ada", "user.email=ada@example.com", "commit.gpgsign=false"] {
            let (k, v) = kv.split_once('=').unwrap();
            sh(&r, &["config", k, v]);
        }
        std::fs::write(r.join("a.txt"), "one\n").unwrap();
        sh(&r, &["add", "."]);
        sh(&r, &["commit", "-q", "-m", "First commit\n\nWith a body."]);
        std::fs::write(r.join("a.txt"), "one\ntwo\n").unwrap();
        sh(&r, &["commit", "-q", "-am", "Add two"]);
        std::fs::write(r.join("a.txt"), "one\ntwo\nthree\n").unwrap();

        let cfg = vec![r.display().to_string()];
        assert_eq!(resolve(&cfg, None).unwrap(), r);
        assert_eq!(resolve(&cfg, Some("DEMO")).unwrap(), r);
        assert!(resolve(&cfg, Some("other")).unwrap_err().fix.unwrap().contains("repos"));

        let st = status(&r, 20).unwrap();
        assert_eq!((st["branch"].as_str(), st["changed"][0]["path"].as_str()), (Some("main"), Some("a.txt")), "{st}");
        let lg = log(&r, None, None, None, 10).unwrap();
        assert_eq!(lg["commits"].as_array().unwrap().len(), 2);
        assert_eq!(lg["commits"][0]["subject"], "Add two");
        assert_eq!(log(&r, None, None, Some("FIRST"), 10).unwrap()["commits"].as_array().unwrap().len(), 1);
        let d = diff(&r, None, None, 0).unwrap();
        assert!(d["patch"].as_str().unwrap().contains("+three") && d["stat"].as_str().unwrap().contains("a.txt"), "{d}");
        let s = show(&r, "HEAD~1", None, 0).unwrap();
        assert_eq!(s["message"], "First commit\n\nWith a body.");
        assert!(s["patch"].as_str().unwrap().contains("+one"), "{s}");
        assert_eq!(repos(&cfg)["repos"][0]["changed"], 1);

        // A patch longer than one page reads on from next_offset; the stat comes once.
        std::fs::write(r.join("big.txt"), "line of text\n".repeat(1000)).unwrap();
        sh(&r, &["add", "big.txt"]);
        let p1 = diff(&r, None, Some("big.txt"), 0).unwrap();
        let next = p1["next_offset"].as_u64().unwrap() as usize;
        assert_eq!((next, p1["patch"].as_str().unwrap().chars().count()), (PATCH_MAX, PATCH_MAX));
        assert!(diff(&r, None, Some("big.txt"), next).unwrap().get("stat").is_none());
        let mut pages = p1["patch"].as_str().unwrap().to_string();
        let mut at = Some(next);
        while let Some(o) = at {
            let p = diff(&r, None, Some("big.txt"), o).unwrap();
            pages += p["patch"].as_str().unwrap();
            at = p["next_offset"].as_u64().map(|n| n as usize);
        }
        assert_eq!(pages.matches("+line of text").count(), 1000, "every line, once");

        for bad in ["--output=/tmp/x", "-p", "HEAD; rm -rf", ""] {
            assert!(diff(&r, Some(bad), None, 0).is_err(), "{bad}");
        }
        assert!(log(&r, None, Some("--all"), None, 5).is_err());
    }
}
