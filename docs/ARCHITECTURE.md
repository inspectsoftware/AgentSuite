# AgentSuite architecture

Status: Phase 1 (brain core). Sections marked *Phase N* are planned, not built. Where this file
and the code disagree, the code wins and this file is the bug.

## Shape

```
MCP clients ──stdio──► agentsuite-mcp (shim) ──HTTP──┐
MCP clients ──Streamable HTTP (bearer token)─────────┤
                                                     ▼
                     agentsuited  127.0.0.1:7878
                     ├─ /mcp     rmcp Streamable HTTP, one handler per MCP session
                     ├─ /health  version, embedder state, counts, pid (no auth, no content)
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
| `crates/store` (`agentsuite-store`) | Connections (one writer + reader pool), migrations, FTS5 triggers, `ensure_vectors`, `snapshot` |
| `crates/brain` (`agentsuite-brain`) | All domain logic and SQL: sessions + briefing, search, remember, link, forget, get, timeline, embedder, in-RAM vector index, maintenance, audit, tool docs + request schemas |
| `crates/mcp` (`agentsuite-mcp-server`) | rmcp `ServerHandler`: tools/resources/prompts built from `agentsuite-brain` docs + schemas, per-connection `Ctx` |
| `crates/daemon` (`agentsuite-daemon`, bin `agentsuited`) | Config, token, axum router, Host/Origin/token guard, startup and shutdown |
| `crates/shim` (`agentsuite-shim`, bin `agentsuite-mcp`) | Raw stdio ⇄ `/mcp` JSON-RPC proxy (no MCP library); starts the daemon if nothing answers |
| `tests` (`agentsuite-tests`) | End-to-end (real daemon, rmcp clients over HTTP and through the shim), conformance, security, `docs/TOOLS.md` generator, perf bench |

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
| `snapshots/brain-YYYY-MM-DD.db` | Daily `VACUUM INTO` copies, kept 30 days |
| `models/` | Embedding model cache (downloaded once from Hugging Face on first use) |
| `logs/agentsuited.log` | Daemon output when the shim started it |

## Data model

See `crates/store/src/schema.sql`; it is the source of truth. Highlights:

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
    pub fn status(&self) -> Value;   // {"version","embedder","model","memories","entities","sessions_open"}
    pub fn config(&self) -> &Config;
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
for writes → run → record a `tool.called` event (not for `session_start`/`session_end`) and an
`audit.log` line (agent, session, tool, redacted args, ok/error code, bytes, ms) → maybe
append a one-time nudge.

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
| `brain_remember` | `text`, `title?`, `kind?`=fact, `tags?`, `importance?`=3, `entity?`, `untrusted?`, `id?` (update), `dedupe?`=true | `{id,action:created\|updated\|merged\|proposed,…}` |
| `brain_link` | `entities?[{id?,name,kind?,summary?,status?,importance?}]`, `links?[{from,to,rel,note?}]` (from/to: id or entity name) | ids + actions |
| `brain_forget` | `ids[]`, `reason`, `restore?` | per-id result, `budget_left` |
| `timeline_query` | `since?`, `until?`, `agent?`, `entity?`, `session?`, `types?[]`, `limit?`=10, `cursor?` | `{events:[{id,ts,type,agent,summary,item?}],next_cursor?}`; `item` only when the summary does not already name it |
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
   fewer than 100 of many matches.
3. Vector arm: embed the query; KNN (k = 100) over an in-RAM int8 copy of `memory_vec` /
   `entity_vec` (`vindex.rs`), then the same filter lookup. Hits with cosine ≤ 0 are dropped.
4. Fuse with reciprocal rank fusion, `rrf = Σ 1/(60 + rank)`.
5. Boost: `score = rrf × (0.75 + 0.1·importance) × (1 + 0.25·0.5^(age_days/30)) × (pinned ? 1.2 : 1)`.
6. Page (offset cursor `o5`), build a ≤ 200-char snippet around the first query term. Untrusted
   title and snippet are wrapped in `<<untrusted-data …>>` delimiters.

`mode` is `hybrid`, or `keyword` when no embedder is ready (loading, disabled, failed).

The vector index: vec0's own KNN is a scalar brute-force scan (108 ms at 100k). The brain keeps
one int8 code plus a scale per vector in RAM (~40 MB per 100k × 384 dims) and scans it in
~5 ms. vec0 stays the durable store. The index is built from vec0's shadow tables (sqlite-vec
0.1 layout; row-by-row fallback), kept current by the brain's own writes, rebuilt when vec0
holds rowids the brain did not write (bulk loads), and dropped with the model on idle unload.
The first search after a build costs ~0.4–0.6 s at 100k. Dedupe and contradiction checks use
the same index.

## Embeddings

`fastembed` with `BGESmallENV15Q` (bge-small-en-v1.5, quantized, 384 dims) cached under
`models/`. Loaded on a background thread by `start_background` (cold start never waits for it;
the index is warmed after it loads). After an idle unload, the next embed loads it
synchronously. ONNX Runtime allows one environment per process and cannot create another after
the first is dropped, so the brain keeps one environment for the process lifetime and only the
model session is unloaded. A failed load is retried every 10 minutes; meanwhile search runs in keyword mode.
Writes made while it is not ready are embedded later by the backfill job. `hash` is a
deterministic feature-hashing embedder (384 dims) for tests and offline use; `none` disables
vectors.

## Remember: dedupe, review, rate limits

- Dedupe: nearest live memory of the same kind and the same trust class (untrusted vs
  agent/human) with cosine ≥ 0.92 (keyword mode: same kind and same title, case-insensitive)
  is merged: new title/text replace old, tags union, importance max; old row kept in
  `memory_versions`. `digest` never dedupes; `dedupe:false` opts out. Untrusted text can never
  overwrite a trusted memory.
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
activity (last 10 events, excluding `tool.called`) · Left for you (`next` items from recent
sessions) · How to use (4 lines). Each section has a budget and ends with `(+N more: <call>)`
when cut.

`session_end` saves `learned` (default kind `fact`) and `decided` (kind `decision`) through the
remember path, stores `summary` and `next` on the session, emits `session.ended`.

A session that disconnects (MCP session dropped), idles past `session_idle_minutes`, or is
left open across a daemon restart is closed by the daemon: `end_kind = 'auto'`, and if it did
anything, a `digest` memory (the session's agent and id as provenance, plus a `digest.created`
event) built from its timeline events. A `Ctx` notices that its session was auto-closed on the
throttled `last_seen_at` touch (at most every 30 s), so writes within that window still attach
to the closed session.

Nudge: once per session, after 10 tool calls with no writes, a reply gains a one-line reminder to
`brain_remember` and `session_end`.

## Timeline

Event types: `session.started`, `session.ended`, `memory.created`, `memory.updated`,
`memory.merged`, `memory.proposed`, `memory.forgotten`, `memory.restored`, `decision.made`,
`entity.created`, `entity.updated`, `entity.forgotten`, `entity.restored`, `link.created`,
`link.updated`, `link.forgotten`, `link.restored`, `digest.created`, `tool.called`.
`timeline_query` omits `tool.called` unless asked for in `types`. Summaries quote titles up to
60 chars.

Daily digests: for each past day with events and no digest yet (looking back 7 days), the
maintenance job writes a `digest` memory (created by `agentsuite`; tags `digest`,
`YYYY-MM-DD`; importance 2) summarizing sessions, their summaries, memories created and
decisions.

## Maintenance (background, hourly + at start)

Auto-close idle/orphan sessions · daily digests · daily snapshot (`VACUUM INTO`, keep
`snapshot_keep_days`) · purge rows soft-deleted more than `soft_delete_days` ago (memories,
entities, links touching them, their vectors and `memory_versions`; `memories.entity_id` and
`sessions.project_id` are nulled first; events stay) · embedding backfill and failed-load retry
· unload the model after `embed_idle_unload_secs` (checked every 30 s).

## Daemon

- `agentsuited [--bind ADDR] [--home DIR] [--version] [--help]`. Exit 0 after serving, when
  another agentsuited already holds the address, or for help/version; 1 on a startup failure
  (`agentsuited: <what>\nfix: <how>` on stderr); 2 on bad arguments.
- Startup order: data dir → `config.toml` (template on first start; unknown keys warned,
  invalid TOML is an error with line and column) → `daemon.token` → **bind** → `Brain::open` →
  `close_orphan_sessions` → write `daemon.addr` → `start_background` → serve. Binding first
  means a second agentsuited never touches the running one's sessions: on a busy port it
  probes `/health` (1 s) and exits 0 if the holder answers `"service":"agentsuited"`. Logs
  `startup: ready in X ms` (measured from the top of `main`).
- `/health` (no auth): `Brain::status()` plus `"service":"agentsuited"`, `addr`, `pid`. Never
  brain content.
- `/mcp`: rmcp `StreamableHttpService`, stateful, `LocalSessionManager` with keep-alive =
  `session_idle_minutes`, SSE keep-alive 15 s. A middleware runs first and checks, in order:
  `Host` is `127.0.0.1:<port>`, `localhost:<port>` or `[::1]:<port>` (DNS rebinding, 403);
  `Origin`, if present, is `http://127.0.0.1:<port>` or `http://localhost:<port>` (403);
  `Authorization: Bearer <daemon.token>`, compared in constant time (401 with
  `WWW-Authenticate: Bearer`). Every refusal says what to send instead. rmcp's own looser Host
  check stays on underneath.
- Shutdown on Ctrl+C, SIGTERM (Unix) or Ctrl+Break (Windows): cancel rmcp's token, stop axum,
  remove `daemon.addr`, then `close_orphan_sessions` (handlers dropped during runtime teardown
  cannot reliably run their own cleanup).
- Logs go to stderr, filtered by `AGENTSUITE_LOG`, then `RUST_LOG`, else `info,rmcp=warn`.
- Planned, not built (DECISIONS.md, device migration): `agentsuited export | import | sync`.

## Shim (`agentsuite-mcp`)

A raw JSON-RPC proxy on a current-thread tokio runtime, so MCP methods it does not know pass
through untouched. Each stdin line is POSTed to `/mcp` in its own task with the bearer token,
`Mcp-Session-Id` (from the initialize response header) and `MCP-Protocol-Version` (from
`result.protocolVersion`); JSON bodies are written as one line, SSE bodies event by event, by a
single stdout writer. After `notifications/initialized` it opens the GET event stream
(reconnect with backoff, stops on 404/405). On stdin EOF: wait ≤ 5 s for replies, DELETE the
session, exit 0.

- URL: `--url`, else `<home>/daemon.addr`, else config `[server] bind`, else `127.0.0.1:7878`.
  Token: `--token`, else `AGENTSUITE_TOKEN`, else `daemon.token`. Without overrides both are
  re-read on every request, so a daemon started by anyone is picked up.
- Autostart: before the first request and after a refused connection it checks `/health` (1 s;
  any HTTP answer counts as up). If nothing answers it starts `AGENTSUITE_DAEMON_BIN` (strict),
  else `agentsuited` next to its own exe, else on PATH, detached (Windows:
  `DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW`; Unix: own process group),
  output appended to `logs/agentsuited.log`, `--bind` passed when `--url` was given, then polls
  `/health` for ≤ 10 s. On Windows it first clears the inherit flag on its own std handles, or
  the daemon would hold the client's stdout pipe open for its whole life.
- Errors: a 4xx whose body is a JSON-RPC message is forwarded unchanged (rmcp answers unknown
  methods with 404 + JSON-RPC error). Otherwise the shim answers the request itself with code
  -32000 and `"<what>\nfix: <command>"` (401 names the token file; a plain 404 with a session
  means the daemon restarted: reconnect). A failed autostart is remembered, so requests get an
  error in about 1 s instead of hanging.
- stdout carries only JSON-RPC; diagnostics go to stderr.

## Tests (`tests/`)

| File | Covers |
| --- | --- |
| `tests/e2e.rs` | Definition of done (client A over HTTP writes, client B through the shim is briefed and finds it), shim autostart, auto-ended session + digest on disconnect, 4 concurrent writers × 20 memories |
| `tests/conformance.rs` | `tools/list` = the 9 tools; schemas are draft-07 and compile (`jsonschema`), reject unknown args, accept their examples; descriptions ≤ 400 chars with an example; typical replies < 2 KB on a seeded brain; briefing ≤ 6,000 chars; resources and prompts |
| `tests/security.rs` | 401/403 guards, untrusted wrapping and delimiter break-out, untrusted text kept out of the core/profile/entity pages, no agent pinning, pinned → proposal, forget budget, revoked scope, hostile query/filter strings, audit log redaction. Path traversal (`files.*`) is Phase 2 and plugin sandboxing Phase 4 |
| `tests/tools_md.rs` | Renders `docs/TOOLS.md`; fails when stale (`UPDATE_TOOLS_MD=1` rewrites) |
| `tests/model.rs` | Ignored (downloads the model): the real bge model reloads after an idle unload |
| `benches/perf.rs` | The performance targets below (`cargo bench -p agentsuite-tests`) |

Helpers in `tests/src/lib.rs` build `agentsuited` and `agentsuite-mcp` once per run into
`<target>/agentsuite-bins` (a separate target dir, so the different feature unification of a
two-package build does not invalidate the workspace build), run daemons in temp homes with the
`hash` embedder, and connect rmcp clients.

## Performance targets (Mission §9) and how they are met

| Target | Approach | Measured (Windows 11, release, 100k memories) |
| --- | --- | --- |
| Cold start < 200 ms | Bind before anything slow; no model load at start; migrations are no-ops after the first run | spawn → `/health` median 23–25 ms (in-process ready 5 ms) |
| Search < 50 ms at 100k | FTS5 top-100 without joins + in-RAM int8 KNN + RRF in Rust | p50 27 ms, p95 44 ms (hash, 200 queries); kinds filter 30 ms; bge hybrid p50 35 ms (query embed 12 ms) |
| Idle RAM < 80 MB | ONNX model (~200 MB) loaded on demand, unloaded when idle with the vector index | 23 MB with `hash`; 144 MB with bge + index loaded, 74 MB after the unload |

The bench builds the 100k brain once by bulk SQL with `hash` vectors and caches it in
`target/agentsuite-bench/`. Known slow paths: a selective filter (e.g. a tag on 1% of rows)
takes the join fallback (~60–75 ms at 100k); the first search after a model load or bulk load
builds the vector index (~0.5 s).
