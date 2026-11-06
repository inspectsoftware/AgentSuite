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

**Device migration: code in `inspectsoftware/Atoma`, brain data in `inspectsoftware/Atoma-brain` (both private).**
The human asked for the repo to carry everything needed to move between devices. Personal
memory never goes into the code repo. `atomad export/import` write the brain as text
(JSONL per table, diffable, full fidelity incl. timeline and versions); `atomad sync`
commits that export to a local clone of the data repo and pushes/pulls it. Sync is
single-writer migration, not multi-master: rowid ids would collide if two devices wrote at
once, so sync refuses when both sides changed since the last sync and asks for
`--prefer local|remote`. The previous local brain is snapshotted before any import.

**Workspace binaries: `atomad` (package `atoma-daemon`) and `atoma-mcp`
(package `atoma-shim`).** The MCP handler library is `atoma-mcp-server` so its name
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

**The daemon binds before it opens the brain.** A second `atomad` started on a busy port
would otherwise auto-close the running daemon's live sessions as "orphans" before noticing the
port is taken. On a busy port it asks `/health` (which now says `"service":"atomad"`) and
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

**Tests run the real binaries.** The integration tests build `atomad` and
`atoma-mcp` and drive them with rmcp clients over HTTP and through the shim, with the
`hash` embedder so they are offline and deterministic. The perf bench builds its 100k brain by
bulk SQL with `hash` vectors (same dimensions as bge, so latency is real) and caches it. Its
text mixes a 440-word domain vocabulary (mildly skewed: the commonest content word is in ~28%
of memories) with long-tail tokens (35k distinct terms in all). A first version drew every word
from the 440 words, putting "build" in 83% of memories; that is what exposed the cost of
high-frequency terms above.

## 2026-10-22 — Device migration, from building it

**One daemon per home, by an OS file lock.** `atomad` takes `daemon.lock`
(`File::try_lock`) before anything else and keeps it until its process exits, so a background
thread finishing a write can never race an import that `atomad stop` let through. The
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

**Sync commits as `Atoma <atoma@localhost>` when git has no identity.** A fresh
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

**The shim does not restart the daemon under a live session.** After `atomad stop` an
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
an older build refuses to import them with "update Atoma". It closes like an auto-close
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
open, so `POST /api/sync` answers 409 with "stop the daemon, then atomad sync" (the app
runs that as a CLI command with the daemon stopped).

**Event streams end when the daemon stops.** axum's graceful shutdown waits for open responses,
and an SSE stream never finishes, so `atomad stop` would time out while the app is open. A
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
fix line. `atomad sync` in a terminal still prompts there. An SSH key with a passphrase and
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

**Setup ships the VC++ runtime next to the exes, not vc_redist.** `atomad` and
`atoma-mcp` import `vcruntime140*.dll` and `msvcp140*.dll`; Windows loads them from the exe's
folder first, so a per-user install needs no admin rights and no redistributable. The app
(tauri-build) links the runtime statically.

**Setup connects Claude only for per-user installs, and upgrades keep what Settings changed.**
An all-users Setup runs elevated: running the user's `claude` or writing their config as admin
is a privilege problem, and the uninstaller could not undo it as the original user. The Connect tasks start
unticked on upgrades (`checkedonce`), and autostart starts unticked when Settings removed its
Run value; an unticked task removes nothing.

**Uninstall disconnects only this install's registrations, before it stops the daemon.**
`--disconnect-claude-desktop` and `--disconnect-claude-code` compare the registered command
with this install's `atoma-mcp.exe`, so another copy (a cargo install, a second install
folder) keeps working. They run before `atomad stop`, because `claude mcp get`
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

**A marker file says which brain the notes show.** `notes/.atoma-mirror.json` holds the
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
(ATOMA.md: human edits win over agent edits made in the same minute). Memories were already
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
its Stop message after the pass. `atomad stop` gave up after 10 s and the daemon ran on for
minutes (measured: stop failed at 10,049 ms, the daemon still up 70 s later). `Watcher::stop` now
sets a flag the pass checks every 500 notes (stop: 386 ms on the same brain). The stopped pass
writes no marker, so the next start writes every note again and finishes (50,000 notes in 105 s
on the next start, marker written).

## 2026-10-24 — Phase 4: webhooks, SDKs, the CLI, examples

**Webhooks are one tool behind four routes, and MCP does not list it.** `webhooks` (`action`
create, list, delete, deliveries) goes through `Brain::call` like every write (scope, audit,
`tool.called`, the live feed), and `/v1/webhooks` maps onto it with fixed actions. MCP clients
cannot receive a callback, so the tool would only cost every agent 400 chars of tool list:
`mcp_tools()` leaves it out, `suite_help` and `/v1/call` still know it.

**Only API keys and the owner register hooks.** "Per API key" is the contract, and it is also the
safe line: a hook is a standing channel out of the brain, and an agent token is an AI's own
credential, so an AI could open one without the human ever seeing it. Agent tokens get Forbidden
with the fix "ask the human for an API key". The owner's token (the human's own programs, the CLI)
may, as it may do everything. A hook belongs to the key's agent (`key-<name>`); a key sees and
deletes only its own, and another key's id is NotFound, not Forbidden.

**A hook needs brain:read, at every delivery.** Receiving events is reading the brain, the same
scope `GET /v1/events` checks. Events are queued only for hooks whose agent still holds
brain:read and, when credentials act as it, still has a live one; a delivery due after a revoke
fails untried. So revoking a key in the app stops its hooks within one event.

**`events` is required; `["*"]` is every type.** An implicit "everything" would include
`job.output` (one event per chunk of a running build) and grow with every new event type.

**The secret lives in the database, shown once.** HMAC needs the key itself at every delivery,
so it cannot be hashed like credentials. The tables are this device's own (never exported; import
and restore keep them as they are, so a restore never revives a deleted hook), the reply that
created a hook is the only place the secret appears, and the live feed's preview scrubs it
(`whsec_…`). The HMAC key is the whole secret string, so receivers paste it as they got it.

**The body is the SSE event plus `hook`.** One parser for `GET /v1/events` and webhooks (both SDKs
share the `Event` type). `X-Atoma-Delivery` (`d17`) and the body are the same on every retry:
at least once and unordered; receivers dedupe on the event `id`.

**Backoff ×3 from a minute, capped at 6 h: 8 tries over about 12 hours** (1, 3, 9, 27, 81, 243 min,
6 h). 2xx within 10 s is delivered; a redirect is a failure (not followed: it could point
anywhere, the daemon included). The queue is rows in SQLite, so retries survive restarts; an event
is queued when it happens, and a daemon that crashes between an event and its row loses that one.
Finished deliveries are kept 7 days, at most 200 per hook.

**The dispatcher starts before anything writes, and catches the last events on the way out.**
It subscribes right after the brain opens, before the last run's sessions are closed, plugins
settled or maintenance runs, so the digests of sessions a crash left open reach their hooks. At
shutdown the daemon subscribes as it begins stopping and, after the final session close, queues
what the stopped listener missed; those rows go out on the next start. An event the listener
took in its last moments may be queued twice, which at-least-once allows.

**One slow receiver holds up no other hook.** The first dispatcher sent a batch and waited for
all of it: on Windows a refused connection to localhost takes 2 s, so one dead hook delayed
every other hook's deliveries by 2 s a batch (seen in the app check). Now each try is its own
task (at most 32 in flight), and a claimed delivery is leased for 60 s instead of held in memory,
so it is sent once, and a daemon that dies mid-send retries it a minute later.

**Where a hook may point.** https anywhere; plain http only to localhost or a private-network or
link-local IP (events in the clear across the internet are a leak); no `user:password@` (it would
be stored and listed); never the daemon itself: refused at create time (from `daemon.addr`) and at
every try (the host resolved, any address on the daemon's port that is loopback, unspecified, its
own, or private when it listens on every interface). The receiver's answer body is never stored,
so a key learns only a status code about the URLs it names.

**The OpenAPI reply example is per route for a multi-route tool.** `response_doc` takes the first
JSON example after `<action>: ` in the help's Response section, so `GET /v1/webhooks` documents the
list, not the create reply; the SDK reply types come from these examples.

**The SDKs' typed layer comes from one small generator, not openapi-typescript or
datamodel-code-generator.** `scripts/gen-sdks.mjs` (Node, no dependencies) writes both languages
from `docs/openapi.json`, the same way, deterministically; `--check` in CI. One method per
operationId (`getBrainSearch`, `get_brain_search`) on `suite.api`, so routes added later (envs,
plugins) appear with a regeneration and no hand-written code. Replies in the spec are untyped
objects with documented examples, so reply types are inferred from the example with every field
optional and open (`[key: string]: unknown`, `TypedDict(total=False)`): typed where it helps,
never a parse error when the daemon adds a field.

**Python is typed with TypedDicts, and events are a dataclass.** Replies stay the dicts the API
sent (forward compatible, no copying), typed for editors and mypy; `Event` is a frozen dataclass
because it is one fixed shape both SSE and webhooks produce. `httpx` gives sync and async from one
dependency; the async client is a twin of the sync one rather than a wrapper (boring beats clever:
each reads top to bottom). Python 3.11+ (`typing.Required`).

**The TypeScript SDK needs only fetch and WebCrypto,** so it runs in Node 20+, Deno, Bun and a
browser. `verifySignature` uses `crypto.subtle.verify` (constant time).

**`agent` opens a session only for the owner's token.** With `daemon.token` a script must name
the agent it acts as; the SDKs open that session lazily on the first call. API keys and agent
tokens are their own agent (implicit sessions), so the option is ignored for them rather than
failing with Forbidden. A session the SDK opened itself is reopened once, and the request
retried, when the daemon answers `no_session` or "is not open on /v1" (a daemon restart, an idle
close); concurrent callers share the one new session, and a session the caller passed is never
replaced. A failed open is not cached. Text replies (`suite_help`, `plugin_<name>`) come back as
strings (`POST /v1/call/{tool}` documents both `application/json` and `text/markdown`, so the
generated type is `Record<string, unknown> | string`), and a daemon that cannot be reached is
`AtomaError` with code `unreachable` and a fix, not a bare fetch/httpx error.

**The CLI keeps one session per agent name for the owner.** `atoma` with `daemon.token`
runs as agent `cli` (`--agent` to change), in a session kept in `<home>/cli-session` and reopened
when the daemon forgot it: a script calling it a hundred times makes one session, not a hundred
started/ended pairs. Lines by default, the API's JSON with `--json`, events one JSON object per
line. Exit 1 prints the problem and its `fix`; 2 is a usage error. `env exec`/`env job` exit with
the command's exit code (1 for failed, timeout, lost), so `atoma env exec py pytest && deploy`
stops on failing tests. A command's own `--flags` go after `--` (as with `kubectl exec` and
`cargo run`), not docker-style (flags end at the command): with docker-style parsing a trailing
`--home`/`--url`/`--token` silently became part of the command and the CLI talked to the default
daemon. Without `--`, a misplaced flag is a usage error that shows the `--` form. `events` opens
no session (the owner's token needs none), so a stale `cli-session` cannot break it. `env` and `plugins` go through
`POST /v1/call/<tool>`, so they work whatever resource routes those get; `keys` and `approvals`
use the owner's `/api` (a key gets a plain "these are the human's" error). `files read` prints the
file unwrapped (a program reads it; `<<`/`>>` inside come back as `‹‹`/`››`, as the brain stores
the wrapped text).

**The installer puts the CLI in `{app}\cli`.** `atoma.exe` and the app's `Atoma.exe` are
one file name on Windows. With "Add to PATH" the cli folder comes first, so `atoma` in a
terminal is the CLI, not the app; the VC++ runtime DLLs are copied beside it too.

**Examples are tested.** The TypeScript suite runs the meeting-note script, the webhook listener
and the GitHub Action against a temp daemon; pytest runs the notebook's code cells. The Action is
dependency-free (fetch) because a JavaScript action cannot `npm install`, and marks release notes
untrusted: they are outside text an AI will later read.

## 2026-10-24 — Phase 4: environments

**An environment is an image; every job gets a fresh container.** `env_create` pulls the base
image (`python:<version>-slim`, 3.12 by default) and, with packages, runs `pip install` in a setup
container that has network but no host folder, then commits it as `atoma/<name>:<home id>`.
`env_exec` starts a new container of that image per job and removes it after: limits, network
and the mount are per job, a timeout is one `kill`, concurrent jobs never share a process table,
and only `/work` (the workspace) carries state between runs. Packages come at creation, with
network, so jobs run offline; an agent that needs more packages creates another env (a different
spec under a taken name is a Conflict whose fix names `<name>-2`, so one agent never rebuilds
another's env under it). The same name and spec again answers `action: exists`; a failed build
is built again.

**Containers are hardened beyond the contract's list.** `network_mode none` (bridge only for an
approved env), one bind mount (`/work`), `nano_cpus`/`memory` (= swap)/`pids_limit 512`, `cap_drop
ALL`, `no-new-privileges`, user = the workspace's owner on Unix (files written in `/work` stay the
human's; `65534` if that is root) or `1000:1000` with Docker Desktop. `HOME=/tmp`, `WORK=/work`.
Labels `atoma.home` (a hash of the home, so two homes on one engine never touch each other),
`atoma.env`, `atoma.job`; the suite lists, kills and removes containers only by them,
and the first detection of an engine removes this home's job containers no running job owns (a
daemon that died left them). An engine that runs Windows containers (GitHub's Windows runners) is
skipped with a note: the images are Linux ones.

**The venv fallback isolates nothing, and says so.** The briefing's third line (`Environments:
python -m venv (not sandboxed: no network or file isolation).`), `env_list`'s `runtime` and
`sandboxed: false` name it. A network env still needs the human's approval in venv mode: the
request is recorded the same way, and the rule is the same everywhere. What venv jobs do get: the
environment cleared down to what programs need (PATH, SYSTEMROOT, TEMP, HOME, ...; never the
daemon's tokens), the venv first on PATH, the workspace as working folder, the process tree
killed at the time limit (`taskkill /T` on Windows, a process group on Unix), and
`CREATE_NO_WINDOW`, so a job never opens a console on the human's screen. Python is found on PATH
without the Microsoft Store aliases (`WindowsApps\python.exe` opens the Store) and without the
`py` launcher, which may offer to install a version; `python_version` must match the Python found
unless `uv` makes the venv. The briefing line comes after the session line, which existing
clients and tests parse as it was.

**`runtime` in `[envs]`**: `auto` (default), `container` or `venv`, so the human can keep agents
on venvs while Docker runs, or refuse venvs; tests pin each path with it.

**Jobs answer within 20 s; polls wait too.** `env_exec` and `env_create` wait up to `wait_secs`
(0-20, default 20) and then return `{job, state: "running"}` with the output so far. A poll,
`env_exec({"job":"j5"})`, waits the same way instead of answering at once: an agent has no way to
sleep, and immediate answers turn into a polling loop that burns calls. `GET /v1/jobs/{job}` is
that call (so it can hang up to 20 s; `?wait_secs=0` answers at once). States: running, done (any
exit code: a failing test run is a result, not an error), timeout, failed (could not run, with
`error`), lost (a job a previous daemon left running, found on read). `env_create` is a job too
(pulls and installs can take minutes; 30 min cap).

**Output: 1 KB head + 3 KB tail.** The end of a run (the error, the summary line) matters most,
the start shows what it was doing; between them a line says how many bytes are left out and the
note names the `files_read` call for the whole log. The log (`.atoma/logs/j5.log`, capped
at 64 MB) starts with the command and ends with `[done: exit 0]`; it is a workspace file, so the
same `files:<project>` scope reads it, and hidden folders keep it out of `files_list`, search and
the watcher's inbox. Commands are a shell string or an argv array: argv needs no quoting, which
matters with `cmd.exe` in Windows venvs.

**Scopes.** `env_create` and `env_exec` need `env:exec` (new agents do not have it: running code is
the human's call once per agent); `env_exec` also needs `files:<project>` of the workspace it
mounts, and a poll the project of the job, since the output is that workspace's content.
`env_list` needs brain:read. `/v1/events` streams `job.ended` (no output) to any brain:read
holder; `job.output` goes only to the human's `/api/events` for the same reason.

**Network and secrets are separate approvals.** `network: true` files `env_network` (subject the
env name, details the whole spec); an agent the human granted `env:network` skips it. `secrets`
files `env_secrets` (a new approval kind: migration 6 rebuilds `approvals`, since its kinds are a
CHECK). An approval counts only for the exact spec it showed the human. Separate, because the risks
differ and together they are exfiltration: the human may give a key to an offline env and not a
networked one. Values live only in the OS keychain (`keyring`, service `[envs] keyring_service`),
set by the human (`PUT /api/secrets/{name}`, Settings › Secrets in the app; `GET /api/secrets`
lists names and whether each is set, never a value; audited by name). A job gets them as env vars;
every byte of its output passes a redactor before the log, the reply, the jobs row or the live
stream see it, including a value split across two reads (`[secret NAME]` in its place). A secret
missing from the keychain stops the job before it starts, naming who adds it. Redaction catches
the value as it is, not an encoding of it (base64, reversed): the approval is the control, the
redactor the safety net against a job that prints its environment by accident.

**Shutdown kills jobs.** `Brain::stop_jobs()` (the daemon calls it as it stops) signals every
runner, which kills its process tree or container and records the job as failed ("the daemon shut
down"); a call waiting on a job then returns and graceful shutdown is not held up.

**Ids and tables.** Jobs are `j5` (`ItemId::Job`, `brain_get` reads them), environments are keyed
by their slug name. `environments` and `jobs` (migration 6) are this device's own, like
credentials: never exported, kept across import and restore. The timeline gains `env.created`;
job runs stay out of the timeline (the `tool.called` of each `env_exec` already records them).

**One runtime of the crate's own.** `atoma-envs` runs bollard and the child processes on a
two-thread tokio runtime it starts on first use, so the synchronous brain calls it from any thread
(never `block_on`, which panics inside the daemon's runtime), and dropping it never blocks.

**Whether an env's venv or image is still there is the envs crate's answer.** `Envs::exists`
checks the venv's python, or asks the engine to inspect the image (404 is gone; no engine or
another error is "cannot tell", which changes nothing). The brain uses it in two places: an exec
that failed to run (its env is then `failed`, and the error names the `env_create` call with the
env's own settings), and `env_create` of an env that reads `ready` (rebuilt instead of answering
`exists`). It replaced a copy of the venv layout and a match on the engine's error text.

## 2026-10-24 — Phase 4: plugins, from building it

**WIT: capabilities are the imports, trimmed per plugin.** `wit/atoma-plugin.wit` declares
every host interface the world may import, one per capability. The build is handed a copy of the
world with the `import` lines of the capabilities the manifest did not declare removed, so a Rust
plugin that uses an undeclared import does not compile, a Python/JS one has no binding for it, and
the human only ever sees a plugin that could have reached what its manifest says. `check_imports`
re-reads the compiled component's imports as a backstop (and catches any stray WASI). `log` is a
capability like the rest: a plugin that logs declares it, so "reaches nothing" means an empty
`capabilities` list, nothing hidden. The one WIT quirk: `list` is a keyword, so `files-read`'s
listing is `list-files`.

**wasmtime 50 + WASIp2, synchronous.** The brain is synchronous and calls plugins inside
`spawn_blocking`, so the sandbox is `add_to_linker_sync` with `p2`; no async, no component-model
futures. WASI is linked but inert: `WasiCtxBuilder` with no preopens, no env or args, an empty
stdin, and sockets left denied (the default) — a plugin that opens a file or a socket traps inside
the guest, which is the escape test passing. stdout/stderr go to a 1 MB `MemoryOutputPipe`, read
back only to explain a failed call.

**Three limits, three mechanisms.** Memory is a `ResourceLimiter` capping total linear memory at
256 MB (a `memory.grow` past it traps). CPU is fuel (`set_fuel`, ~10 s on a current core, measured
with a busy loop); but a plugin blocked in a host call burns no fuel, so epoch interruption
(`set_epoch_deadline` + a thread ticking every 100 ms) is a 30 s wall-clock backstop. Classifying
the trap (`Trap::OutOfFuel` vs `Interrupt`, and our own `OverMemory` error) lets the error tell the
agent which limit it hit. Epochs fire only between wasm instructions, never inside a blocking host
call, so the two host calls that wait end by the call's deadline themselves: the linker shadows
WASI's `monotonic-clock` with one that cuts every `subscribe-*` at the deadline (a
`std::thread::sleep` of 10 h returns at 30 s and the call fails as over the wall limit; a
`describe()` that sleeps fails its checks the same way), and http-fetch's per-hop timeout is the
smaller of 10 s and the time left. An async engine would bound any host call, but would put the
synchronous brain and the blocking build of each fetch inside a runtime; in an inert sandbox these
are the only waits there are.

**Host imports run as the calling agent.** `brain-search`, `brain-remember` and `files-read` go
through `Brain::call_inner` — the same choke point as a direct tool call, minus the nudge and the
human's-question hint — with the agent's own `Ctx`. So a plugin cannot do what the agent cannot:
its brain:read / brain:write / files:\<project\> scopes, write limit, audit lines and timeline
events all apply, and a plugin that reads files is refused exactly when the agent would be.
`brain-remember` always stores untrusted and tags `plugin-<name>`, so a plugin can never launder
untrusted web text into a trusted memory.

**files-write is the plugin's own folder, nothing else.** `<home>/plugins/<name>/data/`, checked
by a path cleaner (relative, no `..`, no device names, no links out) and a post-canonicalize
`inside` check against a hand-planted junction, with 10 MB/file and 50 MB/folder caps. The brain
and workspace stay off-limits; a plugin that wants the workspace declares `files-read` and gets it
read-only, as the agent.

**http-fetch is the SSRF boundary.** HTTPS only; the host must be a domain the manifest's
`http_allow` lists (checked at create time: no IP literals, ports, schemes or `localhost`); and a
custom reqwest DNS resolver refuses any name that resolves to a loopback, private, link-local,
shared-CGN or otherwise non-public address, re-checked on every redirect hop. So a plugin cannot
reach `127.0.0.1:7878` (the daemon), the LAN, or a cloud metadata endpoint, even by pointing a
domain it owns at them. No proxies, 2 MB and 10 s per request, at most 5 redirects.

**State is files, not SQLite.** `<home>/plugins/<name>/plugin.json` holds the versions and their
state; the source, `plugin.wasm` and the compiled `plugin.cwasm` live under `v<n>/`. Nothing in
`brain.db`, so plugins are this device's own (like credentials and environments): a WebAssembly
binary and a build toolchain do not belong in the diffable brain export, and another device
rebuilds a plugin from its source if it wants it. The compiled `plugin.cwasm` makes a restart's
reload fast; wasmtime refuses it if the engine version or settings changed, and it is recompiled.

**plugins_create returns in 20 s; the build is a thread.** A Rust build can take a minute or two.
The call starts the build on its own thread and waits up to 20 s; a build that finishes files its
approval and the call returns `pending`, otherwise `building`. There is no job id (a plugin's
name and version already name the build), so the wait that `env_exec({job})` gives is
`plugins_create` again with the same arguments: it starts nothing and waits up to 20 s more for
the build of that exact source (`unchanged: true`), or `plugins_list({"name":...,"wait_secs":20})`
(0-20, default 0, so a plain list still answers at once; refused without `name`, since it waits
for one build). A different source while a version builds is refused (`conflict`, naming the
building version) rather than dropped behind that build's reply. The contract's "plugin builds
are jobs too" was not built: a `j` id would add a second way to name the same build, and
`env_exec({job})` polling a plugin build would read oddly; the wait is the same 20 s either way.

**A newer version supersedes older ones still waiting.** When a version reaches `pending`, older
`pending` versions become `disabled` ("superseded by v3 (approval a9)") and their approvals are
withdrawn (`Brain::withdraw_plugin_approval`: `expired` now, decided by `atoma`, with that
note, recorded as `approval.decided` so the app's badge and list refresh), so the human never
sees two reviews of one plugin and cannot put older code back by approving the stale one. A
decision that races the withdrawal answers with the note and loads nothing. Rolling back is a new
`plugins_create` of the old source. Pruning (the newest five versions) never drops an active,
pending or building version; approving one that was pruned anyway answers `state: gone`.

**The Rust template is checked by the Rust check.** A test takes the ```` ```rust ```` block of
`plugins_create`'s help and runs `check_rust` on it, so the template the agent copies and the
check that refuses `generate!` (the build adds it) cannot drift apart again; a refused Rust
source gets a Rust fix line, not the Python example.

**A container build that times out is removed.** Each build container gets a unique `--name`;
when the `docker run` CLI fails or is killed at the 10-minute limit (killing the CLI leaves the
container running: componentize-py and Wizer run the plugin's top-level code at build time, so a
top-level loop never ends), the build runs `docker rm -f` on it.

**A crash reply leads with what the plugin printed.** A Python traceback or a Rust panic message
says more than wasm frames (for Python, eleven frames of abort plumbing): the crash text is the
printed tail, then wasmtime's root cause; the top eight frames appear only when nothing was printed.

**Approval loads with no restart; MCP clients are told.** Approving a `plugin` approval (through
`/api/approvals`, which calls the host's `decided`) loads the component and records
`plugin.loaded`. The MCP handler subscribes to live events and, on `plugin.loaded`, sends its
client `notifications/tools/list_changed`; `list_tools` then includes the active plugins' tools
(appended to `mcp_tools()`). REST clients, which cannot receive a notification, call a plugin with
`POST /v1/call/plugin_<name>`. `webhooks` was already left out of MCP for the same reason; plugins
are the opposite case — added at runtime rather than hidden.

**Build modes and local toolchains under `.tools`.** `[plugins] build` is `auto` (containers when
an engine answers, else local), `container` or `local`, mirroring `[envs] runtime`. Local builds
look in `[plugins] toolchains` (a folder of `python/`, `node/`, `cargo/`) before PATH, so a
machine can carry the toolchains project-locally without a global install; CI populates `.tools`
and runs the example and security tests there, and the container path on its Linux runner. The
Rust plugin template (`crates/plugins/template/`) pins its dependencies in `Cargo.lock` and builds
`--locked` (and `--offline` in the container), so a plugin's dependency set is fixed and auditable.

## 2026-10-24 — Phase 4: the desktop views

**The human makes environments without an approval.** `POST /api/envs` runs `env_create` as
`human`, and the network and secrets gates are skipped for that caller only (`human` can never be
an agent's name, and the check also needs an unbound context). The human is who those approvals
ask; making them approve their own request would be ceremony. It returns at once (`wait_secs: 0`)
and the app shows the build's output live, instead of holding a request open for 20 s.

**Stop is per job.** The envs runtime had one stop signal for all jobs (daemon shutdown); each job
now gets its own `watch` channel carrying why it stops, so `POST /api/jobs/{id}/stop` kills one
job (its process tree, or its container) and it ends `failed` with `stopped: the human stopped
it`, while shutdown still says the daemon shut down. A watched runaway job is the case: waiting
for its `timeout_secs` (300 s by default) is not a control.

**Deleting an env removes only what Atoma made.** A venv folder (`<home>/envs/<name>`, from
the name, never from a stored path) or the image it committed (`atoma/<name>:<home id>`);
an env without packages runs its base image directly, and a pulled `python:3.12-slim` may be
used by anything else on the machine, so it stays. Refused while the env is being created or a
job runs in it (Stop first). With no engine answering, the row goes and the answer names the
`docker rmi` that removes the image; a missing engine must not make an env undeletable. Its jobs
and logs stay, and `env.deleted` is recorded as the human (a new event type, so webhooks and
`/v1/events` see it like `env.created`).

**Jobs in the app.** `GET /api/jobs` lists raw output (no untrusted wrapper: the app labels it as
program output instead, and Svelte renders it as text). Live output is what the daemon had when
the job was picked plus each `job.output` after, capped at the last 256 KB (the log file has all
of it); the log tab reads the last 512 KB from a line start. The list polls every 5 s while the
view is open, because a job that prints nothing sends no event until it ends. The live stream
shows `job.ended` (`j5 in py done (exit 0)`), never `job.output`.

**A plugin's source comes from its approval.** `GET /api/plugins/{name}` adds `review`: the
details of the approval its version filed (source, manifest, capabilities, description, schema,
sha256). That is exactly what the human approved, and it needs no new method on `PluginHost`.
A version whose build failed filed none and shows none: nothing of it ever ran. In Approvals the
plugin's `reason` (its own description) is not shown as "Why": the review shows the description
once, badged as the plugin's words. Capabilities are listed with what each allows; manifests
print short lists on one line.

**A plugin's calls are its `tool.called` events.** `GET /api/timeline` gained `tool`, filtering
on `data.tool`; no per-call storage was added for the view.

**Webhooks per key, made from the app too.** Settings › Webhooks groups hooks by API key (live
keys with no hooks too, so one can be added; revoked keys' hooks last). `POST /api/webhooks`
makes a hook for a key's agent, as if the key had (same checks, same owner), and the secret is
shown once in a dialog. **Retry** (a failed delivery) and **Resend** (a delivered one) set it
due now and wake the dispatcher (`atoma_webhooks::start` returns its `Notify`); it is one
more try, so a failed one that fails again stays failed rather than restarting the 8-try
schedule. A pending delivery is refused (409): it is already on its way.

**Secrets: names in the app, values only in a password field.** Settings › Secrets lists the
names environments ask for and whether the keychain holds each; **Set…** sends the value once
(`PUT /api/secrets/{name}`) from a password input that is cleared when its dialog closes, and
nothing ever reads a value back. A name no env asks for yet can be set ahead of time.

**Two more views, the same shortcuts.** Environments and Plugins sit after Inbox; Ctrl+1–9 stay
on the first nine views and Ctrl+0 on Settings (`SHORTCUTS`), so nobody's muscle memory moved.

## 2026-10-24 — Phase 4: the integration run

**The done checks are one test on one real daemon, driven as a stdio model would.**
`tests/tests/phase4.rs` writes JSON-RPC lines to the shim and reads its stdout, with no MCP
library in between, so what is checked is exactly what a stdio client gets, including
`notifications/tools/list_changed` arriving over the shim's GET stream on a connection opened
before the plugin existed. The human's part goes through `/api` as the app does. The webhook part
starts first and waits for the daemon's own first retry (1 minute, not a shortened schedule): it
falls while the plugins build, so checking the real schedule costs no extra time (about 85-110 s
locally). On CI the workspace run skips the plugin part (no toolchains yet); the Linux job runs it
again after installing them.

**`install.mjs` opens a session, and with the owner's token grants the installer
`plugins:create`.** `/v1` needs a session, so the one-command install failed outright. With the
owner's token (the human running it), asking for the scope would add a second approval for the
same act; the approval that matters is each plugin's, and that one still waits for the app. An
API key gets the usual scope request. It waits for the build (the reply is `building` at once)
so its line names the approval to grant, ends its session with what it created, and sets
`process.exitCode` rather than calling `process.exit()`, which trips a libuv assertion on Windows
while fetch's sockets close.

**The building note no longer singles out Rust.** From the `plugins_create` call to `pending`
(debug daemon, fresh home, `.tools`, validation included): Rust 14 s, Python 24 s, JavaScript
31 s; approval to `tools/list_changed` 15-41 ms. Only a first container image build takes
minutes.

**No lazy start for the plugin host.** `Plugins::start` creates the wasmtime engine, its epoch
thread and the http-fetch client at startup. The bench (release, 100k memories, quiet machine)
holds every target with room: cold start 24.3 ms (6.4 ms in-process), idle RAM 22.4 MB, 47.9 MB
with the mirror settled, `brain_search` p50 26.5 ms. Deferring them would save little and add a
first-use path to test. (A run with the workspace tests in parallel measured search p50 56.7 ms:
contention, not a regression; `Brain::call`'s search path did not change.)

## 2026-11-06 — The rename

**AgentSuite is now Atoma.** The project was renamed before Phase 5: crates (`atoma-*`), the
binaries (`atomad`, `atoma-mcp`, `atoma`), the data folder (`%APPDATA%\Atoma`, `~/.atoma`),
environment variables (`ATOMA_*`), headers (`Atoma-Session`, `X-Atoma-Signature`), resources
(`atoma://`), the SDK packages (`@atoma/sdk`, `atoma`) and the app id
(`com.inspectsoftware.atoma`). Kept as they were: the tool `suite_help` and the credential
prefixes `as_agt_`/`as_key_` (renaming them changes the public tool list and every key's format
for no gain). A brain in the old data folder is not moved: copy it to the new one.

## 2026-11-06 — Phase 5: connectors, remote mode, installers

**Connectors are one tool, `connector({name, action, …})`.** Five connectors with eleven
actions as tools would have taken the core surface from 22 to 33 tools, against Mission §4 (about
15). One tool keeps the tool list readable; its description names every connector and action,
`connector({})` says which are ready and granted, and `suite_help` has the details. A typo in a
name or action fails at parse time, before the scope gate, so it never files a scope request
for a connector that does not exist.

**A connector's output is untrusted, as one block.** Calendar titles, page titles, URLs, the
clipboard, command output, commit messages and diffs all come from outside. Wrapping each field
would add the delimiters dozens of times; the reply instead keeps short meta fields (counts,
offsets, the exit code) as JSON and puts everything read in one `data` string, wrapped once, one
line per item. Lines, not JSON objects: JSON inside a JSON string escapes every quote (found
using it, docs/AGENT_FEEDBACK.md).

**`connector` is not a write.** Reading a calendar saves nothing for the next agent, so it does
not stop the "nothing saved yet" nudge; and the write limit guards the brain, which connectors do
not change. The terminal, the one connector that changes this computer, is held back by its
per-command approval instead.

**Every terminal command is approved once, for that command in that folder.** The spec asks
for an approval per command. An approval matches by command text and folder, so approving
`npm test` in one repo approves nothing elsewhere, and is spent when the command runs
(`approvals.used_at`, migration 7; claimed in the same write that finds it, so two racing calls
run it once). An approved command not run within 24 h needs asking again. The shell is
PowerShell on Windows (what its users type) and `sh -c` elsewhere; no stdin, the human's home
folder by default, a time limit from `[connectors] terminal_timeout_secs` (120 s), and the whole
process tree is ended at the limit.

**The first terminal command asks the human once.** The scope `connector:terminal` alone allows
nothing (each command still needs approval), so asking for it first made the human decide
blind, then decide again on the command. Without the scope, the command's approval carries
`grants: connector:terminal` and approving it grants the scope too. Revoking the scope makes the
next command ask for both again. (Found using it, docs/AGENT_FEEDBACK.md.)

**Calendars are ICS, from files or feeds; recurrences come from the `rrule` crate.** Every
calendar app exports ICS or publishes a "secret iCal address", so no account or OAuth flow is
needed (and none is stored). Parsing is hand-written (unfolding, escapes, `TZID`, `VALUE=DATE`,
`DURATION`, `EXDATE`, `RECURRENCE-ID` overrides, cancelled events); RRULE expansion is not a few
lines, so it uses `rrule` (chrono-tz for IANA zones). A TZID chrono-tz does not know (Outlook's
Windows zone names) reads as this computer's zone. Feeds are cached 5 minutes in memory.

**Browsers are read from copies, Safari not at all.** Chrome, Edge, Brave, Chromium, Vivaldi and
Firefox keep their databases locked while running; copying the file (with its WAL or journal)
and opening the copy reads a consistent state without touching the browser's own file. Safari
needs Full Disk Access for the daemon, which is more than the feature is worth for now.

**Git is read-only and only for the repos the human listed.** Agents can already change files
in workspaces and run commands through envs or the terminal; the git connector is for looking at
the human's repositories, so it reads and never writes, and only the folders in
`[connectors] git_repos`. Each run disables what a repo's config could make git execute
(fsmonitor, external diff, textconv, pager) and refuses revisions or paths that look like
options. Patches page by `offset`.

**The clipboard is text only, held for the daemon's life.** On X11 and Wayland whoever writes the
clipboard must keep serving it, so the daemon keeps one `arboard` handle. Reading is capped at
16,000 chars, writing at 100,000.

**Remote mode is a second listener, not a different bind.** The spec's "explicit bind address":
`[remote] bind` is its own address, so turning remote mode on never changes how this computer's
own clients, the app and the shim connect, and turning it off again is one switch. It is TLS
only, agent tokens and API keys only (`daemon.token` is the machine's master key and never
leaves loopback), without `/api` or `/shutdown`, and refuses any Origin. A loopback `bind` is
allowed (TLS behind an SSH tunnel or a local reverse proxy, and tests without firewall prompts).

**A self-signed certificate unless the human brings one.** Made once with rcgen for this
computer's name, `localhost` and its addresses (or `[remote] hostnames`), and again when the
names change; the app shows its SHA-256 fingerprint and the file, which clients trust
(`NODE_EXTRA_CA_CERTS`, `SSL_CERT_FILE`) or pin. Host must be one of those names, which keeps
DNS rebinding out as on loopback. A remote listener that cannot start (bad certificate, busy
port) is an error in the log and in Settings, never a daemon that does not start.

**macOS and Linux installers are Tauri bundles; the Windows one stays Inno Setup.** Inno
Setup does what the Windows installer needs (per-user or all users, PATH, connecting Claude,
the VC++ runtime, keeping the brain on uninstall). On macOS (`.dmg`) and Linux (`.deb`,
`.AppImage`) the Tauri bundler packs the app, with the daemon and shim as `externalBin` (beside
the app binary, where the app looks for them) and the CLI as a resource under `cli/` (`atoma`
and `Atoma` would be one file on macOS's case-insensitive disk). The Installers workflow builds
all three on their own runners; this computer (Windows, no Inno Setup) built none of them.
The AppImage's daemon and shim live in its temporary mount, so connecting Claude Desktop from an
AppImage writes a path that changes each run: the `.deb` is the package to use with Claude.

**Autostart writes the file each OS reads at sign-in.** A LaunchAgent plist on macOS
(`RunAtLoad`) and an XDG autostart entry on Linux, both running the app with `--start-daemon` as
the Windows Run value does; no `launchctl` or systemd calls, so it takes effect at the next sign-in
and needs no privileges.

## 2026-11-06 — Installers for every change

**Every push to `main`, every pull request and every tag builds the three installers, and each
is installed and run.** The human asked for an installer for every change and every feature.
A local hook would rebuild for minutes after every edit and could build only this OS's
installer (and this machine has no Inno Setup, macOS or Linux); CI builds all three on their
own runners, in parallel with the tests. Building is not enough to know an installer works,
so each job installs what it built the way a user would and runs the installed binaries
(`scripts/smoke-installed.mjs`: the daemon in a temp home answers, the CLI writes and finds a
memory, the shim answers), and checks the Windows and Debian uninstalls. The smoke test is Node,
not bash: it runs the same on all three runners and on a Windows machine without bash. Branch and
pull-request builds are run artifacts with the short commit in each file name (GitHub keeps
them for the repository's artifact retention, 90 days by default); a newer push to a pull
request cancels its older run, while `main` and tags build every commit. A tag also attaches its
installers to the release. macOS runner minutes cost more than the others on private
repositories; dropping `pull_request` from the triggers keeps installers to `main` and tags.

## 2026-11-06 — The redesign and The Border

**One dark look, taken from the human's references.** The app follows four example videos the
human gave (a technical product site, a 3D portfolio with HUD overlays, a contour-line data
piece, an X-ray butterfly with section boxes): a charcoal ground with a faint blueprint grid,
tiles that share 1 px hairlines, square corners, mono uppercase labels with square markers,
bracketed status tags, and one green accent, with red kept for failures and amber for what
waits on the human. The light theme, its Settings switch and its palette actions went: every
reference is dark, and one theme done properly beats two done halfway. The token names stayed,
so every view kept working while it was restyled.

**"Brain map" became The Border, a terrain of the agents; the graph is its 2D mode.** The human
named the place: where the models live and keep their memories. Each agent is a peak, the
projects sit on the ridges between the agents that worked on them, and the borders are drawn
where one agent's ground meets another's. The view id stays `map`, so Ctrl+2, the palette and
"On the map" links still land there; an entity that is not on the terrain (a person, a topic)
switches to the graph.

**Canvas 2D with an orthographic camera, not three.js.** The look is line art: 1 and 2 px lines
and dashes, drawn see-through. WebGL ignores line width on Windows, so three.js would need its
fat-line helpers for the selected outline, and nothing here needs a depth buffer. With an
orthographic camera every contour level projects by one affine matrix, so each level is a
world-space `Path2D` placed with `addPath(path, matrix)`: a few strokes per frame, no
per-vertex work for contours, and nothing drawn while nothing moves. No new dependency.

**Peaks keep their places.** Each agent takes a sunflower slot stored per data folder, so a new
agent never moves the others; heights are the log of memory counts (the tallest is 1, every
agent with memories at least 0.22 so it shows two rings beside a giant), from `/api/agents`
when the agent is registered and from the sample otherwise (`human`, shown as "≥ n" when the
sample is cut). A share handle on a peak (`▲ 0.30 ▼`) steps between peaks; dragging it would
misstate the data, so it does not reshape anything.

**The terrain asks for projects only on the entity side.** `/api/graph` fills its limit with
entities first, so on a big brain a plain `memories=true` request returns no memories at all;
`kinds=project` keeps the entity side small and leaves the limit to memories.

**Live writes land before the reload.** A `memory.created` or `decision.made` drops a point where
the reload will put it (importance 3, the daemon's default, so it does not jump) with a ripple,
and the terrain reloads at most every 1.2 s. The graph's reload now also listens for
`decision.made`, which it missed.

**Importance is a handle, not a select.** `◀ 3 ▶` with the scale as ticks, a `spinbutton` for
the keys, in Memories and the entity drawer. The installer's wizard images and the app icon
were redrawn from the new mark (`installer/images/make.py`, `tauri icon`), so all three
installers ship it.