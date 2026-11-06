# Atoma architecture

Status: all five phases. Phase 1 (brain core), the viewer API and live events, the desktop app
and the Windows installer (`docs/DESKTOP.md`); Phase 2 (`docs/PHASE2.md`: workspaces and
`files_*`, the task board, agent tokens, API keys, scopes and approvals, the public REST API
`/v1`, the watcher and inbox, the Markdown mirror); Phase 3 (`docs/PHASE3.md`, the app's views);
Phase 4 (`docs/PHASE4.md`: environments, plugins, webhooks, SDKs, CLI); Phase 5
(`docs/PHASE5.md`: connectors, remote mode, macOS and Linux installers and autostart). Where
this file and the code disagree, the code wins and this file is the bug.

## Shape

```
MCP clients ──stdio──► atoma-mcp (shim) ──HTTP──┐
MCP clients ──Streamable HTTP (bearer token)─────────┤
                                                     ▼
                     atomad  127.0.0.1:7878
                     ├─ /mcp     rmcp Streamable HTTP, one handler per MCP session
                     ├─ /health  version, embedder state, counts, pid (no auth, no content)
                     ├─ /shutdown  POST, same guard as /mcp (atomad stop)
                     ├─ /api     viewer API for the desktop app, same guard; /api/events SSE
                     ├─ /v1     public REST API, same guard; /v1/events SSE (crates/api)
                     └─ /v1/openapi.json, /docs  OpenAPI 3.1, offline docs (no auth, no content)
Other computers ──TLS──► atomad [remote] bind (off by default)
                     ├─ /mcp, /v1   agent tokens and API keys only (never daemon.token)
                     └─ /health (service, version), /v1/openapi.json, /docs
                              │  thin adapter: tool name + JSON args
                              ▼
                     Brain::call(ctx, tool, args)   ← the one choke point
                     scope check · rate limit · provenance · audit · timeline
                              │
                     atoma-store (SQLite WAL, FTS5, sqlite-vec)
```

One daemon owns `brain.db`. Adapters (MCP, REST) never touch SQL and never
implement policy: they turn a request into `Brain::call(&mut ctx, tool_name, json_args)` and
render the `Reply`. Humans may still open `brain.db` with SQLite tools while the daemon runs
(WAL); the tests do this to revoke scopes and pin memories.

## Crates

| Crate (package) | Role |
| --- | --- |
| `crates/core` (`atoma-core`) | `ItemId`, kinds (`MemoryKind`, `EntityKind`, `LinkRel`, `Source`), `Error` with `fix`, timestamps, paths, untrusted delimiters |
| `crates/store` (`atoma-store`) | Connections (one writer + reader pool), migrations, FTS5 triggers, `ensure_vectors`, `vec_chunks` (bulk read of vec0's chunk tables), `snapshot` |
| `crates/brain` (`atoma-brain`) | All domain logic and SQL: sessions + briefing, search, remember, link, forget, get, timeline, workspaces and `files_*` (`files.rs`), the task board and leases (`tasks.rs`), embedder, in-RAM vector index, maintenance, audit, tool docs + request schemas, the human's lists and edits (`human.rs`), live events (`live.rs`), what the watcher and the mirror read and write (`notes.rs`: note data, `mirror_state`, inbox items, workspace files changed outside, the human's forget/restore from a note) |
| `crates/perms` (`atoma-perms`) | Credentials (agent tokens, API keys: create, list, revoke, resolve to a `Principal`), scope names, per-credential `RateLimiter`, approvals (file with dedupe, expire, list, decide). SQL over the store; the brain wraps it (`access.rs`) for events and audit |
| `crates/api` (`atoma-api`) | The public REST API `/v1`: one route table over `Brain::call`, sessions by header (implicit per credential), problem details whose fix is a REST request, SSE, the OpenAPI 3.1 document (utoipa) and the `/docs` page |
| `crates/watcher` (`atoma-watcher`) | One thread: `notify` watches (one per root) on `workspaces/`, `notes/` and `[watcher] folders`, batched per folder, turned into inbox items and `file.changed` events; the Markdown mirror (`mirror.rs`) written from the brain's live events and read back; a strict frontmatter reader (`frontmatter.rs`) |
| `crates/mcp` (`atoma-mcp-server`) | rmcp `ServerHandler`: tools/resources/prompts built from `atoma-brain` docs + schemas, per-connection `Ctx` bound to the request's principal |
| `crates/daemon` (`atoma-daemon`, bin `atomad`) | Config, token, home lock, axum router, auth guard and the owner's credential/approval routes (`auth.rs`), startup and shutdown, viewer API (`api.rs`); `stop`, `export`/`import`/`restore` (`transfer.rs`), `sync` (`sync.rs`, git CLI) |
| `crates/shim` (`atoma-shim`, bin `atoma-mcp`) | Raw stdio ⇄ `/mcp` JSON-RPC proxy (no MCP library); starts the daemon if nothing answers |
| `crates/envs` (`atoma-envs`) | Environments and jobs: runtime detection (Docker/Podman over `bollard`, else `uv` or `python -m venv`), building envs (images, venvs), running a job with streamed output, time limits and the daemon's stop, the OS keychain (`keyring`), the 4 KB head/tail capture and the secret redactor. Its own small tokio runtime; no brain dependency (the brain's `env.rs` keeps rows, logs, replies) |
| `crates/webhooks` (`atoma-webhooks`) | The webhook dispatcher the daemon starts: queues live events for matching hooks (the queue and the hooks are SQL in `brain/webhooks.rs`), POSTs what is due with an HMAC-SHA256 signature, retries on the schedule |
| `crates/plugins` (`atoma-plugins`) | Builds AI-written tools into WebAssembly components (containers or local toolchains), checks them, holds them pending, loads approved ones with no restart, and runs each call in a `wasmtime` sandbox (256 MB, ~10 s CPU, inert WASI, only declared host imports). The brain's `plugins.rs` keeps `plugins_create`/`plugins_list` and the `PluginHost` trait; this crate is the host it registers |
| `crates/cli` (`atoma-cli`, bin `atoma`) | The command line on `/v1` (and the owner's `/api/credentials`, `/api/approvals`) |
| `crates/connectors` (`atoma-connectors`) | What the `connector` tool reaches on this computer: ICS calendars with RRULE expansion (`calendar.rs`), Chromium-family and Firefox bookmarks and history read from copies (`browser.rs`), the clipboard (`clipboard.rs`, `arboard`), one shell command with a time limit (`terminal.rs`), read-only git (`git.rs`). No agents, scopes or SQL: the brain's `connector.rs` checks scopes, files the terminal's approvals and wraps what comes back |
| `sdks/typescript`, `sdks/python` | `@atoma/sdk` and `atoma`: a typed layer generated from `docs/openapi.json` (`scripts/gen-sdks.mjs`) under a thin hand-written client; `examples/` uses them |
| `tests` (`atoma-tests`) | End-to-end (real daemon, rmcp clients over HTTP and through the shim), conformance, security, `docs/TOOLS.md` generator, perf bench |
| `apps/desktop` (`atoma-desktop`, bin `Atoma`) | Tauri 2 + SvelteKit app; not a workspace member (own lockfile), uses `atoma-core` for paths. Its Rust side proxies `/api` with the token, bridges `/api/events`, runs the CLI hidden and connects Claude. `installer/Atoma.iss` packs it with the two binaries. Contract: `docs/DESKTOP.md` |


## On disk

`ATOMA_HOME` if set, else `%APPDATA%\Atoma` (Windows) or `~/.atoma`
(`atoma_core::paths`).

| Path | What |
| --- | --- |
| `config.toml` | Human-editable settings, written with defaults and comments on first start |
| `brain.db` | SQLite (WAL). Schema in `crates/store/src/schema.sql` |
| `audit.log` | Append-only JSON lines: every tool call |
| `daemon.token` | 64 hex chars (32 random bytes), created on first start, reused after; mode 0600 on Unix |
| `daemon.addr` | `ip:port` the running daemon bound (written after bind, removed on clean exit) |
| `daemon.lock` | Exclusive OS file lock (`File::try_lock`) held by the daemon until its process exits; `import`, `restore` and an importing `sync` take it too. The shim and the app trust `daemon.addr` only while the lock is held, and delete a stale one under it |
| `snapshots/brain-YYYY-MM-DD.db` | Daily `VACUUM INTO` copies, kept `snapshot_keep_days` (30) |
| `snapshots/brain-YYYY-MM-DD-manual-HHMMSS.db` | Taken from the app (`POST /api/snapshot`), pruned like the daily ones |
| `snapshots/pre-import-<UTC time>.db` | The brain an import replaced; pruned like the daily ones (by the date in its name) |
| `sync/` | Clone of the data repo used by `atomad sync` (only exports; safe to delete) |
| `sync-state.json` | `{repo, content_hash, last_event, files_hash, synced_at}` of the last successful sync (`last_event`: the brain's highest `events.id` then; `files_hash`: the workspace listing's hash then); outside `brain.db`, so a sync that pushes never writes the database of a running daemon. `import` and `restore` delete it |
| `models/` | Embedding model cache (downloaded once from Hugging Face on first use) |
| `workspaces/<project-slug>/` | Project workspaces for `files_*`, created on the first write |
| `notes/` | The Markdown mirror (an Obsidian vault): `<Entity name>.md`, `memories/<title> (m42).md`, `.trash/` for forgotten items, `.atoma-mirror.json` (which brain the notes show). Deleting it gets it written again |
| `logs/atomad.log` | Daemon output when the shim started it |
| `envs/<name>/` | Venvs of `env_create` when no Docker or Podman answers (containers are images in the engine: `atoma/<name>:<home id>`) |
| `workspaces/<project>/.atoma/logs/j5.log` | Full log of job `j5` (`files_read`-able; hidden from listings and the watcher) |
| `tls/cert.pem`, `tls/key.pem`, `tls/names.txt` | Remote mode's self-signed certificate, its key (0600 on Unix) and the names it was made for; made again when `[remote] hostnames` (or this computer's names) change. Not used when `[remote] cert`/`key` name the human's own files |

## Data model

See `crates/store/src/schema.sql` and the migrations after it (`migration2.sql`: `end_kind` may be
`human`, and a partial index makes the flagged count in every status cheap; `migration4.sql`:
`tasks.labels`, `inbox.dismissed_at`); they are the source of truth. Highlights:

- Ids are rowids shown with a prefix: `m42` memory, `e7` entity, `l3` link, `t9` timeline event,
  `s5` session, `k12` task, `a7` approval, `i30` inbox item, `j5` job (Phase 4). Agents are slugs (`claude-code`); `human` is reserved; daemon-written digests
  use `atoma`.
- Every memory/entity/link row has provenance (`created_by`, `session_id`, `created_at`,
  `updated_by`, `updated_at`, `version`) and soft-delete columns.
- Before any update, the old memory/entity row is copied as JSON into `memory_versions`
  (`item_id` = `m42`/`e7`).
- Core layer = memories with kind `profile`/`preference`/`focus` or `pinned = 1`, not deleted,
  not `source = 'untrusted'`, not flagged (`review IS NULL`).
- `events` is append-only (triggers reject UPDATE/DELETE).
- `memory_vec` / `entity_vec` are `vec0` tables keyed by rowid, created by
  `Store::ensure_vectors(model, dims)`; changing the model drops them and the brain re-embeds.

## Brain service API (`atoma-brain`)

```rust
#[derive(Clone, Serialize, Deserialize)] #[serde(default)]
pub struct Config {
    pub embedding_model: String,     // "bge-small-en-v1.5" (default) | "hash" (tests/offline) | "none"
    pub embed_idle_unload_secs: u64, // 600: drop the ONNX model (and the vector index) after this long unused
    pub writes_per_minute: u32,      // 60 per agent per rolling minute
    pub forgets_per_session: u32,    // 5 per agent per rolling hour (old name); beyond it a forget files a `delete` approval
    pub snapshot_keep_days: u32,     // 30
    pub soft_delete_days: u32,       // 30
    pub session_idle_minutes: u32,   // 120 (at least 1): open sessions idle longer are auto-closed with a digest
    pub envs: EnvsConfig,            // [envs]: runtime auto|container|venv, cpus 2, memory_mb 2048, timeout_secs 300, keyring_service
}

#[derive(Clone)] pub struct Brain(/* Arc<Inner> */);   // Send + Sync
impl Brain {
    pub fn open(home: &Path, cfg: Config) -> Result<Brain>;  // fast: store, migrations, audit file; never loads ONNX
    pub fn start_background(&self);                          // once: model load thread + maintenance thread (Weak refs)
    pub fn call(&self, ctx: &mut Ctx, tool: &str, args: Value) -> Result<Reply>; // "brain.search" == "brain_search"
    pub fn briefing(&self, ctx: &Ctx) -> Result<String>;     // ≤ 6,000 chars; also atoma://briefing
    pub fn resource(&self, ctx: &Ctx, uri: &str) -> Result<String>;
    pub fn prompt(&self, ctx: &Ctx, name: &str, args: Map<String, Value>) -> Result<String>;
    pub fn end_session_auto(&self, session_id: i64, why: &str) -> Result<()>; // idempotent
    pub fn close_orphan_sessions(&self) -> Result<usize>;    // daemon start and shutdown
    pub fn run_maintenance(&self) -> Result<()>;
    pub fn status(&self) -> Value;   // {"version","embedder","model","memories","entities","links","sessions_open","sessions_total","flagged"}
    pub fn config(&self) -> &Config;
    pub fn subscribe(&self) -> broadcast::Receiver<LiveEvent>;  // live events, capacity 1024
    // The viewer API (one method per /api route, JSON shaped for the app; see below):
    pub fn sessions(&self, q: SessionList) -> Result<Value>;     pub fn memories(&self, q: MemoryList) -> Result<Value>;
    pub fn memory(&self, id: &str) -> Result<Value>;             pub fn entities(&self, q: EntityList) -> Result<Value>;
    pub fn entity(&self, id: &str) -> Result<Value>;             pub fn timeline(&self, q: TimelineList) -> Result<Value>;
    pub fn snapshots(&self) -> Result<Value>;                    pub fn snapshot_now(&self) -> Result<Value>;
    pub fn human_create_memory(&self, m: NewMemory) -> Result<Value>;
    pub fn human_patch_memory(&self, id: &str, p: MemoryPatch) -> Result<Value>;
    pub fn human_revert_memory(&self, id: &str, version: i64) -> Result<Value>;
    pub fn human_forget_memory(&self, id: &str, reason: Option<&str>) -> Result<Value>;
    pub fn human_restore_memory(&self, id: &str) -> Result<Value>;
    pub fn human_patch_entity(&self, id: &str, p: EntityPatch) -> Result<Value>;
    pub fn human_end_session(&self, id: &str) -> Result<Value>;
    // Phase 2, for the daemon's guard and /api (access.rs) and the watcher (notes.rs):
    pub fn authenticate(&self, secret: &str) -> Result<Option<Principal>>;
    pub fn credentials / human_create_credential / human_revoke_credential / approvals / human_decide_approval(..);
    pub fn workspace_changed(..); pub fn inbox_add(..); // + the mirror's note reads and writes, human_forget/human_restore
    // Phase 3, the app's views (graph.rs, tasks.rs, files.rs, access.rs, human.rs):
    pub fn graph(&self, q: GraphQuery) -> Result<Value>;  pub fn graph_json(&self, q: GraphQuery) -> Result<String>;
    pub fn tasks / task / human_create_task / human_patch_task / human_release_task(..);
    pub fn human_ask(&self, a: Ask) -> Result<Value>;     pub fn ask_state(&self, id: &str) -> Result<Value>;
    pub fn workspaces / workspace_tree / workspace_file / human_restore_file(..);
    pub fn agents / agent / human_set_scopes(..);         pub fn human_revert_entity(&self, id: &str, version: i64) -> Result<Value>;
    pub fn inbox(&self, q: InboxList) -> Result<Value>;   pub fn human_dismiss_inbox(&self, id: &str) -> Result<Value>;
}

pub struct Ctx { … }   // one per MCP connection or /v1 session: Ctx::new(Some("client/version")); bind(agent), allow_large_writes(); session_id(), agent_id(), scopes(), project_id()
pub enum Reply { Text(String), Json(Value) }   // render(): Markdown as is, JSON compact
pub const INSTRUCTIONS: &str;                  // ≤ 600 chars, for MCP initialize
pub fn tools() -> Vec<ToolDoc>;   // name, title, description (≤ 400 chars, ends "Example: <call>"), example, help, input_schema, read_only, destructive
pub fn prompts() -> Vec<PromptDoc>;  pub fn resources() / resource_templates() -> Vec<ResourceDoc>;
pub fn hash_embed(text) / memory_embed_text(..) / entity_embed_text(..);  // for bulk loaders (bench)
```

`Brain::call` does, in order: look up the tool and deserialize args (`deny_unknown_fields`;
teaching error with the tool's example on mismatch) → require a session (all tools except
`session_start` and `suite_help`) → scope check (`docs::scope`: `brain:read` / `brain:write`,
or `files:<project>` for the workspace a `files_*` call names; `session_note` and a
`session_end` with only a summary need none, so any key closes what it opens) → rate limit for writes → run → record a `tool.called` event (not for `session_start`/`session_end`/
`session_note`, which have events of their own) and an `audit.log` line (agent, session, tool,
redacted args, ok/error code, bytes, ms) → send a live `call` event → maybe append a one-time
nudge, and a `human_asks` hint naming a question the human asked this agent that its session
was not told about yet (one indexed read per call).

Blocking: SQLite and ONNX are synchronous; async adapters call `Brain::call` inside
`tokio::task::spawn_blocking`.

## MCP surface

Wire names use underscores (`brain_search`), see DECISIONS.md. The spec's `domain.verb` names
map 1:1 (`brain.search` → `brain_search`) and are accepted by `Brain::call`. Full reference:
`docs/TOOLS.md`, generated from `tools()` by `tests/tests/tools_md.rs`.

| Tool | Args | Returns |
| --- | --- | --- |
| `session_start` | `agent_name`, `model`, `purpose?`, `project?` (id or name; created as a project if new) | Markdown briefing, ≤ 6,000 chars |
| `session_end` | `summary`, `learned?[]`, `decided?[]`, `next?[]` (items: string or `{text,title?,kind?,tags?,importance?,entity?}`), `done?[]` (task ids) | ids saved, `tasks` (the next steps' task ids), `done?` |
| `brain_search` | `query`, `kinds?`, `tags?`, `entity?`, `agent?`, `since?`, `include_entities?`=true, `limit?`=5 (≤25), `cursor?` | `{results:[{id,kind,title,snippet,score,entity?}],mode,next_cursor?}` |
| `brain_get` | `id`, `links?`, `history?`, `version?` | Full item (memory, entity, link, event, session, task, approval, inbox item) |
| `brain_remember` | `text` (optional with `id`: kept), `title?`, `kind?`=fact, `tags?` (lowercased, leading `#` dropped), `importance?`=3, `entity?`, `untrusted?`, `id?` (update), `dedupe?`=true | `{id,action:created\|updated\|merged\|proposed,note?,similar?}` |
| `brain_link` | `entities?[{id?,name,kind?,summary?,status?,importance?}]`, `links?[{from,to,rel,note?}]` (from/to: id or entity name) | ids + actions |
| `brain_forget` | `ids[]`, `reason`, `restore?` | per-id result, `budget_left` |
| `timeline_query` | `since?`, `until?`, `agent?`, `entity?`, `session?`, `types?[]`, `limit?`=10, `cursor?` | `{events:[{id,ts,type,agent,summary,item?}],next_cursor?}`; `item` only when the summary does not already name it |
| `files_read` | `path`, `project?`, `offset?`, `limit?`=8000 (≤ 64000), `version?` (one of the 10 kept) | `{path,etag,size,text\|base64,next_offset?}` (with `version`: `version,replaced_by,replaced_at`); text wrapped as untrusted |
| `files_write` | `path`, `text`\|`base64` (≤ 1 MB), `project?`, `mode?`=create (overwrite with `if_match`)\|overwrite\|append, `if_match?` | `{path,etag,size,version}` |
| `files_list` | `project?`, `dir?`, `glob?`, `limit?`=50, `cursor?` | `{entries:[{path,kind,size?,modified}],next_cursor?}` |
| `files_search` | `query`, `project?`, `glob?`, `limit?`=10 | `{hits:[{path,line?,offset?,snippet?}],note?}`; snippets wrapped as untrusted |
| `tasks_list` | `project?` (`"*"` all), `status?[]`, `assignee?`, `mine?`, `limit?`=10, `cursor?` | `{tasks:[{id,title,status,priority,assignee?,claimed_by?,project?,waits_for?}],next_cursor?}` |
| `tasks_update` | `id?` (omit to create), `title?`, `body?`, `status?`, `priority?`, `assignee?`, `project?`, `depends_on?`, `if_version?` | `{id,action:created\|updated\|flagged,version}` |
| `tasks_claim` | `id`, `minutes?`=30 (≤ 240), `release?`, `takeover?` (own claim, earlier session) | `{id,claimed_by,expires_at,waits_for?}` or `{id,released}` |
| `session_note` | `text` (1-500 chars) | `{"ok":true}`; a `note` event the human sees live (counts toward the write limit) |
| `env_create` | `name`, `python_version?` \| `image?`, `packages?[]`, `network?`, `secrets?[]`, `wait_secs?`=20 | `{name,state,runtime,image?,python?,packages,network,size?,job}`; `creating` with output and a poll note after `wait_secs` (Phase 4, below) |
| `env_exec` | `name`, `cmd` (string or argv), `cwd?`, `stdin?`, `timeout_secs?`, `project?`, `wait_secs?`=20; or `job` to poll | `{job,env,state,exit_code?,output (≤ 4 KB, untrusted),bytes,log,ms?,note?}` |
| `env_list` | none | `{runtime,sandboxed,envs:[{name,state,runtime,…,last_used?,running?}]}` |
| `suite_help` | `tool?` | Markdown: overview (title per tool), or one tool's full docs and examples |

Resources: `atoma://briefing`, `atoma://profile`, templates `atoma://project/{id}`
and `atoma://entity/{id}` (id or percent-encoded name), all `text/markdown`. Prompts:
`resume-project(project)`, `daily-review`, `handoff`.

Responses are compact JSON (no pretty-printing) except briefing/help (Markdown). Typical
responses stay under 2 KB (checked by `tests/tests/conformance.rs` on a seeded brain and by
`tests/tests/phase2.rs` for every reply of its two agents); lists paginate with an opaque
`cursor`.

Tool errors are tool results with `isError: true` and text `"<what went wrong>\nfix: <exact
call>"`, never JSON-RPC errors. Resources and prompts have no `isError`, so their failures are
JSON-RPC errors (`-32002` not found, `-32602` bad argument, `-32600` no session, forbidden, rate
limited or conflict, `-32603` internal) whose message carries the same `fix:` line.

Protocol versions: 2024-11-05 through 2025-11-25 (`LATEST_WITH_INITIALIZE`). The stateless
2026-07-28 mode has no per-connection state to hang a brain session on, so it is not offered
(a client that wants sessions per request has `/v1` and its `Atoma-Session` header).

When an MCP session ends (client DELETE, idle expiry after `session_idle_minutes`, transport
EOF), the handler's `Drop` calls `end_session_auto(id, "client disconnected")`.

## Search

1. Query terms: letters/digits, 2+ chars, max 16; common English stopwords are dropped unless
   nothing else is left. A query with no terms (`*`, punctuation) is an `InvalidInput` error.
   Each term is quoted and OR-ed, so user text never reaches FTS5 syntax.
2. Keyword arm: FTS5 over `memories_fts(title,text,tags)` and `entities_fts(name,summary)`,
   top 100 by `bm25` (title ×5, tags ×2), ranked in FTS alone. In brains of 20k+ memories, a
   term matching 10k+ rows and at least half of all memories is left out of the memory arm
   (unless no term is left): bm25 gives it an IDF of ~0, but ranking its matches cost 45–110 ms. Filters (kinds, tags, entity,
   agent, since, live rows) are applied in one batched id lookup; with filters the arm
   over-fetches 1,000 and falls back to an FTS ⋈ table join only when a selective filter keeps
   fewer than 100 of many matches. Without `kinds`, that lookup also drops digests: they
   repeat their sessions' titles and would shadow the memories themselves; `kinds` with
   `digest` searches them.
3. Vector arm: embed the query; KNN (k = 100) over an in-RAM int8 copy of `memory_vec` /
   `entity_vec` (`vindex.rs`), then the same filter lookup. Hits with cosine ≤ 0 are dropped.
4. Fuse with weighted reciprocal rank fusion, `rrf = Σ w/(61 + rank)`. A keyword hit's `w` is the share of
   query terms its text contains (prefix match standing in for porter stems, at least one term); a
   vector hit's `w` is `(sim − worst)/(best − worst)` over all vector candidates of both arms.
   Rows scoring 0 are dropped. Plain RRF let one incidental shared word ("use") outrank the
   memory that semantically answered the question.
5. Boost: `score = rrf × (0.75 + 0.1·importance) × (1 + 0.25·0.5^(age_days/30)) × (pinned ? 1.2 : 1)`.
6. Page (offset cursor `o5`), build a ≤ 200-char snippet around the first query term; a memory's
   title is omitted when the snippet starts with it (auto titles). Untrusted title and snippet are wrapped in `<<untrusted-data …>>` delimiters.

`mode` is `hybrid`, or `keyword` when no embedder is ready (loading, disabled, failed).

The vector index: vec0's own KNN is a scalar brute-force scan (108 ms at 100k). The brain keeps
one int8 code plus a scale per vector in RAM (~40 MB per 100k × 384 dims) and scans it in
~5 ms. vec0 stays the durable store. The index is built from vec0's shadow tables
(`atoma_store::vec_chunks`, sqlite-vec 0.1 layout; row-by-row fallback), kept current by
the brain's own writes, rebuilt when vec0
holds rowids the brain did not write (bulk loads), and dropped with the model on idle unload.
The first search after a build costs ~0.4–0.6 s at 100k. Dedupe and contradiction checks use
the same index.

## Embeddings

`fastembed` with `BGESmallENV15Q` (bge-small-en-v1.5, quantized, 384 dims) cached under
`models/`. Loaded on a background thread by `start_background` (cold start never waits for it;
the vector index is built after the load and before the model counts as ready, so an idle
unload, which drops both, is never followed by a stray rebuild). After an idle unload, the next embed loads it
synchronously. ONNX Runtime allows one environment per process and cannot create another after
the first is dropped, so the brain keeps one environment for the process lifetime and only the
model session is unloaded. A failed load is retried every 10 minutes; meanwhile search runs in keyword mode.
Writes made while it is not ready are embedded later by the backfill job. `hash` is a
deterministic feature-hashing embedder (384 dims) for tests and offline use; `none` disables
vectors.

## Remember: dedupe, review, rate limits

- Dedupe: nearest live memory of the same kind, the same entity (default: the session's
  project) and the same trust class (untrusted vs agent/human) with cosine ≥ 0.97 (keyword
  mode: same title, case-insensitive, instead of the cosine) is merged: new title/text replace
  old, tags union, importance max; old row kept in `memory_versions`. `digest` never dedupes;
  `dedupe:false` opts out. Untrusted text can never overwrite a trusted memory. bge-small
  scores rewordings of one fact 0.96–0.99 but also different facts as high as 0.93 (staging vs
  production database). So between 0.90 and 0.97 nothing merges: the new memory is created and
  the reply lists up to 3 such memories as `similar: [{id, title, similarity}]` (untrusted
  titles wrapped), with a `note` giving the `brain_remember({"id":…})` + `brain_forget` calls
  that merge by hand. Not with `dedupe:false`. `session_end` saves the same way but reports
  only ids and actions.
- Poisoning guard: agents cannot pin (`pinned` is not an argument). An agent update (explicit
  `id` or merge) to a pinned or human-written memory is not applied; it is saved as a new
  memory with `review = "proposed change to m3"` (action `proposed`). A new memory within
  cosine ≥ 0.80 of a pinned/human core memory is saved with `review = "may contradict m3"`.
  Flagged memories stay out of the core layer until the human clears them.
- Writes per agent per rolling minute are capped (`writes_per_minute`, in memory; a new session
  resets nothing); the error says how long to wait.
- `untrusted: true` stores `source = 'untrusted'`: never in the core layer or profile, always
  returned wrapped. Timeline summaries and entity pages show `[untrusted]` instead of its
  title; the briefing's project section and prompts leave it out. An update by id without
  `untrusted` keeps the stored trust; only `untrusted: false` vouches for the text.

`brain_link`: an entity matched by name keeps its stored spelling (only an explicit `id`
renames it); `kind` is needed only to create, and a name lookup without `kind` searches all
kinds, projects winning ties.

## Sessions and the briefing

`session_start` registers the agent (default scopes `brain:read brain:write`, granted only on
first registration), opens a session, emits `session.started`, and returns the briefing (hard
cap 6,000 chars ≈ 1,500 tokens): header (session id, agent, scopes, search mode) · The human
asks you (the human's open questions to this agent, oldest first, with the `tasks_update` call
that answers them) · Core · Project (when given: status + top memories, leaving out those Core
already showed) · Active projects (one-line status) · Recent activity (last 10 events,
excluding `tool.called`, the caller's own session, and the creation of memories Core and the
Project section list) · Open tasks (max 8: open, in_progress or blocked tasks
assigned to this agent in any project, then unassigned ones in the session's project, or in
every project without one; by priority; `- k3 Title (P2 · other-project · for you · blocked ·
claimed by codex)`) · Inbox (inbox items newer than the agent's `inbox_seen`, newest 5, in one
untrusted block; the briefing then advances `inbox_seen`) · How to use (5 lines). Each section
has a budget and ends with `(+N more: <call>)` when cut. Times in the briefing, entity pages
and prompts are this computer's local time with the UTC offset (`10-23 13:00 +03`,
`atoma_core::local_short`); JSON keeps RFC 3339 UTC. The `resume-project` prompt shows every
open task of its project.

`session_end` saves `learned` (default kind `fact`) and `decided` (kind `decision`) through the
remember path, turns `next` into open tasks in the session's project (a step matching a task
still open there reuses it), ends the session's task leases, stores `summary` and `next` on the
session, emits `session.ended`, all in one transaction. Its UPDATE needs `ended_at IS NULL`; if the session was closed meanwhile, nothing
is saved and the call is refused.

A session that disconnects (MCP session dropped), idles past `session_idle_minutes`, or is
left open across a daemon restart is closed by the daemon: `end_kind = 'auto'`, and if it did
anything, a `digest` memory (the session's agent and id as provenance, plus a `digest.created`
event) built from its timeline events. The human can end one from the app (`end_kind =
'human'`, same digest). A `Ctx` re-checks its session on the throttled `last_seen_at` touch (at
most every 30 s), and at once after any close (a counter every close bumps), so the agent's
next call after a human end is refused with "the human ended session sN in the Atoma
app".

Nudge: once per session, after 10 tool calls with no writes, a reply gains a one-line reminder to
`brain_remember` and `session_end`.

## Workspaces and files (Phase 2)

`files.rs`. A call's workspace is `project` (an entity id, or any name: it need not be an entity)
or else the session's project, slugged (`atoma_core::slug`): folder
`<home>/workspaces/<slug>/`, scope `files:<slug>` for reads and writes alike.

- Paths: `\` and `/` both separate; empty and `.` parts drop out. Refused: control characters,
  absolute and UNC paths, `:` (drive letters, alternate data streams), `..`, Windows device names
  (`CON`, `PRN`, `AUX`, `NUL`, `COM0-9`, `LPT0-9`, `COM¹²³`, `CONIN$`, `CONOUT$`, `CLOCK$`, also
  with an extension), names ending in a dot or space, `<>"|?*`, more than 240 chars. Then
  `locate` canonicalizes every existing part (links, junctions) and requires the real path to
  start with the canonical root (Forbidden otherwise); the rest is appended as plain names. The
  root-relative path as the disk spells it is the index key.
- `files_write`: inside one `Brain::write`: locate, read the current file, check the mode
  (`create` fails if it exists; `overwrite` of an existing file needs `if_match` = its sha256;
  a stale or dangling `if_match` is a Conflict whose fix is the `files_read` call), store the old
  content in `file_versions` (version = previous max + 1; the newest 10 kept), then write
  `.<name>.atoma-tmp` and rename it over the file, index it, record `file.written` (summary
  `wrote <slug>/<path> (<size>, v<n>)`, data `{project,path,etag,size,version}`). Limits: 1 MB
  per call, 10 MB per file.
- Index: `files_index` row per file (size, mtime, sha256, is_text = UTF-8 without NUL); text up to
  1 MB also in `files_fts`, whose rowid is the `files_index` rowid. `files_search` first walks
  the workspace (no link is followed; ≤ 10,000 entries) and re-reads files whose size or mtime
  differ from the index, dropping vanished ones; then FTS5 (`bm25`, path weighted ×4) per file,
  the first line holding a query word as `line` + snippet (wrapped untrusted), then binary files
  whose path holds a query word.
- `files_read`: text pages by chars (`next_offset`), binary as base64 by bytes (≤ 48 KB); `etag`
  hashes the whole file on disk, so outside edits change it. `files_list`: one folder (or, with
  `glob`, every file below it), sorted by path, `o<n>` cursors; links are listed as `link` and
  never followed; temp files are hidden.

## Tasks and leases (Phase 2)

`tasks.rs`. Tasks (`k12`) carry provenance and `version`; every change copies the old row into
`memory_versions` (`item_id` `k12`), so `brain_get` history and versions work as for memories.
A claim is a row in `locks` (`resource` `task:k12`, holder agent and session, `expires_at`);
a lease is live while `expires_at > now` (expiry is read, never swept). `tasks_claim` inserts or
renews it (Conflict when another session's lease is live, naming it and its end); a new claim of
an `open` task sets `in_progress`. A live lease of another session makes `tasks_update` a
Conflict, except `status: blocked` with only a `body`, which appends `Blocked (<agent>,
<date>): <note>` (action `flagged`). `if_version` must equal the current version. Leases end on
release, on `done`/`cancelled`, and in the same transaction as `session_end` or an auto/human
close (`task.released`, "(session ended)"). Priority 1 is the most urgent; lists sort by
priority, then id.

Phase 3: tasks have `labels` (JSON array; the human sets them). The human's edits
(`/api/tasks`) go through the same `apply` as `tasks_update`, as `human`: they win over another
session's claim and replace a body rather than appending a blocker note; the human can end a
live claim (`release`). **Ask mode:** `POST /api/ask` creates a task assigned to the agent,
labelled `question`, priority 2. `Brain::call` adds `human_asks` (JSON key, or a last Markdown
line) naming the oldest open question of the caller's agent its `Ctx` was not told about; the
briefing lists the ones that fit (a cut one points at `brain_get` for its whole text, the rest
are named by id) and marks only those told. Questions stay out of "Open tasks". A question is
its assignee's: any other agent's `tasks_update`, blocker flag, `tasks_claim` or `session_end`
`done` on it is Forbidden, the assignee may only answer (body + `done`) or set `in_progress`, and
a done question is not reopened, so its title stays the human's words. An agent setting one done
records `question.answered`; `GET /api/ask/{id}` reads the answer (the body). See DECISIONS for
why not `sampling/createMessage`.

A human edit of a task stands for a minute (`util::human_wins`, shared with `brain_link`):
within 60 s of it (version > 1, `updated_by` human), an agent's `tasks_update` without
`if_version`, or `session_end` `done`, is a Conflict naming the time; the current `if_version`
or a blocker flag still goes through.

## Watcher, inbox and the Markdown mirror (Phase 2)

`crates/watcher`. `Watcher::start(brain, home, options)` spawns one thread that owns everything
below, so the mirror's writes and the human's edits to the same notes never race. Roots:
`workspaces/`, `notes/` and each `[watcher] folders` path, each with its own `notify` watcher (a
deleted folder's watch is dropped; on a shared one notify's own late unwatch-by-path would kill
the watch of a folder made again under that path), checked every 5 s (a missing `[watcher]`
folder is watched once it exists). Hidden folders (`.git`, `.obsidian`, `.trash`), temp files
(`.atoma-tmp`, `.crdownload`, `.part`, `~$…`) and workspace `node_modules` are ignored. A
root's changed paths are batched until it has been quiet for 5 s (at most 60 s), then:

- **Workspaces** → `Brain::workspace_changed(slug, paths)`: folders are walked, vanished paths drop
  everything indexed below them; a file whose size and mtime match `files_index` is Atoma's
  own write and is not even read; otherwise its sha256 decides. Changed text is re-indexed
  (`files_index`/`files_fts`), and one `file.changed` event (agent `human`, entity = the project
  whose name slugs to it, data `{project, files: [{path, change}] (≤ 50), total}`) plus one
  `files_changed` inbox item say `3 files changed in webapp: a.rs, b.md (new), c.txt (deleted)`.
- **Other folders** → a `download` item when the batch only brought new files (`new in Downloads:
  report.pdf`), else `files_changed`; removals are not news. Events from a folder that holds the
  home are ignored below the home.
- **Notes** → the mirror reads them back (below).

The human's approval decisions are inbox items too (`approval`: `approved a7: scope
files:webapp for codex`), so an agent whose session ended before the decision learns it. They
are the agents' news: `GET /api/inbox` leaves them out and the human cannot dismiss one (400).
The briefing shows inbox items newer than the agent's `inbox_seen` (max 5, one untrusted block)
and advances it; `brain_get` reads `i30`.

**Mirror.** Entities at `notes/<Name>.md` (`<Name> (<kind>).md` when an older live entity of
another kind has the name; ` (e7)` when a file of the human's or another item's note holds the
name), memories at `notes/memories/<title> (m42).md` (title ≤ 60 chars), forgotten items in
`notes/.trash/`. File names drop `<>:"/\|?*#^[]` and control characters, leading dots and
trailing dots and spaces, and suffix Windows device names with `_`. A note:

```
---
id: m42
kind: fact
tags:
  - rust
importance: 3
pinned: false
entity: webapp
source: agent
created_by: claude-code
created_at: 2026-10-23T14:30:05.123Z
updated_by: claude-code
updated_at: 2026-10-23T14:30:05.123Z
version: 1
---
# Use cargo for builds

The project builds with cargo.

Entity: [[webapp]]
Links: relates_to [[Other memory (m12)]], depends_on [[postgres]]
```

(entities: `status` instead of `tags`/`entity`; the body is the summary.) Live `event`s naming a
memory, entity or link mark notes dirty: the item, the memories of an entity and the items
linking to it (their notes name it), a link's source. About 1 s after the last change they are
written (temp file renamed into place; `mirror_state` gets path, item and sha256). A note whose
file holds an edit not read yet (disk sha ≠ `mirror_state`), or with file events still batched,
waits. A lagging live stream triggers a full pass that writes only what changed. Purged items'
notes are removed (unless edited).

**Reading back** (frontmatter: a strict reader of `key: value`, quoted scalars, flow and block
lists; anything else is an error naming the line): a changed `.md` whose sha differs from
`mirror_state` is parsed. Its item is the `id:` line, else whatever `mirror_state` has at that
path; a copy of a note whose original is still there is a new memory. Without an item and with
text, it becomes a memory (`human_create_memory`: heading or file name as title, frontmatter
fields) and gets its id written into it where it is. Otherwise the change is a three-way merge:
the base is the item at the note's `version:` (from its history), so only what the human changed
against that version is applied (`human_patch_memory`/`_entity`, author `human`, versioned) and
an agent's change made meanwhile survives; on a real conflict the human wins. With a frontmatter,
absent `tags`/`entity`/`status` mean none; `id`, provenance and `version` are read-only; unknown
keys are ignored. Renaming a note that was named after its title renames the item (Obsidian's
inline title); a note moved into a folder of the human's stays there. A note back from `.trash`
restores its item. Deleted notes forget their items (`human_forget`, restorable), except when
more than 10 go in one batch or `notes/` itself went: then nothing is forgotten and the notes are
written again. Anything that cannot be applied (bad frontmatter, unknown id, a brain refusal)
changes nothing and becomes a `note_invalid` inbox item with the reason; applied changes become
one `note_edited` item per batch.

**Start and rebuild.** `notes/.atoma-mirror.json` holds the latest event id and time the
notes were written at. At start, when `notes/` is missing, `mirror_state` is empty or the marker
names another brain (an `import`, `restore` or `sync` replaced it), every note is written from the
brain and nothing is read back; otherwise notes changed while nothing watched are read back
first, then what changed in the brain is written. `atomad mirror --rebuild` (through the
running daemon's `POST /api/mirror/rebuild`, or on its own under the home lock) writes every note
from the brain and moves notes that carry an id but are not their item's current note to
`.trash/`: `{notes, written, moved_away, removed, ms}`. Stopping the daemon ends a pass under
way at its next 500 notes, before the marker is written, so a big brain's first start (minutes
for 50k-100k notes) never holds up `atomad stop`; the next start writes every note again.

**Memory.** Besides `mirror_state`, the mirror keeps what it wrote in RAM for the daemon's life:
lowercased path → item and raw sha256, item → path (about 280 bytes a note, 28 MB at 100k). A
pass over every note (start, rebuild) fills SQLite's page caches; the watcher then has the store
drop them (`Store::release_memory`, `PRAGMA shrink_memory`), so the idle daemon stays inside
the 80 MB budget with 100k notes (see Performance).

## Timeline

Event types: `session.started`, `session.ended`, `memory.created`, `memory.updated`,
`memory.merged`, `memory.proposed`, `memory.forgotten`, `memory.restored`, `decision.made`,
`entity.created`, `entity.updated`, `entity.forgotten`, `entity.restored`, `link.created`,
`link.updated`, `link.forgotten`, `link.restored`, `digest.created`, `task.created`,
`task.changed`, `task.claimed`, `task.released`, `file.written`, `file.changed`, `question.answered`,
`scopes.changed`, `env.created`, `env.deleted`, `plugin.loaded`, `tool.called`, `note`.
`timeline_query` omits `tool.called` and `note` unless asked for in `types`; the briefing, entity
pages, prompts and digests leave both out. Summaries quote titles up to 60 chars.

Daily digests: for each past day with events (other than `tool.called`, `note` and
`digest.created`, or a running daemon would digest its own digests every day) and no digest yet (looking back 7
days), the maintenance job writes a `digest` memory (created by `atoma`; tags `digest`,
`YYYY-MM-DD`; importance 2) summarizing sessions, their summaries, memories created and
decisions.

## Maintenance (background, hourly + at start)

Auto-close idle/orphan sessions · daily digests · daily snapshot (`VACUUM INTO` a
`<name>.tmp` that is renamed when complete, so a killed copy never passes for a snapshot;
`brain-*` (daily and manual) and `pre-import-*` snapshots older than `snapshot_keep_days` and `.tmp` leftovers are
deleted) · purge rows soft-deleted more than `soft_delete_days` ago (memories,
entities, links touching them, their vectors and `memory_versions`; `memories.entity_id` and
`sessions.project_id` are nulled first; events stay) · embedding backfill and failed-load retry
· unload the model after `embed_idle_unload_secs` (checked every 30 s).

## Daemon

- `atomad [--bind ADDR] [--home DIR]` serves; `atomad stop | export DIR | import DIR
  [--yes] | sync [--repo URL] [--prefer local|remote] | restore SNAPSHOT [--yes] | mirror --rebuild` (each with `--home`) are one-shot
  commands; no argument-parser crate. Exit 0 after serving, when another atomad already
  serves this home or holds the address, or for help/version; 1 on a failure
  (`atomad: <what>\nfix: <how>` on stderr); 2 on bad arguments. Fix lines that name an
  `atomad` command add `--home "<home>"` when the home is not the default one.
- Startup order: **home lock** (`daemon.lock`; if held and `daemon.addr` exists: print
  `atomad is already running for this home (<addr>)` and exit 0; held without
  `daemon.addr`, i.e. by an import or sync or a daemon still opening the brain: retry every
  100 ms for up to 60 s, then exit 1 with a fix) → `config.toml` (template on first start;
  unknown keys warned, invalid TOML is an error with line and column) → `daemon.token` → **bind** →
  `Brain::open` → the webhook dispatcher (`atoma_webhooks::start`, subscribed before
  anything below writes) → `Plugins::start` (loads the active plugins) → `close_orphan_sessions`
  → write `daemon.addr` → `start_background` → the watcher (`[watcher] folders`; its first pass
  runs on its own thread) → serve.
  The lock means a second atomad never touches the running one's brain (it would close
  live sessions as "orphans"). The OS releases it when the process exits, after every
  background thread is gone. A daemon of another home on the same port is caught at bind: it
  probes `/health` (1 s) and exits 0 if the holder answers `"service":"atomad"`. Logs
  `startup: ready in X ms` (measured from the top of `main`).
- `/health` (no auth): `Brain::status()` plus `"service":"atomad"`, `addr`, `pid`. Never
  brain content.
- `/api/*`: the viewer API (section above), behind the same guard as `/mcp`.
- `/mcp`: rmcp `StreamableHttpService`, stateful, `LocalSessionManager` with keep-alive =
  `session_idle_minutes`, SSE keep-alive 15 s. The auth guard (`auth.rs`, section below) runs
  first. rmcp's own looser Host check stays on underneath.
- Shutdown on Ctrl+C, SIGTERM (Unix), Ctrl+Break (Windows) or `POST /shutdown`: subscribe to live
  events, cancel rmcp's token, kill running env jobs (`Brain::stop_jobs`), end the event streams
  and the webhook listener, stop axum, remove `daemon.addr`, stop the watcher thread, then
  `close_orphan_sessions` (handlers dropped during runtime teardown cannot reliably run their own
  cleanup) and queue for webhooks what the stopped listener missed (`queue_late_events`; sent on
  the next start). `/shutdown` sits behind the `/mcp`
  guard (Host, Origin, bearer token).
- `stop`: if the home lock is free, "not running" (exit 0). Else `POST /shutdown` to
  `daemon.addr` with the token (raw HTTP/1.1 over tokio, no client crate), then poll the lock
  for up to 10 s.
- Logs go to stderr, filtered by `ATOMA_LOG`, then `RUST_LOG`, else `info,rmcp=warn`.

## Auth: principals, credentials, scopes, approvals

The guard (`crates/daemon/src/auth.rs`) runs on every route but `/health` and checks, in order:

1. `Host` is `127.0.0.1:<port>`, `localhost:<port>` or `[::1]:<port>` (DNS rebinding, 403);
   `Origin`, if present, is `http://127.0.0.1:<port>` or `http://localhost:<port>` (403).
2. `Authorization: Bearer <secret>` resolves to a `Principal`: `daemon.token` (compared in
   constant time) is `Owner`; `as_agt_…` / `as_key_…` are looked up by sha256 in `credentials`
   (`Brain::authenticate`) and become `Credential {id, kind, agent, rate_limit_per_min}`. Missing,
   unknown, revoked and expired all get the same 401 (`WWW-Authenticate: Bearer`), whose fix
   names `daemon.token` and where agent tokens and API keys come from.
3. A credential may use only `/mcp` and `/v1` (403 elsewhere: `/api`, `/shutdown`).
4. A credential with a rate limit (API keys: default 120/min) is counted in a per-credential
   rolling minute (`RateLimiter`, in memory); beyond it 429 with `Retry-After`.
5. The principal goes into the request's extensions. rmcp hands the HTTP request parts to the
   handler, so `call_tool` reads it there and calls `Ctx::bind(principal.bound_agent())` before
   every `Brain::call`; `/v1` does the same.

Refusals speak the route's format: `{"error","fix"}` on `/api`, RFC 9457 problem details
(`urn:atoma:problem:unauthorized|forbidden|rate_limited`) on `/v1`, `<error>\nfix: <fix>`
text elsewhere.

Credentials (`atoma-perms`): the secret is the kind marker plus 64 hex chars (32 random
bytes), shown once at creation; the table keeps its sha256 and `prefix` (marker plus the next 8
chars, for display). `last_used_at` is written at most once a minute. An agent token is bound to
one agent (registered with the default scopes if new) and has that agent's scopes. An API key
`ci` acts as agent `key-ci`, whose permissions are replaced by the key's scopes when it is
created. Revocation and expiry apply to the next request.

In the brain:

- **Binding**: a bound `Ctx` may only `session_start` as its agent (Forbidden, with the
  `session_start` call that works), and a session opened under another name on the same MCP
  connection is refused. `restart_fix` names the bound agent.
- **Scopes**: `Brain::require_scope(ctx, tool, scope)` is the one gate, for fixed scopes
  (`brain:read`/`brain:write` from `docs::scope`) and per-project ones (`files:<project>`). On a
  miss it re-reads the agent's grants (an approval may have landed), then files a `scope`
  approval and fails: `<tool> needs scope X ... Approval a7 waits for the human`, fix: retry once
  a7 is approved, `brain_get({"id":"a7"})` shows its status. The 30 s session touch also re-reads
  the grants, so a revoked scope stops working within 30 s.
- **Approvals** (`approvals` table): one pending request per agent, kind and subject; a request
  the human denied in the last 24 h is not filed again (the agent is told it was denied); pending
  ones expire after 24 h (`expired`, counts as denied; marked when the next request or decision
  comes, and read as expired at once). `approval.requested` (by the agent) and
  `approval.decided` (by `human`) are timeline events, sent live. Approving a scope inserts the
  permission (`granted_by human`).
- **Forget budget**: per agent and rolling hour, counted from the agent's `*.forgotten` timeline
  events (so neither a new session nor a restart resets it). A forget beyond
  `forgets_per_session` writes nothing and files a `delete` approval (`subject` `m1,m2,…`,
  `details {ids, reason}`); approving it forgets the items still live as `human` (reason
  `<agent's reason> (approved a7, asked by <agent>)`), outside the agent's budget.
- Owner methods for `/api`: `credentials`, `human_create_credential`, `human_revoke_credential`,
  `approvals`, `human_decide_approval`, audited as `api.credential.*` / `api.approval.*`
  (never the secret).

## Viewer API and live events (`/api`, for the desktop app)

Contract: `docs/DESKTOP.md`. `crates/daemon/src/api.rs` maps each route to one brain method in
`spawn_blocking`; the brain shapes the JSON. Errors are `{"error","fix"}` with the HTTP status of
the error code (invalid 400, not found 404, forbidden 403, conflict 409, rate limited 429,
internal 500); a bad query string or body is 400 naming the field. The guard is the `/mcp` one,
answering JSON on `/api` (401 carries `WWW-Authenticate: Bearer`).

- Live events: `Brain::subscribe()`, a `tokio::sync::broadcast` channel (capacity 1024; a slow
  subscriber loses the oldest, sending never blocks or fails a call). `call` is sent by
  `Brain::call` after the audit line (only when someone listens); `event` by `util::event` for
  every event but `tool.called` and `note`, queued per thread and sent by `Brain::write` once the
  transaction commits, so a rolled-back write is never shown; `note` by `session_note`; `session`
  on start, explicit end, auto-close and human end. `GET /api/events` streams them as
  `data: <json>` with `: ping` every 15 s, and ends when the daemon shuts down (a `watch`
  channel), or graceful shutdown would wait for it forever.
- Human edits (`human_*`, `snapshot_now`): agent `human`, no session, no scope checks, rate limit
  or forget budget; versioned in `memory_versions`, evented, and audited with the operation
  (`api.memory.patch`, ...) in place of the tool. Reads are not audited. A human-edited memory has
  `updated_by = human`, so agents' later changes to it become proposals; `"review": null` clears
  a flag. Revert writes the old version's content, kind, tags, importance, pin, entity (unless
  purged since) and source back as a new version. A human end closes the session like an
  auto-close (digest when it did anything) with `end_kind = 'human'`, summary
  `ended by the human`; sync counts it as upkeep, like an auto-close.
- Lists: sessions and the timeline page by id (`next_cursor` `b<id>`), memories and entities by
  offset (`o<n>`). Memories with `query` use the search ranking over all memory kinds (digests
  included); with `deleted=true` a `query` matches title or text instead.
- Phase 3 (`docs/PHASE3.md`): the brain map (`graph.rs`: plain scans of entities, memory
  counts, memories and links, sorted and cut in Rust and serialized from structs; the route
  sends that string as is), the task board and ask mode, workspace files (tree, preview up to
  2 MB, versions, restore through `files_write` as `human`), agents and scopes (a grant or revoke
  bumps the session-close counter so every connection re-reads its scopes on its next call),
  approval previews, entity revert, the inbox (dismissed items leave briefings too), and
  `values` beside the raw config text.
- `POST /api/sync` runs `sync` with `push_only`: an import (the repo's brain is newer) is a 409
  with fix `stop the daemon, then atomad sync`; one sync at a time. `PUT /api/config`
  validates TOML (line and column), types and the embedding model before writing (atomically);
  changes apply on restart. `GET /api/log` reads the last 1 MB of `logs/atomad.log`.

## Public REST API (`/v1`, `crates/api`)

`atoma_api::routes(brain, stopping)` is merged into the daemon's router before the auth
guard (whose refusals on `/v1` are already problem details); `atoma_api::public()` adds
`GET /v1/openapi.json` and `GET /docs` after it: no brain content, so no token. One route table,
`OPS` in `lib.rs`, drives the router, the OpenAPI document and the translation of fix lines. A
route names a tool and where its arguments come from: path parameters (named as the tool's
arguments; `{id}` must be the route's id kind, and `brain_forget` takes it as `ids:[id]`), query
parameters (typed by the tool's JSON Schema: integers, booleans, arrays as comma lists or
repeated keys; unknown ones refused), the JSON body (merged; a key the URL gives is refused, and
one the route leaves to another route is refused with that route as the fix), a body that
becomes one list item (`POST /v1/entities` is `brain_link({"entities":[body]})`), the raw body
of `PUT /v1/files/...` (UTF-8 → `text`, else `base64`; `If-Match` → `if_match` and mode
`overwrite`), and fixed arguments (`restore:true`, `release:true`). Then `Brain::call` in
`spawn_blocking`: scopes, provenance, rate limits, audit, timeline and live events are the
brain's, as over MCP.

| Route | Tool |
| --- | --- |
| `POST /v1/sessions`, `POST /v1/sessions/{id}/end` | `session_start` (new session), `session_end` |
| `GET /v1/brain/search`, `GET /v1/timeline` | `brain_search`, `timeline_query` (query = arguments) |
| `POST /v1/memories`; `GET`, `PATCH`, `DELETE /v1/memories/{id}`; `POST .../restore` | `brain_remember`; `brain_get`, `brain_remember`, `brain_forget` (`?reason=`), `brain_forget` + `restore` |
| `POST /v1/entities`, `GET /v1/entities/{id}`, `POST /v1/links` | `brain_link` (one entity), `brain_get`, `brain_link` (one link) |
| `GET /v1/files/{project}`, `.../search`, `GET`/`PUT /v1/files/{project}/{*path}` | `files_list`, `files_search`, `files_read`, `files_write` |
| `GET`/`POST /v1/tasks`, `GET`/`PATCH /v1/tasks/{id}`, `POST`/`DELETE /v1/tasks/{id}/claim` | `tasks_list`, `tasks_update`, `brain_get`, `tasks_update`, `tasks_claim` (`release`) |
| `POST /v1/notes`, `GET /v1/help`, `GET /v1/help/{tool}` | `session_note`, `suite_help` (Markdown) |
| `POST /v1/call/{tool}` | any tool but `session_start`/`session_end`, the body as its arguments |
| `GET /v1/events` | SSE (below) |

- Replies: the tool's JSON as is; `201` for a POST that created (`action: created`, a new task,
  a session) and a PUT that could only create (no `If-Match`, no append), `ETag: "<sha256>"`
  when the reply has an `etag`, `Atoma-Session` naming the session used. A single-id forget
  or restore that did nothing is a 404 (no such id) or 409 (restoring a live memory) problem.
  `PATCH /v1/memories/{id}` without `text` sends none: `brain_remember` with an `id` keeps the
  stored text (read in the same write) and its trust. `If-Match: *` is refused (400).
- Sessions (`sessions.rs`): a brain session lives in a `Ctx`, so `/v1` keeps one per session id
  in memory, owned by the principal that opened it (a credential, or the owner). `POST
  /v1/sessions` runs `session_start` in a new `Ctx` (client: the `User-Agent`; `agent_name`
  defaults to a credential's own agent) and answers `{session, briefing}`. A request names its
  session with `Atoma-Session: s12`; another principal's, an ended one or one from before
  a restart is a 404 whose fix opens a new one. Without the header an agent token or API key
  uses its implicit session, opened on first use (`model` `unknown`, purpose `implicit /v1
  session`) without a briefing (`Ctx::skip_briefing`, so the agent's inbox stays unseen); the
  owner, which may act as any agent, gets 400 `no_session`. Every request first ends sessions
  idle for `session_idle_minutes` minus a minute (at most half of it) (`end_session_auto`,
  digest as usual), so an implicit session is replaced between requests and never closed by the brain
  under one. A session found closed (the human ended it) is dropped; the credential's next
  request opens a new implicit one. `suite_help` needs no session. REST contexts may write a
  whole file per call (`Ctx::allow_large_writes`, 10 MB; MCP stays at 1 MB), and the files route
  takes a 10 MB body (2 MB elsewhere); a body over it is a 413 naming the limit, with
  `Connection: close`, since its unread rest leaves the connection unusable.
- Errors: RFC 9457 `application/problem+json` `{type: "urn:atoma:problem:<code>", title,
  status, detail, fix}`, with `/api`'s statuses (invalid_input and no_session 400, not_found
  404, forbidden 403, rate_limited 429, conflict 409, internal 500). `fix.rs` rewrites every MCP
  call in the brain's fix line as the REST request that does the same: the first route in `OPS`
  that can carry its arguments (path parameters present and of the right id kind, fixed
  arguments matching, the rest fitting its query or body), else `POST /v1/call/<tool> {args}`;
  a `files_write` becomes `PUT /v1/files/{project}/{path} (body: the content; header If-Match:
  <etag>)`. A fix that is only an example (the tool's or the route's) becomes the route's example with
  the request's own path parameters and, for a write, `<name>` placeholders for its values. An
  unknown `/v1` path is a 404 problem pointing at `/v1/openapi.json`; a method the path does not
  take is a 405 problem (with `Allow`).
- Events (`events.rs`): `GET /v1/events?types=a,b&project=x` streams each live `event` (timeline
  events, not `call`s or notes) as `event: <type>`, `id: t42`, `data: {id, ts, type, agent,
  session, item, entity, summary}`, with `: ping` every 15 s, until the daemon stops. `types`
  must be in the brain's `EVENT_TYPES` (less `tool.called` and `note`; plus `plugin.loaded`); `project` (`e7` or a
  project's name) matches the entity an event is filed under, which live events carry as
  `entity`. Credentials, and anyone naming a session, prove `brain:read` with a `timeline_query`
  in their session first; the owner without a session needs none, as on `/api/events`. A
  credential's stream re-checks its bearer (`Brain::authenticate`) and its agent's brain:read
  before each event it would send and every 30 s, and ends when either is gone.
- OpenAPI (`openapi.rs`): utoipa's 3.1 model built from `OPS` and the tool schemas: a request
  body is the tool's schema minus what the URL gives; query parameters carry the property's
  schema and description (arrays as comma lists); response descriptions and examples come from
  the tool help's `## Response`. `docs/openapi.json` is the committed copy; the
  `crates/api/tests/openapi.rs` test fails when it differs, and `UPDATE_OPENAPI=1` rewrites it
  only when `CHANGELOG.md` has a `## <version>` entry. `/docs` (`docs.html`) is one
  self-contained page: it reads the spec and sends requests with the token and session typed
  into it, renders everything through `textContent`, and its CSP lets it connect only to the
  daemon.
- `scripts/curl-demo.sh` (bash and curl, no jq) and `scripts/curl-demo.ps1` (PowerShell 5.1 or
  7, `HttpClient`) run the whole sequence in one session (the event tail names it too); with
  `daemon.token` they approve their own `files:<project>` request through `/api/approvals`, as
  the app would; with an agent token or API key they leave `agent_name` to the daemon (it can
  only be the credential's own agent) and need `files:<project>` granted beforehand.

## Environments (Phase 4)

`brain/env.rs` (tools, rows, logs, replies) over `crates/envs` (running things). Contract:
`docs/PHASE4.md`; reasons: DECISIONS.md "Phase 4: environments".

- Runtime: `[envs] runtime` `auto` tries `DOCKER_HOST`, Docker's pipe/socket, then Podman's
  (`podman-machine-default` pipe, `$XDG_RUNTIME_DIR/podman/podman.sock`, `/run/podman`) with a 2 s
  `version` each, skipping engines that run Windows containers; else `uv` on PATH, else a Python
  with `venv` on PATH (never a `WindowsApps` alias or the `py` launcher). Looked up on first use
  and again after 60 s. The briefing's third line and `env_list` name it; the first detection of
  an engine removes this home's job containers that no running job owns.
- Rows (migration 6, this device's own): `environments` (name, runtime, image, python,
  packages, network, secrets, state creating|ready|failed, ref = image tag or venv folder, size,
  error, job_id, provenance, last_used_at) and `jobs` (`j5`: kind create|exec, env, cmd JSON,
  project slug, state running|done|failed|timeout|lost, exit_code, error, output = the redacted
  head and tail, bytes, log path, agent, session, times). Migration 6 also rebuilds `approvals` to
  allow kind `env_secrets`.
- `env_create`: name slug, spec checks (pip requirements without options or spaces, image names,
  versions, env var names for secrets), the same spec again answers `exists`, another one under
  the name is a Conflict; `network` needs an approved `env_network` request for this exact spec
  (or the agent's `env:network`), `secrets` an `env_secrets` one; then a `create` job: containers
  pull the base image (`python:<v>-slim`) and, with packages, pip-install them in a networked
  setup container without mounts, committed as `atoma/<name>:<home id>`; venvs are made in
  `<home>/envs/<name>/` (uv, or `python -m venv` + pip). 30 min cap. Ready records `env.created`.
- `env_exec`: scopes `env:exec` and `files:<project>`; `cwd` under the workspace (must exist),
  `timeout_secs` ≤ `[envs] timeout_secs`, secrets read from the keychain (missing: Forbidden,
  before anything runs). An `exec` job row, the log file `.atoma/logs/j5.log` (header `$ cmd`,
  footer `[state: exit N]`), then the runner: a container per job (`network_mode none` unless
  approved, `/work` bind mount only, nano_cpus, memory = swap, pids 512, cap_drop ALL,
  no-new-privileges, non-root user, labels `atoma.home|env|job`, removed after), or a child
  process with the venv on PATH and a cleared environment (`CREATE_NO_WINDOW`; its own process
  group on Unix). A thread per job drains the output: redactor → log (≤ 64 MB) → capture (first
  1 KB, last 3 KB) → live `job.output` events (coalesced, ≤ 16 KB); at the end the row, then
  `job.ended`, then waiters wake. Calls wait up to `wait_secs` (≤ 20) on a condvar; polls
  (`{job}`) the same; a job's live entry is added inside the write that inserts its row, so a
  `running` row with no live job is one an earlier daemon left, marked `lost`. An exec that
  fails because its venv or image is gone (`Envs::exists`: the venv's python, or the engine's
  image inspect answering 404) fails the env, and the error names the `env_create` call (with
  the env's own settings) that builds it again; `env_create` of a `ready` env checks the same
  first.
- `env_list`: rows (50 most recently used) with the jobs running in each, the runtime phrase and
  `sandboxed`. `brain_get` reads `j` ids. `Brain::stop_jobs()` (daemon shutdown) kills every
  runner's job (`failed`, "the daemon shut down") within 5 s.
- Secrets: `Brain::secrets()` / `human_set_secret` / `human_delete_secret` behind `GET
  /api/secrets`, `PUT|DELETE /api/secrets/{name}` (audited by name; values only in the keychain
  under `[envs] keyring_service`).
- REST: `POST /v1/envs`, `GET /v1/envs`, `POST /v1/envs/{name}/exec`, `GET /v1/jobs/{job}`
  (`?wait_secs=0` at once). `/v1/events` streams `job.ended` without output.

## Webhooks (Phase 4)

- Tool `webhooks` (`brain/webhooks.rs`; `action` create, list, delete, deliveries) behind
  `POST|GET /v1/webhooks`, `DELETE /v1/webhooks/{id}`, `GET /v1/webhooks/{id}/deliveries`; left
  out of MCP's tool list (`mcp_tools()`). Creating needs an API key's agent or the owner (bound
  agent `None`); agent tokens are Forbidden. Scope brain:read (it reads events; `writes()`
  leaves it out). A key lists and deletes only its own hooks; another key's id is NotFound.
- Tables (migration 5, this device's own, kept by import and restore): `webhooks` (`agent_id`,
  `url`, `events` JSON, `project_id`, `secret`) and `webhook_deliveries` (one row per event per
  hook: the exact body, `state` pending|delivered|failed, `attempts`, `next_at`, last status
  and error).
- `atoma_webhooks::start(brain, Options::new(addr), stopping)` in the daemon: a listener
  task turns each live `event` into rows for the hooks that asked for its type (or `*`) and
  project and whose agent may still receive (brain:read, and a live credential when any acts as
  it); a sender task claims what is due (each claimed row is leased for 60 s, so it is sent once)
  and sends every one as its own task, at most 32 in flight, 10 s each: a slow receiver holds up
  no other hook. It records each try and sleeps until the next due time (at most 60 s, woken by
  new rows and finished tries). `Options` takes the
  delays, so tests retry in milliseconds.
- Each POST: the body is the `GET /v1/events` object plus `hook`; headers
  `X-Atoma-Signature: sha256=<hex HMAC-SHA256(secret, body)>` (RFC 2104 over `sha2`),
  `X-Atoma-Event`, `X-Atoma-Delivery: d17` (stable across retries),
  `X-Atoma-Hook`. 2xx is delivered; anything else (redirects are not followed) waits 1, 3,
  9, 27, 81, 243 min, then 6 h; the 8th failure is final. Before each try the URL's host is
  resolved and refused (failed, untried) when it is the daemon itself. Response bodies are never
  read into history, so a key learns only a status code from the URLs it names.
- History: `GET /v1/webhooks/{id}/deliveries` (the key's), `/api/webhooks` and
  `/api/webhooks/{id}/deliveries` for the app (Settings > Webhooks), `DELETE /api/webhooks/{id}`
  for the human. Finished deliveries are pruned hourly after 7 days, and past 200 per hook.

## Plugins (Phase 4)

`brain/plugins.rs` (the `plugins_create`/`plugins_list` tools, the `PluginHost` trait, the
`plugin_<name>` dispatch) over `crates/plugins` (the host the daemon registers with
`Brain::set_plugin_host`). Contract: `docs/PHASE4.md`, `docs/PLUGINS.md`; reasons: DECISIONS.md
"Phase 4: plugins".

- Interface: `wit/atoma-plugin.wit` (`package atoma:plugin@0.1.0`, world `plugin`).
  Exports `describe() -> tool-spec` and `call(input) -> result<string, string>`; imports one
  interface per capability (`brain-search`, `brain-remember`, `files-read`, `files-write`,
  `http-fetch`, `log`). The build is handed a copy of the world with the `import` lines of
  undeclared capabilities removed, so a plugin can only name what it declared.
- Build (`builder.rs`): `[plugins] build` `auto` uses Docker or Podman when one answers (an image
  per language from `template/*.Dockerfile`, built once, cached by a hash of its inputs; the run
  gets `--network none`, 2 GB, 2 CPUs, no new privileges, the build folder at `/build`), else
  local toolchains — the `[plugins] toolchains` folder (`python/`, `node/`, `cargo/`) first, then
  PATH — in a scrubbed environment with no window. Rust builds from `template/` (its `Cargo.lock`
  pins wit-bindgen, serde, serde_json; `--locked`, and `--offline` in the container); a check
  rejects Rust that would read the host at compile time (`include_str!`, `env!`, `#[path]`, …).
- Rows: none in SQLite. Each plugin is `<home>/plugins/<name>/`: `plugin.json` (its versions and
  their state building|pending|active|disabled|failed|replaced, sha, approval, the checked
  `describe()` output), `v<n>/` (the source, `build.log`, `plugin.wasm`, the compiled
  `plugin.cwasm`), `data/` (its `files-write` folder) and `plugin.log`. The newest 5 versions
  and every active, pending or building one are kept.
- Validation (`check`): a component; its imports are a subset of the declared capabilities
  (`check_imports`, backstopping the build's trimmed world) plus the inert WASI the host links; a
  `describe()` that names the plugin, gives a ≤ 400-char description ending in an example, an
  object JSON Schema (compiled with `jsonschema`), and the manifest's capabilities. Then the
  compiled code is cached.
- Approval: a `plugin` approval (migration 3's `approvals.kind` already allowed it) with the
  source, manifest and capabilities in `details`; `plugins_create` returns within 20 s with the
  state (`pending`/`failed`/`building`). The build is a thread, not a job: the same call again
  starts nothing and waits up to 20 s more for that build (`unchanged: true`), as does
  `plugins_list({name, wait_secs})` (a `Condvar` the build notifies); a different source while a
  version builds is a Conflict. A version reaching `pending` disables older pending ones
  ("superseded by vN") and withdraws their approvals (`Brain::withdraw_plugin_approval`:
  `expired` with that note, `approval.decided` by `atoma`), so the human's queue drops
  them. Approving (through `/api/approvals`, which calls the
  host's `decided`) loads the version and records `plugin.loaded`; the MCP handler watches that
  event and sends `notifications/tools/list_changed` to its client (`crates/mcp`). A denial or a
  24 h expiry disables the version; the host settles decisions it was not told about at start and
  on the next `plugins_list`/`plugins_create` (`refresh`).
- Runtime (`runtime.rs`): one `wasmtime` engine (component model, fuel and epochs on) with an
  epoch-ticking thread. Per call a fresh `Store`: 256 MB (a `ResourceLimiter`), ~10 s of CPU
  (`FUEL`, with epoch interruption as a 30 s wall backstop), WASI with no preopens, no env or
  args, empty stdin, sockets denied (`host.rs`). The two host calls that block end by the
  call's deadline themselves: WASI's `monotonic-clock` is shadowed so every sleep is cut there
  (the call then fails as over the wall limit), and each http-fetch hop gets the smaller of 10 s
  and the time left. Imports run tool calls as the calling agent
  through `Brain::call_inner` (scopes, write limit, audit, timeline all apply); `files-write` is
  the plugin's own `data/` folder; `http-fetch` (`fetch.rs`) is HTTPS to the manifest's
  allowlisted domains only, refusing IP literals, `localhost` and any name that resolves to a
  non-public address (SSRF to the daemon). A call's reply is wrapped untrusted and capped at
  64 KB.

## SDKs and CLI (Phase 4)

- `scripts/gen-sdks.mjs` reads `docs/openapi.json` and writes `sdks/typescript/src/generated.ts`
  and `sdks/python/atoma/_generated.py`: one method per operationId (path parameters, query,
  JSON or raw body, `If-Match`), request types from the route's schemas, reply types inferred
  from its documented example (every field optional, open to more). `--check` fails on stale
  files (CI). Routes the env and plugin work adds appear on the next run.
- The hand-written clients wrap a transport (`fetch` + WebCrypto in TypeScript, `httpx` sync and
  async in Python), problem details as `AtomaError {status, code, detail, fix}`, an
  `agent` option that opens a session lazily for `daemon.token`, the common calls
  (`remember`, `search`, `get`, `tasks.*`, `files.*`, `webhooks.*`), SSE `events()` and
  `verifySignature` / `verify_signature`.
- `atoma` (CLI): token from `--token`, `ATOMA_TOKEN`, else `<home>/daemon.token`;
  daemon from `--url`, `ATOMA_URL`, else `<home>/daemon.addr`. With the owner's token it
  keeps one `/v1` session per agent name (`--agent`, default `cli`) in `<home>/cli-session` and
  opens a new one when the daemon forgot it. Lines by default, the reply's JSON with `--json`
  (events: one object per line). `env` and `plugins` go through `POST /v1/call/<tool>`; `keys`
  and `approvals` through the owner's `/api`. Exit codes: 0, 1 (the daemon refused: the error and
  its `fix` on stderr; or a job failed, timed out or was lost), 2 (usage); `env exec`/`env job`
  exit with the command's own code (1 when it does not fit 1-255). A bare `--` ends the flags
  (`env exec py -- pip install --upgrade numpy`). `events` opens no session: the owner's token
  needs none.
- The SDKs reopen a session they opened themselves (agent + `daemon.token`) once when the daemon
  answers `no_session` or "is not open on /v1", and never replace one the caller passed; text
  replies (`suite_help`, `plugin_<name>`: `text/markdown`, documented on `POST /v1/call/{tool}`)
  come back as strings; a daemon that cannot be reached is `AtomaError` code `unreachable`.

## Connectors (Phase 5)

- One tool, `connector({name, action, …})`, parsed like every tool; `connector::check` rejects an
  unknown connector or action at parse time, before any scope gate, so a typo never files a
  request. Without `name` it lists the connectors with `granted` (from the session's scopes) and
  `ready` (calendars or repos set up, a browser profile found).
- Scopes: `docs::scope` maps `connector:<name>` for every connector but the terminal, through
  the usual gate (`require_scope`, named `connector <name> <action>` in the approval's reason).
  The terminal checks `connector:terminal` itself: without it the command's `terminal` approval
  carries `details.grants = "connector:terminal"`, and `approvals::decide` grants it on approve.
- Terminal: an approval matches by agent, subject (the command), `details.command` and
  `details.cwd`, approved in the last 24 h and `used_at IS NULL`; it is claimed (`used_at` set)
  in the same write that finds it, then the command runs (`terminal::run`: PowerShell
  `-NoProfile -NonInteractive -Command` or `sh -c`, no stdin, no window, its own process group
  on Unix, killed with its children at the timeout; output through `atoma_envs::Capture`).
- Calendar feeds are fetched with reqwest (15 s, 10 MB) and reused for 5 minutes in memory;
  files are read each call. Occurrences are computed per call for `[since, until)` (at most 366
  days, 400 occurrences per event). TZIDs chrono-tz does not know read as local time.
- Browser databases are copied (with `-wal`/`-journal`) into a temp folder deleted after the
  call and opened there; the browser's own files are never opened. History words filter in SQL
  (`LIKE` with escaped wildcards), newest first, `limit` per profile then merged.
- Git runs the `git` CLI with `-c core.fsmonitor=false -c core.pager=cat -c diff.external=`,
  `--no-pager`, `--no-ext-diff --no-textconv`, `GIT_OPTIONAL_LOCKS=0`, `GIT_TERMINAL_PROMPT=0`;
  revisions and paths that start with `-` are refused, paths go after `--`. Repos are only those
  in `[connectors] git_repos` (by folder name or path). Patches page by `offset` (6,000 chars).
- Replies: plain meta fields (`count`, `more`, `since`, `repo`, `exit_code`, `next_offset`, …)
  and one `data` string wrapped as untrusted, one line per item (`connector::row`).

## Remote mode (Phase 5)

- `[remote] enabled` starts a second listener at `[remote] bind` before the brain opens; a bad
  certificate or a busy port is logged and shown in `/api/status` `remote.error`, and the
  loopback listener starts anyway.
- TLS: rustls with the ring provider, HTTP/1.1, the human's PEM pair or the self-signed one in
  `tls/` (rcgen, made again when its names change). Handshakes run in their own tasks with a
  10 s limit (`remote::TlsListener`, an `axum::serve::Listener` fed by a channel), so a slow
  client holds up no other.
- Routes (`remote_router`): `/mcp` (its own rmcp service with `allowed_hosts` = the names), the
  `/v1` routes, a `/health` with service and version only, `/v1/openapi.json` and `/docs`. No
  `/api`, no `/shutdown`. Its `Guard` (`Guard::remote`) accepts Host = a name with or without the
  port, refuses every Origin and refuses `daemon.token`; it shares the loopback guard's
  per-credential rate limiter.

## Installers and autostart (Phase 5)

- Windows: `scripts/build-installer.ps1` and `installer/Atoma.iss` (Inno Setup), as before.
- macOS and Linux: `scripts/build-installer.sh` release-builds the three binaries, copies them to
  `apps/desktop/src-tauri/binaries/` (`atomad-<triple>`, `atoma-mcp-<triple>`, `cli/atoma`) and
  runs `tauri build` with the overlay `tauri.bundle.conf.json` (`externalBin`: daemon and shim
  next to the app binary, where `daemon::find_bin` looks; `resources`: the CLI under `cli/`, as
  `atoma` and `Atoma` would collide on a case-insensitive disk). Bundles: `.dmg` (macOS),
  `.deb` and `.AppImage` (Linux).
- `.github/workflows/installers.yml` builds all three OSes for every push to `main`, every pull
  request (a newer push cancels the older run) and every `v*` tag, installs each the way a user
  would (silent Inno Setup per user, the `.dmg` mounted, the `.deb` with apt, the AppImage
  unpacked) and runs `scripts/smoke-installed.mjs` on the installed binaries: the daemon in a
  temp home on port 7979 with the `hash` embedder answers `/health`, the CLI remembers and finds
  a memory through it, the shim answers `--version`, the daemon stops. The Windows and Debian
  uninstalls must remove the daemon. Branch and PR builds are artifacts with the short commit
  in each file name; a tag uploads them to its release.
- Autostart (`autostart.rs` in the app): the HKCU Run value on Windows; on macOS
  `~/Library/LaunchAgents/com.inspectsoftware.atoma.plist` (`RunAtLoad`); on Linux
  `$XDG_CONFIG_HOME/autostart/atoma.desktop`; each runs `"<app>" --start-daemon` (an AppImage
  runs `$APPIMAGE`, not its mount). `ATOMA_AUTOSTART_DIR` redirects the file in tests.

## Export, import, sync, restore (device migration)

`export DIR` writes `DIR/brain/`:

- `<table>.jsonl` for `agents`, `permissions`, `entities`, `sessions`, `memories`,
  `memory_versions` (task history too, as `k12`), `links`, `tasks`, `events`, `meta`: one JSON
  object per row with every column, keys in column order, rows by primary key,
  newline-terminated UTF-8. Not exported: `memory_vec` / `entity_vec` (derived; see import), FTS
  tables (rebuilt by triggers), SQLite internals, meta `embed_model`, `files_index`/`files_fts`
  (rebuilt from the files), and this device's own tables (`transfer::LOCAL`): `credentials`
  and `approvals` (secrets and grants stay on the device that issued them), `locks` (leases),
  `file_versions`, `inbox`/`inbox_seen` and `mirror_state`. A table the brain does not have
  yet (an older schema) is left out. Each file is hashed as it is written, so memory stays
  flat at any size.
- `workspaces/<project>/<path>`: the workspace files, byte for byte, as
  `atoma_brain::workspace_files` finds them (the walk `files_search` uses, uncapped: links
  never followed, hidden folders, `node_modules` and temp files skipped, folders that are no
  project slug ignored). Files over 10 MB, or with a path no workspace may hold, stay behind and
  are named in the manifest's `skipped`. `workspaces.jsonl` lists the copied files,
  `{"project","path","size","sha256"}` per line, sorted by project and path.
- `manifest.json`: `{"format":2,"schema_version","exported_at","host","counts":{table:n,
  "workspaces":n},"content_hash","files_hash","skipped"?}`. `content_hash` is the sha256 of
  the `sha256sum`-style listing (`<sha256>  <table>.jsonl`, one line each) of the table files
  in the order above, then `workspaces.jsonl`; `files_hash` is that file's sha256 alone (sync
  compares it). `counts` names the tables an export holds (Phase 1 exports have no `tasks`,
  format 1 exports no `workspaces`), and only those are hashed and loaded. The manifest is not
  covered, so two exports of an unchanged brain and workspaces differ only in
  `exported_at`/`host`.
- Reads through a read-only connection in one transaction: consistent, and fine while the
  daemon runs (WAL).

`import DIR [--yes]` reads `DIR/brain/manifest.json` first (a mistyped folder is named before
the daemon has to stop), then needs the home lock (daemon stopped). It checks the manifest
(format 1 or 2, `schema_version` ≤ this build's `atoma_store::SCHEMA_VERSION`,
`content_hash`) and that every listed workspace file is a plain file of its listed size and
sha256, refuses a brain with memories or entities unless `--yes`, snapshots `brain.db` to
`snapshots/pre-import-<time>.db`, and builds `brain.db.import` beside it:
`Store::open_at(schema_version)` for the export's own schema, then every row with its id, in
the table order above (foreign-key safe), in one transaction (the events triggers only block
UPDATE/DELETE), then `Store::open` runs the later migrations on it as an upgrade in place would
(a Phase 1 export's latest handoffs become open tasks, as migration 3 does). The AUTOINCREMENT high-water marks
of memories, entities, links, tasks, approvals and inbox items are recovered from the
timeline's `item_id`s, so an id purged on the old device is never reused. This device's own
tables (`LOCAL`) are copied in from the brain being replaced (plus the agents and grants only a
kept key needs; inbox items lose a project the import lacks). If the old brain had vectors (`embed_model`), the new file
gets the same vector tables, and the old vectors of the memories (same title, text, tags) and
entities (same name, summary) the import leaves unchanged are copied over in one pass over
vec0's chunk tables (`vec_chunks`; an unknown layout is logged and everything is re-embedded).
Then it deletes the old `-wal`/`-shm`, renames the new file over `brain.db` and deletes
`sync-state.json`: its `last_event` no longer describes this brain, so the next sync that finds a
brain on both sides asks (`--prefer`) instead of importing over later work. Last the workspaces
(`atoma_brain::replace_workspaces`): every listed path is checked (`clean_path`, project
slug, ≤ 10 MB) and its links resolved inside its workspace before anything changes; local files
the listing lacks are removed and changed ones written through a temp file, each first kept as
a file version by `human`; files that never travel stay; then `files_index`/`files_fts` are
rebuilt from the disk (`reindex_workspaces`). A format 1 export leaves the workspaces alone
(the index is still rebuilt). The next
daemon's backfill embeds whatever has no vector (at 100k memories with bge: none after
importing an unchanged brain, instead of ~40 min of re-embedding).

`sync [--repo URL] [--prefer local|remote]` drives the `git` CLI (`std::process::Command`):

1. Repo: `--repo`, else config `[sync] repo`. Once the clone works (so a mistyped URL is never
   saved), a `--repo` is appended to `config.toml` as a `[sync]` table when it has none (the
   rest of the file is kept byte for byte).
2. Clone in `<home>/sync`, cloned if missing (an empty repo is fine). An existing clone must
   point at the same URL. Without an upstream (cloned empty and never pushed) it is cloned
   again; otherwise `reset --hard @{u}` (drops leftovers of a failed commit or push: they are
   only exports) and `pull --ff-only` (a teaching error if it cannot fast-forward). Every git
   call runs with `-c core.symlinks=false`: the repo's content is not trusted, so a symlink in
   it is checked out as a plain file and nothing sync reads or writes follows one out of the
   clone. When stdin is not a terminal (the daemon's `/api/sync`, the app's terminal) git runs
   without a console window and with `GIT_TERMINAL_PROMPT=0` and `GCM_INTERACTIVE=never`, so
   missing credentials fail at once instead of waiting on a prompt nobody sees.
3. Local hash: a fresh export into a temp dir in the home, after reading the brain's highest
   `events.id` (an event landing during the export then counts as new next time). Remote hash:
   the clone's `brain/manifest.json` (none if absent). Last hash, `last_event` and
   `files_hash`: `sync-state.json`, if it is for this repo.
4. Decide. Equal: up to date. Both empty: nothing to do. Remote empty, or only local changed
   (last = remote): push. Local empty, or only remote changed (last = local): import. Both
   differ from last: count this device's events after `last_event`, leaving out the daemon's
   upkeep (`tool.called`, `session.started`, `digest.created`, and `session.ended` of
   auto-closed sessions; purges and `last_seen_at` touches write no event) and what changed
   only `LOCAL` rows (`task.released`, `approval.requested`, a denied `approval.decided`), plus
   one if the local `files_hash` differs from the last sync's (a workspace file edited while no
   daemon watched leaves no event). None: import, since the repo's brain loses nothing of this
   one. Otherwise, or never synced with data on both
   sides: refuse with both sides' counts and the first 3 local changes unless `--prefer`
   (local: push on top of the pulled history, never a force-push; remote: import, after the
   snapshot).
   - Push: refused while the home lock is held (daemon running) and sessions are open, naming
     each one: how they end (summary, learned, next) would stay on this device. Without a
     daemon, open sessions are crash leftovers that its next start closes. Then replace `brain/`
     in the clone, delete and write `.gitattributes` (`* -text`: Git for Windows'
     `core.autocrlf` would rewrite line endings and break the hash; deleting first means a
     planted link is never written through), `add -A`, `commit -m "sync: <host> <exported_at>
     (<n> memories)"` (as `Atoma <atoma@localhost>` when git has no identity),
     `push -u origin HEAD`. Pushing over a brain this device never had prints the commit that
     keeps the replaced brain and the commands to restore it.
   - Import: needs the home lock ("atomad stop, then atomad sync"), then runs
     `import` from the clone.
5. Write `sync-state.json` (after an import, `last_event` is the imported brain's and
   `files_hash` the repo's; the import itself deleted the old one). Git failures carry git's stderr plus a fix line.

`restore SNAPSHOT [--yes]` needs the home lock (daemon stopped). `SNAPSHOT` is a file name in
`snapshots/` (path separators and `..` are refused). Like `import`, it refuses a brain with
memories or entities unless `--yes`, snapshots `brain.db` to `pre-import-<time>.db`, copies the
snapshot to `brain.db.import`, opens it (proves it is a brain, migrates an older schema),
replaces its `LOCAL` tables with the current ones, as import does (plus the agents and grants
only the keys brought, so a revoked key stays revoked and a newer one keeps working), deletes
the old `-wal`/`-shm`, renames it over `brain.db`, deletes `sync-state.json` (a restore rewinds
the events table, so the last sync's `last_event` would hide the writes after it) and rebuilds
the workspace index from the files, which it does not touch. The snapshot itself stays.

## Shim (`atoma-mcp`)

A raw JSON-RPC proxy on a current-thread tokio runtime, so MCP methods it does not know pass
through untouched. Each stdin line is POSTed to `/mcp` in its own task with the bearer token,
`Mcp-Session-Id` (from the initialize response header) and `MCP-Protocol-Version` (from
`result.protocolVersion`); JSON bodies are written as one line, SSE bodies event by event, by a
single stdout writer. After `notifications/initialized` it opens the GET event stream
(reconnect with backoff; stops on 404/405 and when the session ends). On stdin EOF: wait ≤ 5 s
for replies, DELETE the session (if it still has one), exit 0.

- URL: `--url`, else `<home>/daemon.addr` while another process holds `daemon.lock` (a stale
  one is deleted under the lock), else config `[server] bind`, else `127.0.0.1:7878`. Token:
  `--token`, else `ATOMA_TOKEN`, else `daemon.token`. Without overrides both are re-read on
  every request, so a daemon started by anyone is picked up. Without `--url` nothing is sent
  unless this home's daemon holds the lock: a program now listening at a killed daemon's
  address, or at the default one, never gets the token or a request.
- Autostart: before the first request, and after a refused connection while it holds no MCP
  session (or for `initialize`), it checks `/health` (1 s; any HTTP answer counts as up, but
  without `--url` only from this home's daemon). If that fails it starts
  `ATOMA_DAEMON_BIN` (strict), else `atomad` next to its own exe, else on PATH,
  detached (Windows: `DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW`; Unix: own
  process group), output appended to `logs/atomad.log`, `--bind` passed when `--url` was
  given, then polls `/health` for ≤ 10 s. A daemon that exits is reported at once, even with
  0 (another home's daemon holds the address). On Windows it first clears the inherit flag on
  its own std handles, or the daemon would hold the client's stdout pipe open for its whole life.
- Errors: a 4xx whose body is a JSON-RPC message is forwarded unchanged (rmcp answers unknown
  methods with 404 + JSON-RPC error). Otherwise the shim answers the request itself with code
  -32000 and `"<what>\nfix: <command>"` (401 names the token file). A failed autostart is
  remembered, so requests get an error in about 1 s instead of hanging.
- Lost session: a refused connection (POST or GET stream), a released `daemon.lock`, or a plain
  404 while it holds a session means the daemon was stopped or restarted and the session is
  gone. The shim drops it and, until the client sends `initialize` again, answers every request itself with `the MCP
  session ended ...\nfix: restart this MCP client once any import or sync has finished`. It
  does not autostart then: the new daemon would not know the session either, and it would hold
  the home lock that the `import` or `sync` the user stopped the daemon for needs.
- stdout carries only JSON-RPC; diagnostics go to stderr.

## Tests

The `atoma-tests` package (`tests/`):

| File | Covers |
| --- | --- |
| `tests/e2e.rs` | Definition of done (client A over HTTP writes, client B through the shim is briefed and finds it), shim autostart, auto-ended session + digest on disconnect, 4 concurrent writers × 20 memories |
| `tests/conformance.rs` | `tools/list` = the 23 tools (`webhooks` is REST-only; `plugin_<name>` tools come and go); schemas are draft-07 and compile (`jsonschema`), reject unknown args, accept their examples; descriptions ≤ 400 chars with an example; typical replies < 2 KB on a seeded brain; briefing ≤ 6,000 chars; resources and prompts |
| `tests/auth.rs` | Credentials on a real daemon: an agent token acts only as its agent and gets 403 on `/api` and `/shutdown`; revoked, expired, near-miss and unknown tokens get one identical 401; an API key's scopes hold over MCP and `/v1`, its scope request shows in `/api/approvals`, approve, retry succeeds; 429 with `Retry-After` past a key's rate limit; the secret is never listed |
| `tests/security.rs` | 401/403 guards, untrusted wrapping and delimiter break-out, untrusted text kept out of the core/profile/entity pages, no agent pinning, pinned → proposal, forget budget, revoked scope, hostile query/filter strings, audit log redaction, `files_*` traversal and wrapped file text over MCP (the full path matrix is in `crates/brain/tests/files.rs`). Plugin sandboxing is Phase 4 |
| `tests/rest.rs` | `/v1` on a real daemon: the curl-demo sequence over HTTP gives the same replies as over MCP (times masked) and its event stream sees the task events; an MCP agent and an API key's implicit session on one project (scope request, approve, retry; a stale etag and a claimed task are 409s naming the holder; every write by the right agent; the key's event stream sees the other's change; ending the implicit session releases its claim); problems (unknown route, no session, wrong id kind, the route's own example as fix, a foreign session header), a 3 MB `PUT`, docs and spec without a token; `scripts/curl-demo.sh` and `.ps1` run clean (skipped without bash and curl, or PowerShell) |
| `tests/mirror.rs` | PHASE2's mirror and watcher checks on a real daemon (5 s batches): an agent's memory appears as a note, an edit in place is a `human` version, a file dropped into the workspace and a download in a `[watcher]` folder show in the next briefing's Inbox, a deleted note forgets its memory; `mirror --rebuild` through the running daemon and on its own; `mirror` without `--rebuild` is a usage error |
| `tests/phase2.rs` | PHASE2's done checks, one real daemon per test: an agent over MCP through the shim and one over `/v1` with an API key on one project (scope request → `/api/approvals` → approve → retry for both; six rounds of both overwriting one file with the same etag at once: exactly one wins each, every replaced content is in `file_versions` named by who replaced it, and the timeline names each writer; tasks created and claimed by both, a claimed task is a Conflict naming the holder except for a blocker note, a stale `if_version`, a simultaneous claim gives one lease; rows, events and audit lines name the right agent; ending the `/v1` session releases its claim; the next briefing has the board and the approval); the curl demo with an API key (one session, no approval, its own agent throughout); a memory written over `/v1` round-trips through its note (edit in place → `human` version 2, delete → forgotten as `human`, restore → the note is back), and a dropped file reaches each agent's next briefing once while the agents' own writes do not; every reply < 2 KB, descriptions ≤ 400 chars |
| `tests/tools_md.rs` | Renders `docs/TOOLS.md`; fails when stale (`UPDATE_TOOLS_MD=1` rewrites) |
| `tests/envs.rs` | PHASE4's env done check on a real daemon (venvs): env:exec and files approvals through `/api/approvals`, a Python env built, a job's output and its full log read with `files_read`; `POST /v1/envs/{name}/exec` and `GET /v1/jobs/{id}` polling, `job.ended` on `/v1/events` without output; `/api/secrets` never shows a value and the audit names only the secret; `atomad stop` ends a running job at once. Skipped without Python or uv |
| `tests/phase4.rs` | PHASE4's done checks on one real daemon (venvs, `.tools` toolchains): a model speaking raw JSON-RPC lines through the shim gets env:exec and files approved over `/api`, runs Python (head + tail reply, full log via `files_read`), a network env waits on an `env_network` approval; it writes each example plugin with `plugins_create`, the human approves over `/api`, the same connection receives `notifications/tools/list_changed`, lists `plugin_<name>` and gets the example's expected answer; `plugins/examples/install.mjs` installs with the home's token; a webhook delivery to a listener that fails once is signed, retried by the daemon's own 1-minute schedule (same delivery id and body) and shows as delivered in `/v1/.../deliveries` and the app's `/api/...`. Each part skips, printing why, without Python or a toolchain |
| `tests/sync.rs` | Two temp homes as two devices and a local bare repo: push; a fresh device imports and finds the memory, re-embedded; both-changed refusal; `--prefer remote` with snapshot; sync/import while the daemon runs; deterministic export (tasks included), `--yes`, round trip, tampered exports; `stop` releases the lock; one daemon per home. git runs with `core.autocrlf = true` and no identity; skipped without git |
| `tests/model.rs` | Ignored (downloads the model): the real bge model reloads after an idle unload; different facts it scores as high as paraphrases (staging vs production, Alice vs Bob, 0.93) stay separate memories and the reply names the similar one |
| `benches/perf.rs` | The performance targets below (`cargo bench -p atoma-tests`) |

Each crate also tests itself (unit tests next to the code, plus):

| File | Covers |
| --- | --- |
| `crates/brain/tests/brain.rs` | Every tool through `Brain::call` with temp homes and the `hash` embedder: dedupe within a project only, similar memories kept and named, proposals and contradiction flags, untrusted wrapping, search filters, briefing sections and cap, maintenance (snapshots and their pruning, digests, purge), audit redaction, rate limits |
| `crates/brain/tests/perf.rs` | Ignored: `brain_search` latency at 100k memories (release, by hand) |
| `crates/mcp/tests/mcp.rs` | The MCP surface through an rmcp client over an in-process pipe; dropping the client auto-ends the session |
| `crates/daemon/tests/daemon.rs` | `atomad` as a process: startup files, `/health`, the `/mcp` guards, a real MCP client, waiting while an import holds the lock, a second daemon on the same address, bad config |
| `crates/daemon/tests/api.rs` | `/api` on a real daemon: 401/403 on every route, each route's answer and a bad input, SSE `call`/`session`/`note`/human `event` after real MCP calls and `stop` with a stream open, sync from the API pushes and refuses an import (409), `restore` (needs `--yes`, refuses bad names and a running daemon, snapshots first) |
| `crates/brain/tests/access.rs` | Binding (session_start under another name, a session another principal opened), the scope gate filing one approval, approve → retry, live and timeline approval events, a denial not asked again, forget beyond the budget → delete approval → the human's approval forgets the items, credential audit lines without secrets. `crates/perms` unit tests: secrets, hashing, last_used throttle, revoke, expiry, validation, rate limiter, approval dedupe/denial/expiry |
| `crates/brain/tests/files.rs` | The `files:<project>` scope and project default; no-clobber writes (create, stale and missing etags, outside edits), versions (last 10, provenance), `file.written` events live; text pages and binary base64; adversarial paths (traversal, absolute, UNC, drive letters, streams, device names, trailing dots and spaces, control chars, long paths) create nothing; a `mklink /J` junction (symlink on Unix) out of the workspace refused for read, write and list and never followed by listings, the index or a watcher's report of a path through it; globs, paging; search over text, paths and files changed outside Atoma; a device transfer's file list (no links, hidden folders, `node_modules` or files over 10 MB) and its import (listings through a junction or with `..` refused before anything changes, replaced and removed files kept as `human` versions, files that never travel kept, the index rebuilt) |
| `crates/brain/tests/tasks.rs` | Create/list/update with filters, cursors, `if_version`, history and versions; claims: conflicts naming the holder, blocker notes, renewal, release, expiry, done, session end and auto-close; task events; the briefing's Open tasks and once-only untrusted Inbox; `brain_get` of `k`, `a`, `i` ids |
| `crates/plugins/tests/examples.rs`, `security.rs`, `versions.rs`, `containers.rs` | The example plugins (each created through `plugins_create`, approved as the human, listed as a tool, answering its `plugin.json` `expect`; summarize-folder reads as the agent and is refused without the scope; rss-digest saves an untrusted memory and refuses a host off its allowlist, and fetches a real feed when the network allows). Security: a plugin cannot read the filesystem or open a socket, exhaust memory or CPU, flood the agent with output; an undeclared import fails the build; `files-write` cannot escape its folder; `http-fetch` cannot reach the daemon, `localhost` or a private IP (SSRF); a `call()` or `describe()` that sleeps for hours stops at the 30 s wall limit. Versions: a newer version supersedes a waiting one and withdraws its approval, a waiting version outlives pruning, a different source while one builds is a Conflict and the same one waits, `plugins_list` `wait_secs`. Containers: one plugin built in Docker/Podman and run (skips without an engine; CI's Linux job requires one). Each builds with `.tools` or PATH and skips, saying why, when its language's toolchain is missing. Crate unit tests: name and manifest checks, the import classifier, the Rust compile-time-read check (and that `plugins_create`'s Rust template passes it), the build log's head/tail, public-address and allowlist checks, a timed-out container build removed (where an engine answers) |
| `crates/webhooks/tests/deliver.rs` | The dispatcher on a real brain and a local receiver: signed bodies with the event, retries on the schedule until delivered or given up, a revoked key's hooks stop, agent tokens cannot register, the daemon itself is never a target. `crates/daemon/tests/api.rs` also checks that the sessions closed as the daemon stops and starts reach the hooks |
| `crates/cli/tests/cli.rs` | `atoma` on a real daemon in a temp home (`--home` first and `ATOMA_HOME`): one session reused, lines and `--json`, files through stdin, tasks, webhooks, keys, an API key's own view, live events, errors ending in `fix:`, `env exec` exit codes and `--` (a venv env; skipped without Python) |
| `sdks/typescript/test`, `sdks/python/tests` | vitest and pytest against a temp daemon (debug build): the SDK surface, sessions reopened once, text replies, `unreachable`, SSE `events()` (leaving the loop closes it), webhook signatures; offline tests with a fake transport; the examples (meeting note, webhook listener, the GitHub Action; the notebook's cells). `node scripts/gen-sdks.mjs --check` keeps the generated layer current |
| `crates/brain/tests/envs.rs` | Venvs: exit code, stdout and stderr wrapped, the log, shell strings and argv, stdin, cwd, the cleared environment; 20,000 lines cut to head and tail with the log whole; a timeout kills the job and the process it started; `wait_secs: 0` → running, polled to done, `job.output`/`job.ended` live, a lost job; scope and input errors teach; network needs an `env_network` approval (approve, deny, `env:network`), same spec `exists`, another a Conflict, `env.created`; secrets: approval, keychain (a unique test service, deleted after), redacted in the reply, log, jobs row and audit even when split, absent from other envs, missing → Forbidden; `stop_jobs`. Containers (only where an engine answers; CI's Linux job requires one): `/work` read-write and the only mount, packages installed, not root, no network, the memory limit, timeout, one labelled container per job and none after, stdin; an approved network env reaches the network. `crates/envs` unit tests: the head/tail capture (UTF-8 cuts) and the redactor across chunks |
| `crates/api` unit tests | Query typing from tool schemas, path ids, body merging and refused keys, raw `PUT` bodies, fix translation, every route forwarding every argument of its tool, tool schemas surviving utoipa's model, one OpenAPI operation per route (a create route requiring what creating needs); `tests/openapi.rs`: `docs/openapi.json` is current (`UPDATE_OPENAPI=1` rewrites it when CHANGELOG.md has the version) |
| `crates/watcher/tests/watcher.rs` | Real file events in temp homes (300 ms batches, polled with 30 s deadlines): the mirror's round trip (layout, frontmatter, wikilinks, footer; a human edit becomes version 2 and the note is rewritten; its own write is not read back; a deleted note forgets and lands in `.trash`); empty and new notes, a malformed note and an unknown id change nothing and are reported, an agent's change never overwrites an unread note; a rename renames the memory, a moved note keeps its place and an agent's later change (three-way merge); more than 10 deletes and a deleted `notes/` forget nothing and are written again and watched; offline edits read back at start, a replaced brain (marker) written instead, a stopped pass left unmarked; workspace drops re-indexed, `file.changed`, inbox and the next briefing, own writes and temp files ignored; a Downloads folder's finished download. Unit tests: frontmatter reading, refusals with line numbers, quoting round trips; file names; note parsing; ignored paths |
| `crates/brain/tests/viewer.rs` | Phase 3's daemon side: ask mode (the hint once per session, the briefing, the answer and `question.answered`; only the assignee answers and the title stays the human's; questions the briefing cuts are named by id), a human task edit standing for a minute, the task board (human wins over a claim, release, labels, every-word search over title and body), the brain map's shape, filters and cap, workspace trees, previews and restore, scopes granted and revoked (a drawer grant decides the pending request), approval previews, entity history and revert, the inbox (approval echoes neither listed nor dismissable by the human), local times in the briefing, list filters by agent and entity |
| `crates/brain/tests/human.rs` | Live events (calls, events, notes, sessions; none for a rolled-back write), human edits (version, event, audit, proposals after, clearing a flag, revert, forget/restore), human session end with digest, lists, paging and snapshots |
| `crates/brain/tests/connectors.rs` | The `connector` tool: the list (granted, ready), typos refused before any scope request, a scope request per connector on first use, data wrapped once with one line per item (a title cannot close the block), the git connector's teaching error without repos; the terminal: one approval for the first command (granting the scope), each approval runs its command once, another folder or a spent approval asks again, a denial holds for a day |
| `crates/connectors` unit tests | ICS: recurrences with EXDATE and a moved occurrence, IANA zones, folded lines, all-day events, durations, ranges and queries, unreadable calendars reported; browsers: Chrome-like and Firefox-like profiles (WAL left open) read from copies, folders, newest-first history, literal `%`/`_` in queries; git: a real repo (status, log with grep, diff and its paging over a 1,000-line patch, show), options refused as revisions and paths; terminal: exit code and output, a timeout ending the process tree, a missing folder |
| `crates/daemon/tests/remote.rs` | Remote mode on a real daemon (loopback TLS): a self-signed certificate made, an API key over `/v1` and `/mcp` with the certificate trusted, `daemon.token` refused, no `/api` or `/shutdown`, a foreign Host and any Origin refused, the minimal `/health`, plain HTTP to the TLS port answered by nothing, an untrusting client refused, the loopback listener unchanged. `remote.rs` unit test: the certificate kept, and made again for new names |
| `crates/daemon/tests/sync.rs` | `sync` on brains written in-process, through a local bare repo: daemon upkeep is not a change but agent work is, a workspace edit is a change and a pull keeps this device's keys and inbox (the removed file kept as a version), workspace files (binary too) travel both ways and one edited while no daemon ran is a change, work after a restore is never imported over, push refused with sessions open while the lock is held, symlinks in the repo checked out as plain files, `--repo` saved only once it clones, fix lines with `--home`, a mistyped import folder named before the running daemon |
| `crates/shim/tests/proxy.rs` | The real `atoma-mcp` against a mock `/mcp` that checks sessions as rmcp does: proxying, wrong token, no daemon (an error, not a hang), a stopped daemon ends the session without an autostart, a restarted one ends it until a new `initialize` (nothing is sent without a session) |
| `apps/desktop/src/lib/logic.test.ts` | vitest (`pnpm test`): live-stream rows, filters and the timeline cap, agent colors and formatting, the terminal (argument splitting, history, which commands stop the daemon, refusals before stopping it), API errors, config.toml edits |
| `apps/desktop/src/lib/phase4.test.ts` | vitest: the Environments, Plugins and webhooks views' logic |
| `apps/desktop/src/lib/phase3.test.ts`, `config.test.ts` | vitest: word and line diffs (Myers, cut-off), the palette's prefixes, ranking and merge, the task board (columns, lease countdowns, the rebase of an edit form onto an agent's newer version), file trees and previews, the brain map's graph (filters, focus, local-day date ranges, live adds and drops, cached and seeded positions); watched folders written into config.toml |
| `apps/desktop/src-tauri` unit tests | `cargo test` there: `/api` path check (the token never reaches `/mcp` or `/shutdown`), daemon lookup, `daemon.addr` trusted only under the lock, SSE parsing, CLI and HTTP errors as what + fix, Claude Desktop config merge/remove (only this install's entry for the uninstaller) and backups, the Run value in a throwaway key |

Helpers in `tests/src/lib.rs` build `atomad` and `atoma-mcp` once per run into
`<target>/atoma-bins` (a separate target dir, so the different feature unification of a
two-package build does not invalidate the workspace build), run daemons in temp homes with the
`hash` embedder, and connect rmcp clients.

## Performance targets (Mission §9) and how they are met

| Target | Approach | Measured (Windows 11, release, 100k memories) |
| --- | --- | --- |
| Cold start < 200 ms | Bind before anything slow; no model load at start; migrations are no-ops after the first run | spawn → `/health` median 21.8 ms (in-process ready 5.5 ms) |
| Search < 50 ms at 100k | FTS5 top-100 without joins + in-RAM int8 KNN + RRF in Rust | p50 26.4 ms, p95 46.1 ms (hash, 200 queries); kinds filter 27.4 ms; bge hybrid p50 33.5 ms (query embed 10.8 ms) |
| Idle RAM < 80 MB | ONNX model (~200 MB) loaded on demand, unloaded when idle with the vector index; the mirror's record compact, SQLite caches dropped after its passes | 21.4 MB with `hash` 3 s after start; 46.8 MB with `hash` once 100k notes are mirrored (restart, settled: 30 s within 1 MB); 234.1 MB with bge + index loaded, 70.9 MB after the unload with 100k notes mirrored |

The bench builds the 100k brain once by bulk SQL with `hash` vectors and caches it in
`target/atoma-bench/`; the mirror's 100k notes are written anew each run (a first start
takes ~2–4 min for that, in the background, and ~450 MB of disk). Known slow paths: a selective filter (e.g. a tag on 1% of rows)
takes the join fallback (~60–75 ms at 100k; 58.3 ms for a tag on ~3%); the first search after a
bulk load builds the vector index (~0.39 s; after a model load it is built before the model counts
as ready).
