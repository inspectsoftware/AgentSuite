# Changelog

Changes to Atoma's public interfaces (MCP tools, the REST API, later the SDKs), newest
first. Versions follow semantic versioning: a breaking REST change goes to `/v2`, and `/v1` stays
supported for at least two minor releases after it. `docs/openapi.json` changes only together
with an entry here for the version it describes (`crates/api/tests/openapi.rs` checks).

## 0.1.0 (unreleased)

### Phase 5: connectors and remote mode

- MCP tool `connector({name, action, …})` and REST routes `GET /v1/connectors` (the
  connectors, the scopes the caller holds, whether each is ready on this computer) and
  `POST /v1/connectors/{name}`. Connectors: `calendar` (`events`: ICS files and https/webcal
  feeds from `[connectors] calendars`, recurring events expanded), `browser` (`bookmarks`,
  `history`: Chrome, Edge, Brave, Chromium, Vivaldi and Firefox profiles, read-only from copies),
  `clipboard` (`read`, `write`; text), `terminal` (`run`: PowerShell or `sh -c`) and `git`
  (`repos`, `status`, `log`, `diff`, `show`: the repos in `[connectors] git_repos`, read-only).
  Each needs the scope `connector:<name>`, filed as a scope approval on first use (and listed in
  `GET /api/agents` `scopes_available`). Every terminal command needs a `terminal` approval of
  that command and folder, which lets it run once: approvals gain `used_at` (migration 7).
  Replies carry what the connector read in `data`, wrapped as untrusted data, one JSON object
  per line for lists. `connector` is not a write: it neither counts toward the write limit nor
  stops the "nothing saved yet" nudge. `config.toml` gains `[connectors]` (`calendars`,
  `git_repos`, `browser_profiles`, `terminal_timeout_secs`). Owner route for the app:
  `GET /api/connectors`.
- Remote mode: `config.toml` `[remote]` (`enabled`, `bind`, `cert`, `key`, `hostnames`; off by
  default). When on, a second listener serves `/mcp`, `/v1`, `/health` (service and version
  only) and the API docs over TLS, to agent tokens and API keys only: `daemon.token` is
  refused there (403), `/api` and `/shutdown` are not served, any `Origin` is refused, and
  `Host` must be one of the certificate's names. Without `cert`/`key` a self-signed certificate
  is made once in `<home>/tls/` for this computer's name, `localhost` and its addresses (again
  when the names change). `GET /api/status` gains `remote` (`addr`, `names`, `fingerprint`,
  `cert_file`, `urls`, or `error`).
- From using it as an agent (docs/AGENT_FEEDBACK.md): an agent's first terminal command files
  one `terminal` approval that also grants `connector:terminal` (`details.grants`), not a scope
  request and then a command request; connector `data` holds one plain line per item instead
  of escaped JSON; `git status` takes `limit` (default 20); git `diff` and `show` take `offset`
  and answer `next_offset`, `patch_chars` and a `note` with the call that reads on (the stat
  comes with the first page only); a scope request's reason names the connector and action.
  `POST /api/approvals/{id}/approve|deny` decide without a note on an empty body of any
  Content-Type.
- CLI: `--ca FILE` (`ATOMA_CA`) trusts a PEM certificate (remote access's `tls/cert.pem`); a
  refused certificate's fix names it.
- `docs/openapi.json` (38 operations), `docs/TOOLS.md` and the SDKs' generated layer
  regenerated.

### Phase 4: integration

- `docs/openapi.json` (36 operations), `docs/TOOLS.md` and the SDKs' generated layer
  (`sdks/typescript/src/generated.ts`, `sdks/python/atoma/_generated.py`) regenerated from
  the combined Phase 4 surface below; nothing changed beyond those entries.
  `plugins/examples/install.mjs` now waits for the build and names the approval to grant.
- `plugins_list` takes `wait_secs` (with `name`, 0-20, default 0): it waits while that plugin's
  newest version builds (`GET /v1/plugins?name=word-count&wait_secs=20`). `plugins_create` again
  with the same arguments also waits for that build (`unchanged: true`); a different source while
  a version builds is a Conflict naming that version. A version that reaches `pending` withdraws
  the approvals of older pending versions: they read `expired` with the note "… is superseded by
  vN (aM)", recorded as `approval.decided` by `atoma`. A Rust source the check refuses gets
  a Rust fix line.
- `POST /v1/call/{tool}` documents both replies, `application/json` and `text/markdown`
  (`suite_help`, `plugin_<name>`); the SDKs type `call()`/`postCallByTool` as
  `Record<string, unknown> | string` (`dict[str, Any] | str`). `GET /v1/events` documents
  `job.ended` (no `id:` line; `data` `{ts, type, agent, session, item, entity, env, state,
  exit_code}`). Path parameters `name` (an environment) and `job` are described as such.
- `env_exec` on an env whose venv or image is gone fails the job and marks the env `failed`,
  with the exact `env_create` call (the env's own settings) that builds it again; `env_create`
  of such an env rebuilds it instead of answering `exists`. The env_create examples no longer
  pass `python_version` (venvs use the Python on PATH).
- Webhooks get the events of the sessions the daemon closes as it starts and as it stops (the
  latter are sent on the next start). Job ids continue past imported ones.
- SDKs: a session the SDK opened itself is reopened once when the daemon forgot it; text
  replies are strings; an unreachable daemon is `AtomaError` code `unreachable`; leaving
  `events()` closes the connection. CLI: `env exec`/`env job` exit with the command's exit code
  (1 for failed, timeout or lost jobs), `--` ends the flags, `--takeover` is a switch, and
  `events` opens no session.

### Phase 4: the desktop app's views

- New timeline event `env.deleted` (the human deleted an env in the app; also on `/v1/events`
  and for webhooks). Owner routes for the app's Environments, Plugins and Settings views:
  `GET`/`POST /api/envs`, `DELETE /api/envs/{name}`, `GET /api/jobs`, `GET /api/jobs/{id}`,
  `GET /api/jobs/{id}/log`, `POST /api/jobs/{id}/stop`, `GET /api/plugins`,
  `GET /api/plugins/{name}`, `POST /api/webhooks` (a hook for an API key, its secret once),
  `POST /api/webhooks/{id}/deliveries/{delivery}/retry`, and `tool` on `GET /api/timeline`
  (docs/DESKTOP.md).

### Phase 4: plugins

- MCP tools `plugins_create` and `plugins_list` and REST routes `POST /v1/plugins`,
  `GET /v1/plugins?name=`. A plugin is one Rust, Python or JavaScript file implementing
  `wit/atoma-plugin.wit` (`describe()`, `call(input)`), built into a WebAssembly component
  (in Docker/Podman when an engine answers, else with local toolchains), checked, and kept
  `pending` behind a `plugin` approval that shows its source, manifest and capabilities. Once the
  human approves it, the tool `plugin_<name>` appears without a restart (MCP clients get
  `notifications/tools/list_changed`; REST clients call it with `POST /v1/call/plugin_<name>`).
  Its reply is untrusted text, wrapped. New timeline event `plugin.loaded` (also on
  `/v1/events`). `config.toml` gains `[plugins]` (`build`, `toolchains`).

### Phase 4: environments

- MCP tools `env_create`, `env_exec`, `env_list` and REST routes `POST /v1/envs`, `GET /v1/envs`,
  `POST /v1/envs/{name}/exec`, `GET /v1/jobs/{job}` (waits up to `wait_secs`, default 20, for
  the job to end; `?wait_secs=0` answers at once). An env is a Docker/Podman image (no network
  unless approved, only the workspace at `/work`, `[envs]` CPU/memory/time limits, non-root),
  or without an engine a venv (uv, else `python -m venv`) that isolates nothing; the briefing's
  third line and `env_list` say which. Jobs are `j5` ids (`brain_get` reads them too): exit
  code, 4 KB of output (head and tail, untrusted), the full log in the workspace at
  `.atoma/logs/j5.log`. `network: true` files an `env_network` approval (none for an agent
  holding `env:network`), `secrets` an `env_secrets` one; secret values come from the OS
  keychain and are redacted from output, logs and replies. New timeline event `env.created`;
  `/v1/events` streams `job.ended` (`item` the job, no output). Owner routes for the app:
  `GET /api/secrets` (names, never values), `PUT /api/secrets/{name} {"value"}`,
  `DELETE /api/secrets/{name}`. `config.toml` gains `[envs]` (`runtime`, `cpus`, `memory_mb`,
  `timeout_secs`, `keyring_service`).

### Phase 4: webhooks, SDKs and the CLI

- Webhooks, per API key: `POST /v1/webhooks {url, events, project?}` (the reply's `secret`,
  `whsec_…`, is shown once), `GET /v1/webhooks`, `DELETE /v1/webhooks/{id}`,
  `GET /v1/webhooks/{id}/deliveries`. Every matching event is POSTed as the JSON
  `GET /v1/events` streams plus `hook`, signed `X-Atoma-Signature: sha256=<hex HMAC-SHA256
  of the body>`, with `X-Atoma-Event`, `X-Atoma-Delivery` (`d17`, the same on every
  retry) and `X-Atoma-Hook`. Non-2xx answers are retried after 1, 3, 9, 27, 81 and 243
  minutes and 6 hours (8 tries). Agent tokens cannot register hooks; a revoked key's hooks stop.
  The tool behind the routes, `webhooks`, is not in MCP's tool list. Owner routes for the app:
  `GET /api/webhooks`, `DELETE /api/webhooks/{id}`, `GET /api/webhooks/{id}/deliveries`.
- Response examples in `docs/openapi.json` are per route for tools with several routes.
- SDKs: `@atoma/sdk` (TypeScript, `sdks/typescript`) and `atoma` (Python, sync and
  async, `sdks/python`), their typed layer generated from `docs/openapi.json` by
  `scripts/gen-sdks.mjs`. CLI: `atoma` (`crates/cli`).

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
  `Atoma-Session` header; `POST /v1/sessions/{id}/end` saves learned, decided and next,
  and closes the tasks in `done`.
  Agent tokens and API keys without the header get an implicit session per credential.
- Errors are RFC 9457 problem details (`application/problem+json`, `type`
  `urn:atoma:problem:<code>`) whose `fix` is the REST request that fixes them. A fix taken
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
- `atomad export` and `sync` carry the task board (`brain/tasks.jsonl`, its history in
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
  prompts; Streamable HTTP on `127.0.0.1:7878/mcp` and the `atoma-mcp` stdio shim.
