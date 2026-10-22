# AgentSuite architecture

Status: Phase 1 (brain core) plus the viewer API and live events, the desktop app and the
Windows installer (`docs/DESKTOP.md`). Sections marked *Phase N* are planned, not built. Where
this file and the code disagree, the code wins and this file is the bug.

## Shape

```
MCP clients ──stdio──► agentsuite-mcp (shim) ──HTTP──┐
MCP clients ──Streamable HTTP (bearer token)─────────┤
                                                     ▼
                     agentsuited  127.0.0.1:7878
                     ├─ /mcp     rmcp Streamable HTTP, one handler per MCP session
                     ├─ /health  version, embedder state, counts, pid (no auth, no content)
                     ├─ /shutdown  POST, same guard as /mcp (agentsuited stop)
                     ├─ /api     viewer API for the desktop app, same guard; /api/events SSE
                     └─ (Phase 2: /v1 REST, /v1/events SSE, /ws)
                              │  thin adapter: tool name + JSON args
                              ▼
                     Brain::call(ctx, tool, args)   ← the one choke point
                     scope check · rate limit · provenance · audit · timeline
                              │
                     agentsuite-store (SQLite WAL, FTS5, sqlite-vec)
```

One daemon owns `brain.db`. Adapters (MCP now, REST in Phase 2) never touch SQL and never
implement policy: they turn a request into `Brain::call(&mut ctx, tool_name, json_args)` and
render the `Reply`. Humans may still open `brain.db` with SQLite tools while the daemon runs
(WAL); the tests do this to revoke scopes and pin memories.

## Crates (Phase 1)

| Crate (package) | Role |
| --- | --- |
| `crates/core` (`agentsuite-core`) | `ItemId`, kinds (`MemoryKind`, `EntityKind`, `LinkRel`, `Source`), `Error` with `fix`, timestamps, paths, untrusted delimiters |
| `crates/store` (`agentsuite-store`) | Connections (one writer + reader pool), migrations, FTS5 triggers, `ensure_vectors`, `vec_chunks` (bulk read of vec0's chunk tables), `snapshot` |
| `crates/brain` (`agentsuite-brain`) | All domain logic and SQL: sessions + briefing, search, remember, link, forget, get, timeline, embedder, in-RAM vector index, maintenance, audit, tool docs + request schemas, the human's lists and edits (`human.rs`), live events (`live.rs`) |
| `crates/mcp` (`agentsuite-mcp-server`) | rmcp `ServerHandler`: tools/resources/prompts built from `agentsuite-brain` docs + schemas, per-connection `Ctx` |
| `crates/daemon` (`agentsuite-daemon`, bin `agentsuited`) | Config, token, home lock, axum router, Host/Origin/token guard, startup and shutdown, viewer API (`api.rs`); `stop`, `export`/`import`/`restore` (`transfer.rs`), `sync` (`sync.rs`, git CLI) |
| `crates/shim` (`agentsuite-shim`, bin `agentsuite-mcp`) | Raw stdio ⇄ `/mcp` JSON-RPC proxy (no MCP library); starts the daemon if nothing answers |
| `tests` (`agentsuite-tests`) | End-to-end (real daemon, rmcp clients over HTTP and through the shim), conformance, security, `docs/TOOLS.md` generator, perf bench |
| `apps/desktop` (`agentsuite-desktop`, bin `AgentSuite`) | Tauri 2 + SvelteKit app; not a workspace member (own lockfile), uses `agentsuite-core` for paths. Its Rust side proxies `/api` with the token, bridges `/api/events`, runs the CLI hidden and connects Claude. `installer/AgentSuite.iss` packs it with the two binaries. Contract: `docs/DESKTOP.md` |

Later phases add `perms`, `api`, `envs`, `plugins`, `watcher` as the spec's layout shows.

## On disk

`AGENTSUITE_HOME` if set, else `%APPDATA%\AgentSuite` (Windows) or `~/.agentsuite`
(`agentsuite_core::paths`).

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
| `sync/` | Clone of the data repo used by `agentsuited sync` (only exports; safe to delete) |
| `sync-state.json` | `{repo, content_hash, last_event, synced_at}` of the last successful sync (`last_event`: the brain's highest `events.id` then); outside `brain.db`, so a sync that pushes never writes the database of a running daemon. `import` and `restore` delete it |
| `models/` | Embedding model cache (downloaded once from Hugging Face on first use) |
| `logs/agentsuited.log` | Daemon output when the shim started it |

## Data model

See `crates/store/src/schema.sql` and the migrations after it (`migration2.sql`: `end_kind` may be
`human`, and a partial index makes the flagged count in every status cheap); they are the source
of truth. Highlights:

- Ids are rowids shown with a prefix: `m42` memory, `e7` entity, `l3` link, `t9` timeline event,
  `s5` session. Agents are slugs (`claude-code`); `human` is reserved; daemon-written digests
  use `agentsuite`.
- Every memory/entity/link row has provenance (`created_by`, `session_id`, `created_at`,
  `updated_by`, `updated_at`, `version`) and soft-delete columns.
- Before any update, the old memory/entity row is copied as JSON into `memory_versions`
  (`item_id` = `m42`/`e7`).
- Core layer = memories with kind `profile`/`preference`/`focus` or `pinned = 1`, not deleted,
  not `source = 'untrusted'`, not flagged (`review IS NULL`).
- `events` is append-only (triggers reject UPDATE/DELETE).
- `memory_vec` / `entity_vec` are `vec0` tables keyed by rowid, created by
  `Store::ensure_vectors(model, dims)`; changing the model drops them and the brain re-embeds.

## Brain service API (`agentsuite-brain`)

```rust
#[derive(Clone, Serialize, Deserialize)] #[serde(default)]
pub struct Config {
    pub embedding_model: String,     // "bge-small-en-v1.5" (default) | "hash" (tests/offline) | "none"
    pub embed_idle_unload_secs: u64, // 600: drop the ONNX model (and the vector index) after this long unused
    pub writes_per_minute: u32,      // 60 per session
    pub forgets_per_session: u32,    // 5; more needs human approval (Phase 3 viewer)
    pub snapshot_keep_days: u32,     // 30
    pub soft_delete_days: u32,       // 30
    pub session_idle_minutes: u32,   // 120: open sessions idle longer are auto-closed with a digest
}

#[derive(Clone)] pub struct Brain(/* Arc<Inner> */);   // Send + Sync
impl Brain {
    pub fn open(home: &Path, cfg: Config) -> Result<Brain>;  // fast: store, migrations, audit file; never loads ONNX
    pub fn start_background(&self);                          // once: model load thread + maintenance thread (Weak refs)
    pub fn call(&self, ctx: &mut Ctx, tool: &str, args: Value) -> Result<Reply>; // "brain.search" == "brain_search"
    pub fn briefing(&self, ctx: &Ctx) -> Result<String>;     // ≤ 6,000 chars; also agentsuite://briefing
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
}

pub struct Ctx { … }   // one per MCP connection: Ctx::new(Some("client/version")); session_id(), agent_id(), scopes(), project_id()
pub enum Reply { Text(String), Json(Value) }   // render(): Markdown as is, JSON compact
pub const INSTRUCTIONS: &str;                  // ≤ 600 chars, for MCP initialize
pub fn tools() -> Vec<ToolDoc>;   // name, title, description (≤ 400 chars, ends "Example: <call>"), example, help, input_schema, read_only, destructive
pub fn prompts() -> Vec<PromptDoc>;  pub fn resources() / resource_templates() -> Vec<ResourceDoc>;
pub fn hash_embed(text) / memory_embed_text(..) / entity_embed_text(..);  // for bulk loaders (bench)
```

`Brain::call` does, in order: look up the tool and deserialize args (`deny_unknown_fields`;
teaching error with the tool's example on mismatch) → require a session (all tools except
`session_start` and `suite_help`) → scope check (`brain:read` / `brain:write`) → rate limit
for writes → run → record a `tool.called` event (not for `session_start`/`session_end`/
`session_note`, which have events of their own) and an `audit.log` line (agent, session, tool,
redacted args, ok/error code, bytes, ms) → send a live `call` event → maybe append a one-time
nudge.

Blocking: SQLite and ONNX are synchronous; async adapters call `Brain::call` inside
`tokio::task::spawn_blocking`.

## MCP surface (Phase 1)

Wire names use underscores (`brain_search`), see DECISIONS.md. The spec's `domain.verb` names
map 1:1 (`brain.search` → `brain_search`) and are accepted by `Brain::call`. Full reference:
`docs/TOOLS.md`, generated from `tools()` by `tests/tests/tools_md.rs`.

| Tool | Args | Returns |
| --- | --- | --- |
| `session_start` | `agent_name`, `model`, `purpose?`, `project?` (id or name; created as a project if new) | Markdown briefing, ≤ 6,000 chars |
| `session_end` | `summary`, `learned?[]`, `decided?[]`, `next?[]` (items: string or `{text,title?,kind?,tags?,importance?,entity?}`) | ids saved |
| `brain_search` | `query`, `kinds?`, `tags?`, `entity?`, `agent?`, `since?`, `include_entities?`=true, `limit?`=5 (≤25), `cursor?` | `{results:[{id,kind,title,snippet,score,entity?}],mode,next_cursor?}` |
| `brain_get` | `id`, `links?`, `history?`, `version?` | Full item (memory, entity, link, event, session) |
| `brain_remember` | `text`, `title?`, `kind?`=fact, `tags?`, `importance?`=3, `entity?`, `untrusted?`, `id?` (update), `dedupe?`=true | `{id,action:created\|updated\|merged\|proposed,note?,similar?}` |
| `brain_link` | `entities?[{id?,name,kind?,summary?,status?,importance?}]`, `links?[{from,to,rel,note?}]` (from/to: id or entity name) | ids + actions |
| `brain_forget` | `ids[]`, `reason`, `restore?` | per-id result, `budget_left` |
| `timeline_query` | `since?`, `until?`, `agent?`, `entity?`, `session?`, `types?[]`, `limit?`=10, `cursor?` | `{events:[{id,ts,type,agent,summary,item?}],next_cursor?}`; `item` only when the summary does not already name it |
| `session_note` | `text` (1-500 chars) | `{"ok":true}`; a `note` event the human sees live (counts toward the write limit) |
| `suite_help` | `tool?` | Markdown: overview (first sentence per tool), or one tool's full docs and examples |

Resources: `agentsuite://briefing`, `agentsuite://profile`, templates `agentsuite://project/{id}`
and `agentsuite://entity/{id}` (id or percent-encoded name), all `text/markdown`. Prompts:
`resume-project(project)`, `daily-review`, `handoff`.

Responses are compact JSON (no pretty-printing) except briefing/help (Markdown). Typical
responses stay under 2 KB (checked by `tests/tests/conformance.rs`); lists paginate with an
opaque `cursor`.

Tool errors are tool results with `isError: true` and text `"<what went wrong>\nfix: <exact
call>"`, never JSON-RPC errors. Resources and prompts have no `isError`, so their failures are
JSON-RPC errors (`-32002` not found, `-32602` bad argument, `-32603` other) whose message carries
the same `fix:` line.

Protocol versions: 2024-11-05 through 2025-11-25 (`LATEST_WITH_INITIALIZE`). The stateless
2026-07-28 mode has no per-connection state to hang a brain session on, so it is not offered
until sessions can travel per request (Phase 2).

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
(`agentsuite_store::vec_chunks`, sqlite-vec 0.1 layout; row-by-row fallback), kept current by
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
- Writes per session per rolling minute are capped (`writes_per_minute`); the error says how
  long to wait.
- `untrusted: true` stores `source = 'untrusted'`: never in the core layer or profile, always
  returned wrapped. Timeline summaries and entity pages show `[untrusted]` instead of its
  title; the briefing's project section and prompts leave it out.

`brain_link`: an entity matched by name keeps its stored spelling (only an explicit `id`
renames it); `kind` is needed only to create, and a name lookup without `kind` searches all
kinds, projects winning ties.

## Sessions and the briefing

`session_start` registers the agent (default scopes `brain:read brain:write`, granted only on
first registration), opens a session, emits `session.started`, and returns the briefing (hard
cap 6,000 chars ≈ 1,500 tokens): header (session id, agent, scopes, search mode) · Core ·
Project (when given: status + top memories) · Active projects (one-line status) · Recent
activity (last 10 events, excluding `tool.called`, the caller's own session, and the creation
of memories the Project section lists) · Left for you (per project, the `next` list of its
latest ended session that left one, so a newer list replaces older ones; sessions without a
project count on their own; the focused project first; each line labelled
`(project · sN agent, MM-DD)`; only the 200 latest handoffs are looked at) · How to use (4
lines). Each section has a budget and ends with `(+N more: <call>)` when cut. The
`resume-project` prompt shows only its project's handoff.

`session_end` saves `learned` (default kind `fact`) and `decided` (kind `decision`) through the
remember path, stores `summary` and `next` on the session, emits `session.ended`, all in one
transaction. Its UPDATE needs `ended_at IS NULL`; if the session was closed meanwhile, nothing
is saved and the call is refused.

A session that disconnects (MCP session dropped), idles past `session_idle_minutes`, or is
left open across a daemon restart is closed by the daemon: `end_kind = 'auto'`, and if it did
anything, a `digest` memory (the session's agent and id as provenance, plus a `digest.created`
event) built from its timeline events. The human can end one from the app (`end_kind =
'human'`, same digest). A `Ctx` re-checks its session on the throttled `last_seen_at` touch (at
most every 30 s), and at once after any close (a counter every close bumps), so the agent's
next call after a human end is refused with "the human ended session sN in the AgentSuite
app".

Nudge: once per session, after 10 tool calls with no writes, a reply gains a one-line reminder to
`brain_remember` and `session_end`.

## Timeline

Event types: `session.started`, `session.ended`, `memory.created`, `memory.updated`,
`memory.merged`, `memory.proposed`, `memory.forgotten`, `memory.restored`, `decision.made`,
`entity.created`, `entity.updated`, `entity.forgotten`, `entity.restored`, `link.created`,
`link.updated`, `link.forgotten`, `link.restored`, `digest.created`, `tool.called`, `note`.
`timeline_query` omits `tool.called` and `note` unless asked for in `types`; the briefing, entity
pages, prompts and digests leave both out. Summaries quote titles up to 60 chars.

Daily digests: for each past day with events (other than `tool.called`, `note` and
`digest.created`, or a running daemon would digest its own digests every day) and no digest yet (looking back 7
days), the maintenance job writes a `digest` memory (created by `agentsuite`; tags `digest`,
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

- `agentsuited [--bind ADDR] [--home DIR]` serves; `agentsuited stop | export DIR | import DIR
  [--yes] | sync [--repo URL] [--prefer local|remote] | restore SNAPSHOT [--yes]` (each with `--home`) are one-shot
  commands; no argument-parser crate. Exit 0 after serving, when another agentsuited already
  serves this home or holds the address, or for help/version; 1 on a failure
  (`agentsuited: <what>\nfix: <how>` on stderr); 2 on bad arguments. Fix lines that name an
  `agentsuited` command add `--home "<home>"` when the home is not the default one.
- Startup order: **home lock** (`daemon.lock`; if held and `daemon.addr` exists: print
  `agentsuited is already running for this home (<addr>)` and exit 0; held without
  `daemon.addr`, i.e. by an import or sync or a daemon still opening the brain: retry every
  100 ms for up to 60 s, then exit 1 with a fix) → `config.toml` (template on first start;
  unknown keys warned, invalid TOML is an error with line and column) → `daemon.token` → **bind** →
  `Brain::open` → `close_orphan_sessions` → write `daemon.addr` → `start_background` → serve.
  The lock means a second agentsuited never touches the running one's brain (it would close
  live sessions as "orphans"). The OS releases it when the process exits, after every
  background thread is gone. A daemon of another home on the same port is caught at bind: it
  probes `/health` (1 s) and exits 0 if the holder answers `"service":"agentsuited"`. Logs
  `startup: ready in X ms` (measured from the top of `main`).
- `/health` (no auth): `Brain::status()` plus `"service":"agentsuited"`, `addr`, `pid`. Never
  brain content.
- `/api/*`: the viewer API (section above), behind the same guard as `/mcp`.
- `/mcp`: rmcp `StreamableHttpService`, stateful, `LocalSessionManager` with keep-alive =
  `session_idle_minutes`, SSE keep-alive 15 s. A middleware runs first and checks, in order:
  `Host` is `127.0.0.1:<port>`, `localhost:<port>` or `[::1]:<port>` (DNS rebinding, 403);
  `Origin`, if present, is `http://127.0.0.1:<port>` or `http://localhost:<port>` (403);
  `Authorization: Bearer <daemon.token>`, compared in constant time (401 with
  `WWW-Authenticate: Bearer`). Every refusal says what to send instead. rmcp's own looser Host
  check stays on underneath.
- Shutdown on Ctrl+C, SIGTERM (Unix), Ctrl+Break (Windows) or `POST /shutdown`: cancel rmcp's
  token, stop axum, remove `daemon.addr`, then `close_orphan_sessions` (handlers dropped during
  runtime teardown cannot reliably run their own cleanup). `/shutdown` sits behind the `/mcp`
  guard (Host, Origin, bearer token).
- `stop`: if the home lock is free, "not running" (exit 0). Else `POST /shutdown` to
  `daemon.addr` with the token (raw HTTP/1.1 over tokio, no client crate), then poll the lock
  for up to 10 s.
- Logs go to stderr, filtered by `AGENTSUITE_LOG`, then `RUST_LOG`, else `info,rmcp=warn`.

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
- `POST /api/sync` runs `sync` with `push_only`: an import (the repo's brain is newer) is a 409
  with fix `stop the daemon, then agentsuited sync`; one sync at a time. `PUT /api/config`
  validates TOML (line and column), types and the embedding model before writing (atomically);
  changes apply on restart. `GET /api/log` reads the last 1 MB of `logs/agentsuited.log`.

## Export, import, sync, restore (device migration)

`export DIR` writes `DIR/brain/`:

- `<table>.jsonl` for `agents`, `permissions`, `entities`, `sessions`, `memories`,
  `memory_versions`, `links`, `events`, `meta`: one JSON object per row with every column,
  keys in column order, rows by primary key, newline-terminated UTF-8. Not exported:
  `memory_vec` / `entity_vec` (derived; see import), FTS tables (rebuilt by triggers), SQLite
  internals, and meta `embed_model`. Each file is hashed as it is written, so memory stays flat
  at any size.
- `manifest.json`: `{"format":1,"schema_version","exported_at","host","counts":{table:n},
  "content_hash"}`. `content_hash` is the sha256 of the `sha256sum`-style listing
  (`<sha256>  <table>.jsonl`, one line each) of the table files in the order above. The
  manifest is not covered, so two exports of an unchanged brain differ only in
  `exported_at`/`host`.
- Reads through a read-only connection in one transaction: consistent, and fine while the
  daemon runs (WAL).

`import DIR [--yes]` reads `DIR/brain/manifest.json` first (a mistyped folder is named before
the daemon has to stop), then needs the home lock (daemon stopped). It checks the manifest
(format, `schema_version` ≤ this build's `agentsuite_store::SCHEMA_VERSION`, `content_hash`),
refuses a brain with memories or entities unless `--yes`, snapshots `brain.db` to
`snapshots/pre-import-<time>.db`, and builds `brain.db.import` beside it: `Store::open` for the
schema, then every row with its id, in the table order above (foreign-key safe), in one
transaction (the events triggers only block UPDATE/DELETE). The AUTOINCREMENT high-water marks
of memories, entities and links are recovered from the timeline's `item_id`s, so an id purged
on the old device is never reused. If the old brain had vectors (`embed_model`), the new file
gets the same vector tables, and the old vectors of the memories (same title, text, tags) and
entities (same name, summary) the import leaves unchanged are copied over in one pass over
vec0's chunk tables (`vec_chunks`; an unknown layout is logged and everything is re-embedded).
Then it deletes the old `-wal`/`-shm`, renames the new file over `brain.db` and deletes
`sync-state.json`: its `last_event` no longer describes this brain, so the next sync that finds a
brain on both sides asks (`--prefer`) instead of importing over later work. The next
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
   the clone's `brain/manifest.json` (none if absent). Last hash and `last_event`:
   `sync-state.json`, if it is for this repo.
4. Decide. Equal: up to date. Both empty: nothing to do. Remote empty, or only local changed
   (last = remote): push. Local empty, or only remote changed (last = local): import. Both
   differ from last: count this device's events after `last_event`, leaving out the daemon's
   upkeep (`tool.called`, `session.started`, `digest.created`, and `session.ended` of
   auto-closed sessions; purges and `last_seen_at` touches write no event). None: import, since
   the repo's brain loses nothing of this one. Otherwise, or never synced with data on both
   sides: refuse with both sides' counts and the first 3 local changes unless `--prefer`
   (local: push on top of the pulled history, never a force-push; remote: import, after the
   snapshot).
   - Push: refused while the home lock is held (daemon running) and sessions are open, naming
     each one: how they end (summary, learned, next) would stay on this device. Without a
     daemon, open sessions are crash leftovers that its next start closes. Then replace `brain/`
     in the clone, delete and write `.gitattributes` (`* -text`: Git for Windows'
     `core.autocrlf` would rewrite line endings and break the hash; deleting first means a
     planted link is never written through), `add -A`, `commit -m "sync: <host> <exported_at>
     (<n> memories)"` (as `AgentSuite <agentsuite@localhost>` when git has no identity),
     `push -u origin HEAD`. Pushing over a brain this device never had prints the commit that
     keeps the replaced brain and the commands to restore it.
   - Import: needs the home lock ("agentsuited stop, then agentsuited sync"), then runs
     `import` from the clone.
5. Write `sync-state.json` (after an import, `last_event` is the imported brain's; the import
   itself deleted the old one). Git failures carry git's stderr plus a fix line.

`restore SNAPSHOT [--yes]` needs the home lock (daemon stopped). `SNAPSHOT` is a file name in
`snapshots/` (path separators and `..` are refused). Like `import`, it refuses a brain with
memories or entities unless `--yes`, snapshots `brain.db` to `pre-import-<time>.db`, copies the
snapshot to `brain.db.import`, opens it (proves it is a brain, migrates an older schema), deletes
the old `-wal`/`-shm`, renames it over `brain.db` and deletes `sync-state.json` (a restore rewinds
the events table, so the last sync's `last_event` would hide the writes after it). The snapshot
itself stays.

## Shim (`agentsuite-mcp`)

A raw JSON-RPC proxy on a current-thread tokio runtime, so MCP methods it does not know pass
through untouched. Each stdin line is POSTed to `/mcp` in its own task with the bearer token,
`Mcp-Session-Id` (from the initialize response header) and `MCP-Protocol-Version` (from
`result.protocolVersion`); JSON bodies are written as one line, SSE bodies event by event, by a
single stdout writer. After `notifications/initialized` it opens the GET event stream
(reconnect with backoff; stops on 404/405 and when the session ends). On stdin EOF: wait ≤ 5 s
for replies, DELETE the session (if it still has one), exit 0.

- URL: `--url`, else `<home>/daemon.addr` while another process holds `daemon.lock` (a stale
  one is deleted under the lock), else config `[server] bind`, else `127.0.0.1:7878`. Token:
  `--token`, else `AGENTSUITE_TOKEN`, else `daemon.token`. Without overrides both are re-read on
  every request, so a daemon started by anyone is picked up. Without `--url` nothing is sent
  unless this home's daemon holds the lock: a program now listening at a killed daemon's
  address, or at the default one, never gets the token or a request.
- Autostart: before the first request, and after a refused connection while it holds no MCP
  session (or for `initialize`), it checks `/health` (1 s; any HTTP answer counts as up, but
  without `--url` only from this home's daemon). If that fails it starts
  `AGENTSUITE_DAEMON_BIN` (strict), else `agentsuited` next to its own exe, else on PATH,
  detached (Windows: `DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW`; Unix: own
  process group), output appended to `logs/agentsuited.log`, `--bind` passed when `--url` was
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

The `agentsuite-tests` package (`tests/`):

| File | Covers |
| --- | --- |
| `tests/e2e.rs` | Definition of done (client A over HTTP writes, client B through the shim is briefed and finds it), shim autostart, auto-ended session + digest on disconnect, 4 concurrent writers × 20 memories |
| `tests/conformance.rs` | `tools/list` = the 10 tools; schemas are draft-07 and compile (`jsonschema`), reject unknown args, accept their examples; descriptions ≤ 400 chars with an example; typical replies < 2 KB on a seeded brain; briefing ≤ 6,000 chars; resources and prompts |
| `tests/security.rs` | 401/403 guards, untrusted wrapping and delimiter break-out, untrusted text kept out of the core/profile/entity pages, no agent pinning, pinned → proposal, forget budget, revoked scope, hostile query/filter strings, audit log redaction. Path traversal (`files.*`) is Phase 2 and plugin sandboxing Phase 4 |
| `tests/tools_md.rs` | Renders `docs/TOOLS.md`; fails when stale (`UPDATE_TOOLS_MD=1` rewrites) |
| `tests/sync.rs` | Two temp homes as two devices and a local bare repo: push; a fresh device imports and finds the memory, re-embedded; both-changed refusal; `--prefer remote` with snapshot; sync/import while the daemon runs; deterministic export, `--yes`, round trip, tampered exports; `stop` releases the lock; one daemon per home. git runs with `core.autocrlf = true` and no identity; skipped without git |
| `tests/model.rs` | Ignored (downloads the model): the real bge model reloads after an idle unload; different facts it scores as high as paraphrases (staging vs production, Alice vs Bob, 0.93) stay separate memories and the reply names the similar one |
| `benches/perf.rs` | The performance targets below (`cargo bench -p agentsuite-tests`) |

Each crate also tests itself (unit tests next to the code, plus):

| File | Covers |
| --- | --- |
| `crates/brain/tests/brain.rs` | Every tool through `Brain::call` with temp homes and the `hash` embedder: dedupe within a project only, similar memories kept and named, proposals and contradiction flags, untrusted wrapping, search filters, briefing sections and cap, maintenance (snapshots and their pruning, digests, purge), audit redaction, rate limits |
| `crates/brain/tests/perf.rs` | Ignored: `brain_search` latency at 100k memories (release, by hand) |
| `crates/mcp/tests/mcp.rs` | The MCP surface through an rmcp client over an in-process pipe; dropping the client auto-ends the session |
| `crates/daemon/tests/daemon.rs` | `agentsuited` as a process: startup files, `/health`, the `/mcp` guards, a real MCP client, waiting while an import holds the lock, a second daemon on the same address, bad config |
| `crates/daemon/tests/api.rs` | `/api` on a real daemon: 401/403 on every route, each route's answer and a bad input, SSE `call`/`session`/`note`/human `event` after real MCP calls and `stop` with a stream open, sync from the API pushes and refuses an import (409), `restore` (needs `--yes`, refuses bad names and a running daemon, snapshots first) |
| `crates/brain/tests/human.rs` | Live events (calls, events, notes, sessions; none for a rolled-back write), human edits (version, event, audit, proposals after, clearing a flag, revert, forget/restore), human session end with digest, lists, paging and snapshots |
| `crates/daemon/tests/sync.rs` | `sync` on brains written in-process, through a local bare repo: daemon upkeep is not a change but agent work is, work after a restore is never imported over, push refused with sessions open while the lock is held, symlinks in the repo checked out as plain files, `--repo` saved only once it clones, fix lines with `--home`, a mistyped import folder named before the running daemon |
| `crates/shim/tests/proxy.rs` | The real `agentsuite-mcp` against a mock `/mcp` that checks sessions as rmcp does: proxying, wrong token, no daemon (an error, not a hang), a stopped daemon ends the session without an autostart, a restarted one ends it until a new `initialize` (nothing is sent without a session) |
| `apps/desktop/src/lib/logic.test.ts` | vitest (`pnpm test`): live-stream rows, filters and the timeline cap, agent colors and formatting, the terminal (argument splitting, history, which commands stop the daemon, refusals before stopping it), API errors, config.toml edits |
| `apps/desktop/src-tauri` unit tests | `cargo test` there: `/api` path check (the token never reaches `/mcp` or `/shutdown`), daemon lookup, `daemon.addr` trusted only under the lock, SSE parsing, CLI and HTTP errors as what + fix, Claude Desktop config merge/remove (only this install's entry for the uninstaller) and backups, the Run value in a throwaway key |

Helpers in `tests/src/lib.rs` build `agentsuited` and `agentsuite-mcp` once per run into
`<target>/agentsuite-bins` (a separate target dir, so the different feature unification of a
two-package build does not invalidate the workspace build), run daemons in temp homes with the
`hash` embedder, and connect rmcp clients.

## Performance targets (Mission §9) and how they are met

| Target | Approach | Measured (Windows 11, release, 100k memories) |
| --- | --- | --- |
| Cold start < 200 ms | Bind before anything slow; no model load at start; migrations are no-ops after the first run | spawn → `/health` median 23.5 ms (in-process ready 5.2 ms) |
| Search < 50 ms at 100k | FTS5 top-100 without joins + in-RAM int8 KNN + RRF in Rust | p50 21.7 ms, p95 32.9 ms (hash, 200 queries); kinds filter 29.2 ms; bge hybrid p50 37.5 ms (query embed 11.3 ms) |
| Idle RAM < 80 MB | ONNX model (~200 MB) loaded on demand, unloaded when idle with the vector index | 23.7 MB with `hash`; 176 MB with bge + index loaded, 63 MB after the unload |

The bench builds the 100k brain once by bulk SQL with `hash` vectors and caches it in
`target/agentsuite-bench/`. Known slow paths: a selective filter (e.g. a tag on 1% of rows)
takes the join fallback (~60–75 ms at 100k; 63.5 ms for a tag on ~3%); the first search after a
bulk load builds the vector index (~0.35 s; after a model load it is built before the model counts
as ready).
