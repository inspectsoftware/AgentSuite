# AgentSuite Desktop: app, viewer API and installer

The desktop app is the human's window into the brain: status, buttons for every operation, a
live stream of what each connected agent is doing, the memories with history, a timeline,
settings, and a terminal for `agentsuited` commands. Design: the "AgentSuite Desktop" canvas
(Live, Memories, Settings artboards). This file is the contract between the daemon, the app
and the installer.

## Shape

```
AgentSuite.exe (Tauri 2)
├─ webview: SvelteKit SPA (static), TypeScript
│    └─ invoke("api", {method, path, body})  ·  listen("suite://event" | "suite://daemon" | "suite://cli")
└─ Rust side (src-tauri)
     ├─ reads <home>/daemon.addr + daemon.token on every call, trusting the address only
     │  while the daemon holds daemon.lock; the token never reaches JS
     ├─ HTTP → http://<addr>/api/...  (same Host/Origin/bearer guard as /mcp)
     ├─ SSE  → /api/events, re-emitted as "suite://event"; reconnects with backoff
     └─ spawns agentsuited (start, CLI commands) with CREATE_NO_WINDOW, never through a shell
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
| GET `/api/status` | | `{version, pid, addr, home, started_at, uptime_secs, rss_bytes, db_bytes, embedder, model, memories, entities, links, sessions_open, sessions_total, flagged, sync: {repo, last_sync_at} \| null}` |
| GET `/api/events` | | SSE: `data: <LiveEvent JSON>` per event, `: ping` every 15 s |
| GET `/api/sessions` | `open` (bool), `limit` (≤ 100, default 50), `cursor` | `{sessions: [{id, agent, model, purpose, client, project, started_at, last_seen_at, ended_at, end_kind, summary, next, calls, writes, last_tool, last_summary}], next_cursor}` newest first |
| POST `/api/sessions/{id}/end` | | `{ended}`; reason "ended by the human"; digest rules as auto-end |
| GET `/api/memories` | `query`, `kind`, `entity`, `flagged` (bool), `deleted` (bool), `limit` (≤ 100, default 50), `cursor` | `{items: [{id, kind, title, snippet, entity, tags, importance, pinned, source, review, created_by, updated_by, updated_at, deleted_at, score?}], mode?, next_cursor}`; with `query`: hybrid search ranking (digests included); without: newest `updated_at` first |
| GET `/api/memories/{id}` | | full row (raw text; `source` tells the UI to badge untrusted), `entity {id,name}`, `links [{id, rel, dir, other, other_title}]`, `history [{version, changed_by, changed_at, reason, data}]` |
| POST `/api/memories` | `{text, title?, kind?, tags?, importance?, entity?, pinned?}` | `{id}`; source `human` |
| PATCH `/api/memories/{id}` | any of `title, text, kind, tags, importance, entity, pinned`, `review: null` (clears a flag) | `{id, version}` |
| DELETE `/api/memories/{id}` | `reason` (query) | `{forgotten}` (soft delete) |
| POST `/api/memories/{id}/restore` | | `{restored}` (undo a forget) |
| POST `/api/memories/{id}/revert` | `{version}` | `{id, version}`: the old version's content written as a new version |
| GET `/api/entities` | `query`, `kind`, `limit`, `cursor` | `{items: [{id, kind, name, summary, status, importance, pinned, memories}], next_cursor}` |
| GET `/api/entities/{id}` | | entity row, `memories` (20 newest titles), `links`, `history` |
| PATCH `/api/entities/{id}` | any of `name, summary, status, importance, pinned` | `{id, version}` |
| GET `/api/timeline` | `types` (comma list), `agent`, `session`, `calls` (bool: include tool.called and note), `limit` (≤ 200, default 100), `cursor` | `{events: [{id, ts, type, agent, session, item, summary, data}], next_cursor}` newest first |
| GET `/api/snapshots` | | `{snapshots: [{name, bytes, created_at, kind: "daily" \| "pre-import"}]}` newest first |
| POST `/api/snapshot` | | `{name}` (snapshot now, named `brain-<date>-manual-<HHMMSS>.db`) |
| POST `/api/export` | `{dir}` | `{dir, counts}` |
| POST `/api/sync` | `{prefer?: "local"}` | `{outcome, message}` (push path only; when an import is needed: 409 with fix "stop the daemon, then agentsuited sync") |
| GET `/api/config` | | `{path, text}` (raw config.toml) |
| PUT `/api/config` | `{text}` | `{saved: true, restart_required: true}`; invalid TOML → 400 naming line and column |
| GET `/api/log` | `lines` (≤ 2000, default 300) | `{path, lines: [..]}` tail of `logs/agentsuited.log` |
| GET `/api/credentials` | | `{credentials: [{id, kind: "agent" \| "api_key", name, agent, prefix, scopes, rate_limit_per_min, created_at, expires_at, last_used_at, revoked_at, status: "active" \| "expired" \| "revoked"}]}` newest first; `id` is a number, `scopes` the agent's current grants, never a secret |
| POST `/api/credentials` | `{kind: "agent", agent, name?, expires_at?, rate_limit_per_min?}` or `{kind: "api_key", name, scopes: [..], expires_at?, rate_limit_per_min? (default 120)}` | the row plus `secret` (`as_agt_…` / `as_key_…`) and `note`: the only time the secret is shown. An API key acts as agent `key-<name>` with exactly its scopes; an agent token registers its agent (brain:read, brain:write) if new. A live credential's name is unique per kind (409) |
| POST `/api/credentials/{id}/revoke` | | the row, `status: "revoked"`; requests with it get 401 at once |
| GET `/api/approvals` | `status` (pending, approved, denied, expired), `limit` (≤ 100, default 50), `cursor` | `{approvals: [{id: "a7", kind: "scope" \| "delete", agent, session, subject, reason, details, status, created_at, expires_at, decided_at, decided_by}], next_cursor}` newest first; a delete's `details` is `{ids, reason}` |
| POST `/api/approvals/{id}/approve` | | `{id, status: "approved", kind, agent, subject}`; a scope is granted to the agent; a delete forgets its items as `human` and adds `results: [{id, result}]` |
| POST `/api/approvals/{id}/deny` | | `{id, status: "denied", kind, agent, subject}`; the same request is not filed again for 24 h |
| POST `/api/mirror/rebuild` | | `{notes, written, moved_away, removed, ms}`: every note of the Markdown mirror (`notes/`) written again from the brain, on the watcher's thread; notes carrying an id that are not their item's current note move to `notes/.trash/` (what `agentsuited mirror --rebuild` calls while the daemon runs) |
| POST `/shutdown` | | (exists) |

Agent tokens and API keys are refused on every `/api` route and `/shutdown` (403); they work on
`/mcp` and `/v1` only. Approval requests and decisions arrive live as `event`s
`approval.requested` / `approval.decided` (item `a7`).

New CLI subcommand: `agentsuited restore <snapshot-name> [--yes]`: needs the home lock (daemon
stopped), snapshots the current brain as `pre-import-…`, replaces `brain.db` with the snapshot
(keeping this device's keys, approvals, task claims, file versions, inbox and mirror state as
they are now) and deletes `sync-state.json` (as `import` does), so the next sync asks before
replacing either brain.

## The app (`apps/desktop`)

- Tauri 2 + SvelteKit (`adapter-static`, SPA, `ssr = false`) + TypeScript; pnpm. Not a member of
  the root Cargo workspace (its crate has its own lockfile; it depends on `agentsuite-core` by
  path for `paths::*`).
- Window: title "AgentSuite", 1280×820, min 960×640, dark theme default with a light theme
  (CSS custom properties; follows the OS, user toggle in Settings). Tokens from the design:
  ground `#0E0F12`, sidebar `#121418`, panel `#16181D`, raised `#1B1E24`, border `#262A31`,
  text `#E8EAED`, muted `#A3AAB5`, faint `#7D8592`, running `#45D6A0`, primary `#7AB0FF`,
  danger `#FF9C8F` on `#2A1715`, warning `#F0C36E`. Inter (UI) + JetBrains Mono (code),
  bundled locally (no network at runtime). Agent colors: stable per agent id (hash into a fixed
  palette), the same in every view.
- Views (sidebar): **Live** (status cards, action buttons, connected agents with "now" and an End
  button, live stream with agent/writes filters, pause with a "N new" counter, expandable rows
  showing args and result, notes in italics), **Memories** (search with hybrid ranking, kind chips,
  flagged/deleted filters, list + detail with Details / History / Links tabs; edit, pin, forget,
  restore, revert to a version, new memory), **Timeline** (paged events, filters, include tool
  calls toggle; at most 500 rows, then "Load older"), **Agents** (open and recent sessions; End),
  **Settings** (connected apps: Claude Desktop and Claude Code connect/remove with status; HTTP
  client URL + copy header; sync repo, Sync now, Export, Import; engine and limits form writing
  config.toml then "Save and restart"; data folder, snapshots with Restore; start with Windows;
  theme).
- Edits send only the fields the human changed, so an agent's change to another field survives.
  If the memory changes while the form is open, the form says so and offers to reload. A draft
  survives switching views; opening another memory asks before discarding it. Ending a session
  and every replace (import, restore) ask first. Proposals from untrusted sources get Open and
  Discard, never Apply.
- Terminal dock (bottom, collapsible, resizable): tabs **Terminal** and **Daemon log**. Terminal
  runs `agentsuited <args>` (status, export, import, sync, stop, restore, --help, …) via the Rust
  side with output streamed line by line, plus built-ins `help`, `clear`, `start`, `status`,
  `search <q>`. Command history with ↑/↓. Commands that need the daemon stopped stop it, run, and
  start it again, saying so in the output. While the daemon runs, `import` and `restore` need
  `--yes`, and `restore` a name from the snapshot list, before anything is stopped; `import` first
  runs once quietly, so a mistyped folder is named without stopping the daemon (the CLI reads the
  manifest before it takes the lock). A `sync` stops the daemon only when it has to import.
- Daemon offline: every view shows a clear banner with **Start daemon**, and empty lists say "Start
  the daemon to see …"; nothing errors silently.
- Ctrl+K focuses the global search (results open in Memories), Ctrl+1–5 switch views, Ctrl+`
  toggles the terminal.
- Rust commands: `api`, `app_info`, `daemon_start`, `daemon_stop`, `daemon_link`, `run_cli`,
  `read_log`, `open_path`, `copy_auth_header` (the token goes to the clipboard, not through JS),
  `claude_desktop_status/connect/disconnect`, `claude_code_status/connect/disconnect`,
  `autostart_get/set`.
- CLI flags, for the installer and sign-in; each does its job without a window and exits 0, or 1
  with `AgentSuite: <what>` and `fix: <how>` on stderr: `--start-daemon` (spawn the daemon
  hidden), `--connect-claude-desktop`, `--connect-claude-code`, `--disconnect-claude-desktop`,
  `--disconnect-claude-code`. The disconnects remove only a registration that runs this
  install's `agentsuite-mcp.exe` (Desktop: `mcpServers.agentsuite.command`; Code: `claude mcp
  get agentsuite` names it); nothing to remove, or no `claude` on PATH, is a success.
- Daemon binary lookup: `AGENTSUITE_DAEMON_BIN`, else `agentsuited.exe` next to `AgentSuite.exe`,
  else PATH. Tests set `AGENTSUITE_HOME`, `AGENTSUITE_RUN_KEY` (another HKCU subkey) and
  `AGENTSUITE_CLAUDE_DESKTOP_CONFIG` (one config file) to stay off the real ones.

## Installer (`installer/AgentSuite.iss`, `scripts/build-installer.ps1`)

- `build-installer.ps1`: checks that the three versions match (workspace `Cargo.toml`, the app's
  `Cargo.toml`, `tauri.conf.json`) and finds ISCC (Program Files or
  `%LOCALAPPDATA%\Programs\Inno Setup 6`) and the VC++ runtime (through `vswhere`:
  `VC\Redist\MSVC\<version>\x64\Microsoft.VC14x.CRT`) before the long builds. Then it
  release-builds `agentsuited` + `agentsuite-mcp` (`--locked`), runs `pnpm install
  --frozen-lockfile` and `pnpm tauri build --no-bundle`, and compiles the script →
  `dist\AgentSuite-Setup-<version>.exe`, printing its size and SHA-256. pnpm comes from `npx`
  when it is not installed.
- Inno Setup 6, `WizardStyle=modern dynamic windows11`, per-user install by default
  (`PrivilegesRequired=lowest`, override dialog allowed), `{autopf}\AgentSuite`, x64, Windows
  10 1903 or later (`agentsuited` imports DirectML.dll). Files: `AgentSuite.exe`,
  `agentsuited.exe`, `agentsuite-mcp.exe`, the VC++ runtime (`vcruntime140.dll`,
  `vcruntime140_1.dll`, `msvcp140.dll`, `msvcp140_1.dll`: next to the exes it is found first,
  so no vc_redist and no admin rights), README.
- Tasks: desktop icon; add the install folder to the user PATH (deduped, removed on uninstall);
  connect Claude Desktop; connect Claude Code (only if `claude` is found); start the daemon at
  sign-in (HKCU Run → `AgentSuite.exe --start-daemon`, the value the app's switch writes).
  The Connect tasks are offered only for per-user installs: an all-users Setup runs elevated and
  must not run the user's `claude` or write their files as admin (Settings connects them
  instead). They are ticked on a fresh install and unticked on upgrades (`checkedonce`), and
  autostart starts unticked on an upgrade when its Run value is gone (unless `/TASKS` or
  `/MERGETASKS` names it), so an upgrade never turns back on what Settings turned off. An
  unticked task never removes anything.
- Before install/upgrade and on uninstall: close the app and the shims running from the install
  folder, `agentsuited stop`, then end what is left. Uninstalling a per-user install first runs
  `AgentSuite.exe --disconnect-claude-desktop --disconnect-claude-code` (output in the uninstall
  log; a failure never blocks it), before the daemon is stopped, because `claude mcp get`
  health-checks the server and may start it. Uninstall keeps the brain (`%APPDATA%\AgentSuite`)
  unless the user picks Delete in a prompt (default: keep; silent uninstalls always keep it).
- Checks for the WebView2 runtime; if missing, explains and links the Evergreen installer.
- Unsigned build: Windows SmartScreen will warn until the exe is code-signed.
- Known limits: in an all-users install the Run value and the PATH entry go to the HKCU of the
  account that elevated, and its uninstaller cannot disconnect Claude registrations made from
  the app's Settings (it cannot run as the original user, and must not run `claude` elevated).
