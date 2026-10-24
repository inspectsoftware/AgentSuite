//! Live events for the desktop app: every tool call, timeline event, note and session change as
//! it happens, on a broadcast channel. A subscriber that falls behind loses the oldest events;
//! sending never blocks or fails a call.

use std::cell::RefCell;

use agentsuite_core::ErrorCode;
use serde::Serialize;
use serde_json::Value;

/// Events buffered per subscriber before the oldest are dropped.
pub(crate) const CAPACITY: usize = 1024;

/// Longest reply text a `call` event carries.
pub(crate) const PREVIEW: usize = 1500;

/// One thing that happened in the brain. Serializes with a `type` tag: `call`, `event`, `note`
/// or `session`. Ids use the brain's prefixed form (`s5`, `t9`, `m42`).
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LiveEvent {
    /// A finished `Brain::call`. `args` are redacted like `audit.log` (strings cut to 200 chars);
    /// `preview` is the reply text (cut to 1,500 chars, untrusted parts still wrapped) or the
    /// error with its fix.
    Call {
        ts: String,
        agent: Option<String>,
        session: Option<String>,
        tool: String,
        args: Value,
        ok: bool,
        error: Option<ErrorCode>,
        ms: u64,
        bytes: usize,
        summary: String,
        preview: String,
    },
    /// A timeline event other than `tool.called` (sent as `call`) and `note` (sent as `note`).
    Event {
        ts: String,
        id: String,
        event: String,
        agent: String,
        session: Option<String>,
        item: Option<String>,
        /// The entity the event is filed under (`e7`): the project for sessions, tasks, files
        /// and approvals, a memory's entity, the entity itself.
        entity: Option<String>,
        summary: String,
    },
    /// `session_note`: an agent narrating its work.
    Note { ts: String, agent: String, session: String, text: String },
    /// A session started (`end_kind` null) or ended (`explicit`, `auto` or `human`).
    Session {
        ts: String,
        session: String,
        agent: String,
        model: Option<String>,
        purpose: Option<String>,
        state: &'static str,
        end_kind: Option<&'static str>,
    },
    /// What a job (`env_exec`, an env's creation) printed, as it runs: stdout and stderr in the
    /// order they came, secrets redacted, at most 16 KB per event (a burst is cut in the middle).
    #[serde(rename = "job.output")]
    JobOutput { ts: String, job: String, env: String, agent: String, session: Option<String>, text: String },
    /// A job ended: `state` done (any exit code), failed or timeout. `entity` is the project of
    /// the session that started it.
    #[serde(rename = "job.ended")]
    JobEnded { ts: String, job: String, env: String, agent: String, session: Option<String>, entity: Option<String>, state: String, exit_code: Option<i64> },
}

thread_local! {
    /// Timeline events the write transaction on this thread recorded, sent once it commits
    /// (`Brain::write`). `util::event` sees only a connection, and a rolled-back write must not
    /// show up live.
    static PENDING: RefCell<Vec<LiveEvent>> = const { RefCell::new(Vec::new()) };
}

pub(crate) fn defer(e: LiveEvent) {
    PENDING.with_borrow_mut(|p| p.push(e));
}

pub(crate) fn take_pending() -> Vec<LiveEvent> {
    PENDING.with_borrow_mut(std::mem::take)
}
