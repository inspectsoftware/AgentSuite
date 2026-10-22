# Decisions

Choices made where the spec was silent or where two of its requirements pulled apart. Newest last.

## 2026-10-22 — Phase 1

**Tool names use underscores on the wire (`brain_search`, not `brain.search`).**
The spec asks for `domain.verb`, but Claude Desktop and the Anthropic API reject tool names
outside `^[a-zA-Z0-9_-]{1,64}$`, and Phase 1 is only done when Claude Desktop connects. The
mapping is 1:1 and docs show both forms.

**Ids are short typed rowids: `m42`, `e7`, `l3`, `t9`, `s5`.**
ULIDs/UUIDs cost 10–20 tokens each and models copy them often. A one-letter prefix makes every
id self-describing so `brain_get` takes any of them. AUTOINCREMENT prevents id reuse after purges.
Cost: ids are not globally unique across brains (no sync is planned).

**One choke point: `Brain::call(ctx, tool, json)`.**
Scope checks, rate limits, provenance, audit and timeline live there, so the Phase 2 REST
adapter behaves identically by construction. Tool docs and input schemas also live in the brain
crate, so MCP, REST, `suite_help` and `docs/TOOLS.md` share one source.

**A session is required for every tool except `session_start` and `suite_help`.**
Provenance needs an agent and a session, and the briefing is how a model gets oriented. The error
gives the exact `session_start` call. One extra call is cheaper than anonymous writes.

**`session_start` takes an optional `project`.**
The briefing then includes that project's status and top memories, and memories written in the
session default to that project's entity. Unknown project names are created as project entities.

**Phase 1 auth is one local bearer token (`daemon.token`) plus Host/Origin checks.**
Per-agent tokens and pairing are Phase 2. Until then, an unauthenticated port on 127.0.0.1 would
let any web page in a browser POST to `/mcp` (CSRF / DNS rebinding). The token file sits next to
`brain.db` with the same OS-level protection.

**Embedding model loads lazily and unloads when idle.**
Measured on Windows: bge-small-en-v1.5 (quantized) loads in ~170 ms from cache and embeds a
query in ~11 ms, but the process holds ~280 MB while it is loaded. The idle-RAM target (80 MB)
is only reachable by unloading it after `embed_idle_unload_secs` (default 600). The first search
after an unload pays the load. Search falls back to keyword mode (and says so) while the model
is unavailable. The model is downloaded once from Hugging Face into `models/`; no text ever
leaves the machine.

**Quantized `BGESmallENV15Q` instead of full-precision bge-small.**
Same model, a quarter of the size on disk and in RAM, near-identical retrieval quality.

**`tool.called` events are in the timeline but hidden by default.**
The spec lists "tool called" as a timeline event; recording every search would drown the
briefing's "recent activity", so the briefing and `timeline_query` skip them unless asked.
The full record (with timings) is `audit.log`.

**Agents cannot pin; changes to pinned or human-written memories become proposals.**
Pinned and human facts feed the core layer of every briefing, the most valuable target for
memory poisoning. Agents' edits to them are saved as flagged proposals for the human.

**Forget is capped at 5 items per session.**
The spec requires approval for deleting more than 5 items; approvals arrive with the viewer
(Phase 3). Until then the cap is enforced and the error says so. `restore: true` undoes a forget.

**`next[]` from `session_end` is stored on the session, not as memories.**
Next steps are work items, which become tasks in Phase 2. Until then the briefing shows the
latest sessions' next steps under "Left for you".

**Digests are built mechanically.**
The daemon has no LLM. Daily and auto-close digests list sessions, summaries, memories created
and decisions from the timeline. Good enough to find things; models can write richer summaries
via `session_end`.

**Device migration: code in `inspectsoftware/AgentSuite`, brain data in `inspectsoftware/AgentSuite-brain` (both private).**
The human asked for the repo to carry everything needed to move between devices. Personal
memory never goes into the code repo. `agentsuited export/import` write the brain as text
(JSONL per table, diffable, full fidelity incl. timeline and versions); `agentsuited sync`
commits that export to a local clone of the data repo and pushes/pulls it. Sync is
single-writer migration, not multi-master: rowid ids would collide if two devices wrote at
once, so sync refuses when both sides changed since the last sync and asks for
`--prefer local|remote`. The previous local brain is snapshotted before any import.

**Workspace binaries: `agentsuited` (package `agentsuite-daemon`) and `agentsuite-mcp`
(package `agentsuite-shim`).** The MCP handler library is `agentsuite-mcp-server` so its name
does not collide with the shim binary.

## 2026-10-22 — Phase 1, from building it

**Vector KNN runs on an in-RAM int8 index, not on vec0's KNN query.**
vec0's brute force took 108 ms at 100k memories (150 MB of floats, scalar cosine, no SIMD in
sqlite-vec's build), more than the whole 50 ms search budget. The brain keeps an int8 copy with
a per-vector scale (~40 MB per 100k) and scans it in ~5 ms; vec0 stays the durable store. Cost:
it reads sqlite-vec 0.1's shadow tables for a fast build (row-by-row fallback, ~2.4 s at 100k,
if a future version changes them) and the first search after a load builds it (~0.5 s).

**The keyword arm drops stopwords and ranks without joins.**
Joining every FTS match to its row cost 42 ms vs 14 ms at 100k. Filters are applied to the
ranked ids in one lookup; only a selective filter that keeps too few of many matches pays for
the join (~70 ms). Stopwords are dropped from the FTS query (unless nothing else is left) so
"how is X deployed" ranks on X; the vector arm still sees the whole question.

**Terms in half the brain are left out of the keyword arm.** In a brain of 20k+ memories, a
query term that matches 10k+ rows and at least half of all memories (a single-project brain's
project name, say) is dropped from the memory arm's FTS query unless nothing else is left.
FTS5's bm25 already gives such a term an IDF of ~0, so the ranking barely changes, but scoring
every row it matches took 45–110 ms at 100k. Counting a term's matches first costs ≤ 4 ms.
The vector arm still sees the whole query.

**Vector hits with cosine ≤ 0 do not count.** Otherwise unrelated rows fill the results in
`hash`/offline mode.

**Dedupe merges only within the same trust class.** Untrusted text can never overwrite an
agent's or the human's memory by being similar to it.

**Untrusted titles never travel outside a wrapper.** Timeline summaries and entity pages show
`[untrusted]`; the briefing and prompts leave such memories out. Only `brain_search` and
`brain_get` return the text, always wrapped.

**MCP protocol versions stop at 2025-11-25.** In 2026-07-28 rmcp serves each request
statelessly with a fresh handler, so the per-connection `Ctx` and its brain session would be
lost between calls. Clients that negotiate through `initialize` (Claude Desktop, Claude Code,
rmcp) are unaffected; stateless-only clients wait for per-request sessions (Phase 2).

**The daemon binds before it opens the brain.** A second `agentsuited` started on a busy port
would otherwise auto-close the running daemon's live sessions as "orphans" before noticing the
port is taken. On a busy port it asks `/health` (which now says `"service":"agentsuited"`) and
exits 0 if a daemon answers. On shutdown it closes still-open sessions itself, because MCP
handlers dropped during runtime teardown cannot reliably run their cleanup.

**The shim is a raw JSON-RPC proxy, not an rmcp client.** It forwards methods it has never
heard of, and a 4xx that carries a JSON-RPC body (rmcp answers unknown methods with 404) is
passed through instead of being mistaken for an expired session. Any HTTP answer on `/health`
counts as "something is listening": starting a second daemon on a taken port cannot help.

**Shim autostart detaches cleanly on Windows.** Rust's spawn inherits handles, so the daemon
held Claude Desktop's stdout pipe open for its whole life (the client saw the shim exit 20 s
late). The shim clears the inherit flag on its std handles before spawning.

**Timeline replies omit `item` when the summary already names it, and `suite_help`'s overview
lists one sentence per tool.** Both keep typical replies under 2 KB.

**Tests run the real binaries.** The integration tests build `agentsuited` and
`agentsuite-mcp` and drive them with rmcp clients over HTTP and through the shim, with the
`hash` embedder so they are offline and deterministic. The perf bench builds its 100k brain by
bulk SQL with `hash` vectors (same dimensions as bge, so latency is real) and caches it. Its
text mixes a 440-word domain vocabulary (mildly skewed: the commonest content word is in ~28%
of memories) with long-tail tokens (35k distinct terms in all). A first version drew every word
from the 440 words, putting "build" in 83% of memories; that is what exposed the cost of
high-frequency terms above.
