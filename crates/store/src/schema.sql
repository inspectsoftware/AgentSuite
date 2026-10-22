-- AgentSuite brain schema, migration 1.
-- Ids are INTEGER rowids, shown to models with a type prefix (m42, e7, l3, t9, s5).
-- Timestamps are fixed-width RFC 3339 UTC text, so text order is time order.
-- Every brain row carries provenance: created_by (agent id), session_id, created_at, updated_at, version.

CREATE TABLE meta (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL
) STRICT;

CREATE TABLE agents (
  id           TEXT PRIMARY KEY,          -- slug of the agent name; 'human' is reserved
  name         TEXT NOT NULL,
  model        TEXT,                      -- last model seen for this agent
  created_at   TEXT NOT NULL,
  last_seen_at TEXT NOT NULL
) STRICT;

CREATE TABLE permissions (
  agent_id   TEXT NOT NULL REFERENCES agents(id),
  scope      TEXT NOT NULL,               -- brain:read, brain:write, files:<project>, ...
  granted_by TEXT NOT NULL,
  granted_at TEXT NOT NULL,
  PRIMARY KEY (agent_id, scope)
) STRICT;

CREATE TABLE entities (
  id             INTEGER PRIMARY KEY AUTOINCREMENT,
  kind           TEXT NOT NULL,           -- project, person, topic, file, tool, environment
  name           TEXT NOT NULL,
  summary        TEXT NOT NULL DEFAULT '',
  status         TEXT,                    -- one-line status, shown for projects in the briefing
  importance     INTEGER NOT NULL DEFAULT 3 CHECK (importance BETWEEN 1 AND 5),
  pinned         INTEGER NOT NULL DEFAULT 0,
  source         TEXT NOT NULL DEFAULT 'agent',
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
CREATE UNIQUE INDEX entities_kind_name ON entities(kind, name COLLATE NOCASE) WHERE deleted_at IS NULL;
CREATE INDEX entities_updated ON entities(updated_at);

CREATE TABLE sessions (
  id           INTEGER PRIMARY KEY AUTOINCREMENT,
  agent_id     TEXT NOT NULL REFERENCES agents(id),
  model        TEXT,
  purpose      TEXT,
  client       TEXT,                      -- MCP clientInfo name/version
  project_id   INTEGER REFERENCES entities(id) ON DELETE SET NULL,
  started_at   TEXT NOT NULL,
  last_seen_at TEXT NOT NULL,
  ended_at     TEXT,
  end_kind     TEXT CHECK (end_kind IN ('explicit', 'auto')),
  summary      TEXT,
  next         TEXT                       -- JSON array of next steps left for later agents
) STRICT;
CREATE INDEX sessions_agent ON sessions(agent_id, started_at);
CREATE INDEX sessions_ended ON sessions(ended_at);

CREATE TABLE memories (
  id             INTEGER PRIMARY KEY AUTOINCREMENT,
  kind           TEXT NOT NULL,           -- fact, decision, lesson, howto, profile, preference, focus, digest
  title          TEXT NOT NULL,
  text           TEXT NOT NULL,
  tags           TEXT NOT NULL DEFAULT '[]',  -- JSON array of lowercase tags
  importance     INTEGER NOT NULL DEFAULT 3 CHECK (importance BETWEEN 1 AND 5),
  pinned         INTEGER NOT NULL DEFAULT 0,
  entity_id      INTEGER REFERENCES entities(id) ON DELETE SET NULL,
  source         TEXT NOT NULL DEFAULT 'agent',  -- agent, human, untrusted
  review         TEXT,                    -- non-null: flagged for human review, with the reason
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
CREATE INDEX memories_kind ON memories(kind, updated_at);
CREATE INDEX memories_entity ON memories(entity_id, updated_at);
CREATE INDEX memories_updated ON memories(updated_at);
CREATE INDEX memories_deleted ON memories(deleted_at);

-- Previous versions of memories (item_id 'm42') and entities ('e7'): the row as JSON before each change.
CREATE TABLE memory_versions (
  item_id    TEXT NOT NULL,
  version    INTEGER NOT NULL,
  data       TEXT NOT NULL,
  changed_by TEXT NOT NULL,
  session_id INTEGER,
  changed_at TEXT NOT NULL,
  reason     TEXT,
  PRIMARY KEY (item_id, version)
) STRICT;

CREATE TABLE links (
  id             INTEGER PRIMARY KEY AUTOINCREMENT,
  src            TEXT NOT NULL,           -- item id: 'e7' or 'm42'
  dst            TEXT NOT NULL,
  rel            TEXT NOT NULL,           -- relates_to, depends_on, part_of, decided_in, authored_by
  note           TEXT,
  created_by     TEXT NOT NULL,
  session_id     INTEGER,
  created_at     TEXT NOT NULL,
  updated_at     TEXT NOT NULL,
  version        INTEGER NOT NULL DEFAULT 1,
  deleted_at     TEXT,
  deleted_by     TEXT,
  deleted_reason TEXT
) STRICT;
CREATE UNIQUE INDEX links_unique ON links(src, dst, rel) WHERE deleted_at IS NULL;
CREATE INDEX links_dst ON links(dst);

-- Append-only timeline.
CREATE TABLE events (
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  ts         TEXT NOT NULL,
  type       TEXT NOT NULL,               -- session.started, memory.created, tool.called, ...
  agent_id   TEXT,
  session_id INTEGER,
  item_id    TEXT,                        -- 'm42', 'e7', 'l3'
  entity_id  INTEGER,                     -- project/entity the event concerns, for filtering
  summary    TEXT NOT NULL,               -- one line
  data       TEXT                         -- JSON details
) STRICT;
CREATE INDEX events_ts ON events(ts);
CREATE INDEX events_type ON events(type, ts);
CREATE INDEX events_agent ON events(agent_id, ts);
CREATE INDEX events_session ON events(session_id, ts);
CREATE INDEX events_entity ON events(entity_id, ts);
CREATE TRIGGER events_no_update BEFORE UPDATE ON events BEGIN SELECT RAISE(ABORT, 'events are append-only'); END;
CREATE TRIGGER events_no_delete BEFORE DELETE ON events BEGIN SELECT RAISE(ABORT, 'events are append-only'); END;

-- Full-text search (external content; kept in sync by triggers). Soft-deleted rows stay indexed
-- and are filtered out by joining on deleted_at IS NULL.
CREATE VIRTUAL TABLE memories_fts USING fts5(
  title, text, tags, content='memories', content_rowid='id', tokenize='porter unicode61 remove_diacritics 2'
);
CREATE TRIGGER memories_fts_ai AFTER INSERT ON memories BEGIN
  INSERT INTO memories_fts(rowid, title, text, tags) VALUES (new.id, new.title, new.text, new.tags);
END;
CREATE TRIGGER memories_fts_ad AFTER DELETE ON memories BEGIN
  INSERT INTO memories_fts(memories_fts, rowid, title, text, tags) VALUES ('delete', old.id, old.title, old.text, old.tags);
END;
CREATE TRIGGER memories_fts_au AFTER UPDATE OF title, text, tags ON memories BEGIN
  INSERT INTO memories_fts(memories_fts, rowid, title, text, tags) VALUES ('delete', old.id, old.title, old.text, old.tags);
  INSERT INTO memories_fts(rowid, title, text, tags) VALUES (new.id, new.title, new.text, new.tags);
END;

CREATE VIRTUAL TABLE entities_fts USING fts5(
  name, summary, content='entities', content_rowid='id', tokenize='porter unicode61 remove_diacritics 2'
);
CREATE TRIGGER entities_fts_ai AFTER INSERT ON entities BEGIN
  INSERT INTO entities_fts(rowid, name, summary) VALUES (new.id, new.name, new.summary);
END;
CREATE TRIGGER entities_fts_ad AFTER DELETE ON entities BEGIN
  INSERT INTO entities_fts(entities_fts, rowid, name, summary) VALUES ('delete', old.id, old.name, old.summary);
END;
CREATE TRIGGER entities_fts_au AFTER UPDATE OF name, summary ON entities BEGIN
  INSERT INTO entities_fts(entities_fts, rowid, name, summary) VALUES ('delete', old.id, old.name, old.summary);
  INSERT INTO entities_fts(rowid, name, summary) VALUES (new.id, new.name, new.summary);
END;

-- The vec0 tables (memory_vec, entity_vec) depend on the embedding model's dimensions, so
-- Store::ensure_vectors creates them at runtime instead of this migration.
