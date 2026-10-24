# Changelog

Changes to AgentSuite's public interfaces (MCP tools, the REST API, later the SDKs), newest
first. Versions follow semantic versioning: a breaking REST change goes to `/v2`, and `/v1` stays
supported for at least two minor releases after it. `docs/openapi.json` changes only together
with an entry here for the version it describes (`crates/api/tests/openapi.rs` checks).

## 0.1.0 (unreleased)

### Phase 3: the viewer's daemon side

- Ask mode: the human can ask an agent from the app; the question is a task assigned to it,
  labelled `question`. Its next tool reply (MCP and `/v1`) carries `human_asks` (a one-line
  hint: JSON replies get the key, Markdown ones a last line), once per session; its briefing
  lists open questions first under "The human asks you". It answers with
  `tasks_update({"id":"k12","body":"<answer>","status":"done"})`, which also records the new
  event `question.answered`. A question is its assignee's: any other agent's `tasks_update`,
  blocker flag, `tasks_claim` or `session_end` `done` on it is Forbidden, the assignee may only
  answer or set `in_progress` (anything else is InvalidInput, with the answering call as fix),
  and a done question is not reopened (Conflict). Questions the briefing has no room for are
  named by id (`+2 more: k14 k15; brain_get({"id":"k14"}) reads one`), and a cut one points at
  `brain_get` for its whole text.
- A human edit of a task stands for a minute: an agent's `tasks_update` without `if_version`,
  or `session_end` `done`, within 60 s of it is a Conflict naming the time (the current
  `if_version` or a blocker flag still goes through).
- `session_note`, and a `session_end` with only a `summary`, need no scope, so a read-only or
  files-only key ends its own sessions; `learned`, `decided`, `next` and `done` still need
  `brain:write`.
- Tasks carry `labels` (in `tasks_list` items and `brain_get` when there are any; set by the
  human). New event type `scopes.changed` (the human granted or revoked scopes). Both are
  accepted by `timeline_query` `types` and `GET /v1/timeline`/`/v1/events` filters.
- `brain_link` answers `"action":"kept"` (with a `note`) for an entity the human edited less
  than a minute ago: the human's version stands.
- The briefing's Inbox names the human's note on an approval they decided
  (`… for codex (note: …)`); `brain_get` on an approval id returns `note`.
- The briefing's times (Recent activity, Inbox, the human's questions) are local time with
  their UTC offset (`10-23 13:00 +03`); JSON fields stay RFC 3339 UTC. Its Project section no
  longer repeats memories Core already shows.

### Phase 2: the public REST API `/v1`

- Every MCP tool over HTTP, as JSON resources on the daemon's port: `GET /v1/brain/search`,
  `POST /v1/memories`, `GET`/`PATCH`/`DELETE /v1/memories/{id}`, `POST /v1/memories/{id}/restore`,
  `POST /v1/entities`, `GET /v1/entities/{id}`, `POST /v1/links`, `GET /v1/timeline`,
  `GET /v1/files/{project}` (list), `GET /v1/files/{project}/search`,
  `GET`/`PUT /v1/files/{project}/{path}` (the body is the file; `If-Match` replaces, `ETag` comes
  back; `GET ...?version=N` reads one of the 10 kept versions), `GET`/`POST /v1/tasks`,
  `GET`/`PATCH /v1/tasks/{id}`, `POST`/`DELETE /v1/tasks/{id}/claim`, `POST /v1/notes`,
  `GET /v1/help[/{tool}]`, and `POST /v1/call/{tool}` for any tool by name.
- Sessions: `POST /v1/sessions` returns `{session, briefing}`; requests name it in the
  `AgentSuite-Session` header; `POST /v1/sessions/{id}/end` saves learned, decided and next,
  and closes the tasks in `done`.
  Agent tokens and API keys without the header get an implicit session per credential.
- Errors are RFC 9457 problem details (`application/problem+json`, `type`
  `urn:agentsuite:problem:<code>`) whose `fix` is the REST request that fixes them. A fix taken
  from a route's example names the request's own resource, and a write's values are `<name>`
  placeholders. A method a path does not take is a 405, a body over its limit a 413 (10 MB for
  files, 2 MB for JSON).
- Statuses: `PUT /v1/files/...` answers 201 when it created the file, and `If-Match: *` is
  refused (replacing needs the ETag you read); `DELETE /v1/memories/{id}` and `.../restore`
  answer 404 for a missing id and 409 for restoring a memory that is not forgotten;
  `POST /v1/call/{tool}` may answer 201 (declared). `PATCH /v1/memories/{id}` keeps every field
  it omits, the text included (one `brain_remember` call, no read-then-write). In the OpenAPI
  document `POST /v1/memories` requires `text` and `POST /v1/tasks` requires `title`.
- `GET /v1/events`: Server-Sent Events per timeline event (`memory.created`, `task.changed`,
  `approval.requested`, `session.started`, …), filtered by `types` and `project`. A credential's
  stream ends once the credential is revoked or its agent loses brain:read.
- OpenAPI 3.1 at `/v1/openapi.json` (also `docs/openapi.json`) and interactive docs at `/docs`,
  both served offline and without a token.
- Agent tokens and API keys (`as_agt_…`, `as_key_…`) with scopes, rate limits and approvals,
  shared with MCP.
- MCP tools `files_read`, `files_write`, `files_list`, `files_search`, `tasks_list`,
  `tasks_update`, `tasks_claim`; ids `k12` (task), `a7` (approval), `i30` (inbox item;
  `brain_get` returns its summary and data as wrapped untrusted text, since file names come
  from outside).
  `files_read` takes `version` (one of the 10 kept); `files_search` hits carry `offset`, where
  `files_read` starts the hit's line; `if_match` alone means overwrite; `tasks_list` rows and
  `tasks_claim` show `waits_for`; `tasks_claim` takes `takeover` (your own claim from an earlier
  session); `session_end` takes `done` (tasks you finished); `brain_remember` with an `id` keeps
  the memory's `untrusted` mark unless it passes `untrusted: false`, and may omit `text` (the
  stored text stays, read in the same write). Tags drop a leading `#` (`#Ops` is `ops`).
- The briefing shows Open tasks (replacing "Left for you") and an Inbox: files changed on disk,
  downloads, edited notes and the human's approval decisions.
- `agentsuited export` and `sync` carry the task board (`brain/tasks.jsonl`, its history in
  `memory_versions`) and the workspace files (export format 2: `brain/workspaces.jsonl` and
  `brain/workspaces/`, files up to 10 MB; bigger ones are named in the manifest's `skipped`).
  `import` makes the workspaces match the export, keeping what a replaced or removed file held
  as a file version, and rebuilds the file index. Phase 1 exports (format 1) still import, and
  their latest handoffs become open tasks. This device's own tables never travel: `import`, a
  sync pull and `restore` keep its API keys and agent tokens (revoked stays revoked),
  approvals, task claims, file versions, inbox and mirror state as they are. A workspace file
  changed since the last sync, with or without a daemon watching, is a change for `sync`.

### Phase 1: brain core

- MCP tools `session_start`, `session_end`, `brain_search`, `brain_get`, `brain_remember`,
  `brain_link`, `brain_forget`, `timeline_query`, `session_note`, `suite_help`; resources and
  prompts; Streamable HTTP on `127.0.0.1:7878/mcp` and the `agentsuite-mcp` stdio shim.
