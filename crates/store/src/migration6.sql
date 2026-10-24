-- Migration 6 (Phase 4, docs/PHASE4.md): named environments (containers or venvs) and the jobs
-- that run in them. Both are this device's own (an image or a venv folder lives here): never
-- exported, kept across import and restore.

CREATE TABLE environments (
  name         TEXT PRIMARY KEY,                -- a slug: env_exec({"name":"py"})
  runtime      TEXT NOT NULL,                   -- docker | podman | uv | venv
  image        TEXT,                            -- containers: the base image
  python       TEXT,                            -- the Python version asked for (venvs: found)
  packages     TEXT NOT NULL DEFAULT '[]',      -- JSON array of pip requirements, installed at creation
  network      INTEGER NOT NULL DEFAULT 0,      -- 1: its jobs have network (an approved env_network request)
  secrets      TEXT NOT NULL DEFAULT '[]',      -- JSON array of env var names (values: OS keychain only)
  state        TEXT NOT NULL CHECK (state IN ('creating', 'ready', 'failed')),
  ref          TEXT,                            -- the image jobs run (containers) or the venv folder
  size         INTEGER,                         -- bytes on disk
  error        TEXT,                            -- why creation failed
  job_id       INTEGER,                         -- the job that built it (j4)
  created_by   TEXT NOT NULL,
  session_id   INTEGER,
  created_at   TEXT NOT NULL,
  last_used_at TEXT
) STRICT;

-- Jobs (ids shown as j5): an env's creation or one command.
CREATE TABLE jobs (
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  kind       TEXT NOT NULL,                     -- create | exec
  env        TEXT NOT NULL,
  cmd        TEXT NOT NULL,                     -- JSON: a shell string or an argv array
  project    TEXT,                              -- workspace slug mounted at /work
  state      TEXT NOT NULL CHECK (state IN ('running', 'done', 'failed', 'timeout', 'lost')),
  exit_code  INTEGER,
  error      TEXT,
  output     TEXT,                              -- head + tail (4 KB), secrets redacted
  bytes      INTEGER NOT NULL DEFAULT 0,        -- all output, in bytes
  log        TEXT,                              -- the full log, relative to the workspace
  agent_id   TEXT NOT NULL,
  session_id INTEGER,
  started_at TEXT NOT NULL,
  ended_at   TEXT
) STRICT;
CREATE INDEX jobs_env ON jobs(env, id);

-- An env asking for secrets files an env_secrets approval. Approval kinds are a CHECK (migration
-- 3), so the table is rebuilt with its rows, columns (migration 4's note last) and indexes as
-- they were.
CREATE TABLE approvals_new (
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  kind       TEXT NOT NULL CHECK (kind IN ('scope', 'delete', 'plugin', 'env_network', 'env_secrets', 'terminal')),
  agent_id   TEXT NOT NULL,
  session_id INTEGER,
  subject    TEXT NOT NULL,
  reason     TEXT,
  details    TEXT,
  status     TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'approved', 'denied', 'expired')),
  created_at TEXT NOT NULL,
  expires_at TEXT NOT NULL,
  decided_at TEXT,
  decided_by TEXT,
  note       TEXT
) STRICT;
INSERT INTO approvals_new(id, kind, agent_id, session_id, subject, reason, details, status, created_at, expires_at, decided_at, decided_by, note)
  SELECT id, kind, agent_id, session_id, subject, reason, details, status, created_at, expires_at, decided_at, decided_by, note FROM approvals;
DROP TABLE approvals;
ALTER TABLE approvals_new RENAME TO approvals;
CREATE INDEX approvals_status ON approvals(status, created_at);
CREATE UNIQUE INDEX approvals_pending ON approvals(kind, agent_id, subject) WHERE status = 'pending';
