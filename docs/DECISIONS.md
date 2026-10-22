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
Cost: ids are not globally unique across brains (sync moves one brain between devices; it never
merges two).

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
Next steps are work items, which become tasks in Phase 2. Until then the briefing shows, under
"Left for you", each project's newest `next[]`, which replaces that project's earlier ones, so
finished steps drop out instead of repeating in every briefing.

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

**Dedupe merges only within the same trust class and the same entity.** Untrusted text can
never overwrite an agent's or the human's memory by being similar to it, and a near-identical
fact about another project (its test command, say) never overwrites that project's memory.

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

## 2026-10-22 — Device migration, from building it

**One daemon per home, by an OS file lock.** `agentsuited` takes `daemon.lock`
(`File::try_lock`) before anything else and keeps it until its process exits, so a background
thread finishing a write can never race an import that `agentsuited stop` let through. The
busy-port probe stays for a daemon of another home on the same port.

**`stop` is an HTTP call, not a signal.** `POST /shutdown` behind the `/mcp` guard (token,
Host, Origin) runs the same graceful shutdown as Ctrl+C on every OS; Windows has no SIGTERM
for a detached process. `stop` then waits for the lock, which is the real "it is gone".

**The content hash is a hash of a `sha256sum` listing.** Hashing the concatenated files
would let a row move between tables without changing the hash. The listing form is also
checkable by hand with `sha256sum` in the table order.

**Sync state lives in `sync-state.json`, not in `brain.db`,** so a sync that only pushes never
writes the database under a running daemon, and an import cannot carry another device's state.

**Sync commits carry `.gitattributes` `* -text`.** Git for Windows enables `core.autocrlf`
system-wide; without this a Windows checkout rewrote the JSONL line endings and every import
failed its hash check. The test runs git with `autocrlf = true` for that reason.

**Before pulling, the sync clone is reset to its upstream; without one it is cloned again.**
The clone only ever holds exports. A failed push left a local commit that a later sync would
have read as the repo's brain (a false "both changed"); a failed first push left a clone with
no upstream. Both are regenerated from `brain.db`, so throwing them away loses nothing.

**Sync commits as `AgentSuite <agentsuite@localhost>` when git has no identity.** A fresh
device often has none, and these are machine commits; a configured identity is used as is.

**Import recovers AUTOINCREMENT high-water marks from the timeline.** `sqlite_sequence` is a
SQLite internal and is not exported, so after an import a new memory could take the id of one
purged earlier that old events still name. Every creation is in `events.item_id`, so import
sets each sequence to the highest id the table or the timeline has seen.

**The CLI stays hand-parsed.** Four subcommands and five flags do not justify an argument
parser crate; misplaced flags are rejected by name.

## 2026-10-22 — From the Phase 1 review

**Dedupe merges only near-identical text (cosine ≥ 0.97); 0.90–0.97 is reported, not merged.**
bge-small scores different facts ("the staging database is reset on Sunday" vs "the production
database ...", Alice vs Bob) at 0.93, as high as real paraphrases, and the old 0.92 threshold
silently replaced the first fact. Rewordings of one fact measured 0.96–0.99; from 0.97 they still
merge. A new
memory within 0.90 of others is kept, and the reply lists them under `similar` with the calls
that merge by hand: a duplicate costs a little noise, a wrong merge loses a fact.

**What the daemon does on its own is not a change for sync.** A device left running closes
idle sessions, writes digests and purges, which changed its export hash, so every switch
looked like "both changed". `sync-state.json` keeps the highest event id at the last sync;
sync counts only later events an agent caused (not `tool.called`, `session.started`,
`digest.created` or the end of an auto-closed session). The events table is append-only and
every agent write logs one, so this misses nothing an agent did; diffing two exports would cost
an export of the old commit per sync. A restore or import rewinds that table (a restored brain
reuses event ids), so both delete `sync-state.json`: the next sync with a brain on both sides
then asks for `--prefer` instead of importing over the work done since.

**Sync refuses to push while the daemon runs with sessions open.** The push would carry those
sessions half-done, and how they end (summary, learned, next) would stay on this device. With
no daemon running they are crash leftovers and the push goes ahead. Requiring a stopped daemon
for every sync would also cover a session opened mid-push, but pushing works beside a running
daemon (the export reads one consistent transaction), and only an import must replace the file.

**Import keeps the vectors of rows it leaves unchanged.** Rebuilding all vectors after every
import took ~40 min of all-core embedding at 100k memories with bge. The old brain's vectors
are copied for memories and entities whose embedded text is unchanged (one pass over vec0's
chunk tables, 3–4 s at 100k); the backfill embeds the rest.

**Pre-import snapshots are pruned like the daily ones.** Each is a full copy of the brain and
every sync that imports writes one; kept forever they would grow without bound.
`snapshot_keep_days` covers both.

**The shim does not restart the daemon under a live session.** After `agentsuited stop` an
open client's next request used to autostart a new daemon, which took the home lock that the
`import` or `sync` the user stopped it for needed, and could not serve the old MCP session
anyway. A refused connection or a 404 while holding a session now ends the session in the
shim, which answers with a teaching error until the client restarts and sends `initialize`.

**A starting daemon waits for a lock held without `daemon.addr`.** That is an import or sync
(seconds) or a daemon still opening the brain. Exiting at once made the shim report a failed
start and remember it; waiting up to 60 s lets the next MCP client simply work afterwards.

## 2026-10-22 — Connecting as an agent

**Weighted reciprocal rank fusion.** Using the suite through the shim with the real bge model,
"which port does the background service use?" ranked a tool-naming decision above the memory
holding the port, because that decision shares the word "use" and plain RRF gives any arm's
rank 1 the same credit. bge itself ranked the port memories first (0.57/0.53 vs 0.47). Keyword
credit is now scaled by query-term coverage and vector credit by relative similarity. Still RRF,
as the spec asks, but it no longer discards how good a match is.

**Search results drop a title that repeats the snippet.** Most titles are derived from the
text, so title and snippet carried the same words twice (~30% of a typical response).

**Searches wait up to 1.5 s for a model that is loading from the local cache.** The shim
starts the daemon on the first MCP connection, and a model load from cache takes ~200 ms, so
an agent's first searches landed in keyword-only mode. During a first-run download (no cache)
searches do not wait.

## 2026-10-22 — Desktop app: viewer API and live events

**Live `event`s are sent after the commit, queued per thread.** `util::event` sees only a
connection, so it queues the event in a thread-local list that `Brain::write` sends once the
transaction commits and drops when it fails. A rolled-back write (a `brain_link` whose second
link is bad) never shows up in the app. Every brain write goes through `Brain::write`; the
embedding backfill, which writes no events, is the one that does not.

**Notes are their own event type, hidden like `tool.called`.** `session_note` records a `note`
event and no `tool.called` (the note is the record). Notes stay out of the briefing, digests,
entity pages, `timeline_query` (unless asked) and sync's change count: narration, not
knowledge. MCP does not expose a model's private reasoning; the app shows every call with its
arguments and result, plus these notes.

**A session the human ends has `end_kind = 'human'` (schema migration 2).** SQLite cannot change
a CHECK constraint, so the sessions table is rebuilt. Exports from this build say schema v2, and
an older build refuses to import them with "update AgentSuite". It closes like an auto-close
(digest when the session did anything), and sync counts it as upkeep like one.

**A human edit makes the memory the human's.** It sets `updated_by = human`, so the existing
poisoning guard turns agents' later changes into proposals. An edit never changes `source`: the
API has no way to vouch for untrusted text. A revert restores the old version's `source` with its
text, so untrusted text never comes back as trusted.

**Only the human's writes are audited.** The app polls status and lists every few seconds;
auditing reads would bury the agents' calls in `audit.log`.

**Viewer API errors are `{"error","fix"}`, not RFC 9457 problem details.** That is the app's
contract (`docs/DESKTOP.md`); the public `/v1` API of Phase 2 keeps problem details.

**Memories and entities page by offset; sessions and the timeline by id.** Offset paging can skip
or repeat a row when the list changes between pages; keyset cursors on `(updated_at, id)` if
that shows in the app. The app skips ids it already lists, so a repeat never breaks the list; a
skipped row shows on the next refresh.

**Sync from the API only pushes.** An import replaces `brain.db`, which the running daemon holds
open, so `POST /api/sync` answers 409 with "stop the daemon, then agentsuited sync" (the app
runs that as a CLI command with the daemon stopped).

**Event streams end when the daemon stops.** axum's graceful shutdown waits for open responses,
and an SSE stream never finishes, so `agentsuited stop` would time out while the app is open. A
`watch` channel ends the streams on shutdown.

**`PUT /api/config` checks the embedding model as well as the TOML.** A config saved from the
app must never stop the daemon from starting; a bad `bind` still does, and the error says how to
fix it.

## 2026-10-23 — Desktop app and installer

**Tauri 2 + SvelteKit, and the Rust side holds the token.** The app is a 4 MB exe on the
system WebView2, where Electron would ship a browser. Every daemon call goes through a Rust
command that adds the bearer token, so script injected into the webview (say, through rendered
memory text) cannot read it, and the daemon's Origin guard stays as strict as for `/mcp`.

**`daemon.addr` is trusted only while `daemon.lock` is held.** A killed daemon leaves
`daemon.addr` behind, and whatever binds that port next would get the token from the app or the
shim (and could answer an agent's tool calls). Both now send nothing unless another process holds
the lock, and delete a stale file under it, so a starting daemon never mistakes it for a running
one. Checking `/health` is not enough: anything can answer it.

**`session_end` is one transaction that needs an open session.** A human could end a session in
the app while the agent's `session_end` was running; the agent's summary then overwrote the
human's end, and its learned items were saved into a closed session. Now the closing UPDATE needs
`ended_at IS NULL` and everything rolls back if it changes nothing. Every close bumps a counter,
so the agent's next call is refused at once, not after the 30 s touch interval.

**Git from the daemon never prompts.** The daemon has no console, so a credential prompt would
open a stray window or wait forever. When stdin is not a terminal, git runs with
`CREATE_NO_WINDOW`, `GIT_TERMINAL_PROMPT=0` and `GCM_INTERACTIVE=never`, and fails with the usual
fix line. `agentsuited sync` in a terminal still prompts there. An SSH key with a passphrase and
no agent can still block; `BatchMode` would override the user's `core.sshCommand`.

**The app sends only the fields the human changed, with no version check.** A full-form save
reverted an agent's change to another field. A version check (409) would also refuse the
common case, a title edit while an agent fixed the text. The app is single-instance and warns
when the memory changes while the form is open, so two humans racing on one field cannot happen.

**The app terminal checks before it stops the daemon.** Stopping ends every agent's MCP session,
so an import or restore that the CLI would refuse must not cost that: `--yes` and the snapshot
name are checked first, and an import runs once quietly (the CLI reads the export's manifest
before it takes the lock) and stops the daemon only when the CLI says it is in the way.

**The Timeline view keeps at most 500 rows.** Live events keep arriving while it is open, and
every row is a DOM node; the newest 500 keep it fast through a long session. "Load older" pages
on from the oldest stored row that was cut. Live `call` and `note` rows carry no event id, so
when only those were cut a page can skip their stored rows; adding the id to those events
would fix that.

**Setup ships the VC++ runtime next to the exes, not vc_redist.** `agentsuited` and
`agentsuite-mcp` import `vcruntime140*.dll` and `msvcp140*.dll`; Windows loads them from the exe's
folder first, so a per-user install needs no admin rights and no redistributable. The app
(tauri-build) links the runtime statically.

**Setup connects Claude only for per-user installs, and upgrades keep what Settings changed.**
An all-users Setup runs elevated: running the user's `claude` or writing their config as admin
is a privilege problem, and the uninstaller could not undo it as the original user. The Connect tasks start
unticked on upgrades (`checkedonce`), and autostart starts unticked when Settings removed its
Run value; an unticked task removes nothing.

**Uninstall disconnects only this install's registrations, before it stops the daemon.**
`--disconnect-claude-desktop` and `--disconnect-claude-code` compare the registered command
with this install's `agentsuite-mcp.exe`, so another copy (a cargo install, a second install
folder) keeps working. They run before `agentsuited stop`, because `claude mcp get`
health-checks the server, which may start the daemon again.
