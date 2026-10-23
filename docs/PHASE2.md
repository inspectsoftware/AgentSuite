# Phase 2 contract: files, tasks, multi-agent, public API, watcher, mirror

Spec: AGENTSUITE.md Phase 2. Done when two agents work on one project without clobbering each
other, and a curl script can do everything an MCP client can. Later phases: the app's views for
these (Phase 3), environments/plugins/webhooks/SDKs (Phase 4), remote mode (Phase 5).

## New ids

`k12` task, `a7` approval, `i30` inbox item (add `ItemId::Task`, `Approval`, `Inbox`; `brain_get`
handles them). Files are addressed by `project` + relative `path`.

## Migration 3 (one file, `crates/store/src/migration3.sql`)

| Table | Columns (all STRICT; provenance where it applies) |
| --- | --- |
| `credentials` | `id`, `kind` (`agent` \| `api_key`), `name`, `agent_id`, `secret_hash` (sha256 hex), `prefix` (first 8 chars, for display), `rate_limit_per_min`, `created_at`, `expires_at`, `last_used_at`, `revoked_at` |
| `approvals` | `id`, `kind` (`scope` \| `delete` \| `plugin` \| `env_network` \| `terminal`), `agent_id`, `session_id`, `subject` (e.g. `files:agentsuite`), `reason`, `details` JSON, `status` (`pending` \| `approved` \| `denied` \| `expired`), `created_at`, `expires_at`, `decided_at`, `decided_by` |
| `tasks` | `id`, `project_id`, `title`, `body`, `status` (`open` \| `in_progress` \| `blocked` \| `done` \| `cancelled`), `priority` 1–5, `assignee`, `depends_on` JSON ids, provenance, `version`, soft delete |
| `task_versions` | like `memory_versions` (or reuse `memory_versions` with `item_id` `k12`) |
| `locks` | `resource` (PK, e.g. `task:k12`), `holder_agent`, `holder_session`, `acquired_at`, `expires_at` |
| `files_index` | `project`, `path`, `size`, `mtime`, `sha256`, `is_text`, `indexed_at`; PK (`project`, `path`) |
| `files_fts` | FTS5(`project` UNINDEXED, `path`, `content`), text files ≤ 1 MB |
| `file_versions` | `project`, `path`, `version`, `sha256`, `content` BLOB, `changed_by`, `session_id`, `changed_at`; keep the last 10 per file |
| `inbox` | `id`, `kind` (`files_changed` \| `download` \| `note_edited` \| `approval` \| …), `summary`, `data` JSON, `project_id`, `created_at` |
| `inbox_seen` | `agent_id` PK, `last_seen` (inbox id) |
| `mirror_state` | `path` PK, `item_id`, `sha256` (what the mirror last wrote) |

## Auth: principals and credentials (`crates/perms`)

`Authorization: Bearer <secret>` resolves to a principal:

- **Owner**: `daemon.token`. The desktop app, CLI and stdio shim. On `/api` it is the human. On
  `/mcp` and `/v1` it acts as whatever agent its session names (local stdio clients run as the OS
  user; that is the trust boundary). See DECISIONS.
- **Agent token** (`as_agt_…`): bound to one agent id. `/mcp` and `/v1` only; `session_start`
  with another `agent_name` is Forbidden. Scopes come from that agent's `permissions`.
- **API key** (`as_key_…`): name, scopes, optional expiry, rate limit (requests/min, 429 problem
  when exceeded). Acts as agent `key-<name>` whose `permissions` are the key's scopes. Appears in
  audit and live activity like any agent.

Secrets are shown once at creation, stored as sha256, compared in constant time. Owner-only
management under `/api/credentials` (list, create → secret once, revoke). `last_used_at` updated
at most once a minute.

## Scopes and approvals

`files:<project>` gates `files_*` for that project (reads and writes). A scope check that fails
files an approval (`kind: scope`, deduped per agent + subject while pending, expires after 24 h →
`expired`, which counts as denied) and the error says: what is missing, that approval `a7` is
waiting for the human, and to retry after it is granted. Owner API: `GET /api/approvals?status=`,
`POST /api/approvals/{id}/approve|deny`. Approving a scope inserts the permission (`granted_by
human`). Events/LiveEvents: `approval.requested`, `approval.decided`. Forget beyond the agent's
budget (`forgets_per_session`, now per agent and rolling hour) files a `delete` approval instead
of only refusing (approved → the brain forgets the items as `human`). One agent may have at most
10 approvals pending; a read naming a project that is neither an entity nor a workspace folder is
NotFound, not a scope request.

## Workspaces and `files_*`

Root `<home>/workspaces/<project-slug>/` (created on first write). `project` defaults to the
session's project; without one the error names the call to fix it.

| Tool | Args | Returns |
| --- | --- | --- |
| `files_read` | `path`, `project?`, `offset?` (chars), `limit?` (default 8,000, max 64,000), `version?` (one of the 10 kept) | `{path, etag, size, text, next_offset?}`; binary → `base64` (≤ 48 KB per call); with `version`: `{path, version, replaced_by, replaced_at, …}` |
| `files_write` | `path`, `text` \| `base64`, `project?`, `mode?` (`create` default \| `overwrite`, the default with `if_match` \| `append`), `if_match?` | `{path, etag, size, version}` |
| `files_list` | `project?`, `dir?`, `glob?`, `limit?` (50), `cursor?` | `{entries: [{path, kind, size, modified}], next_cursor?}` |
| `files_search` | `query`, `project?`, `glob?`, `limit?` (10) | `{hits: [{path, line, offset, snippet}], note?}` (FTS over text + path match; `offset` is where `files_read` starts the hit's line) |

No clobbering: `overwrite` of an existing file requires `if_match` = the etag (sha256) from
`files_read`/`files_list`; a missing or stale etag is a Conflict whose fix is the exact
`files_read` call. `create` fails if the file exists. Every write keeps the previous content in
`file_versions` and emits `file.written` (timeline + LiveEvent).

Path safety (also for REST): relative only; normalize `/` and `\`; reject `..`, absolute paths,
drive letters, UNC, `:` (alternate data streams), NUL and control chars, Windows reserved names
(`CON`, `NUL`, `COM1`, …), trailing dots/spaces; resolve symlinks/junctions and require the real
path to stay inside the project root; max path 240 chars, max file 10 MB (MCP writes ≤ 1 MB).
File text is untrusted content (spec, Security): `files_read` and `files_search` always return it
wrapped in the untrusted delimiters, whoever wrote it.

## Tasks and locks

| Tool | Args | Returns |
| --- | --- | --- |
| `tasks_list` | `project?`, `status?` (list), `assignee?`, `mine?`, `limit?` (10), `cursor?` | `{tasks: [{id, title, status, priority, assignee, claimed_by?, project, waits_for?}], next_cursor?}` |
| `tasks_update` | `id?` (omit to create), `title?`, `body?`, `status?`, `priority?`, `assignee?`, `project?`, `depends_on?`, `if_version?` | `{id, action, version}` |
| `tasks_claim` | `id`, `minutes?` (default 30, max 240), `release?`, `takeover?` (your own claim from an earlier session) | `{id, claimed_by, expires_at, waits_for?}` or Conflict naming the holder and when the lease ends |

Claims are leases in `locks` (`task:k12`); re-claiming renews; leases die at expiry, on
`session_end`, and on auto-close; the same agent may take over its own lease from an earlier
session (`takeover`). Updating a task claimed by another live lease is a Conflict
(except `status` → `blocked` with a `body` note, which anyone may do). `if_version` gives
optimistic concurrency on edits. `session_end`'s `next[]` now creates open tasks in the
session's project (replacing "Left for you") and its `done[]` closes finished ones; the briefing shows "Open tasks" (assigned to
this agent first, then unassigned in the project; max 8) and "Inbox". Events: `task.created`,
`task.changed`, `task.claimed`, `task.released`.

## Watcher and inbox (`crates/watcher`)

`notify` (debounced) on the workspaces root plus `[watcher] folders = [...]` from config (e.g.
Downloads). Changes are batched per folder over 5 s into one inbox item ("4 files changed in
agentsuite: src/a.rs, …"; "new download: foo.zip"); while no agent has seen the newest item and it
is the same workspace's, a batch joins it. Writes made by AgentSuite itself (files_write,
mirror) are ignored. External edits in workspaces update `files_index`/`files_fts` and are
recorded as `file.changed` events by agent `human` (the summary counts files; the names, which
are outside text, stay in the event's data and the inbox). Paths that resolve out of a workspace
(links, junctions) are never read. The briefing shows inbox items newer than
the agent's `inbox_seen` (max 5) and advances it.

## Markdown mirror

`<home>/notes/` opens cleanly in Obsidian:

- Entities: `notes/<Name>.md` (`notes/<Name> (<kind>).md` when two kinds share a name).
- Memories: `notes/memories/<title, sanitized, ≤ 60 chars> (m42).md`.
- YAML frontmatter: `id, kind, tags, importance, pinned, entity, source, created_by, created_at,
  updated_by, updated_at, version`. Body: text, then `Entity: [[Name]]` and `Links:` lines with
  `[[wikilinks]]`. Soft-deleted items move to `notes/.trash/`.
- Written after brain changes (debounced ~1 s, driven by the brain's events); `agentsuited mirror
  --rebuild` rewrites everything; built on start when `notes/` is missing.
- Edits by the human are picked up by the watcher: content hash differs from `mirror_state` →
  parse → human update (author `human`, versioned). A new file without an `id` creates a memory;
  deleting a file forgets the item (soft, restorable). Malformed frontmatter → inbox item
  explaining the problem, nothing changed.

## Device transfer

`agentsuited export`/`import`/`sync` carry what Phase 2 added that the brain is: the task board
(its history is in `memory_versions`) and the workspace files (format 2: `brain/workspaces/`,
listed with sha256 in `brain/workspaces.jsonl`; links, hidden folders and `node_modules` stay
behind, as do files over 10 MB, named in the manifest's `skipped`). An import makes the
workspaces match the export, keeping what a replaced or removed file held as a file version
(`human`), then rebuilds `files_index`. This device's own tables (`credentials`, `approvals`,
`locks`, `file_versions`, `inbox`, `inbox_seen`, `mirror_state`) never travel; import and
`restore` keep them as they are, so a revoked key is never revived. For `sync`, a workspace file
changed since the last sync is a change, with or without a daemon watching.

## Public REST API `/v1` (`crates/api`)

Thin over `Brain::call(ctx, tool, args)`: same scopes, provenance, rate limits, audit, events.

- Sessions: `POST /v1/sessions {agent_name, model, purpose?, project?}` → `{session, briefing}`;
  `POST /v1/sessions/{id}/end {summary, learned?, decided?, next?, done?}`. Requests name their session
  with the header `AgentSuite-Session: s12`; agent tokens and API keys without the header get an
  implicit per-credential session (opened on first use, auto-closed when idle).
- Routes: `GET /v1/brain/search`, `GET/PATCH/DELETE /v1/memories/{id}`, `POST /v1/memories`,
  `POST /v1/memories/{id}/restore`, `POST /v1/entities`, `GET /v1/entities/{id}`,
  `POST /v1/links`, `GET /v1/timeline`, `GET /v1/files/{project}` (list),
  `GET /v1/files/{project}/search`, `GET/PUT /v1/files/{project}/{*path}` (PUT honours
  `If-Match`; GET takes `version`), `GET/POST /v1/tasks`, `GET/PATCH /v1/tasks/{id}`,
  `POST/DELETE /v1/tasks/{id}/claim`, `POST /v1/notes`, `GET /v1/help[/{tool}]`,
  `POST /v1/call/{tool}` (any tool), `GET /v1/events` (SSE; `types`, `project` filters;
  event names per the spec: `memory.created`, `memory.updated`, `task.changed`,
  `approval.requested`, `session.started`, `session.ended`, `plugin.loaded`).
- Errors: RFC 9457 `application/problem+json` `{type: "urn:agentsuite:problem:<code>", title,
  status, detail, fix}`. Cursor pagination everywhere lists exist.
- OpenAPI 3.1 at `/v1/openapi.json` (utoipa), interactive docs at `/docs` served offline (no CDN).
  `docs/openapi.json` is committed; a test fails when the generated spec differs, and
  `UPDATE_OPENAPI=1` regenerates it only if `CHANGELOG.md` has an entry for the current version.
- `scripts/curl-demo.sh` (and `.ps1`): session start, remember, search, link, files write/read
  with If-Match, tasks create/claim/update, timeline, events tail, session end. A test runs the
  same sequence over HTTP and compares with the MCP results.

## Done checks

- Two agents (one over MCP, one over `/v1`) on one project: both create and claim tasks, both
  write the same file; no lost update ever (stale etag → Conflict; claimed task → Conflict),
  everything recorded with the right agent.
- The curl demo runs clean against a temp daemon.
- Scope request → approval in `/api/approvals` → approve → retry succeeds.
- Mirror round trip: an agent's memory appears as a note; editing the note in place updates the
  memory as `human` with a new version; deleting the note forgets it.
- Watcher: a file dropped into a workspace shows in the next briefing's Inbox.
- Perf targets still met (bench); no new tool description over 400 chars; typical responses
  under 2 KB.
