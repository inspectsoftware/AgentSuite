//! `brain_search`: FTS5 keyword arm + vector KNN arm, fused with weighted reciprocal rank
//! fusion, boosted by importance, recency and pinning.
//!
//! Plain RRF gives every arm's rank 1 the same credit, so a memory that shares one incidental
//! word with the query ("use") outranked the memory that semantically answers it. Each rank's
//! credit is therefore weighted: keyword hits by the share of query terms they contain, vector
//! hits by their similarity relative to the best and worst candidates.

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
    /// Only these kinds: memory (fact, decision, lesson, howto, profile, preference, focus, digest) or entity (project, person, topic, file, tool, environment). Digests (auto-written session and daily logs) are searched only when listed.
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
    #[schemars(range(min = 1, max = 25))]
    pub limit: Option<u32>,
    /// next_cursor from the previous page.
    pub cursor: Option<String>,
}

/// One searchable table: memories or entities, with the request's filters as SQL on alias `x`.
struct Arm {
    table: &'static str,
    fts: &'static str,
    bm25: &'static str,
    /// SQL for a row's searchable text, to count which query terms it contains.
    text: &'static str,
    filter: String,
    args: Vec<Sql>,
}

/// Best and worst similarity among all vector candidates (memories and entities together, so a
/// tiny entity table cannot make its nearest row look as good as the best memory).
#[derive(Clone, Copy)]
struct Spread {
    top: f32,
    floor: f32,
}

impl Spread {
    fn of(sims: impl Iterator<Item = f32>) -> Self {
        sims.fold(Self { top: f32::MIN, floor: f32::MAX }, |s, x| Self { top: s.top.max(x), floor: s.floor.min(x) })
    }

    /// 1 for the best candidate, 0 for the worst.
    fn weight(self, sim: f32) -> f64 {
        if self.top > self.floor { ((sim - self.floor) / (self.top - self.floor)) as f64 } else { 1.0 }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum Key {
    Memory(i64),
    Entity(i64),
}

/// Every hit of a search, best first, with the mode it ran in and its query terms.
pub(crate) struct Ranked {
    pub hits: Vec<(Key, f64)>,
    pub mode: &'static str,
    pub terms: Vec<String>,
}

pub(crate) fn run(b: &Brain, _ctx: &Ctx, r: Search) -> Result<(Reply, String)> {
    let limit = r.limit.unwrap_or(5).clamp(1, 25) as usize;
    let offset = match &r.cursor {
        None => 0,
        Some(c) => c.strip_prefix('o').and_then(|n| n.parse::<usize>().ok()).ok_or_else(|| {
            Error::invalid(format!("cursor '{c}' was not issued by brain_search; pass next_cursor from the previous response")).fix(EXAMPLE)
        })?,
    };
    let Ranked { hits, mode, terms } = rank(b, &r)?;
    let total = hits.len();
    let page: Vec<(Key, f64)> = hits.into_iter().skip(offset).take(limit).collect();
    let results = b.0.store.read(|c| render(c, &page, &terms))?;
    let mut out = Map::new();
    let n = results.len();
    out.insert("results".into(), results.into());
    out.insert("mode".into(), mode.into());
    if offset + limit < total {
        out.insert("next_cursor".into(), format!("o{}", offset + limit).into());
    }
    Ok((Reply::Json(Value::Object(out)), format!("brain_search \"{}\" -> {n} result{}", line(&r.query, 80), if n == 1 { "" } else { "s" })))
}

/// Ranks every candidate of both arms (at most 100 per arm and table) for `r`; paging is the
/// caller's.
pub(crate) fn rank(b: &Brain, r: &Search) -> Result<Ranked> {
    let terms = terms(&r.query);
    if terms.is_empty() {
        return Err(Error::invalid("query has no searchable words (letters or digits, 2+ chars)").fix(EXAMPLE));
    }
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
    b.0.embed.wait_if_loading(std::time::Duration::from_millis(1500));
    let qvec = b.0.embed.embed_one(r.query.clone());
    let mode = if qvec.is_some() { "hybrid" } else { "keyword" };
    let fts = terms.iter().map(|t| format!("\"{t}\"")).collect::<Vec<_>>().join(" OR ");

    let hits = b.0.store.read(|c| {
        let entity = r.entity.as_deref().map(|e| util::resolve_entity(c, e)).transpose()?.map(|(id, _)| id);
        let near = |want: bool, table: &str| match (&qvec, want) {
            (Some(v), true) => b.0.vindex.knn(c, table, v, ARM_K as usize),
            _ => Ok(Vec::new()),
        };
        let (mem_near, ent_near) = (near(want_mem, "memory_vec")?, near(want_ent, "entity_vec")?);
        let spread = Spread::of(mem_near.iter().chain(&ent_near).map(|(_, s)| *s));
        let mut scores: HashMap<Key, f64> = HashMap::new();
        if want_mem {
            let mut arm = Arm::new("memories", "memories_fts", "5.0, 1.0, 2.0", "x.title || ' ' || x.text || ' ' || x.tags");
            arm.add_in("x.kind", &mem_kinds);
            // Digests repeat their session's titles and queries (forgotten ones included), so by
            // default they would shadow the memories themselves.
            if mem_kinds.is_empty() {
                arm.filter += " AND x.kind <> 'digest'";
            }
            if !tags.is_empty() {
                arm.filter += " AND (SELECT count(DISTINCT value) FROM json_each(x.tags) WHERE value IN (SELECT value FROM json_each(?))) = ?";
                arm.args.push(Sql::Text(Value::from(tags.clone()).to_string()));
                arm.args.push(Sql::Integer(tags.len() as i64));
            }
            arm.add_common(entity.map(|e| ("x.entity_id", e)), agent.as_deref(), since.as_deref());
            arm.score(c, &memory_fts(c, &terms, &fts)?, &terms, &mem_near, spread, Key::Memory, &mut scores)?;
        }
        if want_ent {
            let mut arm = Arm::new("entities", "entities_fts", "5.0, 1.0", "x.name || ' ' || x.summary");
            arm.add_in("x.kind", &ent_kinds);
            arm.add_common(entity.map(|e| ("x.id", e)), agent.as_deref(), since.as_deref());
            arm.score(c, &fts, &terms, &ent_near, spread, Key::Entity, &mut scores)?;
        }
        let mut ranked: Vec<(Key, f64)> = scores.into_iter().collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        Ok(ranked)
    })?;
    Ok(Ranked { hits, mode, terms })
}

impl Arm {
    fn new(table: &'static str, fts: &'static str, bm25: &'static str, text: &'static str) -> Self {
        Self { table, fts, bm25, text, filter: String::from(" AND x.deleted_at IS NULL"), args: Vec::new() }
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

    /// Adds this arm's fused, boosted scores: keyword top-100 and vector top-100 (`near`), both
    /// filtered, fused by weighted RRF, then boosted per row.
    #[allow(clippy::too_many_arguments)]
    fn score(
        &self,
        c: &Connection,
        fts: &str,
        terms: &[String],
        near: &[(i64, f32)],
        spread: Spread,
        key: fn(i64) -> Key,
        scores: &mut HashMap<Key, f64>,
    ) -> Result<()> {
        // Rank in FTS alone (joining every match to its row costs ~3x at 100k rows) and let the
        // batched lookup apply the filters. With filters, over-fetch; only if a selective filter
        // keeps too few of many matches, pay for the join that filters every match.
        let filtered = !self.args.is_empty();
        let top = if filtered { 10 * ARM_K } else { ARM_K };
        let sql = format!("SELECT rowid FROM {fts} WHERE {fts} MATCH ?1 ORDER BY bm25({fts}, {w}) LIMIT {top}", fts = self.fts, w = self.bm25);
        let mut keyword = query_ids(c, &sql, [Sql::Text(fts.into())])?;
        let nearest: Vec<i64> = near.iter().map(|(id, _)| *id).collect();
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
        let cover = self.coverage(c, &keyword, terms)?;
        let keyword: Vec<(i64, f64)> = keyword.into_iter().map(|id| (id, cover.get(&id).copied().unwrap_or(1.0))).collect();
        let near: Vec<(i64, f32)> = near.iter().filter(|(id, _)| meta.contains_key(id)).copied().collect();
        let now = chrono::Utc::now();
        for (id, s) in fuse(&keyword, &near, spread) {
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

    /// Share of the query terms each keyword hit contains (at least one: FTS matched it).
    fn coverage(&self, c: &Connection, ids: &[i64], terms: &[String]) -> Result<HashMap<i64, f64>> {
        let sql = format!("SELECT x.id, {} FROM {} x WHERE x.id IN (SELECT value FROM json_each(?1))", self.text, self.table);
        let mut st = c.prepare_cached(&sql).map_err(db_err)?;
        let rows = st
            .query_map([json_ids(ids.iter().copied())], |r| {
                let words = words_all(&r.get::<_, String>(1)?);
                let hit = terms.iter().filter(|t| words.iter().any(|w| same_stem(t, w))).count().max(1);
                Ok((r.get(0)?, hit as f64 / terms.len() as f64))
            })
            .map_err(db_err)?;
        rows.collect::<rusqlite::Result<_>>().map_err(db_err)
    }
}

/// Weighted RRF over the ranked keyword hits (with their term coverage) and vector hits (with
/// their similarity). Rows scoring zero (the worst vector candidate, no keyword hit) are dropped.
fn fuse(keyword: &[(i64, f64)], near: &[(i64, f32)], spread: Spread) -> HashMap<i64, f64> {
    let mut rrf: HashMap<i64, f64> = HashMap::new();
    for (rank, (id, cover)) in keyword.iter().enumerate() {
        *rrf.entry(*id).or_default() += cover / (61.0 + rank as f64);
    }
    for (rank, (id, sim)) in near.iter().enumerate() {
        *rrf.entry(*id).or_default() += spread.weight(*sim) / (61.0 + rank as f64);
    }
    rrf.retain(|_, s| *s > 0.0);
    rrf
}

/// Same word up to a short suffix ("name"/"names", "build"/"building"): a cheap stand-in for the
/// porter stemming FTS5 matched with.
fn same_stem(a: &str, b: &str) -> bool {
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    long.starts_with(short) && (long.len() == short.len() || (short.len() >= 3 && long.len() - short.len() <= 3))
}

/// Every lowercase word of `text`, unlike [`words`] not deduped or capped.
fn words_all(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_lowercase).collect()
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
            // A title derived from the text is the snippet's own start: sending both doubles the tokens.
            let title = (!snip.starts_with(title.trim_end_matches('…'))).then_some(title);
            let wrap = |s: String| if source == "untrusted" { untrusted::wrap(&s) } else { s };
            if let Some(t) = title {
                o.insert("title".into(), wrap(t).into());
            }
            o.insert("snippet".into(), wrap(snip).into());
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
pub(crate) fn snippet(text: &str, terms: &[String]) -> String {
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

    /// Live case with bge-small: "which port does the background service use?" against m1/m4
    /// (the daemon's port, no shared keyword), m2 (tool naming, shares only "use"), m3, m5. Plain
    /// RRF ranked m2 first; weighted RRF must rank the port memories first.
    #[test]
    fn weak_keyword_hit_does_not_beat_the_semantic_answer() {
        let near = [(4, 0.574f32), (1, 0.530), (2, 0.472), (5, 0.461), (3, 0.398)];
        let spread = Spread::of(near.iter().map(|(_, s)| *s));
        let ranked = |kw: &[(i64, f64)]| {
            let mut v: Vec<_> = fuse(kw, &near, spread).into_iter().collect();
            v.sort_by(|a, b| b.1.total_cmp(&a.1));
            v.into_iter().map(|(id, _)| id).collect::<Vec<_>>()
        };
        // m2 contains 1 of the 4 query terms (port, background, service, use).
        assert_eq!(ranked(&[(2, 0.25)]), [4, 1, 2, 5], "m3 (worst, no keyword hit) is dropped");
        // Plain RRF (full keyword credit, flat vector credit) is what failed.
        let plain = |kw: &[i64]| {
            let mut s: HashMap<i64, f64> = HashMap::new();
            kw.iter().enumerate().for_each(|(r, id)| *s.entry(*id).or_default() += 1.0 / (61.0 + r as f64));
            near.iter().enumerate().for_each(|(r, (id, _))| *s.entry(*id).or_default() += 1.0 / (61.0 + r as f64));
            s.into_iter().max_by(|a, b| a.1.total_cmp(&b.1)).unwrap().0
        };
        assert_eq!(plain(&[2]), 2);
        // A full keyword match on the semantic best stays first.
        let near = [(2, 0.790f32), (4, 0.538), (1, 0.514)];
        let mut v: Vec<_> = fuse(&[(2, 0.75)], &near, Spread::of(near.iter().map(|(_, s)| *s))).into_iter().collect();
        v.sort_by(|a, b| b.1.total_cmp(&a.1));
        assert_eq!(v[0].0, 2);
    }

    #[test]
    fn stems_and_spread() {
        assert!(same_stem("names", "name") && same_stem("build", "building") && same_stem("port", "port"));
        assert!(!same_stem("port", "portability") && !same_stem("to", "tool"));
        let s = Spread::of([0.574, 0.530, 0.398].into_iter());
        assert_eq!(s.weight(0.574), 1.0);
        assert_eq!(s.weight(0.398), 0.0);
        assert_eq!(Spread::of([0.5].into_iter()).weight(0.5), 1.0);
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
