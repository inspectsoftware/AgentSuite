//! The brain map (the app's graph view): entities, optionally memories, and the links between
//! them, in one response capped for WebGL. Plain scans, sorted and cut here (SQLite's sorter and
//! window functions cost more than the scans at 50k rows), serialized straight from structs.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

use agentsuite_core::{EntityKind, Error, ItemId, MemoryKind, Result, slug};
use agentsuite_store::{db_err, rusqlite};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::Brain;
use crate::util::{self, line};

/// Query of `GET /api/graph`.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GraphQuery {
    /// Comma-separated entity and/or memory kinds. Entity kinds filter the entities, memory
    /// kinds the memories; a side with none listed is not filtered (memories then leave out
    /// digests).
    pub kinds: Option<String>,
    /// Only nodes created by this agent.
    pub agent: Option<String>,
    /// Only nodes updated at or after this time (YYYY-MM-DD or RFC 3339).
    pub since: Option<String>,
    /// Only nodes updated before this time.
    pub until: Option<String>,
    /// Memories as nodes too, each linked to its entity (default false).
    pub memories: Option<bool>,
    /// Most nodes, default 5,000, max 50,000.
    pub limit: Option<u32>,
}

/// Default and largest node count of one graph.
const LIMIT: u32 = 5_000;
const LIMIT_MAX: u32 = 50_000;
/// Most edges one graph carries (links are sparse; this only guards against a pathological brain).
const EDGES_MAX: usize = 4 * LIMIT_MAX as usize;
const EXAMPLE: &str = "GET /api/graph?kinds=project,person&since=2026-10-01&memories=true&limit=5000";

/// One node: an entity (`e7`) or a memory (`m42`).
#[derive(Serialize)]
struct Node {
    id: String,
    kind: String,
    label: String,
    importance: i64,
    size: f64,
    agent: String,
    updated_at: String,
    /// Entities: their live memories.
    #[serde(skip_serializing_if = "Option::is_none")]
    memories: Option<i64>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    untrusted: bool,
    /// Memories: their entity.
    #[serde(skip)]
    entity: Option<i64>,
    #[serde(skip)]
    n: i64,
}

#[derive(Serialize)]
struct Edge {
    id: String,
    src: String,
    dst: String,
    rel: String,
}

#[derive(Serialize)]
struct Graph {
    nodes: Vec<Node>,
    edges: Vec<Edge>,
    truncated: bool,
    total: usize,
}

/// A node id as a key, without building strings for the edge filter.
fn key(id: &str) -> Option<(u8, i64)> {
    match id.parse::<ItemId>().ok()? {
        ItemId::Entity(n) => Some((b'e', n)),
        ItemId::Memory(n) => Some((b'm', n)),
        _ => None,
    }
}

/// Relative node size: entities grow with importance and their memory count, memories with
/// importance (always smaller than an entity).
fn entity_size(importance: i64, memories: i64) -> f64 {
    ((2.0 + importance as f64 + 2.5 * (1.0 + memories as f64).ln()) * 10.0).round() / 10.0
}

fn memory_size(importance: i64) -> f64 {
    ((1.0 + 0.3 * importance as f64) * 10.0).round() / 10.0
}

/// The rows of `sql` (bound to the filters) as nodes, memories when `memory`.
fn scan(c: &rusqlite::Connection, sql: &str, args: impl rusqlite::Params, memory: bool) -> Result<Vec<Node>> {
    let mut st = c.prepare_cached(sql).map_err(db_err)?;
    let rows = st.query_map(args, |r| {
        Ok(Node {
            id: String::new(),
            kind: r.get(1)?,
            label: r.get(2)?,
            importance: r.get(3)?,
            size: 0.0,
            agent: r.get(4)?,
            updated_at: r.get(5)?,
            memories: None,
            untrusted: memory && r.get::<_, bool>(7)?,
            entity: if memory { r.get(6)? } else { None },
            n: r.get(0)?,
        })
    });
    rows.and_then(|r| r.collect()).map_err(db_err)
}

/// Gives the kept `nodes` their id (`prefix` + number), label and size.
fn finish(nodes: &mut [Node], prefix: char) {
    for node in nodes {
        node.id = format!("{prefix}{}", node.n);
        node.label = line(&node.label, 80);
        node.size = match node.memories {
            Some(m) => entity_size(node.importance, m),
            None => memory_size(node.importance),
        };
    }
}

impl Brain {
    /// [`Brain::graph_json`] as a value (tests, callers that edit it).
    pub fn graph(&self, q: GraphQuery) -> Result<Value> {
        Ok(serde_json::from_str(&self.graph_json(q)?)?)
    }

    /// `{nodes: [{id, kind, label, importance, size, agent, updated_at, memories?, untrusted?}],
    /// edges: [{id, src, dst, rel}], truncated, total}`, serialized (the daemon sends it as it
    /// is: a 50k-node graph is ~10 MB, and a `Value` tree of it costs more than the queries).
    /// Entities come first (by importance, memory count, recency), then memories (by importance,
    /// recency) while the cap allows; edges are the live links between returned nodes (`l3`,
    /// labelled by `rel`) and memory → entity (`m42>e7`, rel `about`). `truncated`: nodes (or
    /// edges) were left out; `total`: nodes matching the filters. Labels are raw text, one line
    /// of at most 80 chars (`untrusted: true` marks untrusted memories); `size` is relative.
    pub fn graph_json(&self, q: GraphQuery) -> Result<String> {
        let limit = q.limit.unwrap_or(LIMIT).clamp(1, LIMIT_MAX) as usize;
        let (mut ekinds, mut mkinds) = (Vec::new(), Vec::new());
        for k in q.kinds.as_deref().unwrap_or_default().split(',').map(str::trim).filter(|k| !k.is_empty()) {
            if let Ok(e) = k.parse::<EntityKind>() {
                ekinds.push(e.as_str());
            } else if let Ok(m) = k.parse::<MemoryKind>() {
                mkinds.push(m.as_str());
            } else {
                return Err(Error::invalid(format!("'{k}' is neither an entity nor a memory kind"))
                    .fix(format!("use project, person, topic, file, tool, environment, fact, decision, lesson, howto, profile, preference, focus or digest: {EXAMPLE}")));
            }
        }
        let list = |v: &[&str]| (!v.is_empty()).then(|| serde_json::to_string(v)).transpose();
        let (ekinds, mkinds) = (list(&ekinds)?, list(&mkinds)?);
        let agent = q.agent.as_deref().map(slug).filter(|a| !a.is_empty());
        let since = q.since.as_deref().map(|s| util::ts_arg("since", s, EXAMPLE)).transpose()?;
        let until = q.until.as_deref().map(|s| util::ts_arg("until", s, EXAMPLE)).transpose()?;
        let graph = self.0.store.read(|c| {
            let mut entities = scan(
                c,
                "SELECT id, kind, name, importance, created_by, updated_at FROM entities
                 WHERE deleted_at IS NULL AND (?1 IS NULL OR kind IN (SELECT value FROM json_each(?1)))
                   AND (?2 IS NULL OR created_by = ?2) AND (?3 IS NULL OR updated_at >= ?3) AND (?4 IS NULL OR updated_at < ?4)",
                rusqlite::params![ekinds, agent, since, until],
                false,
            )?;
            if !entities.is_empty() {
                // A full scan: through memories_entity, each row would cost a lookup for deleted_at.
                let mut st = c
                    .prepare_cached("SELECT entity_id, count(*) FROM memories NOT INDEXED WHERE deleted_at IS NULL AND entity_id IS NOT NULL GROUP BY entity_id")
                    .map_err(db_err)?;
                let counts: HashMap<i64, i64> = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).and_then(|r| r.collect()).map_err(db_err)?;
                for e in &mut entities {
                    e.memories = Some(counts.get(&e.n).copied().unwrap_or(0));
                }
            }
            let mut total = entities.len();
            entities.sort_by(|a, b| {
                (Reverse(a.importance), Reverse(a.memories), Reverse(&a.updated_at), a.n).cmp(&(Reverse(b.importance), Reverse(b.memories), Reverse(&b.updated_at), b.n))
            });
            entities.truncate(limit);
            finish(&mut entities, 'e');
            let mut keys: HashSet<(u8, i64)> = entities.iter().map(|e| (b'e', e.n)).collect();
            let mut nodes = entities;
            let mut edges = Vec::new();
            if q.memories == Some(true) {
                let mut memories = scan(
                    c,
                    "SELECT id, kind, title, importance, created_by, updated_at, entity_id, source = 'untrusted' FROM memories
                     WHERE deleted_at IS NULL AND (?1 IS NULL AND kind <> 'digest' OR kind IN (SELECT value FROM json_each(?1)))
                       AND (?2 IS NULL OR created_by = ?2) AND (?3 IS NULL OR updated_at >= ?3) AND (?4 IS NULL OR updated_at < ?4)",
                    rusqlite::params![mkinds, agent, since, until],
                    true,
                )?;
                total += memories.len();
                memories.sort_by(|a, b| (Reverse(a.importance), Reverse(&a.updated_at), a.n).cmp(&(Reverse(b.importance), Reverse(&b.updated_at), b.n)));
                memories.truncate(limit - nodes.len());
                finish(&mut memories, 'm');
                for m in &memories {
                    keys.insert((b'm', m.n));
                    if let Some(e) = m.entity.filter(|e| keys.contains(&(b'e', *e))) {
                        edges.push(Edge { id: format!("{}>e{e}", m.id), src: m.id.clone(), dst: format!("e{e}"), rel: "about".into() });
                    }
                }
                nodes.extend(memories);
            }
            let mut truncated = total > nodes.len();
            let mut st = c.prepare_cached("SELECT id, src, dst, rel FROM links WHERE deleted_at IS NULL ORDER BY id").map_err(db_err)?;
            let mut rows = st.query([]).map_err(db_err)?;
            while let Some(r) = rows.next().map_err(db_err)? {
                let (src, dst): (String, String) = (r.get(1).map_err(db_err)?, r.get(2).map_err(db_err)?);
                let both = key(&src).is_some_and(|k| keys.contains(&k)) && key(&dst).is_some_and(|k| keys.contains(&k));
                if !both {
                    continue;
                }
                if edges.len() >= EDGES_MAX {
                    truncated = true;
                    break;
                }
                edges.push(Edge { id: format!("l{}", r.get::<_, i64>(0).map_err(db_err)?), src, dst, rel: r.get(3).map_err(db_err)? });
            }
            Ok(Graph { nodes, edges, truncated, total })
        })?;
        Ok(serde_json::to_string(&graph)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_grow_with_importance_and_memories() {
        assert!(entity_size(3, 0) < entity_size(3, 10) && entity_size(1, 5) < entity_size(5, 5));
        assert!(memory_size(5) < entity_size(1, 0), "a memory never outgrows an entity");
        assert_eq!((key("e7"), key("m42"), key("l3"), key("x")), (Some((b'e', 7)), Some((b'm', 42)), None, None));
    }
}
