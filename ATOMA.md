# Atoma — Master Build Prompt

## How to use this prompt

Save this file as `ATOMA.md` in an empty folder and tell your coding agent (Claude Code works best): "Build Phase 1 from ATOMA.md." The agent builds in phases and stops for your review after each one.

- Phase 1 alone gives you a working shared brain any MCP client can use.
- Every section is written as instructions to the building agent. Edit any choice before you start.
- Requires: Rust (stable), Node 20+ with pnpm, and Docker or Podman for sandboxed environments.

---

**You are building Atoma.** It is a local, persistent, model-agnostic "shared brain" that any AI model on this computer can connect to over MCP. It stores memory, files, projects, and environments, and it lets AIs extend it with their own tools. A desktop app lets the human see and edit everything inside. You are one of the AIs this suite is for, so design it the way you would want it to work. Where this spec is silent, make the choice you would prefer as a user of the suite, and record it in `docs/DECISIONS.md`.

## Mission and principles

Atoma is the brain; the models are interchangeable. Any AI that connects, whether Claude, a local Llama, or a future model, must be fully oriented within one call and must leave the brain smarter than it found it.

1. **Knowledge lives in the suite, never in the model.** All state is stored in open, readable formats: SQLite plus Markdown files. Swapping models loses nothing.
2. **Orient in one call.** On connect, a model receives a compact briefing covering who the user is, active projects, recent activity, and how to use the suite.
3. **Tokens are the scarce resource.** Every tool returns the smallest useful answer: structured, paginated, and summarized by default, with full detail on request. Target under 2 KB for typical responses.
4. **Few sharp tools beat many vague ones.** Keep the core MCP surface around 15 tools. Each gets a precise description with an example call.
5. **Errors teach.** Every error says what went wrong and the exact call that would fix it.
6. **Write-back is the default.** Models record what they learned and decided before they leave. The suite nudges them if they forget.
7. **Provenance everywhere.** Every item records which model wrote it, when, and in which session.
8. **The human can see and override everything.** Nothing an AI writes is hidden from the viewer, and every change is versioned and reversible.
9. **Fast.** Cold start under 200 ms. Memory search under 50 ms at 100k items. Idle RAM under 80 MB for the daemon.

## Tech stack

The core is Rust for speed and safety, plugins are WebAssembly so AIs can write tools in any language safely, and the viewer is Tauri plus Svelte.

| Layer | Choice | Why |
| --- | --- | --- |
| Daemon | Rust, `tokio`, `axum` | Single small binary, low RAM, fast cold start |
| MCP | `rmcp` (official Rust SDK), stdio + Streamable HTTP | Works with every MCP client, local or multi-agent |
| Database | SQLite via `rusqlite` in WAL mode, FTS5 | One file, concurrent readers, built-in full-text search |
| Vectors | `sqlite-vec` extension | Semantic search inside the same database |
| Embeddings | `fastembed-rs` with `bge-small-en-v1.5`, local ONNX | No cloud calls; pluggable for bigger models |
| Plugins | WebAssembly components via `wasmtime` + WIT interface | Sandboxed by design; AIs can write tools in Rust, Python, JS, or Go |
| Environments | Docker/Podman via `bollard`; `uv` venvs as a light fallback | Isolated code execution with reusable named environments |
| Viewer | Tauri 2 + SvelteKit + TypeScript + Tailwind | Native feel, small footprint |
| Graph view | `sigma.js` + `graphology` | WebGL graph that stays smooth at 50k nodes |
| Config | TOML at `~/.atoma/config.toml` | Human-editable |

All data lives under `~/.atoma/` (Windows: `%APPDATA%\Atoma`). Target Windows, macOS, and Linux.

## Architecture and repo layout

One daemon (`atomad`) owns the brain. AIs reach it over MCP; the viewer reaches it over a local REST + WebSocket API on the same port. A tiny `atoma-mcp` shim lets stdio-only clients connect to the running daemon.

- **Clients:** Claude Desktop, Claude Code, local LLM frontends, other agents → MCP (stdio shim or `http://127.0.0.1:7878/mcp`).
- **Daemon:** MCP layer → permission gate → services (brain, files, environments, plugins, tasks, watcher, connectors) → SQLite + workspace folders.
- **Viewer:** Tauri app → `http://127.0.0.1:7878/api` + `/ws` for live events.

Use a Cargo workspace and a pnpm workspace in one repo:

```
atoma/
  Cargo.toml                # workspace
  crates/
    core/                   # domain types, errors, IDs
    store/                  # SQLite schema, migrations, FTS, vectors
    brain/                  # memory, entities, links, timeline, boot briefing
    mcp/                    # rmcp tool + resource handlers
    api/                    # REST + WebSocket for the viewer
    perms/                  # agent identities, scopes, approvals, audit log
    envs/                   # container + venv environments
    plugins/                # wasmtime host, WIT interface, hot reload
    watcher/                # filesystem + event watcher, inbox queue
    daemon/                 # atomad binary, config, wiring
    shim/                   # atoma-mcp stdio bridge
  wit/atoma-plugin.wit
  apps/viewer/              # Tauri 2 + SvelteKit
  plugins/examples/         # sample plugins in Rust, Python, JS
  docs/                     # ARCHITECTURE.md, TOOLS.md, DECISIONS.md
  tests/                    # integration + MCP conformance
```

On disk, the brain lives at `~/.atoma/` with `brain.db`, `notes/` (one Markdown file per memory or entity, mirrored from SQLite), `workspaces/<project>/`, `plugins/`, `envs/`, `snapshots/`, and `audit.log`.

## Brain data model

The brain has three memory layers plus a graph. Every row carries provenance: `created_by` (agent id), `session_id`, `created_at`, `updated_at`, and a `version` integer.

1. **Core** (always loaded, under 1,500 tokens): user profile, standing preferences, current focus, pinned facts. Assembled into the boot briefing.
2. **Long-term**: memories (facts, decisions, lessons, how-tos), each with kind, tags, importance 1–5, an optional entity link, an embedding, and FTS text. Retrieved by hybrid search.
3. **Timeline**: an append-only log of events (session started, tool called, file changed, decision made). Summarized per day into digest memories automatically.
4. **Graph**: entities (project, person, topic, file, tool, environment) and typed links between them (`relates_to`, `depends_on`, `part_of`, `decided_in`, `authored_by`).

Core tables: `agents`, `sessions`, `entities`, `links`, `memories`, `memory_versions`, `events`, `tasks`, `locks`, `files_index`, `environments`, `plugins`, `permissions`, `approvals`, `inbox`. Use FTS5 on `memories.text` and `entities.summary`, and a `vec0` table for embeddings.

**Hybrid search:** combine BM25 and vector similarity with reciprocal rank fusion, then boost by importance and recency. Return id, title, a 200-character snippet, score, and entity. Full text only through `brain.get`.

**Markdown mirror:** each entity and memory is also written to `notes/` as Markdown with YAML frontmatter and `[[wikilinks]]`, so the folder opens cleanly in Obsidian. Edits made to those files are detected by the watcher and synced back, with the human treated as the author.

**Versioning:** every update writes the previous row to `memory_versions`. Daily snapshots of `brain.db` go to `snapshots/` and are kept for 30 days. Deletes are soft for 30 days.

## MCP surface: tools, resources, boot sequence

A connecting model is oriented by the server's `instructions` field plus one `session.start` call; everything else is on demand.

**Boot sequence**

1. The MCP `initialize` response carries short `instructions`: what Atoma is, and to call `session.start` first and `session.end` before finishing.
2. `session.start({agent_name, model, purpose?})` registers or recognizes the agent and returns the briefing: core memory, active projects with one-line status, the last 10 timeline events, open tasks assigned to this agent, inbox items from the watcher, and the agent's granted scopes. Hard cap: 1,500 tokens.
3. `session.end({summary, learned[], decided[], next[]})` writes these as memories and events. If a session disconnects without it, the daemon auto-writes a digest from the timeline.

**Core tools** (names use `domain.verb`; every list call takes `limit` and `cursor`):

| Tool | Does |
| --- | --- |
| `session.start` / `session.end` | Briefing in, write-back out |
| `brain.search` | Hybrid search across memories and entities, with filters |
| `brain.get` | Full item by id, with links and version history on request |
| `brain.remember` | Create or update a memory; dedupes against near matches and returns the merge |
| `brain.link` | Create or update entities and links |
| `brain.forget` | Soft delete with reason |
| `timeline.query` | Events by time, agent, entity, or type |
| `files.read` / `files.write` / `files.list` / `files.search` | Workspace files, scoped per project |
| `env.create` / `env.exec` / `env.list` | Named sandboxed environments and command execution |
| `tasks.list` / `tasks.update` / `tasks.claim` | Shared task board with locks for multi-agent work |
| `plugins.create` / `plugins.list` | Write and register new tools (see next section) |
| `suite.help` | Detailed docs and examples for any tool, so descriptions stay short |

**Resources:** `atoma://briefing`, `atoma://profile`, `atoma://project/{id}`, `atoma://entity/{id}`. **Prompts:** `resume-project`, `daily-review`, `handoff`.

Plugin tools appear in the tool list as `plugin.<name>` and trigger a `tools/list_changed` notification when added.

## Plugins, environments, connectors

AIs extend the suite themselves, but every extension runs sandboxed and is approved by the human once.

**Plugins (AI-written tools)**

- Define the interface in `wit/atoma-plugin.wit`: a plugin exports `describe() -> tool-spec` and `call(input-json) -> result-json`. It may import only host functions it declared: `brain-search`, `brain-remember`, `files-read`, `files-write` (scoped to its own folder), `http-fetch` (allowlisted domains), and `log`.
- `plugins.create({name, language, source, manifest})` builds the plugin inside a build environment (Rust via `cargo component`, Python via `componentize-py`, JS via `jco`), validates it, and stores it as `pending`. The viewer shows the source and requested capabilities; once the human approves, it hot-loads with no restart.
- Limits per call: 256 MB memory, 10 s CPU (fuel-metered), no ambient filesystem or network.
- Ship three example plugins: `word-count` (Rust), `summarize-folder` (Python), `rss-digest` (JS).

**Environments**

- `env.create({name, image | python_version, packages[]})` creates a named, reusable environment. Containers run with no network by default, the project workspace mounted at `/work`, and CPU and RAM limits from config.
- `env.exec` streams stdout and stderr, truncates to 4 KB in the response, and saves full logs as files the agent can read.
- With no container runtime available, fall back to `uv` venvs and say so in the briefing.

**Watcher and inbox**

- Watch configured folders (default: the workspaces) for changes, finished builds, and new downloads. Batch events into `inbox` items so the next connecting agent sees them in its briefing.

**Connectors (phase 5)**

- Optional scoped bridges to the host: calendar (ICS), browser bookmarks and history (read-only), clipboard, terminal (approval required per command), and git repositories. Each is a separate scope the human grants per agent.

## Public API and SDKs

Everything available over MCP is also available over a versioned HTTP API, so developers can integrate Atoma into their own apps, scripts, and pipelines.

- **One core, two front doors.** MCP tool handlers and API routes are thin adapters over the same service layer. Permissions, provenance, rate limits, and audit logging live in that layer, never in an adapter, so behavior is identical either way.
- **REST at `/v1`.** Resource-style routes mirror the tools: `/v1/brain/search`, `/v1/memories/{id}`, `/v1/entities`, `/v1/links`, `/v1/timeline`, `/v1/files/{project}/{path}`, `/v1/envs/{name}/exec`, `/v1/tasks`, `/v1/plugins`, `/v1/sessions`. JSON in and out, cursor pagination, and errors as RFC 9457 problem details with a `fix` hint.
- **OpenAPI 3.1** generated from the Rust types with `utoipa`, served at `/v1/openapi.json`, with an interactive docs page at `/docs`. CI fails if the spec changes without a version note.
- **Events.** Server-Sent Events at `/v1/events` and the existing WebSocket stream emit `memory.created`, `memory.updated`, `task.changed`, `approval.requested`, `session.started`, `session.ended`, and `plugin.loaded`, filterable by type and project.
- **Webhooks.** Registered per API key, signed with HMAC-SHA256, retried with backoff, and listed with delivery history in the viewer.
- **Long-running work.** `env.exec` and plugin builds return a job id; poll `/v1/jobs/{id}` or subscribe to its events.
- **SDKs.** Generate typed clients from the OpenAPI spec for TypeScript (`@atoma/sdk`) and Python (`atoma`), plus a thin hand-written convenience layer (`suite.remember(...)`, `suite.search(...)`). Ship an `atoma` CLI built on the same Rust client for shell scripts.
- **API keys.** Created in the viewer, each with a name, scopes from the same scope system as agents, an optional expiry, and a rate limit. Keys appear in the audit log and live activity like any agent.
- **Remote mode (opt-in).** Default bind stays `127.0.0.1`. Remote mode requires TLS (auto-generated or user-supplied certificate), an explicit bind address, and API keys; it is off until the human enables it in Settings.
- **Stability.** Semantic versioning for the API and SDKs. Breaking changes go to `/v2`, and `/v1` stays supported for at least two minor releases after. A `CHANGELOG.md` tracks every API change.
- **Examples.** Include runnable examples in `examples/`: a TypeScript script that logs a meeting note, a Python notebook that searches the brain, a GitHub Action that records release notes as memories, and a webhook listener that reacts to new tasks.

## Human viewer app

The viewer lets the human open any part of the brain and see what's inside in two clicks. It stays live over WebSocket while agents work.

| View | What the human sees and can do |
| --- | --- |
| The Border | The brain as a 3D terrain: each agent a peak as tall as its memories, its memories as points on its slopes, projects on the ridges between the agents that worked on them, borders where their ground meets; click to open an agent, project or memory. A 2D mode is the WebGL graph of entities and links, colored by type, sized by importance, filtered by agent, type, or date |
| Drawers | Each project, person, topic, or agent opens as a panel with summary, memories, files, decisions, linked items, and version history |
| Timeline | Scrollable feed of events, grouped by session and tagged by model; jump to any moment |
| Live activity | Connected agents, what each is doing now, and a stop button per agent |
| Approvals | Queue of pending plugins, scope requests, and risky actions with approve or deny, showing source and diff |
| Search | Command palette (Ctrl/Cmd+K) over everything, plus an optional "ask" mode that routes the question to a connected agent |
| Settings | Agents and their scopes, API keys, watched folders, resource limits, snapshots and restore |

Editing rules: the human can edit, pin, re-tag, link, or delete anything. Human edits are recorded with author `human` and win over agent edits made in the same minute. Every item has a history tab with diff and one-click restore.

Design: one dark "instrument panel" look (charcoal ground, tiles split by hairlines, square corners, mono labels, one green accent, red only for failures), keyboard-first, and fast. Opening a drawer should take under 100 ms. Agent colors stay consistent across every view.

## Security and permissions

One brain with system reach is one big target, so a misbehaving or prompt-injected model must not be able to poison memory silently or act outside its scopes.

- **Local only by default.** Bind to `127.0.0.1`. HTTP clients need a per-agent bearer token created in the viewer; stdio shim clients get a token on first pairing.
- **Scopes per agent:** `brain:read`, `brain:write`, `files:<project>`, `env:exec`, `env:network`, `plugins:create`, `connector:<name>`. New agents start with `brain:read` and `brain:write` only.
- **Approvals** for anything destructive or external: deleting more than 5 items, network-enabled environments, new plugins, terminal commands, and scope escalations. Unanswered approvals time out as denied.
- **Untrusted content is data.** Text from files, web fetches, and plugin output is stored with a `source:untrusted` flag and wrapped in delimiters when returned, so models don't treat it as instructions. Never put it into the boot briefing's core layer.
- **Memory poisoning guard.** Rate-limit writes per session, flag memories that contradict pinned core facts for human review, and keep full version history so anything can be rolled back.
- **Secrets** are kept in the OS keychain, never in the brain, and are injected into environments only as named env vars an approved plugin or env requested.
- **Audit log:** every tool call and API request is recorded with agent or key, arguments (secrets redacted), result size, and duration. It's append-only and visible in the viewer.

## Build phases, testing, definition of done

Build in five phases. Stop after each one, run its checks, summarize what changed, and wait for the human's go-ahead.

1. **Phase 1 — Brain core:** store, migrations, memories, entities, links, hybrid search, timeline, `session.start/end`, brain tools, stdio shim. Done when Claude Desktop connects, gets a briefing, and remembers something that a second client then finds.
2. **Phase 2 — Files, tasks, multi-agent, API:** HTTP transport, the public `/v1` API with OpenAPI spec, events, and API keys, tokens, scopes, workspaces, task board with locks, watcher and inbox, Markdown mirror. Done when two agents work on one project without clobbering each other, and a curl script can do everything an MCP client can.
3. **Phase 3 — Viewer:** Tauri app with brain map, drawers, timeline, search, live activity, approvals, editing and restore.
4. **Phase 4 — Environments and plugins:** containers, venv fallback, wasmtime host, `plugins.create` with approval and hot reload, the three example plugins, webhooks, and the TypeScript and Python SDKs plus CLI.
5. **Phase 5 — Connectors and polish:** connectors, remote mode, snapshots and restore UI, installers for Windows, macOS, and Linux, and autostart of the daemon.

**Testing**

- Unit tests per crate; integration tests that drive the daemon through a real MCP client and through the REST API.
- An MCP conformance check: every tool's schema validates, its description fits in 400 characters, and its typical response stays under 2 KB.
- A benchmark (`cargo bench`) at 100k memories that enforces the targets in Mission and principles.
- A security test suite: scope bypass attempts, path traversal in `files.*`, sandbox escapes in plugins, and injected instructions in stored content.

**Definition of done**

- `cargo test`, `pnpm test`, and benchmarks pass in CI on all three operating systems.
- `docs/TOOLS.md` is generated from tool schemas; `docs/ARCHITECTURE.md` and `docs/DECISIONS.md` are current.
- A fresh install goes from download to a connected agent with a briefing in under 5 minutes, following the README alone.
- Finally, connect yourself as an agent, use the suite for a real task, and write a `docs/AGENT_FEEDBACK.md` listing what felt clumsy. Fix the top three items.
