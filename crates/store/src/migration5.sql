-- Migration 5 (Phase 4, docs/PHASE4.md): webhooks registered per API key, and their deliveries.
-- Both are this device's own (like credentials): never exported, kept across import and restore.

-- Hooks (ids shown as w3). The secret signs every body (HMAC-SHA256); it is shown once, at creation.
CREATE TABLE webhooks (
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  agent_id   TEXT NOT NULL,                     -- who registered it: an API key's agent key-<name>, or the owner's session agent
  session_id INTEGER,
  url        TEXT NOT NULL,
  events     TEXT NOT NULL DEFAULT '[]',        -- JSON array of event types; [] = every type
  project_id INTEGER REFERENCES entities(id) ON DELETE SET NULL,  -- only events filed under it
  secret     TEXT NOT NULL,
  created_at TEXT NOT NULL
) STRICT;
CREATE INDEX webhooks_agent ON webhooks(agent_id);

-- One row per event per hook: the exact signed body, retried with backoff until delivered or failed.
CREATE TABLE webhook_deliveries (
  id              INTEGER PRIMARY KEY AUTOINCREMENT,
  hook_id         INTEGER NOT NULL REFERENCES webhooks(id) ON DELETE CASCADE,
  event_id        TEXT NOT NULL,                -- t42
  event_type      TEXT NOT NULL,
  payload         TEXT NOT NULL,
  state           TEXT NOT NULL DEFAULT 'pending' CHECK (state IN ('pending', 'delivered', 'failed')),
  attempts        INTEGER NOT NULL DEFAULT 0,
  next_at         TEXT,                         -- when the next try is due (pending only)
  last_status     INTEGER,                      -- HTTP status of the last try
  last_error      TEXT,
  created_at      TEXT NOT NULL,
  last_attempt_at TEXT,
  delivered_at    TEXT
) STRICT;
CREATE INDEX webhook_deliveries_due ON webhook_deliveries(next_at) WHERE state = 'pending';
CREATE INDEX webhook_deliveries_hook ON webhook_deliveries(hook_id, id);
