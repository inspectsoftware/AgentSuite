//! A strict reader and writer for the YAML subset notes use: `key: value` lines between `---`
//! fences, a value being a plain, `'single'` or `"double"` quoted scalar, a flow list
//! (`[a, "b c"]`) or a block list (`- a` lines under `key:`), plus `#` comments. Everything else
//! (nested maps, `|`/`>` blocks, anchors, tags) is an error naming the line, so a note is never
//! half understood. Typing (numbers, booleans) is left to the caller, per key.

/// One frontmatter value.
#[derive(Debug, Clone, PartialEq)]
pub enum Val {
    /// `key:` with nothing after it (and no list below), `~` or `null`.
    Null,
    Str(String),
    List(Vec<String>),
}

/// `(key, value, line number)` in file order.
pub type Fields = Vec<(String, Val, usize)>;

/// Splits a note (`\n` line ends) into its frontmatter and body. No `---` on the first line
/// means no frontmatter: `Ok((None, text))`.
pub fn split(text: &str) -> Result<(Option<Fields>, &str), String> {
    let Some(rest) = text.strip_prefix("---\n").or_else(|| (text.trim_end() == "---").then_some("")) else {
        return Ok((None, text));
    };
    let mut fields: Fields = Vec::new();
    // The last key had no value, so '- item' lines may follow it.
    let mut open_list = false;
    let mut offset = 0;
    for (i, raw) in rest.split_inclusive('\n').enumerate() {
        let n = i + 2;
        offset += raw.len();
        let l = raw.trim_end();
        if l == "---" || l == "..." {
            return Ok((Some(fields), &rest[offset..]));
        }
        if l.trim().is_empty() || l.trim_start().starts_with('#') {
            continue;
        }
        if let Some(item) = l.trim_start().strip_prefix('-').filter(|s| s.is_empty() || s.starts_with(' ')) {
            let Some((_, v, _)) = fields.last_mut().filter(|_| open_list) else {
                return Err(format!("line {n}: a '- item' line must follow a 'key:' line with no value"));
            };
            let item = match scalar(item.trim(), n)? {
                Val::Str(s) => s,
                _ => String::new(),
            };
            match v {
                Val::List(items) => items.push(item),
                _ => *v = Val::List(vec![item]),
            }
            continue;
        }
        if l.starts_with([' ', '\t']) {
            return Err(format!("line {n}: indented line; nested values are not supported, use 'key: value'"));
        }
        let Some((key, value)) = l.split_once(':').filter(|(_, v)| v.is_empty() || v.starts_with([' ', '\t'])) else {
            return Err(format!("line {n}: expected 'key: value'"));
        };
        let key = key.trim();
        if key.is_empty() || !key.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.')) {
            return Err(format!("line {n}: '{key}' is not a plain key name"));
        }
        if fields.iter().any(|(k, ..)| k == key) {
            return Err(format!("line {n}: '{key}' appears twice"));
        }
        let value = value.trim();
        let v = match value.chars().next() {
            None => Val::Null,
            Some('[') => Val::List(flow(value, n)?),
            Some('|' | '>') => return Err(format!("line {n}: multi-line '{key}' (| or >) is not supported; write it on one line")),
            Some('{') => return Err(format!("line {n}: '{key}' is a map; only text and lists are supported")),
            Some('&' | '*' | '!') => return Err(format!("line {n}: YAML anchors and tags are not supported")),
            _ => scalar(value, n)?,
        };
        open_list = matches!(v, Val::Null);
        fields.push((key.to_string(), v, n));
    }
    Err("the frontmatter that starts with --- on line 1 has no closing --- line".into())
}

/// One scalar (quotes resolved, a trailing ` # comment` dropped).
fn scalar(s: &str, n: usize) -> Result<Val, String> {
    let (v, rest) = match s.chars().next() {
        Some('"') => {
            let end = closing(s, '"').ok_or_else(|| format!("line {n}: unterminated \"quote\""))?;
            // A JSON string is a valid YAML double-quoted scalar, and the reverse for the escapes notes use.
            let v: String = serde_json::from_str(&s[..=end]).map_err(|e| format!("line {n}: bad escape in \"quote\" ({e})"))?;
            (v, &s[end + 1..])
        }
        Some('\'') => {
            let end = closing(s, '\'').ok_or_else(|| format!("line {n}: unterminated 'quote'"))?;
            (s[1..end].replace("''", "'"), &s[end + 1..])
        }
        _ => {
            let v = match s.find(" #") {
                Some(i) => &s[..i],
                None => s,
            };
            let v = v.trim();
            return Ok(if matches!(v, "" | "~" | "null" | "Null" | "NULL") { Val::Null } else { Val::Str(v.to_string()) });
        }
    };
    let rest = rest.trim();
    if !rest.is_empty() && !rest.starts_with('#') {
        return Err(format!("line {n}: unexpected text after the closing quote"));
    }
    Ok(Val::Str(v))
}

/// Byte index of the quote closing the one `s` starts with (`\"` and `''` skipped).
fn closing(s: &str, q: char) -> Option<usize> {
    let b = s.as_bytes();
    let mut i = 1;
    while i < b.len() {
        match (q, b[i]) {
            ('"', b'\\') => i += 1,
            ('"', b'"') => return Some(i),
            ('\'', b'\'') if b.get(i + 1) == Some(&b'\'') => i += 1,
            ('\'', b'\'') => return Some(i),
            _ => {}
        }
        i += 1;
    }
    None
}

/// `[a, "b, c", 'd']`: items split on commas outside quotes.
fn flow(s: &str, n: usize) -> Result<Vec<String>, String> {
    let mut items = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = s[1..].char_indices();
    while let Some((i, c)) = chars.next() {
        match (quote, c) {
            (Some('"'), '\\') => {
                cur.push(c);
                if let Some((_, e)) = chars.next() {
                    cur.push(e);
                }
                continue;
            }
            (Some(q), _) if c == q => quote = None,
            (None, '"' | '\'') if cur.trim().is_empty() => quote = Some(c),
            (None, '[' | '{') => return Err(format!("line {n}: nested lists or maps are not supported")),
            (None, ',' | ']') => {
                let item = cur.trim();
                if !item.is_empty() {
                    if let Val::Str(v) = scalar(item, n)? {
                        items.push(v);
                    }
                } else if c == ',' {
                    return Err(format!("line {n}: empty item in the [list]"));
                }
                cur.clear();
                if c == ']' {
                    let rest = s[1 + i + 1..].trim();
                    if !rest.is_empty() && !rest.starts_with('#') {
                        return Err(format!("line {n}: unexpected text after ']'"));
                    }
                    return Ok(items);
                }
                continue;
            }
            _ => {}
        }
        cur.push(c);
    }
    Err(format!("line {n}: the [list] has no closing ']'"))
}

/// `s` as a YAML scalar: plain when that reads back as the same text in any YAML tool, else
/// double-quoted.
pub fn quote(s: &str) -> String {
    let lower = s.to_ascii_lowercase();
    let plain = s.chars().next().is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '(')
        && s.trim() == s
        && !s.contains(": ")
        && !s.contains(" #")
        && !s.ends_with(':')
        && !s.chars().any(char::is_control)
        && !matches!(lower.as_str(), "true" | "false" | "yes" | "no" | "on" | "off" | "null" | "y" | "n")
        && s.parse::<f64>().is_err();
    if plain { s.to_string() } else { serde_json::to_string(s).expect("strings serialize") }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(t: &str) -> Vec<(String, Val)> {
        split(t).unwrap().0.unwrap().into_iter().map(|(k, v, _)| (k, v)).collect()
    }

    #[test]
    fn reads_what_obsidian_and_people_write() {
        let t = "---\nid: m42\ntags:\n  - rust\n  - \"build tools\"\nflow: [a, 'b, c', \"d\\\"\"]  # comment\nentity: \"[[webapp]]\"\nstatus:\nempty: []\nn: 3 # three\nq: 'it''s'\n---\n# Title\n\nbody\n";
        let (_, body) = split(t).unwrap();
        assert_eq!(body, "# Title\n\nbody\n");
        let s = |v: &str| Val::Str(v.into());
        let l = |v: &[&str]| Val::List(v.iter().map(|x| x.to_string()).collect());
        assert_eq!(
            fields(t),
            [
                ("id".into(), s("m42")),
                ("tags".into(), l(&["rust", "build tools"])),
                ("flow".into(), l(&["a", "b, c", "d\""])),
                ("entity".into(), s("[[webapp]]")),
                ("status".into(), Val::Null),
                ("empty".into(), l(&[])),
                ("n".into(), s("3")),
                ("q".into(), s("it's")),
            ]
        );
        assert_eq!(split("no frontmatter\n").unwrap(), (None, "no frontmatter\n"));
        assert_eq!(split("---\n---\nbody").unwrap(), (Some(vec![]), "body"));
    }

    #[test]
    fn refuses_what_it_does_not_understand_with_the_line() {
        for (t, want) in [
            ("---\nid: m1\n", "no closing"),
            ("---\nid: m1\n  nested: x\n---\n", "line 3"),
            ("---\nbody: |\n  text\n---\n", "line 2: multi-line"),
            ("---\nmap: {a: 1}\n---\n", "map"),
            ("---\njust text\n---\n", "line 2: expected 'key: value'"),
            ("---\na: \"open\n---\n", "unterminated"),
            ("---\na: [x, y\n---\n", "no closing ']'"),
            ("---\na: 1\na: 2\n---\n", "line 3: 'a' appears twice"),
            ("---\na: x\n- y\n---\n", "line 3"),
            ("---\n- y\n---\n", "line 2"),
            ("---\na: &x 1\n---\n", "anchors"),
            ("---\na: \"x\" y\n---\n", "after the closing quote"),
        ] {
            let e = split(t).unwrap_err();
            assert!(e.contains(want), "{t:?}: {e}");
        }
    }

    #[test]
    fn quoted_values_read_back_unchanged() {
        for s in ["webapp", "true", "3", "1.5", "a: b", "x #y", "", " pad", "[[x]]", "#tag", "-dash", "it's \"q\"\n", "Ünïcode ok", "2026-10-23T14:30:05.123Z"] {
            let t = format!("---\nk: {}\n---\n", quote(s));
            let want = if s.is_empty() { Val::Str(String::new()) } else { Val::Str(s.into()) };
            assert_eq!(fields(&t), [("k".into(), want)], "{s:?} as {}", quote(s));
        }
        assert_eq!(quote("webapp"), "webapp");
        assert_eq!(quote("true"), "\"true\"");
    }
}
