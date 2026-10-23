//! `brain_forget`: soft delete (restorable until purged) with a budget per agent and hour;
//! beyond it, a `delete` approval for the human.

use agentsuite_core::{Error, ErrorCode, HUMAN, ItemId, Result, now};
use agentsuite_perms::approvals::{self, Filed};
use agentsuite_store::{db_err, rusqlite};
use rusqlite::{Connection, OptionalExtension, params};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;

use crate::util::{self, Who, line};
use crate::{Brain, Ctx, Reply};

pub(crate) const EXAMPLE: &str = r#"brain_forget({"ids":["m42"],"reason":"superseded by m57"})"#;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Forget {
    /// Memory (m), entity (e) or link (l) ids, max 25.
    pub ids: Vec<String>,
    /// Why (required).
    pub reason: String,
    /// true restores forgotten items instead.
    pub restore: Option<bool>,
}

/// State of one item before the call.
pub(crate) struct Item {
    id: ItemId,
    pub found: bool,
    pub deleted: bool,
    protected: bool,
    label: String,
    entity: Option<i64>,
}

pub(crate) fn run(b: &Brain, ctx: &Ctx, r: Forget) -> Result<(Reply, String)> {
    if r.ids.is_empty() || r.ids.len() > 25 {
        return Err(Error::invalid("pass 1-25 ids").fix(EXAMPLE));
    }
    let reason = line(&r.reason, 500);
    if reason.is_empty() {
        return Err(Error::invalid("reason is required: say why, so the human can review it").fix(EXAMPLE));
    }
    let mut ids: Vec<ItemId> = Vec::new();
    for s in &r.ids {
        let id: ItemId = s.parse()?;
        if !matches!(id, ItemId::Memory(_) | ItemId::Entity(_) | ItemId::Link(_)) {
            return Err(Error::invalid(format!("{id} cannot be forgotten: only memories (m), entities (e) and links (l) can")).fix(EXAMPLE));
        }
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    let restore = r.restore.unwrap_or(false);
    let budget = b.0.cfg.forgets_per_session;
    let who = Who::of(ctx);
    // Err: the live ids of a forget beyond the budget and what was left of it (nothing written).
    let done = b.write(|tx| {
        let used = forgotten_lately(tx, &who.agent)?;
        let items = ids.iter().map(|&id| load(tx, id)).collect::<Result<Vec<_>>>()?;
        let mut results = Vec::new();
        let mut forgotten = 0u32;
        if restore {
            for it in &items {
                let res = match (it.found, it.deleted) {
                    (false, _) => "not found (purged)",
                    (true, false) => "not forgotten",
                    (true, true) => {
                        set_deleted(tx, it, None, &who, &reason)?;
                        "restored"
                    }
                };
                results.push(json!({"id": it.id.to_string(), "result": res}));
            }
            return Ok(Ok((results, used)));
        }
        if let Some(p) = items.iter().find(|i| i.found && !i.deleted && i.protected) {
            return Err(Error::new(ErrorCode::Forbidden, format!("only the human can delete pinned or human-written items ({})", p.id))
                .fix(r#"leave it; if it is wrong, brain_remember({"id":"...","text":"<correction>"}) saves a proposal for the human"#));
        }
        let live: Vec<String> = items.iter().filter(|i| i.found && !i.deleted).map(|i| i.id.to_string()).collect();
        if live.len() as u32 > budget.saturating_sub(used) {
            return Ok(Err((live, budget.saturating_sub(used))));
        }
        for it in &items {
            let res = match (it.found, it.deleted) {
                (false, _) => "not found",
                (true, true) => "already forgotten",
                (true, false) => {
                    set_deleted(tx, it, Some(&now()), &who, &reason)?;
                    forgotten += 1;
                    "forgotten"
                }
            };
            results.push(json!({"id": it.id.to_string(), "result": res}));
        }
        Ok(Ok((results, used + forgotten)))
    })?;
    let (results, used) = done.map_err(|(live, left)| over_budget(b, ctx, &live, left, &reason))?;
    let summary = format!("brain_forget {} items{}", results.len(), if restore { " (restore)" } else { "" });
    Ok((Reply::Json(json!({"results": results, "budget_left": budget.saturating_sub(used)})), summary))
}

/// Items `agent` forgot in the last hour. The budget counts per agent, from the timeline, so a
/// new session (or a daemon restart) does not reset it.
fn forgotten_lately(c: &Connection, agent: &str) -> Result<u32> {
    let since = agentsuite_core::fmt_ts(chrono::Utc::now() - chrono::Duration::hours(1));
    c.prepare_cached(
        "SELECT count(*) FROM events WHERE agent_id = ?1 AND ts > ?2 AND type IN ('memory.forgotten', 'entity.forgotten', 'link.forgotten')",
    )
    .and_then(|mut st| st.query_row(params![agent, since], |r| r.get(0)))
    .map_err(db_err)
}

/// The refusal of a forget beyond the budget, after filing a `delete` approval: if the human
/// approves it, the items are forgotten for the agent.
fn over_budget(b: &Brain, ctx: &Ctx, live: &[String], left: u32, reason: &str) -> Error {
    let head = format!(
        "forget budget: {left} of {} items left this hour and this call forgets {}; more needs human approval",
        b.0.cfg.forgets_per_session,
        live.len()
    );
    let details = json!({"ids": live, "reason": reason});
    match b.request_approval(ctx, approvals::DELETE, &live.join(","), reason, Some(&details)) {
        Ok(Filed::Denied(id)) => Error::new(ErrorCode::Forbidden, format!("{head}, and the human denied forgetting these (a{id}) in the last 24 h"))
            .fix(format!("leave them, or forget at most {left} now")),
        Ok(f) => Error::new(
            ErrorCode::Forbidden,
            format!("{head}: approval a{} asks the human to forget all {} ({})", f.id(), live.len(), crate::access::how_to_approve(f.id())),
        )
        .fix(format!(r#"nothing to retry: they are forgotten if the human approves a{0}; brain_get({{"id":"a{0}"}}) shows the decision"#, f.id())),
        Err(e) => e,
    }
}

pub(crate) fn load(c: &Connection, id: ItemId) -> Result<Item> {
    let sql = match id {
        ItemId::Memory(_) => {
            "SELECT deleted_at IS NOT NULL, pinned = 1 OR source = 'human' OR created_by = ?2 OR updated_by = ?2,
                    CASE WHEN source = 'untrusted' THEN '[untrusted]' ELSE '\"' || substr(title, 1, 60) || '\"' END, entity_id
             FROM memories WHERE id = ?1"
        }
        ItemId::Entity(_) => {
            "SELECT deleted_at IS NOT NULL, pinned = 1 OR source = 'human' OR created_by = ?2 OR updated_by = ?2,
                    kind || ' \"' || name || '\"', id FROM entities WHERE id = ?1"
        }
        _ => "SELECT deleted_at IS NOT NULL, created_by = ?2, src || ' ' || rel || ' ' || dst, NULL FROM links WHERE id = ?1",
    };
    let row: Option<(bool, bool, String, Option<i64>)> = c
        .prepare_cached(sql)
        .and_then(|mut st| st.query_row(params![id.num(), HUMAN], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).optional())
        .map_err(db_err)?;
    Ok(match row {
        Some((deleted, protected, label, entity)) => Item { id, found: true, deleted, protected, label, entity },
        None => Item { id, found: false, deleted: false, protected: false, label: String::new(), entity: None },
    })
}

/// Soft-deletes (`at` = now) or restores (`at` = None) one item and records the event.
pub(crate) fn set_deleted(c: &Connection, it: &Item, at: Option<&str>, who: &Who, reason: &str) -> Result<()> {
    let (table, noun) = match it.id {
        ItemId::Memory(_) => ("memories", "memory"),
        ItemId::Entity(_) => ("entities", "entity"),
        _ => ("links", "link"),
    };
    if at.is_none() {
        restorable(c, it)?;
    }
    c.prepare_cached(&format!("UPDATE {table} SET deleted_at = ?2, deleted_by = ?3, deleted_reason = ?4 WHERE id = ?1"))
        .and_then(|mut st| st.execute(params![it.id.num(), at, at.map(|_| &who.agent), at.map(|_| reason)]))
        .map_err(db_err)?;
    let (ty, summary) = match at {
        Some(_) => (format!("{noun}.forgotten"), format!("forgot {} {}: {reason}", it.id, it.label)),
        None => (format!("{noun}.restored"), format!("restored {} {}: {reason}", it.id, it.label)),
    };
    util::event(c, who, &ty, Some(it.id), it.entity, &summary, None)?;
    Ok(())
}

/// A forgotten entity or link can come back only if nothing live took its unique key meanwhile.
fn restorable(c: &Connection, it: &Item) -> Result<()> {
    let sql = match it.id {
        ItemId::Entity(_) => {
            "SELECT o.id FROM entities e JOIN entities o ON o.kind = e.kind AND o.name = e.name COLLATE NOCASE
             WHERE e.id = ?1 AND o.deleted_at IS NULL AND o.id <> e.id"
        }
        ItemId::Link(_) => {
            "SELECT o.id FROM links l JOIN links o ON o.src = l.src AND o.dst = l.dst AND o.rel = l.rel
             WHERE l.id = ?1 AND o.deleted_at IS NULL AND o.id <> l.id"
        }
        _ => return Ok(()),
    };
    let clash: Option<i64> = c.query_row(sql, [it.id.num()], |r| r.get(0)).optional().map_err(db_err)?;
    match clash {
        Some(other) => {
            let other = if matches!(it.id, ItemId::Entity(_)) { ItemId::Entity(other) } else { ItemId::Link(other) };
            Err(Error::new(ErrorCode::Conflict, format!("{} cannot be restored: {other} now has the same name/key", it.id))
                .fix(format!(r#"brain_get({{"id":"{other}"}}) and keep that one"#)))
        }
        None => Ok(()),
    }
}
