# Atoma Desktop: app, viewer API and installer

The desktop app is the human's window into the brain: status, buttons for every operation, a
live stream of what each connected agent is doing, the memories with history, a timeline,
settings, and a terminal for `atomad` commands. Design: the "Atoma Desktop" canvas
(Live, Memories, Settings artboards). This file is the contract between the daemon, the app
and the installer.

## Shape

```
Atoma.exe (Tauri 2)
├─ webview: SvelteKit SPA (static), TypeScript
│    └─ invoke("api", {method, path, body})  ·  listen("suite://event" | "suite://daemon" | "suite://cli")
└─ Rust side (src-tauri)
     ├─ reads <home>/daemon.addr + daemon.token on every call, trusting the address only
     │  while the daemon holds daemon.lock; the token never reaches JS
     ├─ HTTP → http://<addr>/api/...  (same Host/Origin/bearer guard as /mcp)
     ├─ SSE  → /api/events, re-emitted as "suite://event"; reconnects with backoff
     └─ spawns atomad (start, CLI commands) with CREATE_NO_WINDOW, never through a shell
```

Why the Rust side proxies: the webview's origin (`http://tauri.localhost`) would fail the
daemon's Origin check, and keeping the bearer token out of JS means a script injected into the
webview (say, from rendered memory text) cannot lift it. No daemon guard is relaxed.

`daemon.addr` stays behind when the daemon is killed, and another program may take that port.
So the app and the shim send the token only while another process holds `daemon.lock`; when
the lock is free they delete the stale `daemon.addr` (under the lock) and treat the daemon as
stopped.

## Live events (brain → daemon → app)

`Brain::subscribe() -> tokio::sync::broadcast::Receiver<LiveEvent>` (capacity 1024; slow
subscribers lose old events, never block the brain). `LiveEvent` serializes with a `type` tag:

| type | fields | when |
| --- | --- | --- |
| `call` | `ts, agent, session, tool, args` (redacted like audit.log, strings ≤ 200 chars), `ok, error` (code or null), `ms, bytes, summary` (the tool.called summary), `preview` (reply text, ≤ 1,500 chars, untrusted parts still wrapped) | every `Brain::call`, after it finishes |
| `event` | `ts, id` (`t9`), `event` (type), `agent, session, item, entity` (`e7`: the project or entity it is filed under, or null), `summary` | every timeline event written (memory.created, session.started, digest.created, …), except tool.called (already a `call`) |
| `note` | `ts, agent, session, text` | `session_note` |
| `session` | `ts, session, agent, model, purpose, state` (`started` / `ended`), `end_kind` | session start/end (explicit, auto, human) |
| `job.output` | `ts, job` (`j5`), `env, agent, session, text` (stdout and stderr as they came, secrets redacted, ≤ 16 KB) | while an `env_exec` or env build runs (Phase 4); only here, not on `/v1/events` |
| `job.ended` | `ts, job, env, agent, session, entity, state` (`done`/`failed`/`timeout`), `exit_code` | a job ends |

Human actions through the viewer API emit the same events with `agent: "human"`.

## `session_note` (10th MCP tool)

`session_note({"text":"Checking whether sync handles open sessions"})` → `{"ok":true}`. Optional
narration so the human can follow an agent's reasoning live. Text ≤ 500 chars; counts toward the
write rate limit; stored as a timeline event of type `note` (hidden from `timeline_query` and the
briefing unless asked, like `tool.called`). Models' private reasoning is not exposed by MCP;
the app shows every call with arguments and results, plus these notes.

## Viewer API (`/api/*` on the daemon)

Same guard as `/mcp`: Host, Origin, `Authorization: Bearer <daemon.token>`. JSON in/out; errors
are `{"error": "<message>", "fix": "<call or action>"|null}` with 4xx/5xx. Ids use the brain's
prefixed form (`m42`). Human actions are attributed to agent `human`, need no session, have no
scope checks or forget budget, and are versioned, evented and audited like any other write.

| Method + path | Body / query | Returns |
| --- | --- | --- |
| GET `/api/status` | | `{version, pid, addr, home, started_at, uptime_secs, rss_bytes, db_bytes, embedder, model, memories, entities, links, sessions_open, sessions_total, flagged, approvals_pending, sync: {repo, last_sync_at} \| null, remote: {enabled, addr?, names?, fingerprint?, cert_file?, self_signed?, urls?, error?}}` |
| GET `/api/events` | | SSE: `data: <LiveEvent JSON>` per event, `: ping` every 15 s |
| GET `/api/sessions` | `open` (bool), `agent`, `limit` (≤ 100, default 50), `cursor` | `{sessions: [{id, agent, model, purpose, client, project, started_at, last_seen_at, ended_at, end_kind, summary, next, calls, writes, last_tool, last_summary}], next_cursor}` newest first |
| POST `/api/sessions/{id}/end` | | `{ended}`; reason "ended by the human"; digest rules as auto-end |
| GET `/api/memories` | `query`, `kind`, `entity`, `agent` (created_by), `flagged` (bool), `deleted` (bool), `limit` (≤ 100, default 50), `cursor` | `{items: [{id, kind, title, snippet, entity, tags, importance, pinned, source, review, created_by, updated_by, updated_at, deleted_at, score?}], mode?, next_cursor}`; with `query`: hybrid search ranking (digests included); without: newest `updated_at` first |
| GET `/api/memories/{id}` | | full row (raw text; `source` tells the UI to badge untrusted), `entity {id,name}`, `links [{id, rel, dir, other, other_title}]`, `history [{version, changed_by, changed_at, reason, data}]` |
| POST `/api/memories` | `{text, title?, kind?, tags?, importance?, entity?, pinned?}` | `{id}`; source `human` |
| PATCH `/api/memories/{id}` | any of `title, text, kind, tags, importance, entity, pinned`, `review: null` (clears a flag) | `{id, version}` |
| DELETE `/api/memories/{id}` | `reason` (query) | `{forgotten}` (soft delete) |
| POST `/api/memories/{id}/restore` | | `{restored}` (undo a forget) |
| POST `/api/memories/{id}/revert` | `{version}` | `{id, version}`: the old version's content written as a new version |
| GET `/api/entities` | `query`, `kind`, `limit`, `cursor` | `{items: [{id, kind, name, summary, status, importance, pinned, memories}], next_cursor}` |
| GET `/api/entities/{id}` | | entity row, `memories` (20 newest titles), `links`, `history` |
| PATCH `/api/entities/{id}` | any of `name, summary, status, importance, pinned` | `{id, version}` |
| GET `/api/timeline` | `types` (comma list), `agent`, `session`, `entity` (id or name), `calls` (bool: include tool.called and note), `tool` (only that tool's `tool.called` events, e.g. `plugin_word_count`), `limit` (≤ 200, default 100), `cursor` | `{events: [{id, ts, type, agent, session, item, summary, data}], next_cursor}` newest first |
| GET `/api/snapshots` | | `{snapshots: [{name, bytes, created_at, kind: "daily" \| "pre-import"}]}` newest first |
| POST `/api/snapshot` | | `{name}` (snapshot now, named `brain-<date>-manual-<HHMMSS>.db`) |
| POST `/api/export` | `{dir}` | `{dir, counts}` |
| POST `/api/sync` | `{prefer?: "local"}` | `{outcome, message}` (push path only; when an import is needed: 409 with fix "stop the daemon, then atomad sync") |
| GET `/api/config` | | `{path, text, values}`: raw config.toml, and `values` every setting it gives with defaults filled in (`{server: {bind}, embedding: {model, idle_unload_secs}, limits: {writes_per_minute, forgets_per_session}, maintenance: {snapshot_keep_days, soft_delete_days, session_idle_minutes}, sync: {repo}, watcher: {folders}}`; null when it does not parse) |
| PUT `/api/config` | `{text}` | `{saved: true, restart_required: true}`; invalid TOML → 400 naming line and column; so is a `[watcher] folders` entry that is not an absolute path |
| GET `/api/log` | `lines` (≤ 2000, default 300) | `{path, lines: [..]}` tail of `logs/atomad.log` |
| GET `/api/credentials` | | `{credentials: [{id, kind: "agent" \| "api_key", name, agent, prefix, scopes, rate_limit_per_min, created_at, expires_at, last_used_at, revoked_at, status: "active" \| "expired" \| "revoked"}]}` newest first; `id` is a number, `scopes` the agent's current grants, never a secret |
| POST `/api/credentials` | `{kind: "agent", agent, name?, expires_at?, rate_limit_per_min?}` or `{kind: "api_key", name, scopes: [..], expires_at?, rate_limit_per_min? (default 120)}` | the row plus `secret` (`as_agt_…` / `as_key_…`) and `note`: the only time the secret is shown. An API key acts as agent `key-<name>` with exactly its scopes; an agent token registers its agent (brain:read, brain:write) if new. A live credential's name is unique per kind (409) |
| POST `/api/credentials/{id}/revoke` | | the row, `status: "revoked"`; requests with it get 401 at once |
| GET `/api/approvals` | `status` (pending, approved, denied, expired), `limit` (≤ 100, default 50), `cursor` | `{approvals: [{id: "a7", kind: "scope" \| "delete", agent, session, subject, reason, details, status, created_at, expires_at, decided_at, decided_by, note, preview}], next_cursor}` newest first; a delete's `details` is `{ids, reason}`, its `preview` `{items: [{id, kind, title, found, forgotten}]}` (what each item is now); a scope's `preview` `{grants, agent_scopes}` (what it allows, what the agent holds now) |
| POST `/api/approvals/{id}/approve` | `{note?}` (≤ 500 chars; no body is fine) | `{id, status: "approved", kind, agent, subject, note}`; the note is kept on the approval and ends the agent's inbox line (`… (note: …)`), so its next briefing says why; a scope is granted to the agent; a delete forgets its items as `human` and adds `results: [{id, result}]` |
| POST `/api/approvals/{id}/deny` | `{note?}` | `{id, status: "denied", kind, agent, subject, note}`; the same request is not filed again for 24 h |
| GET `/api/webhooks` | `limit` (≤ 100, default 20), `cursor` | `{webhooks: [{id: "w3", url, events, project, agent, created_at, pending, delivered, failed, last: {state, status, error, at} \| null}], next_cursor}` every key's hooks, newest first; never a secret |
| GET `/api/webhooks/{id}/deliveries` | `limit`, `cursor` | `{hook, deliveries: [{id: "d17", event: "t42", type, state: "pending" \| "delivered" \| "failed", attempts, status, error, created_at, last_attempt_at, next_attempt_at, delivered_at}], next_cursor}` newest first |
| DELETE `/api/webhooks/{id}` | | `{id, action: "deleted", pending_dropped}`; the hook and its history are gone (audited as `human`) |
| GET `/api/secrets` | | `{secrets: [{name, envs: [env names asking for it], set: bool}], service}`: the env secrets (Phase 4), never a value |
| PUT `/api/secrets/{name}` | `{"value": "…"}` (1-8192 bytes) | `{name, set: true}`: stored in the OS keychain (service `[envs] keyring_service`); audited by name only. Settings › Secrets |
| DELETE `/api/secrets/{name}` | | `{name, removed}` |
| POST `/api/webhooks` | `{key, url, events, project?}` (`key`: an API key's agent, `key-<name>`) | the hook as `webhooks` creates it for that key, with `secret` (only in this answer) and `note`; 400 when `key` is not a live API key's agent |
| POST `/api/webhooks/{id}/deliveries/{delivery}/retry` | | `{id, hook, state: "pending", next_attempt_at}`: due now and the dispatcher woken, so it is tried within moments; a failed one gets one more try (and fails for good if that fails too); 409 while it is still pending |
| GET `/api/envs` | | `env_list`'s answer `{runtime, sandboxed, envs}`, each env also with `created_by`, `created_at` and its build `job` |
| POST `/api/envs` | `env_create`'s arguments | the env as `env_create` answers it with `wait_secs: 0` (`state: "creating"`, `job`); made by `human`, so no approval is filed for network or secrets (the human is the approver) |
| DELETE `/api/envs/{name}` | | `{name, deleted: true, note?}`: its venv folder, or the image Atoma committed for it (never a base image it only pulled), then its row; its jobs and logs stay. 409 while it is created or a job runs in it; `note` when an image was left (no engine answers) with the command that removes it. `env.deleted` |
| GET `/api/jobs` | `env`, `limit` (≤ 100, default 50), `cursor` | `{jobs: [{id: "j5", kind: "create" \| "exec", env, cmd, project, state, exit_code, error, output, bytes, log, agent, session, started_at, ended_at, ms}], next_cursor}` newest first; `cmd` an exec's command line (a creation's: what was asked, JSON); `output` raw head and tail (so far, while it runs) |
| GET `/api/jobs/{id}` | | one job as listed |
| GET `/api/jobs/{id}/log` | | `{job, project, path, size, text, truncated}`: the last 512 KB of its full log (from a line start); 404 for an env's creation, which keeps no log file |
| POST `/api/jobs/{id}/stop` | | `{job, stopped: true}`: killed now (process tree or container); it ends `failed`, error `stopped: the human stopped it; run it again`; 409 when it is not running |
| GET `/api/plugins` | | `plugins_list({})`'s answer: `{plugins: [{name, tool, state, version, language, capabilities, calls, http_allow?, approval?, note?, errors?, latest?}]}` |
| GET `/api/connectors` | | `{connectors: [{name, scope, ready, detail, actions, agents}], profiles: [{browser, profile, dir}]}`: each connector, whether it can reach anything here, and the agents granted its scope; the browser profiles found (or set) |
| GET `/api/plugins/{name}` | | the detailed row (`description`, `log`, `last_error`) plus `review`: what the approval of that version shows (`source`, `manifest`, `capabilities`, `http_allow`, `description`, `input_schema`, `sha256`, `built_with`, `language`, `version`, and the approval's `approval`, `status`, `decided_by`, `decided_at`; null when no approval was filed); `latest.review` for a newer version |
| POST `/api/mirror/rebuild` | | `{notes, written, moved_away, removed, ms}`: every note of the Markdown mirror (`notes/`) written again from the brain, on the watcher's thread; notes carrying an id that are not their item's current note move to `notes/.trash/` (what `atomad mirror --rebuild` calls while the daemon runs) |
| GET `/api/graph` | `kinds` (comma list of entity and/or memory kinds: each side's kinds filter its own nodes; a side with none listed is not filtered, and memories then leave out digests), `agent` (created_by), `since`, `until` (updated_at, `YYYY-MM-DD` or RFC 3339), `memories` (bool, default false), `limit` (default 5,000, max 50,000) | `{nodes: [{id, kind, label, importance, size, agent, updated_at, memories?, untrusted?}], edges: [{id, src, dst, rel}], truncated, total}`. Entities first (by importance, memory count, recency), then memories (importance, recency) while the cap allows. Edges: live links between returned nodes (`l3`, `rel` relates_to, depends_on, …) and memory → entity (`m42>e7`, rel `about`). `memories` is an entity's live memory count, `untrusted: true` marks untrusted memories, `size` is relative (entities 3+, memories ≤ 2.5), `label` one line ≤ 80 chars of raw text. `truncated`: nodes or edges were cut; `total`: nodes matching. ~100 ms at 50k entities + 50k links (release) |
| GET `/api/tasks` | `project` (id or name; default all), `status` (comma list; default all but cancelled), `assignee`, `label` (e.g. `question`), `query` (words that must each be in the title or the body), `limit` (≤ 500, default 200), `cursor` | `{tasks: [{id, title, body, status, priority, assignee, project: {id, name} \| null, labels, depends_on, waits_for, claim: {by, session, expires_at} \| null, created_by, created_at, updated_by, updated_at, version}], next_cursor}` by priority then id; `claim` only while the lease is live |
| GET `/api/tasks/{id}` | | the task as in the list, plus `history: [{version, changed_by, changed_at, reason, data}]` |
| POST `/api/tasks` | `{title, body?, status?, priority?, assignee?, project?, depends_on?, labels?}` | `{id, action: "created", version, note?}`; created by `human`. `note` when the assignee never connected |
| PATCH `/api/tasks/{id}` | any of `title, body, status, priority, assignee` (`""` unassigns)`, project, depends_on, labels` (replaces), `if_version` | `{id, action, version, note?}`. The human edits a task whatever session holds its claim (human wins); `done`/`cancelled` end the claim; a stale `if_version` is 409 |
| POST `/api/tasks/{id}/release` | | `{id, released: true, was: "codex (s7) until 14:30 UTC"}`: ends the live claim (`task.released` by human); 409 when there is none |
| POST `/api/ask` | `{agent, question (1-2000 chars), project?}` | `{id: "k12", agent, status: "open"}`: a task assigned to `agent`, labelled `question`, priority 2 (title: the question on one line, ≤ 200 chars; body: the question as typed when that cut it). The agent's next tool reply carries `human_asks: "The human asks (k12): … Answer with tasks_update({…})"` (JSON replies; a last line in Markdown ones), once per session; its briefing lists open questions first ("The human asks you"). Unknown agent → 404 naming the known ones |
| GET `/api/ask/{id}` | | `{id, agent, question, status, answered, answer, answered_by, answered_at}`: `answered` once an agent set it done; `answer` is then the task's body (null if the agent left none). LiveEvent `event` with `event: "question.answered"`, `item: "k12"` when it happens |
| GET `/api/files` | `query`?, `limit` (with query, ≤ 200, default 50) | `{workspaces: [{project, entity: {id, name} \| null, root, files, bytes}]}` (each workspace folder; counts from the index); with `query`: `{files: [{project, path, size}]}` whose path holds it |
| GET `/api/files/{project}` | | `{project, entity, root, entries: [{path, kind: "file" \| "dir" \| "link", size?, modified}], truncated}`: the whole tree sorted by path (hidden folders and `node_modules` skipped, links not followed, ≤ 10,000 entries). `project`: slug, name or entity id; 404 when neither a project nor a folder |
| GET `/api/files/{project}/{*path}` | `version`? | `{project, path, size, etag, modified, version, is_text, text \| base64, truncated, versions: [{version, size, sha256, replaced_by, replaced_at}]}` (raw content, at most 2 MB; `version` is the number the content now carries; versions newest first). With `version`: that kept version, `replaced_by`, `replaced_at` instead of `modified` |
| POST `/api/files/{project}/{*path}/restore` | `{version}` | `{path, etag, size, version}`: the kept version written back as the file's content by `human` (what it replaces becomes a version; a deleted file comes back); `file.written` |
| GET `/api/agents` | | `{agents: [{id, name, model, models, created_at, last_seen_at, scopes, sessions_open, sessions_total, credentials, memories}], scopes_available: [..]}` most recently seen first; `credentials` counts live tokens and keys; `scopes_available`: brain:read, brain:write, env:exec, env:network, plugins:create and `files:<slug>` per project and workspace |
| GET `/api/agents/{id}` | | one agent as in the list |
| POST `/api/agents/{id}/scopes` | `{grant?: [..], revoke?: [..]}` | `{agent, scopes}`; effective on the agent's next call (a revoked scope stops at once); a pending scope request for a granted scope is approved with it; `scopes.changed` event |
| POST `/api/entities/{id}/revert` | `{version}` | `{id, version}`: name, summary, status, importance and pin of that version written back as a new version |
| GET `/api/inbox` | `dismissed` (bool), `limit` (≤ 100, default 50), `cursor` | `{items: [{id: "i30", kind, summary, data, project: {id, name} \| null, created_at, dismissed_at}], next_cursor}` newest first (kinds: `files_changed`, `download`, `note_edited`, `note_invalid`); raw text (file names from outside). The `approval` items that tell agents the human's decisions are left out |
| POST `/api/inbox/{id}/dismiss` | | `{dismissed: "i30"}`; a dismissed item leaves the inbox list and every later briefing; 409 when already dismissed, 400 for an `approval` item (it stays for the agents) |
| POST `/shutdown` | | (exists) |

Agent tokens and API keys are refused on every `/api` route and `/shutdown` (403); they work on
`/mcp` and `/v1` only. Approval requests and decisions arrive live as `event`s
`approval.requested` / `approval.decided` (item `a7`). A plugin version that a newer one
supersedes has its approval withdrawn: `expired`, `decided_by` `atoma`, with a note saying
which version replaced it, and `approval.decided` like any decision.

New CLI subcommand: `atomad restore <snapshot-name> [--yes]`: needs the home lock (daemon
stopped), snapshots the current brain as `pre-import-…`, replaces `brain.db` with the snapshot
(keeping this device's keys, approvals, task claims, file versions, inbox and mirror state as
they are now) and deletes `sync-state.json` (as `import` does), so the next sync asks before
replacing either brain.

## The app (`apps/desktop`)

- Tauri 2 + SvelteKit (`adapter-static`, SPA, `ssr = false`) + TypeScript; pnpm. Not a member of
  the root Cargo workspace (its crate has its own lockfile; it depends on `atoma-core` by
  path for `paths::*`).
- Window: title "Atoma", 1280×820, min 960×640, one dark theme (the "instrument panel" look:
  CSS custom properties in `src/app.css`, literal hex because the canvases read some of them).
  Ground `#111111` with a faint 24 px blueprint grid (`#191919`), panel `#151515`, raised
  `#1B1B1B`; lines `#232323` (structure), `#2F2F2F`, `#474747` (what can be clicked); text
  `#EDEDED`, muted `#B4B4B4`, faint `#8F8F8F`; one accent, green `#4FE08F` (tints `#1FB871`,
  `#A6E3BF`, `#2B3A30`, `#16211A`), for the main action, selection, writes and running; danger
  `#FF6B6B` on `#241212`, only for failures; warning `#E6B450`, only for what waits on the human.
  Square corners; panels are tiles that share 1 px hairlines; section labels, buttons, tabs and
  readouts in JetBrains Mono caps; status as bracketed tags (`[FAILED]`). Inter (UI) +
  JetBrains Mono, bundled locally (no network at runtime). Agent colors: stable per agent id
  (hash into a fixed palette of seven, none of them the accent), the same in every view.
- Views (sidebar): **Live** (a status strip, action buttons, connected agents with "now", an End
  button and a 10-minute activity barcode (10 s slots: writes, reads, failures), live stream
  with the same barcode for all agents, agent/writes filters, pause with a "N new" counter, expandable rows
  showing args and result, notes in italics), **Memories** (search with hybrid ranking, kind chips,
  flagged/deleted filters, list + detail with Details / History / Links tabs; edit, pin, forget,
  restore, revert to a version, new memory), **Timeline** (paged events, filters, include tool
  calls toggle; at most 500 rows, then "Load older"), **Agents** (open and recent sessions; End),
  **Settings** (connected apps: Claude Desktop and Claude Code connect/remove with status; HTTP
  client URL + copy header; sync repo, Sync now, Export, Import; engine and limits form writing
  config.toml then "Save and restart"; data folder, snapshots with Restore; start with Windows;
  the keyboard shortcuts). The console bar at the bottom carries the daemon's readouts (version,
  address, pid, uptime, memory, brain.db size, whether the event stream is live).
- **The Border** (`views/Border.svelte`, math in `lib/border.ts`, drawing in `lib/borderDraw.ts`):
  the brain as a terrain. Each agent from `/api/agents` and each author in the graph sample
  (but `atoma`) is a peak on a sunflower slot kept per data folder (`border.slots:<home>` in
  local storage), so a peak never moves when another agent arrives. Its height grows with the
  log of its memories (the tallest is 1, every agent with memories at least 0.22), its spread
  with the projects it wrote about (within 0.45 of the way to its nearest neighbour). Projects
  sit between the agents that wrote about them, weighted by how much each wrote (one writer: on
  its slope). The ground is a 96² grid (128² above 16 peaks); 12 contour levels (9 above 24
  peaks) by marching squares; each spot belongs to the peak that raises it most, and the
  borders are where that owner changes. Memories (`/api/graph?memories=true&kinds=project&limit=4000`;
  `kinds=project` because the daemon fills the limit with entities first) are points on their
  author's slope towards their project, nearer the summit the more important. Canvas 2D with an
  orthographic camera: every contour is flat, so a level is one world-space `Path2D` drawn with one
  matrix per frame; nothing redraws while nothing moves. Selecting a peak lights its contours,
  raises its `▲ share ▼` handle and opens a readout box (model, sessions, calls and writes of
  open sessions, last tool, projects); clicking a point or a project opens its drawer. A live
  `memory.created`/`decision.made` lands as a point with a ripple; a failed call flashes its
  summit. Keys: ←/→ walk the peaks, ↓/↑ its projects, Enter opens, Shift+arrows turn, +/− zoom,
  0 fits, T switches to the graph; the list of peaks is the same as buttons. **Graph** (the
  view's toggle, kept in `map.mode`) is the WebGL graph of entities and links below.
- Edits send only the fields the human changed, so an agent's change to another field survives.
  If the memory changes while the form is open, the form says so and offers to reload. A draft
  survives switching views; opening another memory asks before discarding it. Ending a session
  and every replace (import, restore) ask first. Proposals from untrusted sources get Open and
  Discard, never Apply.
- Terminal dock (bottom, collapsible, resizable): tabs **Terminal** and **Daemon log**. Terminal
  runs `atomad <args>` (status, export, import, sync, stop, restore, --help, …) via the Rust
  side with output streamed line by line, plus built-ins `help`, `clear`, `start`, `status`,
  `search <q>`. Command history with ↑/↓. Commands that need the daemon stopped stop it, run, and
  start it again, saying so in the output. While the daemon runs, `import` and `restore` need
  `--yes`, and `restore` a name from the snapshot list, before anything is stopped; `import` first
  runs once quietly, so a mistyped folder is named without stopping the daemon (the CLI reads the
  manifest before it takes the lock). A `sync` stops the daemon only when it has to import.
- Daemon offline: every view shows a clear banner with **Start daemon**, and empty lists say "Start
  the daemon to see …"; nothing errors silently.
- Phase 4 views (sidebar after Inbox; the palette reaches them, Ctrl+1–9 stay on the first nine
  views and Ctrl+0 on Settings): **Environments**: the runtime (a warning when it is venvs, which
  isolate nothing), each env as a card (base, packages, network, secret names, size, last use,
  who made it, jobs running; **Jobs** filters the list, **Delete** after a confirm), **New
  environment** (name, Python version or image, packages, secrets, network), and jobs: a list
  (newest first, polled every 5 s and on events) and the picked job with its command, who ran it,
  **Stop**, **Live output** (what the daemon had, then `job.output` as it comes, the last 256 KB,
  following the end unless unticked) and **Log file** (the last 512 KB). **Plugins**: each plugin
  with its state, version, language and calls; the picked one's capabilities and allowed hosts,
  a pending version's **Review in Approvals**, errors, and tabs **Source** (the review below),
  **Calls** (its `tool.called` events) and **Build log**. **Approvals** shows a plugin as that
  review: the plugin's description badged as its own words, the capabilities each with what it
  allows, the hosts http-fetch may reach, the manifest, the source with line numbers, the input
  schema; `env_network` and `env_secrets` show the env's base, packages, network and secrets.
  The live stream shows each `job.ended`.
- Phase 4 Settings: **Webhooks** (also in the palette): one block per API key (keys with no
  hooks too, then hooks whose key was revoked): each hook's URL, events, delivered/failed/pending
  counts and last try; **Add webhook** (key, URL, events with quick picks, project) shows the
  secret once; **History** opens a hook's deliveries (state, tries, last answer, next try) with
  **Retry** (failed) or **Resend** (delivered); **Delete** after a confirm. **Secrets** (also in
  the palette): the names environments ask for, which envs, and whether the OS keychain holds
  each; **Set…** / **Replace…** takes a value in a password field (never shown again, cleared
  when the dialog closes), **Clear** removes it after a confirm; a name no env asks for yet can
  be set too.
- Phase 5 Settings (also in the palette): **Connectors**: each connector with what it reaches
  here and the agents holding its scope; the calendars (an https/webcal address or an `.ics`
  path) and git repositories (a folder, typed or picked) to add or remove, then "Save and restart
  daemon"; the browser profiles found. **Remote access**: the switch, the address to listen on
  and optional names, then "Save and restart daemon" (turning it on asks first); once running,
  the URL clients use, the certificate file and its SHA-256 fingerprint with Copy, or why it did
  not start. Approvals of a **terminal** command show the command, its folder and the shell,
  say it runs once (and when it ran), and say when approving also grants `connector:terminal`.
  "Start the daemon when I sign in" works on macOS and Linux too.
- Phase 3 views (docs/PHASE3.md): **Brain map** (now The Border's Graph mode), **Tasks**, **Files**, **Approvals** (sidebar
  badge; `approval.requested` raises an in-app toast), **Inbox** (badge), drawers over any view
  (entity, agent, memory; Esc closes, Back returns to the drawer a link came from), Settings
  sections **Agents and keys** and **Watched folders**, and the resource limits in the engine form.
  A task edit that meets an agent's newer version (409) is rebased onto it: fields only the
  agent changed take its values, the human's stay, and Save again wins. Cancelling a task offers
  Undo, and the palette finds cancelled tasks. An Ask answer names who answered and flags one
  that is not the agent asked.
- Ctrl/Cmd+K opens the command palette (`>` actions, `@` agents, `#` entities, `?` ask an agent;
  the header's search box opens it too), Ctrl+1–9 and Ctrl+0 switch views (Live, The Border,
  Memories, Tasks, Files, Timeline, Agents, Approvals, Inbox, Settings), Ctrl+` toggles the
  terminal.
- Rust commands: `api`, `app_info`, `daemon_start`, `daemon_stop`, `daemon_link`, `run_cli`,
  `read_log`, `open_path`, `copy_auth_header` (the token goes to the clipboard, not through JS),
  `claude_desktop_status/connect/disconnect`, `claude_code_status/connect/disconnect`,
  `autostart_get/set`, `check_folder` (a watched folder: full path, exists, outside the data
  folder), `pick_folder` (the shell's folder dialog; null when cancelled).
- CLI flags, for the installer and sign-in; each does its job without a window and exits 0, or 1
  with `Atoma: <what>` and `fix: <how>` on stderr: `--start-daemon` (spawn the daemon
  hidden), `--connect-claude-desktop`, `--connect-claude-code`, `--disconnect-claude-desktop`,
  `--disconnect-claude-code`. The disconnects remove only a registration that runs this
  install's `atoma-mcp.exe` (Desktop: `mcpServers.atoma.command`; Code: `claude mcp
  get atoma` names it); nothing to remove, or no `claude` on PATH, is a success.
- Daemon binary lookup: `ATOMA_DAEMON_BIN`, else `atomad.exe` next to `Atoma.exe`,
  else PATH. Tests set `ATOMA_HOME`, `ATOMA_RUN_KEY` (another HKCU subkey) and
  `ATOMA_CLAUDE_DESKTOP_CONFIG` (one config file) to stay off the real ones.

## Installer (`installer/Atoma.iss`, `scripts/build-installer.ps1`)

- `build-installer.ps1`: checks that the three versions match (workspace `Cargo.toml`, the app's
  `Cargo.toml`, `tauri.conf.json`) and finds ISCC (Program Files or
  `%LOCALAPPDATA%\Programs\Inno Setup 6`) and the VC++ runtime (through `vswhere`:
  `VC\Redist\MSVC\<version>\x64\Microsoft.VC14x.CRT`) before the long builds. Then it
  release-builds `atomad` + `atoma-mcp` + `atoma` (`--locked`), runs `pnpm install
  --frozen-lockfile` and `pnpm tauri build --no-bundle`, and compiles the script →
  `dist\Atoma-Setup-<version>.exe`, printing its size and SHA-256. pnpm comes from `npx`
  when it is not installed.
- Inno Setup 6, `WizardStyle=modern dynamic windows11`, per-user install by default
  (`PrivilegesRequired=lowest`, override dialog allowed), `{autopf}\Atoma`, x64, Windows
  10 1903 or later (`atomad` imports DirectML.dll). Files: `Atoma.exe`,
  `atomad.exe`, `atoma-mcp.exe`, the VC++ runtime (`vcruntime140.dll`,
  `vcruntime140_1.dll`, `msvcp140.dll`, `msvcp140_1.dll`: next to the exes it is found first,
  so no vc_redist and no admin rights), README; the CLI `atoma.exe` in `{app}\cli` with its
  own copy of the runtime (it and the app's `Atoma.exe` are one name on Windows); the example
  plugins in `{app}\plugins\examples` and `wit\atoma-plugin.wit` (the daemon embeds the WIT
  and the build templates and needs neither; they make `node plugins\examples\install.mjs` work
  without the repo).
- Tasks: desktop icon; add `{app}\cli`, then the install folder, to the user PATH (deduped, so
  `atoma` finds the CLI first; both removed on uninstall);
  connect Claude Desktop; connect Claude Code (only if `claude` is found); start the daemon at
  sign-in (HKCU Run → `Atoma.exe --start-daemon`, the value the app's switch writes).
  The Connect tasks are offered only for per-user installs: an all-users Setup runs elevated and
  must not run the user's `claude` or write their files as admin (Settings connects them
  instead). They are ticked on a fresh install and unticked on upgrades (`checkedonce`), and
  autostart starts unticked on an upgrade when its Run value is gone (unless `/TASKS` or
  `/MERGETASKS` names it), so an upgrade never turns back on what Settings turned off. An
  unticked task never removes anything.
- Before install/upgrade and on uninstall: close the app and the shims running from the install
  folder, `atomad stop`, then end what is left. Uninstalling a per-user install first runs
  `Atoma.exe --disconnect-claude-desktop --disconnect-claude-code` (output in the uninstall
  log; a failure never blocks it), before the daemon is stopped, because `claude mcp get`
  health-checks the server and may start it. Uninstall keeps the brain (`%APPDATA%\Atoma`)
  unless the user picks Delete in a prompt (default: keep; silent uninstalls always keep it).
- Checks for the WebView2 runtime; if missing, explains and links the Evergreen installer.
- Unsigned build: Windows SmartScreen will warn until the exe is code-signed.
- Known limits: in an all-users install the Run value and the PATH entry go to the HKCU of the
  account that elevated, and its uninstaller cannot disconnect Claude registrations made from
  the app's Settings (it cannot run as the original user, and must not run `claude` elevated).
