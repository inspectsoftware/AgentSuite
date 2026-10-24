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
`digest.created` or the end of an auto-closed session), and not those that changed only rows
that stay on the device (`task.released`, `approval.requested` and a denied
`approval.decided`; an approved one may have granted a scope, which travels). Workspace files
travel (see "Workspace files travel"), so `file.written` and `file.changed` count, and so does a
file edited while no daemon watched: `sync-state.json` also keeps the hash of the workspace
listing. Such a device then imports instead of refusing; those events leave its timeline with
that import.
The events table is append-only and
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

## 2026-10-23 — CI on three OSes

**macOS builds need macOS 13.4 and link clang's builtins (`.cargo/config.toml`).** ort's prebuilt
ONNX Runtime is built for 13.4, so declaring rustc's default 11.0 promised support the binary
lacks. Its CoreML code calls `___isPlatformVersionAtLeast`; std defines it as an internal symbol
that release LTO drops, so release links fail (debug ones pass); `-fapple-link-rtlib` (ort's
former documented fix) makes clang add `libclang_rt.osx.a`, which defines it. Raising the target
alone cannot help: the calls are already compiled into the prebuilt objects.

**An idle unload hands the freed heap back to the OS.** glibc (and macOS malloc) keep freed pages
for reuse, so on Linux the daemon still held ~110 MB after dropping the model and index, against
the < 80 MB idle target. `malloc_trim(0)` (glibc) and `malloc_zone_pressure_relief` (macOS) run
right after the unload; Windows' heap already gave the memory back (66 MB).

## 2026-10-23 — Phase 2: credentials, scopes and approvals

**The bearer is resolved on every request, not once per MCP session.** The guard turns each
request's token into a principal and the MCP adapter binds the connection's `Ctx` to it before
every call. Revoking or expiring a credential therefore stops an open connection at its next
request, and a request that carries another principal's token on someone else's MCP session
cannot act as that session's agent. The cost is one indexed read per request (the owner token
needs none). An SSE stream (`/v1/events`) is one request, so it re-checks its credential and its
agent's brain:read before every event it would send and every 30 s while none come, and ends
when either is gone: a revoked leaked key gets nothing more, not even until the next restart.

**Unknown, revoked and expired tokens get one answer.** Telling a legitimate user "this key
expired" would also tell whoever holds a leaked key that it once worked. The single 401 still
teaches: it names `daemon.token` and where agent tokens and API keys are made, and says a revoked
or expired one needs a new one; the app's credential list shows which. Secrets carry 256 random
bits and are looked up by their sha256, so there is nothing to brute-force and no timing that
depends on how much of a real secret a guess matches.

**A credential's `prefix` is its kind marker plus the next 8 characters** (`as_key_1a2b3c4d`).
The first 8 characters alone would be `as_key_` plus one, the same for nearly every key.

**An API key `ci` is agent `key-ci`, and creating a key replaces that agent's permissions with
its scopes.** The key's scopes are the agent's (PHASE2), so a new key of a revoked key's name
must not inherit what the old one was granted through approvals. Agent tokens never carry
scopes of their own: they act with the agent's, and creating one for a new agent registers it
with the default scopes, as its first `session_start` would.

**Credentials are device-local.** `export` does not carry `credentials` or `approvals` (like
`daemon.token`, which never leaves the device): on a new device, create the tokens and keys
again. An import or sync pull keeps this device's (see the Phase 2 tables decision), and so does
a `restore`: a snapshot taken before a key was revoked must not bring it back (nor do the
device's other own tables go back to the snapshot's; see the final pass). The scopes they
relied on are in `permissions`, which does travel.

**A missing scope is re-read before it fails, and the session touch re-reads scopes too.** The
scope check used the scopes loaded at `session_start`, so an approval granted meanwhile would
not have helped the retry the error tells the agent to make. On a miss the gate reads the
agent's grants again; the 30 s touch does the same, so a revoked scope stops working within
30 s instead of at the next session.

**A request the human denied is not filed again for 24 h.** Dedupe "while pending" alone lets
an agent that retries in a loop put the same request back in the queue right after every
denial. The agent is told it was denied (`a7`) and to carry on without it. An expired request
(the human did not answer) may be asked again: nobody said no.

**Approving a delete forgets the items as the human.** PHASE2 says the human performs an
approved delete from the app; approving it in the app is that act, so the approval does it in
the same transaction (items still live; pinned or not, it is the human's call), recorded as
`human` with the agent's reason and the approval id. The agent is told there is nothing to
retry.

**Approvals expire lazily.** A pending request past its 24 h reads as `expired` at once in every
list and `brain_get`; the row is marked when the next request is filed or a decision is made.
No timer, and nothing reads the stored status without going through those.

**Per-key rate limits live in daemon memory.** A sliding minute per credential, counted before
any brain work; a restart starts every window afresh, which only ever lets a key through
sooner. Persisting them would cost a write per request.

## 2026-10-23 — Phase 2: workspaces and tasks

**A workspace is the slug of its project's name, and `project` need not be an entity yet.**
`files:<slug>` is the scope and `workspaces/<slug>/` the folder, readable in Explorer. An id
(`e7`) or the session's project resolves to the entity's name first. Cost: renaming the project
entity moves its workspace to a new, empty folder (and scope) until the folder is renamed too.

**`files_list` carries no etag.** PHASE2's Returns column has none, 64 hex chars per entry would
double a listing, and replacing a file means reading it first anyway, which returns the etag.

**Bad paths are refused, never repaired, with Windows' rules on every OS.** `..`, absolute,
drive, UNC and `\\?\` paths, `:` (streams), device names (`CON`, `nul.txt`, `COM¹`), names
ending in a dot or space (Windows strips them, so they alias another file), `<>"|?*` and control
characters. A brain moves between devices; a name that is fine on Linux must not break on
Windows. Then every existing part of the path is resolved (links, junctions) and the real path
must stay inside the root; the index stores it as the disk spells it, so a link or another case
never gives one file two keys.

**A write renames a temp file into place, under the writer lock, after its rows.** Readers never
see half a file, the etag check and the write cannot interleave with another writer, and a
failed write rolls the index and version rows back with it. `append` needs no etag: appends are
serialized, so none is lost. Versions keep whole previous contents; cost: a 10 MB log appended to
often keeps up to 100 MB of history.

**`files_search` re-indexes what changed itself.** The watcher misses whatever changed while the
daemon was down; each search walks its workspace (capped at 10,000 entries) and re-reads files
whose size or mtime changed, dropping vanished ones. Files written through `files_write` are
already current.

**Priority 1 is the most urgent.** The opposite of memory importance (5 = most important), but it
is how task trackers count and how a model reads "P1".

**`tasks_list` defaults to the session's project; `"*"` lists every project.** The same default as
`files_*` and `tasks_update`; the briefing already lists tasks assigned to the agent anywhere.

**A claim belongs to a session, not an agent.** Two windows of one agent are two workers, and a
crashed session's leases die with its auto-close. Claiming an open task makes it `in_progress`;
releasing changes no status, so `in_progress` without a live claim reads as "started, free to
take". A renewal is not a timeline event; only claims and releases are.

**A blocker note is added, not replaced, and anyone may add one.** `status: blocked` with only a
`body` appends `Blocked (<agent>, <date>): <note>` under the task's text, so flagging someone
else's claimed task never clobbers what they wrote. Any other edit of a claimed task is a
Conflict naming the holder and when the lease ends.

**`next[]` become open tasks, and a step that matches an open task reuses it.** Phase 1 taught
"repeat any step still open"; that habit must not duplicate tasks. Migration 3 turns each
project's latest Phase 1 handoff into tasks (the one change to `migration3.sql`), so what the
briefing showed under "Left for you" stays there under "Open tasks". `sessions.next` is still
stored.

**The briefing's Inbox is one untrusted block, and showing it marks it seen.** The watcher's
summaries carry file names from outside (a download can be named anything). The newest 5 are
shown; older unseen ones are counted and readable with `brain_get`, then count as seen.

**`suite_help`'s overview lists each tool's title, not its first sentence.** Seventeen first
sentences passed 2 KB; the full descriptions are in every client's tool list anyway.

## 2026-10-23 — Phase 2: the public REST API `/v1`

**One route table drives the router, the OpenAPI document and the fix lines.** Each `/v1` route
is a row naming its tool and where the arguments come from (path, query typed by the tool's
schema, body, fixed). The OpenAPI request bodies are the brain's tool schemas minus what the URL
gives, so REST, MCP, `suite_help` and `docs/TOOLS.md` still share one source. utoipa provides
the 3.1 model and serialization; its derive macros are not used, because the request types are
the brain's (schemars) and would have to be copied. (utoipa 5.5 does not compile without its
default `macros` feature, so it is on.)

**`POST /v1/call/{tool}` reaches what no resource route does.** Phase 2 is done when "a curl
script can do everything an MCP client can", and the listed routes leave out forgetting entities
and links, `brain_get` of events, sessions, approvals and inbox items, and (Phase 4) plugin
tools. One generic route covers them with the same policy. `session_start` and `session_end`
are refused there: they need the session table. `GET /v1/tasks/{id}` was added next to `PATCH`
because a REST client will try it.

**Fix lines become REST requests.** The brain teaches with MCP calls (`files_read({...})`); a
curl user cannot run those. Each call in a fix is rewritten as the first route that can carry its
arguments, falling back to `POST /v1/call/<tool> {args}`, so a fix is always a request one can
send as written. A fix that is only an example (the tool's generic one, or the route's) becomes
the route's example made into this request's: its own path parameters, and for a write `<name>`
placeholders instead of the example's values. A fix that named `m42` or carried "reset every
Saturday" was a runnable request against someone else's memory; one an AI follows literally
must never write example data or touch a resource the caller did not name.

**A `/v1` session belongs to the principal that opened it and lives in daemon memory.** The
brain keeps a session's state in a `Ctx`; MCP has one per connection, REST one per session id.
Naming another credential's session is a 404 (it says nothing about whether it exists), and so
is a session from before a restart: the daemon closes those as orphans anyway. An MCP session
cannot be used from `/v1`.

**Agent tokens and API keys get one implicit session per credential; the owner names one.** A
script with a key should not have to manage sessions to remember one fact. The owner token may
act as any agent, so `/v1` cannot guess which; its error gives the `POST /v1/sessions` request.
Implicit sessions record model `unknown` (HTTP does not say) and the `User-Agent` as client.
`/v1` ends sessions a minute (at most half the limit, so a 1-minute limit still lets a session
live between requests) before the brain's idle limit, so an implicit one is replaced between
requests instead of being closed by maintenance under one. If the human ends an implicit
session, one request fails and the next opens a new session: revoking the key is how to stop it.
An implicit session builds no briefing (`Ctx::skip_briefing`): nobody reads it, and building
one marks the agent's inbox seen, so the agent's next real briefing (MCP or `POST
/v1/sessions`) would have lost the news.

**`PUT /v1/files/...` takes the raw body, up to 10 MB.** HTTP clients send files, not JSON with
base64, and PHASE2 caps only MCP writes at 1 MB, so REST contexts set `Ctx::allow_large_writes`.
Without `If-Match` a PUT creates (409 if the file exists); with it, it replaces only that
version, which is HTTP's own no-lost-update rule. `GET` answers `files_read`'s JSON, text wrapped
as untrusted, not the raw bytes: file text is data whoever reads it, and the etag and paging come
with it. A workspace file named exactly `search` at the root is read with `POST
/v1/call/files_read` (the search route wins).

**Status codes follow `/api`: `no_session` is 400.** 201 when a POST created something (a session,
a task, `action: created`) and when a PUT created its file (no `If-Match`, no append: it can only
create); a merge, a replace or an unchanged entity is 200. `If-Match: *` is refused: it would
overwrite whatever is there, and replacing a file needs the version one read. A single-id
`DELETE /v1/memories/{id}` or restore that did nothing is a 404 (no such id, as `GET` says) or a
409 (restoring a live memory), so `curl -f` and `raise_for_status` notice; batches keep their
per-item results through `POST /v1/call/brain_forget`. A method a path does not take is a 405
and a body over its limit a 413 naming the limit, both problem details (type `invalid_input`).

**`PATCH /v1/memories/{id}` keeps what it omits, the text included.** A REST client changing
tags should not have to send the text back. `brain_remember` with an `id` takes no `text` to
mean "keep it" (see the final pass), so the route sends only what the client sent; the stored
text is read in the same write transaction, so a text edit landing meanwhile is never
overwritten, and the memory keeps its trust.

**`/v1/events` streams timeline events only, checked like a read.** `call`s carry other agents'
arguments and results, and session start/end already arrive as `session.started`/`ended`. Types
are checked against the brain's list (plus the spec's `plugin.loaded`, which Phase 4 will
emit), so a typo fails instead of streaming nothing. A credential proves `brain:read` with
a `timeline_query` in its session, and keeps proving it while the stream runs (see the bearer
decision); the owner's programs already see everything on `/api/events`.
`project` matches the entity an event is filed under, which live `event`s now carry (`entity`).

**`/v1/openapi.json` and `/docs` need no token, and `/docs` is one offline page of our own.**
Neither holds brain content, and a browser opening `/docs` sends no bearer. utoipa-swagger-ui
downloads Swagger UI from GitHub at build time and the Scalar/Redoc/RapiDoc integrations load it
from a CDN at run time; the spec asks for no CDN. The page (about 200 lines) lists every route
with forms, keeps the token in the page only, renders replies with `textContent` (they can hold
untrusted text) and has a CSP that allows connections to the daemon alone.

**`docs/openapi.json` changes only with a CHANGELOG entry.** The test compares the committed file
with the generated spec as JSON (line endings do not matter); `UPDATE_OPENAPI=1` rewrites it only
when `CHANGELOG.md` has `## <version>` for the current version. Phase 2's routes are under 0.1.0,
which was never released.

**The curl demo approves its own scope request when run with `daemon.token`.** The demo agent has
no `files:<project>` scope, so its first write files an approval. With the owner's token the
script is the human's own program and calls `/api/approvals/aN/approve`, which shows the whole
flow; with an API key it stops at the 403, whose detail names the approval and the
`POST /api/approvals/aN/approve` that grants it (the app's Approvals view comes in Phase 3).

## 2026-10-23 — Phase 2: watcher, inbox and the Markdown mirror

**Frontmatter is read by a strict minimal parser, not a YAML crate.** `serde_yaml` is archived
and its forks are young; notes need `key: value`, quoted scalars and lists, nothing more
(`crates/watcher/src/frontmatter.rs`, ~150 lines). It reads what Obsidian's property editor writes
(block lists, quoted links) and refuses the rest (nested maps, `|`/`>` blocks, anchors, duplicate
keys) with the line number, so a note is never half understood. Values are written plain only when
any YAML tool reads them back as the same text, else as JSON strings (valid YAML).

**One thread does the watching, the batching and the mirror.** The mirror's writes and the
human's edits to the same file can then never interleave. Own writes are recognized by content,
never by timing: a workspace file whose size and mtime match `files_index` (else its sha256), a
note whose sha256 matches `mirror_state`. No suppression windows to tune.

**A batch closes after 5 s of quiet (at most 60 s), not 5 s after its first change.** A download
or a `git checkout` still in progress would otherwise become several inbox items. Workspaces get
one `file.changed` event per batch per project (files listed in its data, up to 50), not one per
file, so a checkout of 300 files is one timeline line, matching its one inbox line.

**External changes are attributed to `human`**, as PHASE2 says, though a build or git may have
made them; the data names the files, not the process.

**A note's title is its `# ` heading; its file name follows the title only while the mirror named
it.** File names are lossy (60 chars, no `:`), so the heading carries the exact title. Renaming a
note that was named after its title renames the item (Obsidian's inline title does exactly that).
A new note the human made, or a note moved into a folder of theirs, stays where it is: moving a
file away under an open editor would make the editor's next save a second memory.

**Edits merge three ways, with the note's `version:` as the base.** Comparing a note with the
current brain would undo every agent change made after the note was written, e.g. when the human
only moved the file. The item at that version comes from its history, and only what the human
changed against it is applied; when both changed the same field, the human wins (spec: human
edits win). A note with unread changes is never overwritten; one that cannot be applied stays as
the human left it until they fix it.

**With a frontmatter, the note is the whole state of its editable fields.** Removing `tags`,
`entity` or `status` clears them (what deleting a property in Obsidian means); `kind`, `importance`
and `pinned` keep their value when absent. A note without frontmatter changes only heading and
text. `id`, provenance and `version` are read-only; other keys (`aliases`, ...) are ignored and not
kept when the mirror next writes the note. An entity's kind cannot change from its note (the app
cannot either): an error, not silence.

**Deleting more than 10 notes at once forgets nothing.** That is a folder moved, a sync tool or a
slip far more often than intent; the notes are written again and the inbox says to use the app.
Deleting `notes/` itself rewrites it. A deleted note's item is forgotten (soft, restorable); a note
moved back out of `.trash` restores it. A copy of a note (same id, original still there) becomes a
new memory.

**A marker file says which brain the notes show.** `notes/.agentsuite-mirror.json` holds the
latest event's id and time. If an `import`, `restore` or `sync` replaced the brain, reading the
notes back at start would write the old brain's text over the new one; instead every note is
written from the brain, and a rebuild moves stale notes that carry an id to `.trash/` (never
deletes them). Notes without an id are the human's and are never moved or deleted.

**Note edits go through the app's human operations.** One code path for the human: versioned,
evented and audited (`api.memory.patch`, ...; forget and restore from a note as `notes.forget` /
`notes.restore`). Each batch adds one `note_edited` inbox item, and each note that could not be
applied one `note_invalid` item with the reason, so agents learn what the human changed and the
human (in the app) why a note was not taken.

**Untrusted memories are written raw**, marked `source: untrusted`: the vault is the human's view,
and the inbox and briefing keep wrapping what reaches a model.

**`mirror --rebuild` goes through the running daemon.** Only the watcher thread writes `notes/`
while a daemon runs (`POST /api/mirror/rebuild`); without one the command takes the home lock and
does it itself.

**Configured folders report new files as `download` and nothing about removals.** "new in
Downloads: report.pdf" is what an agent can act on; a cleaned-up folder is not. Browser and Office
temp names are ignored, and so are `.git`-like folders and `node_modules` in workspaces.
`[watcher] folders` takes absolute paths; a missing one is watched once it exists.

`migration3.sql` was left as it is: `mirror_state (path, item_id, sha256)` and the inbox tables
were enough (the merge base comes from `memory_versions`, not from stored note text).

## 2026-10-23 — Phase 2: making the parts fit

**`tests/tests/phase2.rs` proves "no lost update" by racing, not by taking turns.** Each round,
the MCP agent (through the shim) and the `/v1` agent (API key) read the same etag and overwrite
the file at the same moment (`tokio::join!`). Exactly one must win and the other get a Conflict;
afterwards `file_versions` must hold every replaced content, in order, named by the agent that
replaced it, and the disk the last winner's. A stale etag sent after the fact proves less: it
cannot catch a check-then-write race between the two front doors.

**The curl demo works with an agent token or API key.** Such a credential can only be its own
agent, so the scripts leave `agent_name` to the daemon (`POST /v1/sessions` fills it in) instead
of sending `curl-demo`, which was refused. The event tail sends the script's session header:
without it an API key's stream opened an implicit session that stayed open, unused, until it
idled out.

**Tasks travel with the brain; the rest of Phase 2's tables stay on the device.** Handoffs
became tasks in Phase 2, so an export without `tasks` would have dropped every "left for you" on
a device move that Phase 1 carried (their history is in `memory_versions`, which travels too).
`credentials` and `approvals` stay put (see the credentials decision), and so do leases, the
inbox, `mirror_state` and the file versions; the workspace index is rebuilt from the files
(which travel since the final pass). Staying on the device means an import keeps them: every
sync pull is an import, and dropping them wiped this device's keys, file history and inbox each
time. Import copies `credentials`, `approvals`, `locks`, `file_versions`, `inbox`,
`inbox_seen` and `mirror_state` from the brain it replaces, plus a key's agent and grants when
the export lacks that agent (when it has the agent, its grants win, so a revoked scope stays
revoked). Approval, inbox and task ids join the sequences import recovers from the timeline. A manifest's `counts` names the tables its export
holds, so Phase 1 exports still verify and import, and an export never names a table the brain
does not have yet (a brain not yet opened by this build).

**An import loads an export into the schema it was made with, then migrates.** `Store::open_at`
creates `brain.db.import` at the export's `schema_version`; the rows go in; then `Store::open`
runs the later migrations as an upgrade in place would have. So a Phase 1 export's latest
handoffs become open tasks exactly as migration 3 converts a Phase 1 brain, and a future
migration's data conversion applies to imports for free.

**The human's approval decisions are inbox items** (`approval`, summary `approved a7: scope
files:webapp for codex`). PHASE2 lists the kind; an agent whose session ended before the human
decided would otherwise learn it only by retrying. The inbox is shared, so every agent's next
briefing shows the decision once; that is also how the others learn who may now write a
workspace.

**A refused oversize body closes the connection.** When a `/v1` body is over its limit, axum
stops reading and the rest stays on the socket; hyper then drops the connection after the
problem reply, which said nothing about it, so a pooling client (reqwest, later the SDKs) sent its
next request into a closing connection and failed (`rest.rs` did, under load). The reply now
carries `Connection: close`.

**The mirror's idle cost is measured, and cut to fit the 80 MB budget.** The bench measured idle
RAM 3 s after a start on a home without notes, before the mirror had written any. Measured once
the mirror holds all 100k notes (a restart that reads them back), the daemon idled at 94 MB with
`hash` and 104 MB after a bge-small unload. Two changes bring that to about 48 MB and 71 MB: the
mirror's in-memory record of what it wrote keeps one lowercased key, one path and the raw
sha256 per note instead of two copies of the path and a hex string (47 MB → 28 MB at 100k), and
once its pass over every note is done the watcher has SQLite drop the page caches that pass
filled (`Store::release_memory`, `PRAGMA shrink_memory`). The bench now measures both idle
targets with the mirror built; the first start's 100k-note write takes about two minutes there.

## 2026-10-23 — Phase 2: from the security and agent-UX review (brain)

**Budgets belong to the agent, not the session.** `session_start` is free, so per-session counters
let a loop of new sessions forget without asking and write past the limit. The write limit is now
per agent and rolling minute (in memory); the forget budget per agent and rolling hour, counted
from the timeline's `*.forgotten` events, so a restart does not reset it either and a restore
refunds nothing. `forgets_per_session` keeps its name in `config.toml`.

**Reading brain content takes `brain:read` by every route.** MCP resources and prompts go through
the read tools' gate (`Brain::view`): a credential needs its session and `brain:read`, and every
read is recorded and audited like a tool call; the owner may still read them without a session.
`session_start` without `brain:read` returns only its first line; naming a project that does not
exist there needs `brain:write`, since it creates an entity.

**A files call resolves its workspace once.** The scope check and the I/O share one resolution,
so a rename in between cannot redirect the call. A read naming a project that is neither an
entity nor a folder is not found instead of filing a scope request, and one agent may have at
most 10 approval requests waiting: a loop over made-up names cannot bury the human's queue.

**A write's temp file has a random name and is opened with `create_new`** (`tempfile`), so a link
planted at a predictable name beside the file is never written through.

**Indexing reads files outside the writer lock and commits 64 files (or 8 MB) at a time.** A big
pass (a clone into a workspace, the first search) no longer stalls every agent's writes; a file
that changed between its read and its transaction is left to whatever changed it. Search and
glob listings skip hidden folders and `node_modules`, as the watcher does.

**Outside file names stay out of event summaries.** `file.changed` says "3 files changed in
webapp"; the names are in its data and in the inbox item, both returned wrapped as untrusted.
Recent activity also leaves out what other sections carry (tasks created, claimed, released;
files changed; approvals decided), so handoffs stay in view.

**One unseen inbox item per workspace.** While no agent has seen the newest item and it is the
same workspace's `files_changed`, the next batch joins it instead of adding one (PHASE2 says one
per batch; a human saving every few seconds made dozens and pushed real news out of the five).

**An agent may take over its own claim from an earlier session.** A killed client leaves its
session open until the idle close, and its lease live; the same agent's next session gets a
Conflict saying so, and `tasks_claim` with `takeover: true` moves the lease. Between agents a
claim still belongs to its session. A claim that arrives as its session closes is refused, so no
lease outlives its session.

**Tasks show what they wait for, and `session_end` can close them.** `waits_for` (unfinished
`depends_on`) on list rows, claims and briefing lines; claiming stays allowed, a dependency is
advice. `session_end`'s `done: ["k3"]` sets finished tasks done under tasks_update's holder rule.
An assignee who never started a session is kept (work may be assigned ahead) with a `note`.

**`files_search` hits point where FTS5 matched**: the line with the most words `highlight()`
marked, stems included, and its char `offset` for `files_read`. `files_read` takes `version` to
recover what a write replaced; `if_match` without `mode` overwrites.

**Scope refusals say how the human approves today** (`POST /api/approvals/aN/approve`, README),
until the app's Approvals view (Phase 3). Without `brain:read` they offer no `brain_get` status
check, which would be refused too.

## 2026-10-23 — Phase 2: final pass

**A restore keeps this device's own tables as they are now.** A snapshot holds the credentials
of its day, so restoring one brought a revoked key back to life and dropped keys made since.
Restore now replaces the snapshot's `credentials` with the current ones (and the agents and
grants only they brought), and its approvals, leases, file versions, inbox, inbox marks and
mirror state with the current ones too, exactly as import does (one list, `transfer::LOCAL`):
those describe this device now (its workspaces, its notes, what the human was asked), not the
day of the snapshot. The brain itself, grants included, is restored as it was, and the
workspace index is rebuilt from the files, which a restore does not touch.

**`session_idle_minutes` must be 1 or more.** 0 made `/v1` and the brain's upkeep end every
session at once; `config.toml` with it is refused at start and on save, naming the fix.

**The watcher's paths are checked against the workspace too**, not only the tools'. A path a
watcher reports that resolves out of the workspace (inotify follows links) is never read and
counts as gone, so a stale index row is dropped. The mirror's temp files get random names, as
`files_write`'s do.

**A `files_write` fix reads as the `PUT` that does it** on `/v1` (`PUT /v1/files/demo/a.md
(body: the content; header If-Match: <etag>)`), not `POST /v1/call/files_write`, and
`GET /v1/files/...` takes `version`.

**An update by id keeps the memory's trust.** `brain_remember` with an `id` and no `untrusted`
used to store the text as the agent's own, so retagging a memory copied from a web page made it
trusted (briefing core, unwrapped). Omitted, `untrusted` now keeps its value like every other
field; only `untrusted:false` vouches for the text. `PATCH /v1/memories/{id}` relies on it.

**Workspace files travel with the brain.** Export format 2 adds `brain/workspaces/<project>/<path>`
(byte for byte; the sync repo checks out with `-text`) and `brain/workspaces.jsonl`, one
`{project, path, size, sha256}` line per file in path order, which the content hash covers, so
an unchanged device exports the same hash as the one it imported from. What travels is what
`files_search` sees: links are never followed, `.git`-like folders and `node_modules` stay (a
repo checkout carries its own history), and so do files over 10 MB, which the manifest names in
`skipped` and export and sync print. An import makes the workspaces match the export (sync moves
one state between devices; it does not merge): every listed path is checked and its links
resolved before anything changes, the files a device has that the export does not list are
removed, changed ones replaced through a temp file, and what each held is first kept as a file
version by `human` (who ran the import), readable with `files_read` `version`. Files that never
travel stay as they are. Then `files_index` is rebuilt from the disk, so nothing an import wrote
shows up as an outside change. Format 1 exports still import and leave the workspaces alone.
A file edited while no daemon watched leaves no event, so `sync-state.json` keeps the hash of
the workspace listing at the last sync; when both sides changed, a different hash here is a
change ("workspace files changed") and sync asks for `--prefer` instead of importing over it.

**`brain_remember` with an `id` may omit `text`.** Retagging or re-titling a memory should not
need its text sent back, and a client that reads then writes back the text overwrites an edit
made in between. Without `text`, the update keeps the stored one, read inside the write
transaction (the embedding is computed outside the lock from the text read before it; if the
text changed meanwhile, the backfill embeds the memory again). Creating still needs `text`,
which the OpenAPI document states for `POST /v1/memories` (and `title` for `POST /v1/tasks`)
through the route's `needs`.

**Tags drop a leading `#`.** Obsidian and chat spell tags `#ops`; agents often copy that. Stored
as `#ops` beside `ops` they split one tag in two for search filters. `norm_tag` (trim, drop
leading `#`, lowercase) is the one rule, used by the tools, the desktop app's edits and the
mirror reading a note back, so a note still reads back exactly the tags it was written with.

**Every `/v1` route forwards every argument of its tool**, checked by a test over the route
table: each tool argument comes from the path, the query, the body, a fixed value, or is left
on purpose to the tool's other route (`omit`, or a short list such as `restore` on
`DELETE /v1/memories/{id}`), so a new tool argument cannot silently miss its REST route.

## 2026-10-24 — Phase 3: the daemon side of the viewer

**Ask mode is a task plus a hint, not `sampling/createMessage`.** Sampling asks the client's
model a fresh completion: no conversation, no tools, no knowledge of the work, and the client
shows its user an approval prompt for a request the same user just typed. It would answer
"which port does staging use?" by guessing. The agent that holds the context should answer, and
every client can be reached through what already exists: the question is a task assigned to it
(label `question`, priority 2), its next tool reply carries one `human_asks` line naming the
call that answers it (once per session, oldest unasked first), and its briefing lists the open
ones first. Answering is the `tasks_update` the agent already knows. Nothing for sampling was
built (it would also need a registry of live MCP peers the daemon can call outside a request).

**The hint costs one indexed read per call** (`tasks(assignee, status)` plus a `json_each` over
labels), cheaper than keeping a counter in sync with every write that could assign a question.
A question goes to an agent that has connected before (404 naming the known ones otherwise), so
a typo never parks a question nobody will see.

**Labels are a column, not a convention in the title.** `tasks.labels` (migration 4) is a JSON
array like memory tags (same normalization). Only the human sets them for now; agents see them
in `tasks_list` and `brain_get`. Adding them to `tasks_update` would grow the tool surface for a
need nobody has shown yet.

**The human wins on the task board.** Human edits go through the agents' own `apply` (same
validation, versions, events) but ignore another session's claim, and a body they send replaces
the old one (an agent's `blocked` note appends). Ending a claim is its own route, for the stale
lease of a crashed agent.

**`question.answered` is its own event**, beside `task.changed`, so the app can toast an answer
from the live stream without knowing which task ids are questions. `scopes.changed` records the
human's direct grants and revokes. Both stay out of the briefing's Recent activity (bookkeeping).

**The brain map sorts in Rust and sends a string.** At 50k entities SQLite's sorter, a window
count and the join with memory counts cost ~110 ms before a row came back, and building a
`serde_json::Value` of 50k nodes then serializing it cost more than the queries. Plain scans (no
ORDER BY), a `HashMap` of memory counts, `sort_by` and `serde` structs serialized once: 5k of 50k
entities in ~95 ms, all 50k with 50k links in ~140 ms (release, `crates/brain/tests/perf.rs`);
a brain of a few hundred entities answers in a few ms. The route sends the string as it is.
`kinds` filters each side by its own kinds (entity kinds the entities, memory kinds the
memories), so `kinds=project,decision&memories=true` means "projects and decisions"; digests
are left out unless named, as in search. `size` is relative (entities 3 and up, growing with
importance and log of their memory count; memories at most 2.5), so the app only scales it.
Neighbourhood (n hops) is not a daemon filter: at 50k nodes the app has the whole graph.

**The human's file preview is raw and capped at 2 MB**; agents get untrusted-wrapped pages, the
app renders text as text. Restore reuses `files_write` as `human` with the current etag, so a
restore is versioned, evented and never clobbers an agent's write made a moment before (the
etag no longer matches: Conflict). A restore of a deleted file creates it again.

**A grant or revoke reaches live connections at once.** Scopes are re-read on the 30 s session
touch; for the human's scope changes the brain bumps the session-close counter, so every
connection re-reads its session and scopes on its next call. A grant also approves a pending
request for the same scope, so the queue does not keep asking for what was given.

**Approvals carry a preview**: a delete's items as they are now (kind, title, found,
forgotten), a scope's plain-words meaning and the agent's current scopes. What the human is
deciding must be on the card, not one click away.

**Dismissing an inbox item hides it from briefings too.** The human saying "not news" applies
to every reader; the batch-joining of file changes never joins a dismissed item.

**Config stays text; `values` comes beside it.** The app already edits config.toml as text
(keeping its comments); `GET /api/config` adds the parsed settings with defaults, so lists like
`[watcher] folders` are read without a TOML parser in the webview. Saving refuses a relative
watched folder (it would be relative to wherever the daemon starts); an existing config with one
still loads, so no daemon stops over it.

**Times in Markdown are local, with their offset.** Dogfooding showed `10-23 10:00` read as
local time when it was UTC. Briefings, entity pages and prompts now say `10-23 13:00 +03` (the
offset keeps it unambiguous for a model and for logs read elsewhere); JSON keeps RFC 3339 UTC,
which every program reads right. Lease ends in conflict messages already say "UTC" and stay.

**The briefing's Project section skips what Core showed.** A pinned memory of the project
appeared in both; its budget now goes to the next memories of the project, and Recent activity
leaves out the creation of anything either section lists.

## 2026-10-24 — Phase 3: the desktop views

**sigma.js 3.0.3, not 4.** sigma 4.0.0 shipped on 2026-10-08 and had three patch releases in its
first week; 3.0.3 is the settled line the contract names, with graphology 0.26 and
graphology-layout-forceatlas2 0.10.1. Move to 4 once it has been quiet for a while.

**ForceAtlas2 runs in our own module worker.** The library's worker builds a `blob:` URL, which
the app's CSP (`script-src 'self'`) refuses, and adding `blob:` would loosen it for everything.
`fa2.worker.ts` runs the library's own `iterate` step on the same matrices and streams positions
back every ~40 ms of work. It stops when the average node moved less than 0.05 % of the layout's
width in a batch, or after 6 s (12 s above 10,000 nodes). The human can stop it or run it again.

**The layout is cached per brain and only recomputed when much is new.** Positions go to the
webview's storage under `map.layout:<data folder>` (one decimal, merged, so memories hidden by the
toggle keep their spots). Opening the map runs ForceAtlas2 only when more than 10 % of the nodes
have no cached position; otherwise the first paint is the cached picture. Live updates re-fetch
the graph (1.2 s after the first memory/entity/link event; later ones never postpone it) and sync it in place: new nodes start
next to a placed neighbour and grow in over 0.5 s, and nothing else moves.

**Map filters run in the app; the daemon filters too once the map is cut.** Kind, agent, date,
project neighbourhood and focus are instant over the nodes on hand. When `/api/graph` says
`truncated`, kind, agent and `since` also go to the daemon, so what the human narrows to fits under
the cap. Hover refreshes only the two neighbourhoods involved (sigma's partial refresh), so it stays
cheap at 50k nodes; search dims everything else.

**One drawer at a time, with Back.** A drawer opens over any view; links inside it stack (Back,
at most ten), anything opened from a view replaces it. Each drawer kind keeps its last 50 items,
so reopening paints from the cache in the same frame and refreshes behind it.
`performance.measure('drawer')` records click to content for the < 100 ms check.

**The memory drawer sends edits to Memories.** The Memories form already keeps a draft across
views, warns when an agent changes the memory meanwhile, and handles proposals; a second form in
the drawer would have to repeat all of it. Pin, forget, restore, the version diff and restore work
in the drawer itself.

**Diffs are Myers over words (and lines for files).** The common start and end are cut first, so
a typical edit costs almost nothing; past 1,200 edits (2,000 for file lines) the middle is shown as
one deletion and one addition, which keeps memory at O(D²). Inline or side by side, remembered per
viewer. Entity restore calls `/api/entities/{id}/revert`; against a daemon without that route it
writes the old version's fields back with PATCH.

**Ctrl/Cmd+K opens the palette everywhere.** The header's search box is now the palette's button;
Memories keeps its own search. Prefixes: `>` actions, `@` agents, `#` entities, `?` ask. Ranking:
whole label 1000, prefix 800, word start 600, substring 400, letters in order up to 200, shorter
labels first on ties; ids, hints and action keywords count at a discount. Local matches at
word-start strength come before the daemon's hybrid memory hits, weaker ones after; what the
daemon matched on text the row does not show (a summary, a task body) stays, last.

**Ask mode keeps the session's questions on screen.** Asked questions and their answers are listed
under `?`; the answer arrives with the task's event (`GET /api/ask/{id}` once anything about the
task happens) and shows as a toast. The app keeps them in memory; the task board keeps them for good.

**Ten views; Ctrl+1–9 and Ctrl+0.** Live, Brain map, Memories, Tasks, Files, Timeline, Agents,
Approvals, Inbox, Settings. Memories moved from Ctrl+2 to Ctrl+3; the order follows how often each
is used.

**Watched folders are checked in Rust before they reach config.toml** (`check_folder`): a full
path, an existing folder, and neither inside nor around the data folder, whose workspaces are
watched already and whose own writes would echo back as inbox items. The array is written back on
one line and the rest of config.toml stays as it was. The picker is the shell's folder dialog
through the `windows` crate version Tauri already builds on: no dialog plugin, no new capability.

**Retention settings start at 1.** Snapshot and forgotten-item retention of 0 days would delete
today's snapshot or purge a forget at once; the form refuses it (the daemon's own rule for idle
sessions is the same).

**A new key's secret lives only in its dialog.** It is shown once, held in that dialog's state and
dropped when the dialog closes; Copy writes it to the clipboard only on the human's click.

## 2026-10-24 — Phase 3: the integration run

**The human's note on an approval reaches the agent.** Approve and Deny take an optional note
(at most 500 characters; no body still works). It is kept on the approval (`note`, migration 4)
and ends the asking agent's inbox line ("denied a3: scope files:garden-sensors for codex (note:
Garden is paused; keep notes in the brain)"), so its next briefing says why, and `brain_get` on
the approval shows it. A note only the app kept would tell the agent nothing.

**A human edit of an entity stands for a minute.** `brain_link` leaves an entity alone when the
human changed it less than 60 s ago and answers `"action":"kept"` with a note naming it
(AGENTSUITE.md: human edits win over agent edits made in the same minute). Memories were already
safe: once the human writes or edits one, agents' changes become proposals. After the minute an
agent's update applies as usual and is versioned, so nothing is lost either way.

**Esc closes the drawer wherever the focus is.** The drawer handles Esc when it has the focus;
after a click on the view behind it, a window-level handler closes it unless something else (a
dialog, the map's selection) took the key first.

**The root is the containing block.** `html, body` clip their overflow, but absolutely placed
`.sr-only` labels deep in a scrolled view still extended the root's scrollable area, so a
scrollIntoView (the palette's Settings sections) scrolled the whole window and cut off the
sidebar. `position: relative` on `html, body` keeps them inside.

**Version rows say who wrote each version.** A kept row is that version's content, so it names
its own author and time (`data.updated_by`, `data.updated_at`); what replaced it, and why, is the
second line. Before, "edited by the human" on a row read as if that version was the human's.

## 2026-10-24 — Phase 3 fixes: questions, human task edits, lifecycle scopes
- The human's questions belong to their assignee. On a task labelled `question`, any agent but the assignee is refused (Forbidden) for tasks_update, a blocker flag, tasks_claim and session_end's done. The assignee only answers (body + status done) or sets in_progress, and agents do not reopen a done question. The title therefore stays the human's own words, so the hint and briefing use the live title. A version-1 lookup would hide the human's own later edits of a question.
- Human edits of tasks win for a minute, as with entities. Within 60 s of a human edit (version > 1, updated_by human), an agent's tasks_update without if_version, or session_end's done, is a Conflict that names the time. Passing the current if_version (the agent has read the change) or flagging a blocker still goes through. The human creating a task is not an edit, so a fast answer to a fresh question works.
- session_note and a session_end with only a summary need no scope, like session_start. A read-only or files-only key therefore closes what it opens without filing a brain:write approval. learned, decided, next and done still need brain:write.
- Questions the briefing has no room for are named by id (`+2 more: k14 k15; brain_get({"id":"k14"}) reads one`), because every list call filters by project or ranks questions among tasks. Only the questions shown count as told; the rest come as hints. A cut question points at its whole text (`whole question: brain_get`).
- The briefing budgets fit the 6000-char cap. The asks section's bytes come out of Recent activity, and the Inbox gets what is left before How to use. When nothing fits, the Inbox is skipped and not marked seen.
- A scope granted from the agent drawer approves the matching pending request the same way the Approvals view does: an approval.decided event and an inbox item.

## 2026-10-24 — Phase 3 fixes: the app

**The app names who really answered.** An Ask question keeps `answered_by`; when someone other
than the agent asked answers, the toast and the palette say so ("X (not codex, who was asked)").
A question the human closed shows as closed, not answered, as `GET /api/ask` reports it. The
daemon already refuses other agents' answers; this is the second layer.

**The brain map asks the daemon whenever the whole brain is cut.** Whether to reload depends on
the request (filters, dates), not on the last answer, so narrowing a cut map always fetches what
fits. Date filters are local calendar days, sent as RFC 3339 `since`/`until`. Live events reload
the map at most every 1.2 s (a throttle, so a busy agent cannot postpone it).

**A task-edit conflict rebases the form.** On a 409 the dialog reads the task again: fields only
the agent changed take the new values, the human's edits stay, and the next Save wins. The toast
says what changed in plain words.

**Cancelling a task offers Undo, and the palette lists cancelled tasks**, so one cancelled by
mistake is found and opened. The board keeps its four columns.

**The human's inbox leaves out `approval` items.** They tell the agents what the human decided
(with the note); listing them let the human dismiss the agent's only channel for it. The daemon
leaves them out of `GET /api/inbox` and refuses to dismiss one (400 naming
`/api/approvals`), so every client gets the same rule; the Approvals view has the decisions.

**Task search matches every word, in the title or the body.** `GET /api/tasks?query=fix login`
finds "Fix the login redirect loop" and a task whose body mentions both. Words are ANDed (one
`NOT EXISTS` over `json_each`, so any number of words is one prepared statement); LIKE's own
`%` and `_` are literal. The palette sends the query as typed; a task matched only on its body
is listed after the label matches.

## 2026-10-24 — Phase 3: the final pass

**Stopping the daemon ends the mirror's pass.** A big brain's first start writes every note
(50k entities: about 2 minutes; 100k memories: about 2.5), on the watcher's thread, which only read
its Stop message after the pass. `agentsuited stop` gave up after 10 s and the daemon ran on for
minutes (measured: stop failed at 10,049 ms, the daemon still up 70 s later). `Watcher::stop` now
sets a flag the pass checks every 500 notes (stop: 386 ms on the same brain). The stopped pass
writes no marker, so the next start writes every note again and finishes (50,000 notes in 105 s
on the next start, marker written).
