//! `brain_search`: FTS5 keyword arm + sqlite-vec KNN arm, fused with reciprocal rank fusion,
//! boosted by importance, recency and pinning.

use std::collections::HashMap;

use agentsuite_core::{EntityKind, Error, MemoryKind, Result, parse_ts, untrusted};
use agentsuite_store::{db_err, rusqlite};
use rusqlite::Connection;
use rusqlite::types::Value as Sql;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::util::{self, json_ids, line};
use crate::{Brain, Ctx, Reply};

pub(crate) const EXAMPLE: &str = r#"brain_search({"query":"how is the project built","kinds":["fact","howto"],"limit":5})"#;

/// Candidates taken from each arm before fusion.
const ARM_K: i64 = 100;
const SNIPPET: usize = 200;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Search {
    /// Keywords or a question.
    pub query: String,
    /// Only these kinds: memory (fact, decision, lesson, howto, profile, preference, focus, digest) or entity (project, person, topic, file, tool, environment).
    pub kinds: Option<Vec<String>>,
    /// Only memories carrying all these tags.
    pub tags: Option<Vec<String>>,
    /// Entity id or name: its memories plus the entity itself.
    pub entity: Option<String>,
    /// Only items written by this agent id.
    pub agent: Option<String>,
    /// Only items changed since (YYYY-MM-DD or RFC 3339).
    pub since: Option<String>,
    /// Include entities (default true).
    pub include_entities: Option<bool>,
    /// Default 5, max 25.
    pub limit: Option<u32>,
    /// next_cursor from the previous page.
    pub cursor: Option<String>,
}

/// One searchable table: memories or entities, with the request's filters as SQL on alias `x`.
struct Arm {
    table: &'static str,
    fts: &'static str,
    bm25: &'static str,
    vec: &'static str,
    filter: String,
    args: Vec<Sql>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Key {
    Memory(i64),
    Entity(i64),
}

pub(crate) fn run(b: &Brain, _ctx: &Ctx, r: Search) -> Result<(Reply, String)> {
    let terms = terms(&r.query);
    if terms.is_empty() {
        return Err(Error::invalid("query has no searchable words (letters or digits, 2+ chars)").fix(EXAMPLE));
    }
    let limit = r.limit.unwrap_or(5).clamp(1, 25) as usize;
    let offset = match &r.cursor {
        None => 0,
        Some(c) => c.strip_prefix('o').and_then(|n| n.parse::<usize>().ok()).ok_or_else(|| {
            Error::invalid(format!("cursor '{c}' was not issued by brain_search; pass next_cursor from the previous response")).fix(EXAMPLE)
        })?,
    };
    let (mut mem_kinds, mut ent_kinds) = (Vec::new(), Vec::new());
    for k in r.kinds.iter().flatten() {
        if let Ok(m) = k.parse::<MemoryKind>() {
            mem_kinds.push(m.as_str());
        } else if let Ok(e) = k.parse::<EntityKind>() {
            ent_kinds.push(e.as_str());
        } else {
            return Err(Error::invalid(format!(
                "unknown kind '{k}'. Memory kinds: fact, decision, lesson, howto, profile, preference, focus, digest; entity kinds: project, person, topic, file, tool, environment"
            ))
            .fix(EXAMPLE));
        }
    }
    let any_kind = mem_kinds.is_empty() && ent_kinds.is_empty();
    let tags = util::clean_tags(r.tags.as_deref().unwrap_or_default(), EXAMPLE)?;
    let since = r.since.as_deref().map(|s| util::ts_arg("since", s, EXAMPLE)).transpose()?;
    let agent = r.agent.as_deref().map(agentsuite_core::slug);
    let want_mem = any_kind || !mem_kinds.is_empty();
    let want_ent = r.include_entities.unwrap_or(true) && tags.is_empty() && (any_kind || !ent_kinds.is_empty());
    let qvec = b.0.embed.embed_one(r.query.clone());
    let mode = if qvec.is_some() { "hybrid" } else { "keyword" };
    let fts = terms.iter().map(|t| format!("\"{t}\"")).collect::<Vec<_>>().join(" OR ");

    let (results, total) = b.0.store.read(|c| {
        let entity = r.entity.as_deref().map(|e| util::resolve_entity(c, e)).transpose()?.map(|(id, _)| id);
        let mut scores: HashMap<Key, f64> = HashMap::new();
        if want_mem {
            let mut arm = Arm::new("memories", "memories_fts", "5.0, 1.0, 2.0", "memory_vec");
            arm.add_in("x.kind", &mem_kinds);
            if !tags.is_empty() {
                arm.filter += " AND (SELECT count(DISTINCT value) FROM json_each(x.tags) WHERE value IN (SELECT value FROM json_each(?))) = ?";
                arm.args.push(Sql::Text(Value::from(tags.clone()).to_string()));
                arm.args.push(Sql::Integer(tags.len() as i64));
            }
            arm.add_common(entity.map(|e| ("x.entity_id", e)), agent.as_deref(), since.as_deref());
            arm.score(b, c, &memory_fts(c, &terms, &fts)?, qvec.as_deref(), Key::Memory, &mut scores)?;
        }
        if want_ent {
            let mut arm = Arm::new("entities", "entities_fts", "5.0, 1.0", "entity_vec");
            arm.add_in("x.kind", &ent_kinds);
            arm.add_common(entity.map(|e| ("x.id", e)), agent.as_deref(), since.as_deref());
            arm.score(b, c, &fts, qvec.as_deref(), Key::Entity, &mut scores)?;
        }
        let mut ranked: Vec<(Key, f64)> = scores.into_iter().collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        let total = ranked.len();
        let page: Vec<(Key, f64)> = ranked.into_iter().skip(offset).take(limit).collect();
        Ok((render(c, &page, &terms)?, total))
    })?;
    let mut out = Map::new();
    let n = results.len();
    out.insert("results".into(), results.into());
    out.insert("mode".into(), mode.into());
    if offset + limit < total {
        out.insert("next_cursor".into(), format!("o{}", offset + limit).into());
    }
    Ok((Reply::Json(Value::Object(out)), format!("brain_search \"{}\" -> {n} results", line(&r.query, 80))))
}

impl Arm {
    fn new(table: &'static str, fts: &'static str, bm25: &'static str, vec: &'static str) -> Self {
        Self { table, fts, bm25, vec, filter: String::from(" AND x.deleted_at IS NULL"), args: Vec::new() }
    }

    fn add_in(&mut self, col: &str, values: &[&str]) {
        if !values.is_empty() {
            self.filter += &format!(" AND {col} IN (SELECT value FROM json_each(?))");
            self.args.push(Sql::Text(Value::from(values.to_vec()).to_string()));
        }
    }

    fn add_common(&mut self, entity: Option<(&str, i64)>, agent: Option<&str>, since: Option<&str>) {
        if let Some((col, id)) = entity {
            self.filter += &format!(" AND {col} = ?");
            self.args.push(Sql::Integer(id));
        }
        if let Some(a) = agent {
            self.filter += " AND x.created_by = ?";
            self.args.push(Sql::Text(a.into()));
        }
        if let Some(s) = since {
            self.filter += " AND x.updated_at >= ?";
            self.args.push(Sql::Text(s.into()));
        }
    }

    /// Adds this arm's fused, boosted scores: keyword top-100 and vector top-100, both
    /// filtered, ranked by RRF, then boosted per row.
    fn score(&self, b: &Brain, c: &Connection, fts: &str, qvec: Option<&[f32]>, key: fn(i64) -> Key, scores: &mut HashMap<Key, f64>) -> Result<()> {
        // Rank in FTS alone (joining every match to its row costs ~3x at 100k rows) and let the
        // batched lookup apply the filters. With filters, over-fetch; only if a selective filter
        // keeps too few of many matches, pay for the join that filters every match.
        let filtered = !self.args.is_empty();
        let top = if filtered { 10 * ARM_K } else { ARM_K };
        let sql = format!("SELECT rowid FROM {fts} WHERE {fts} MATCH ?1 ORDER BY bm25({fts}, {w}) LIMIT {top}", fts = self.fts, w = self.bm25);
        let mut keyword = query_ids(c, &sql, [Sql::Text(fts.into())])?;
        let nearest: Vec<i64> = match qvec {
            Some(v) => b.0.vindex.knn(c, self.vec, v, ARM_K as usize)?.into_iter().map(|(id, _)| id).collect(),
            None => Vec::new(),
        };
        let mut meta = self.meta(c, &keyword, &nearest)?;
        if filtered && keyword.len() as i64 == top && (keyword.iter().filter(|id| meta.contains_key(id)).count() as i64) < ARM_K {
            let sql = format!(
                "SELECT x.id FROM {fts} JOIN {t} x ON x.id = {fts}.rowid WHERE {fts} MATCH ?{f}
                 ORDER BY bm25({fts}, {w}) LIMIT {ARM_K}",
                fts = self.fts,
                t = self.table,
                f = self.filter,
                w = self.bm25
            );
            keyword = query_ids(c, &sql, std::iter::once(Sql::Text(fts.into())).chain(self.args.iter().cloned()))?;
            meta = self.meta(c, &keyword, &nearest)?;
        }
        let keyword: Vec<i64> = keyword.into_iter().filter(|id| meta.contains_key(id)).take(ARM_K as usize).collect();
        let mut rrf: HashMap<i64, f64> = HashMap::new();
        for list in [&keyword, &nearest] {
            for (rank, id) in list.iter().filter(|id| meta.contains_key(id)).enumerate() {
                *rrf.entry(*id).or_default() += 1.0 / (61.0 + rank as f64);
            }
        }
        let now = chrono::Utc::now();
        for (id, s) in rrf {
            let (importance, pinned, updated) = &meta[&id];
            let age_days = parse_ts(updated).map_or(0.0, |t| (now - t).num_seconds().max(0) as f64 / 86400.0);
            let boost = (0.75 + 0.1 * *importance as f64) * (1.0 + 0.25 * 0.5f64.powf(age_days / 30.0)) * if *pinned { 1.2 } else { 1.0 };
            scores.insert(key(id), s * boost);
        }
        Ok(())
    }
}

impl Arm {
    /// Boost inputs of the candidates that pass the filters, in one batched query.
    fn meta(&self, c: &Connection, keyword: &[i64], nearest: &[i64]) -> Result<HashMap<i64, (i64, bool, String)>> {
        let sql = format!(
            "SELECT x.id, x.importance, x.pinned, x.updated_at FROM {t} x WHERE x.id IN (SELECT value FROM json_each(?)){f}",
            t = self.table,
            f = self.filter
        );
        let ids = json_ids(keyword.iter().chain(nearest).copied());
        let mut st = c.prepare_cached(&sql).map_err(db_err)?;
        let rows = st
            .query_map(rusqlite::params_from_iter(std::iter::once(Sql::Text(ids)).chain(self.args.iter().cloned())), |r| {
                Ok((r.get(0)?, (r.get(1)?, r.get(2)?, r.get(3)?)))
            })
            .map_err(db_err)?;
        rows.collect::<rusqlite::Result<_>>().map_err(db_err)
    }
}

/// The memory arm's FTS query without terms that match 10k+ rows and half the memories or
/// more. FTS5's bm25 gives such a term an IDF of ~0, so it barely changes the ranking, yet
/// scoring every row it matches dominates search time (~45 ms for 50k matches); counting a
/// term's matches costs under 4 ms even at 80k. Smaller brains are never affected. `all`
/// (every term) is kept when nothing else is left; the vector arm always sees the whole query.
fn memory_fts(c: &Connection, terms: &[String], all: &str) -> Result<String> {
    let rows: i64 = c.query_row("SELECT coalesce(max(id), 0) FROM memories", [], |r| r.get(0)).map_err(db_err)?;
    if rows < 20_000 {
        return Ok(all.to_string());
    }
    let mut count = c.prepare_cached("SELECT count(*) FROM memories_fts WHERE memories_fts MATCH ?1").map_err(db_err)?;
    let mut kept = Vec::new();
    for t in terms {
        let term = format!("\"{t}\"");
        let hits: i64 = count.query_row([&term], |r| r.get(0)).map_err(db_err)?;
        if hits < 10_000 || hits * 2 < rows {
            kept.push(term);
        }
    }
    Ok(if kept.is_empty() { all.to_string() } else { kept.join(" OR ") })
}

fn query_ids(c: &Connection, sql: &str, args: impl IntoIterator<Item = Sql>) -> Result<Vec<i64>> {
    let mut st = c.prepare_cached(sql).map_err(db_err)?;
    let rows = st.query_map(rusqlite::params_from_iter(args), |r| r.get(0)).map_err(db_err)?;
    rows.collect::<rusqlite::Result<_>>().map_err(db_err)
}

/// Builds the page's result objects with two batched queries.
fn render(c: &Connection, page: &[(Key, f64)], terms: &[String]) -> Result<Vec<Value>> {
    let mem_ids = page.iter().filter_map(|(k, _)| if let Key::Memory(n) = k { Some(*n) } else { None });
    let mut st = c
        .prepare_cached(
            "SELECT m.id, m.kind, m.title, m.text, m.source, e.name FROM memories m LEFT JOIN entities e ON e.id = m.entity_id
             WHERE m.id IN (SELECT value FROM json_each(?1))",
        )
        .map_err(db_err)?;
    let mut rows: HashMap<Key, Map<String, Value>> = st
        .query_map([json_ids(mem_ids)], |r| {
            let (kind, title, text, source): (String, String, String, String) = (r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?);
            let mut o = Map::new();
            o.insert("kind".into(), kind.into());
            let snip = snippet(&text, terms);
            if source == "untrusted" {
                o.insert("title".into(), untrusted::wrap(&title).into());
                o.insert("snippet".into(), untrusted::wrap(&snip).into());
            } else {
                o.insert("title".into(), title.into());
                o.insert("snippet".into(), snip.into());
            }
            if let Some(e) = r.get::<_, Option<String>>(5)? {
                o.insert("entity".into(), e.into());
            }
            Ok((Key::Memory(r.get(0)?), o))
        })
        .map_err(db_err)?
        .collect::<rusqlite::Result<_>>()
        .map_err(db_err)?;
    let ent_ids = page.iter().filter_map(|(k, _)| if let Key::Entity(n) = k { Some(*n) } else { None });
    let mut st = c.prepare_cached("SELECT id, kind, name, summary FROM entities WHERE id IN (SELECT value FROM json_each(?1))").map_err(db_err)?;
    let ents = st
        .query_map([json_ids(ent_ids)], |r| {
            let mut o = Map::new();
            o.insert("kind".into(), r.get::<_, String>(1)?.into());
            o.insert("title".into(), r.get::<_, String>(2)?.into());
            let summary: String = r.get(3)?;
            if !summary.is_empty() {
                o.insert("snippet".into(), snippet(&summary, terms).into());
            }
            Ok((Key::Entity(r.get(0)?), o))
        })
        .map_err(db_err)?;
    for e in ents {
        let (k, o) = e.map_err(db_err)?;
        rows.insert(k, o);
    }
    Ok(page
        .iter()
        .filter_map(|(k, score)| {
            let mut o = rows.remove(k)?;
            let id = match k {
                Key::Memory(n) => format!("m{n}"),
                Key::Entity(n) => format!("e{n}"),
            };
            let mut out = Map::new();
            out.insert("id".into(), id.into());
            out.append(&mut o);
            out.insert("score".into(), ((score * 1000.0).round() / 1000.0).into());
            Some(Value::Object(out))
        })
        .collect())
}

/// Common English words skipped by the keyword arm (each would score most of the brain);
/// the vector arm still sees the whole question.
const STOPWORDS: &[&str] = &[
    "an", "and", "are", "as", "at", "be", "but", "by", "can", "do", "does", "for", "from", "has", "have", "how", "if", "in",
    "into", "is", "it", "its", "me", "my", "not", "of", "on", "or", "our", "so", "that", "the", "their", "them", "then",
    "there", "these", "they", "this", "to", "was", "we", "were", "what", "when", "where", "which", "who", "why", "will",
    "with", "you", "your",
];

/// Query words for FTS5: lowercase unicode-alphanumeric runs, 1-char words dropped unless
/// digits, stopwords dropped unless nothing else is left, max 16. Each is quoted for FTS5, so
/// no user text can form FTS syntax.
pub(crate) fn terms(q: &str) -> Vec<String> {
    let all = words(q);
    let content: Vec<String> = all.iter().filter(|w| !STOPWORDS.contains(&w.as_str())).cloned().collect();
    if content.is_empty() { all } else { content }
}

fn words(q: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for w in q.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()) {
        let w = w.to_lowercase();
        let mut chars = w.chars();
        if let (Some(ch), None) = (chars.next(), chars.next())
            && !ch.is_ascii_digit()
        {
            continue;
        }
        if !out.contains(&w) {
            out.push(w);
        }
        if out.len() == 16 {
            break;
        }
    }
    out
}

/// At most 200 chars of `text` (whitespace collapsed) around the first query term, else its start.
fn snippet(text: &str, terms: &[String]) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<char> = flat.chars().collect();
    let n = chars.len();
    if n <= SNIPPET {
        return flat;
    }
    let lower = flat.to_lowercase();
    let hit = terms.iter().filter_map(|t| lower.find(t.as_str())).min().map_or(0, |b| lower[..b].chars().count());
    let start = hit.saturating_sub(60).min(n - (SNIPPET - 2));
    let end = (start + SNIPPET - 2).min(n);
    let mut s = String::with_capacity(SNIPPET * 2);
    if start > 0 {
        s.push('…');
    }
    s.extend(&chars[start..end]);
    if end < n {
        s.push('…');
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terms_are_safe_and_capped() {
        assert_eq!(terms("\"foo\" AND (bar* OR"), ["foo", "bar"]);
        assert_eq!(terms("x' OR 1=1 --"), ["1"]);
        assert_eq!(terms("how do we build the project?"), ["build", "project"]);
        assert_eq!(terms("how do we"), ["how", "do", "we"]);
        assert!(terms("*").is_empty());
        assert_eq!(terms(&"w ".repeat(5)), Vec::<String>::new());
        let many: String = (0..40).map(|i| format!("word{i} ")).collect();
        assert_eq!(terms(&many).len(), 16);
    }

    #[test]
    fn snippet_centers_on_hit() {
        let text = format!("{} needle {}", "a ".repeat(200), "b ".repeat(200));
        let s = snippet(&text, &["needle".into()]);
        assert!(s.contains("needle") && s.starts_with('…') && s.ends_with('…'));
        assert!(s.chars().count() <= SNIPPET);
        assert_eq!(snippet("short text", &[]), "short text");
    }
}
