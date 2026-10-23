-- Migration 3 (Phase 2): credentials, approvals, tasks + locks, workspace file index and
-- versions, watcher inbox, Markdown mirror state. Contract: docs/PHASE2.md.

-- Agent tokens and API keys. Secrets are never stored, only their sha256.
CREATE TABLE credentials (
  id                 INTEGER PRIMARY KEY AUTOINCREMENT,
  kind               TEXT NOT NULL CHECK (kind IN ('agent', 'api_key')),
  name               TEXT NOT NULL,
  agent_id           TEXT NOT NULL REFERENCES agents(id),
  secret_hash        TEXT NOT NULL UNIQUE,
  prefix             TEXT NOT NULL,             -- first 8 chars of the secret, for display
  rate_limit_per_min INTEGER,                   -- API keys; NULL = no limit
  created_at         TEXT NOT NULL,
  expires_at         TEXT,
  last_used_at       TEXT,
  revoked_at         TEXT
) STRICT;
CREATE UNIQUE INDEX credentials_name ON credentials(kind, name) WHERE revoked_at IS NULL;

-- Things only the human may allow: scope grants, bulk deletes, plugins, network, terminal.
CREATE TABLE approvals (
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  kind       TEXT NOT NULL CHECK (kind IN ('scope', 'delete', 'plugin', 'env_network', 'terminal')),
  agent_id   TEXT NOT NULL,
  session_id INTEGER,
  subject    TEXT NOT NULL,                     -- e.g. 'files:agentsuite', 'm12,m13', plugin name
  reason     TEXT,
  details    TEXT,                              -- JSON
  status     TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'approved', 'denied', 'expired')),
  created_at TEXT NOT NULL,
  expires_at TEXT NOT NULL,
  decided_at TEXT,
  decided_by TEXT
) STRICT;
CREATE INDEX approvals_status ON approvals(status, created_at);
CREATE UNIQUE INDEX approvals_pending ON approvals(kind, agent_id, subject) WHERE status = 'pending';

-- Shared task board (ids shown as k12).
CREATE TABLE tasks (
  id             INTEGER PRIMARY KEY AUTOINCREMENT,
  project_id     INTEGER REFERENCES entities(id) ON DELETE SET NULL,
  title          TEXT NOT NULL,
  body           TEXT NOT NULL DEFAULT '',
  status         TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'in_progress', 'blocked', 'done', 'cancelled')),
  priority       INTEGER NOT NULL DEFAULT 3 CHECK (priority BETWEEN 1 AND 5),
  assignee       TEXT,                          -- agent id, or NULL for anyone
  depends_on     TEXT NOT NULL DEFAULT '[]',    -- JSON array of task ids ("k3")
  created_by     TEXT NOT NULL,
  session_id     INTEGER,
  created_at     TEXT NOT NULL,
  updated_by     TEXT NOT NULL,
  updated_at     TEXT NOT NULL,
  version        INTEGER NOT NULL DEFAULT 1,
  deleted_at     TEXT,
  deleted_by     TEXT,
  deleted_reason TEXT
) STRICT;
CREATE INDEX tasks_project ON tasks(project_id, status, priority);
CREATE INDEX tasks_assignee ON tasks(assignee, status);
-- Task history goes to memory_versions with item_id 'k12'.

-- Leases: one holder per resource ('task:k12') until expires_at.
CREATE TABLE locks (
  resource       TEXT PRIMARY KEY,
  holder_agent   TEXT NOT NULL,
  holder_session INTEGER,
  acquired_at    TEXT NOT NULL,
  expires_at     TEXT NOT NULL
) STRICT;
CREATE INDEX locks_session ON locks(holder_session);

-- Workspace files (<home>/workspaces/<project>/...).
CREATE TABLE files_index (
  project    TEXT NOT NULL,
  path       TEXT NOT NULL,                     -- relative, forward slashes
  size       INTEGER NOT NULL,
  mtime      TEXT NOT NULL,
  sha256     TEXT NOT NULL,
  is_text    INTEGER NOT NULL,
  indexed_at TEXT NOT NULL,
  PRIMARY KEY (project, path)
) STRICT;
CREATE VIRTUAL TABLE files_fts USING fts5(
  project UNINDEXED, path, content, tokenize='porter unicode61 remove_diacritics 2'
);

CREATE TABLE file_versions (
  project    TEXT NOT NULL,
  path       TEXT NOT NULL,
  version    INTEGER NOT NULL,
  sha256     TEXT NOT NULL,
  content    BLOB NOT NULL,                     -- the content before the change
  changed_by TEXT NOT NULL,
  session_id INTEGER,
  changed_at TEXT NOT NULL,
  PRIMARY KEY (project, path, version)
) STRICT;

-- Watcher findings waiting for the next agent's briefing (ids shown as i30).
CREATE TABLE inbox (
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  kind       TEXT NOT NULL,                     -- files_changed, download, note_edited, approval, ...
  summary    TEXT NOT NULL,
  data       TEXT,                              -- JSON
  project_id INTEGER REFERENCES entities(id) ON DELETE SET NULL,
  created_at TEXT NOT NULL
) STRICT;
CREATE INDEX inbox_created ON inbox(created_at);

CREATE TABLE inbox_seen (
  agent_id  TEXT PRIMARY KEY,
  last_seen INTEGER NOT NULL                    -- highest inbox id shown to this agent
) STRICT;

-- What the Markdown mirror last wrote, so its own writes are not read back as human edits.
CREATE TABLE mirror_state (
  path    TEXT PRIMARY KEY,                     -- relative to <home>/notes
  item_id TEXT NOT NULL,                        -- 'm42' or 'e7'
  sha256  TEXT NOT NULL
) STRICT;
CREATE UNIQUE INDEX mirror_item ON mirror_state(item_id);

-- Phase 1 handoffs become tasks, so they do not vanish from the briefing: each project's latest
-- session_end next[] (what "Left for you" showed; sessions without a project form one group).
INSERT INTO tasks(project_id, title, body, created_by, session_id, created_at, updated_by, updated_at)
SELECT s.project_id,
       CASE WHEN length(j.value) > 200 THEN substr(j.value, 1, 199) || '…' ELSE j.value END,
       CASE WHEN length(j.value) > 200 THEN j.value ELSE '' END,
       s.agent_id, s.id, s.ended_at, s.agent_id, s.ended_at
FROM (SELECT id, agent_id, ended_at, next, project_id,
             row_number() OVER (PARTITION BY project_id ORDER BY ended_at DESC, id DESC) AS nth
      FROM sessions WHERE ended_at IS NOT NULL AND next IS NOT NULL AND next <> '[]') s, json_each(s.next) j
WHERE s.nth = 1 AND j.type = 'text' AND trim(j.value) <> ''
ORDER BY s.ended_at, s.id, j.key;
