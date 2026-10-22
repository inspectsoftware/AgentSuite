//! Background upkeep: idle sessions, daily digests, snapshots, purging, embeddings.

use std::sync::atomic::Ordering;

use agentsuite_core::{ItemId, Result, fmt_ts, paths};
use agentsuite_store::{db_err, rusqlite};
use chrono::{Duration, NaiveDate, Utc};
use rusqlite::{Connection, params};
use serde_json::{Value, json};

use crate::util::{self, Who, json_ids};
use crate::{Brain, memory_embed_text, remember};

/// Agent id the daemon writes digests under.
const DAEMON: &str = "agentsuite";

impl Brain {
    /// One maintenance pass. Every step runs even if an earlier one fails; the first error is
    /// returned after all have run.
    pub fn run_maintenance(&self) -> Result<()> {
        type Step = fn(&Brain) -> Result<()>;
        let steps: [(&str, Step); 5] = [
            ("closing idle sessions", Brain::close_idle_sessions),
            ("daily digests", Brain::daily_digests),
            ("snapshot", Brain::daily_snapshot),
            ("purge", Brain::purge),
            ("embeddings", Brain::embed_maintenance),
        ];
        let mut first = None;
        for (name, step) in steps {
            if let Err(e) = step(self) {
                tracing::warn!("maintenance {name}: {e}");
                first.get_or_insert(e);
            }
        }
        first.map_or(Ok(()), Err)
    }

    fn close_idle_sessions(&self) -> Result<()> {
        let mins = self.0.cfg.session_idle_minutes;
        let cutoff = fmt_ts(Utc::now() - Duration::minutes(mins.into()));
        let ids: Vec<i64> = self.0.store.read(|c| {
            let mut st = c.prepare("SELECT id FROM sessions WHERE ended_at IS NULL AND last_seen_at < ?1").map_err(db_err)?;
            st.query_map([cutoff], |r| r.get(0)).map_err(db_err)?.collect::<rusqlite::Result<_>>().map_err(db_err)
        })?;
        for id in ids {
            self.end_session_auto(id, &format!("idle for over {mins} min"))?;
        }
        Ok(())
    }

    /// A `digest` memory for each of the last 7 past days that had events and has none yet.
    fn daily_digests(&self) -> Result<()> {
        let today = Utc::now().date_naive();
        for back in 1..=7 {
            let day = today - Duration::days(back);
            let key = format!("digest:{day}");
            if self.0.store.meta(&key)?.is_some() {
                continue;
            }
            let Some(text) = self.0.store.read(|c| day_digest(c, day))? else { continue };
            let title = format!("Daily digest {day}");
            let tags = vec!["digest".to_string(), day.to_string()];
            let vec = self.0.embed.embed_one(memory_embed_text(&title, &text, &tags));
            let who = Who { agent: DAEMON.into(), session: None };
            self.write(|tx| {
                let id = remember::insert_digest(tx, &who, &title, &text, &tags, None)?;
                match &vec {
                    Some(v) => self.put_vec(tx, "memory_vec", id, v)?,
                    None => self.0.backfill_due.store(true, Ordering::SeqCst),
                }
                util::event(tx, &who, "digest.created", Some(ItemId::Memory(id)), None, &format!("daily digest m{id} for {day}"), None)?;
                tx.execute("INSERT OR REPLACE INTO meta(key, value) VALUES (?1, ?2)", params![key, format!("m{id}")]).map_err(db_err)?;
                Ok(())
            })?;
        }
        Ok(())
    }

    /// `snapshots/brain-<today>.db` once a day. Snapshots older than `snapshot_keep_days` are
    /// deleted, the manual and `pre-import-<time>.db` ones too (each is a full brain), and so are
    /// `.tmp` leftovers of copies killed mid-way (only finished copies get the final name).
    fn daily_snapshot(&self) -> Result<()> {
        let dir = paths::snapshots(&self.0.home);
        let today = Utc::now().date_naive();
        let file = dir.join(format!("brain-{today}.db"));
        if !file.exists() {
            self.0.store.snapshot(&file)?;
        }
        let oldest = today - Duration::days(self.0.cfg.snapshot_keep_days.into());
        for entry in std::fs::read_dir(&dir)?.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let date = name
                .strip_suffix(".db")
                .and_then(|n| n.strip_prefix("brain-").or_else(|| n.strip_prefix("pre-import-")))
                .and_then(|n| n.get(..10)?.parse::<NaiveDate>().ok());
            if date.is_some_and(|d| d < oldest) || name.ends_with(".db.tmp") || name.ends_with(".db.tmp-journal") {
                std::fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    }

    /// Snapshots the brain now, for the human: `{"name":"brain-<date>-manual-<HHMMSS>.db"}` (UTC)
    /// in `snapshots/`, pruned like the daily ones.
    pub fn snapshot_now(&self) -> Result<Value> {
        self.human("api.snapshot", json!({}), |_| {
            let name = Utc::now().format("brain-%Y-%m-%d-manual-%H%M%S.db").to_string();
            self.0.store.snapshot(&paths::snapshots(&self.0.home).join(&name))?;
            Ok(json!({"name": name}))
        })
    }

    /// `{"snapshots":[{name, bytes, created_at, kind}]}`, newest first; `kind` is `daily`,
    /// `manual` or `pre-import`, `created_at` the file's modification time.
    pub fn snapshots(&self) -> Result<Value> {
        let mut out: Vec<(String, Value)> = Vec::new();
        let entries = match std::fs::read_dir(paths::snapshots(&self.0.home)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(json!({"snapshots": []})),
            res => res?,
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let kind = match name.strip_suffix(".db") {
                Some(n) if n.starts_with("pre-import-") => "pre-import",
                Some(n) if n.starts_with("brain-") && n.contains("-manual-") => "manual",
                Some(n) if n.starts_with("brain-") => "daily",
                _ => continue,
            };
            let meta = entry.metadata()?;
            let created = meta.modified().map(|t| fmt_ts(t.into())).unwrap_or_default();
            out.push((created.clone(), json!({"name": name, "bytes": meta.len(), "created_at": created, "kind": kind})));
        }
        out.sort_by(|a, b| b.0.cmp(&a.0));
        Ok(json!({"snapshots": out.into_iter().map(|(_, v)| v).collect::<Vec<_>>()}))
    }

    /// Deletes rows soft-deleted more than `soft_delete_days` ago, with their vectors, versions
    /// and dangling links. Events stay.
    fn purge(&self) -> Result<()> {
        let cutoff = fmt_ts(Utc::now() - Duration::days(self.0.cfg.soft_delete_days.into()));
        self.write(|tx| {
            let mems = ids(tx, "SELECT id FROM memories WHERE deleted_at < ?1", &cutoff)?;
            let ents = ids(tx, "SELECT id FROM entities WHERE deleted_at < ?1", &cutoff)?;
            if mems.is_empty() && ents.is_empty() {
                tx.execute("DELETE FROM links WHERE deleted_at < ?1", [&cutoff]).map_err(db_err)?;
                return Ok(());
            }
            let (m, e) = (json_ids(mems.iter().copied()), json_ids(ents.iter().copied()));
            let item_ids: Vec<String> = mems.iter().map(|n| format!("m{n}")).chain(ents.iter().map(|n| format!("e{n}"))).collect();
            let items = serde_json::to_string(&item_ids)?;
            tx.execute("UPDATE memories SET entity_id = NULL WHERE entity_id IN (SELECT value FROM json_each(?1))", [&e]).map_err(db_err)?;
            tx.execute("UPDATE sessions SET project_id = NULL WHERE project_id IN (SELECT value FROM json_each(?1))", [&e]).map_err(db_err)?;
            tx.execute(
                "DELETE FROM links WHERE deleted_at < ?1 OR src IN (SELECT value FROM json_each(?2)) OR dst IN (SELECT value FROM json_each(?2))",
                params![cutoff, items],
            )
            .map_err(db_err)?;
            tx.execute("DELETE FROM memory_versions WHERE item_id IN (SELECT value FROM json_each(?1))", [&items]).map_err(db_err)?;
            for (table, list) in [("memory_vec", &mems), ("entity_vec", &ents)] {
                for &id in list.iter() {
                    self.drop_vec(tx, table, id)?;
                }
            }
            tx.execute("DELETE FROM memories WHERE id IN (SELECT value FROM json_each(?1))", [&m]).map_err(db_err)?;
            tx.execute("DELETE FROM entities WHERE id IN (SELECT value FROM json_each(?1))", [&e]).map_err(db_err)?;
            tracing::info!("purged {} memories and {} entities forgotten before {cutoff}", mems.len(), ents.len());
            Ok(())
        })
    }
}

fn ids(c: &Connection, sql: &str, arg: &str) -> Result<Vec<i64>> {
    let mut st = c.prepare(sql).map_err(db_err)?;
    st.query_map([arg], |r| r.get(0)).map_err(db_err)?.collect::<rusqlite::Result<_>>().map_err(db_err)
}

/// Mechanical digest of one UTC day: sessions, memories created, decisions. `None` if the day
/// had no events but digests (a running daemon would otherwise digest its own digests forever),
/// tool calls and notes.
fn day_digest(c: &Connection, day: NaiveDate) -> Result<Option<String>> {
    let start = fmt_ts(day.and_hms_opt(0, 0, 0).expect("midnight").and_utc());
    let end = fmt_ts((day + Duration::days(1)).and_hms_opt(0, 0, 0).expect("midnight").and_utc());
    let events: i64 = c
        .query_row(
            "SELECT count(*) FROM events WHERE ts >= ?1 AND ts < ?2 AND type NOT IN ('tool.called', 'note', 'digest.created')",
            [&start, &end],
            |r| r.get(0),
        )
        .map_err(db_err)?;
    if events == 0 {
        return Ok(None);
    }
    let lines = |sql: &str, limit: i64| -> Result<(Vec<String>, i64)> {
        let mut st = c.prepare(sql).map_err(db_err)?;
        let rows: Vec<(String, i64)> = st
            .query_map(params![start, end, limit], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(db_err)?
            .collect::<rusqlite::Result<_>>()
            .map_err(db_err)?;
        let total = rows.first().map_or(0, |r| r.1);
        Ok((rows.into_iter().map(|r| r.0).collect(), total))
    };
    let (sessions, n_sessions) = lines(
        "SELECT 's' || id || ' ' || agent_id || coalesce(': ' || purpose, '') || coalesce(' — ' || summary, ''), count(*) OVER ()
         FROM sessions WHERE started_at < ?2 AND coalesce(ended_at, ?1) >= ?1 ORDER BY id LIMIT ?3",
        20,
    )?;
    let (memories, n_memories) = lines(
        "SELECT summary, count(*) OVER () FROM events WHERE ts >= ?1 AND ts < ?2 AND type = 'memory.created' ORDER BY id LIMIT ?3",
        25,
    )?;
    let (decisions, n_decisions) = lines(
        "SELECT summary, count(*) OVER () FROM events WHERE ts >= ?1 AND ts < ?2 AND type = 'decision.made' ORDER BY id LIMIT ?3",
        15,
    )?;
    let mut text = format!("{day}: {n_sessions} sessions, {n_memories} memories created, {n_decisions} decisions, {events} events.\n");
    for (title, list, total) in [("Sessions", &sessions, n_sessions), ("Memories", &memories, n_memories), ("Decisions", &decisions, n_decisions)] {
        if list.is_empty() {
            continue;
        }
        text += &format!("{title}:\n");
        for l in list {
            text += &format!("- {}\n", util::line(l, 200));
        }
        if total > list.len() as i64 {
            text += &format!("- (+{} more: timeline_query({{\"since\":\"{day}\",\"until\":\"{}\"}}))\n", total - list.len() as i64, day + Duration::days(1));
        }
    }
    Ok(Some(text.trim_end().to_string()))
}
