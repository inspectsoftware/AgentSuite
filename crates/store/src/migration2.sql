-- Migration 2: sessions.end_kind may be 'human' (ended from the desktop app), and flagged
-- memories get an index. SQLite cannot change a CHECK constraint in place, so the sessions table
-- is rebuilt. No table references sessions.

CREATE TABLE sessions_new (
  id           INTEGER PRIMARY KEY AUTOINCREMENT,
  agent_id     TEXT NOT NULL REFERENCES agents(id),
  model        TEXT,
  purpose      TEXT,
  client       TEXT,                      -- MCP clientInfo name/version
  project_id   INTEGER REFERENCES entities(id) ON DELETE SET NULL,
  started_at   TEXT NOT NULL,
  last_seen_at TEXT NOT NULL,
  ended_at     TEXT,
  end_kind     TEXT CHECK (end_kind IN ('explicit', 'auto', 'human')),
  summary      TEXT,
  next         TEXT                       -- JSON array of next steps left for later agents
) STRICT;
INSERT INTO sessions_new SELECT * FROM sessions;
DROP TABLE sessions;
ALTER TABLE sessions_new RENAME TO sessions;
CREATE INDEX sessions_agent ON sessions(agent_id, started_at);
CREATE INDEX sessions_ended ON sessions(ended_at);

-- Status counts flagged memories on every poll; without this it reads every memory.
CREATE INDEX memories_flagged ON memories(deleted_at) WHERE review IS NOT NULL;
