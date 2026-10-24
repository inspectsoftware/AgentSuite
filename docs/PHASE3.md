# Phase 3 contract: the viewer, complete

Spec: AGENTSUITE.md "Human viewer app" and Phase 3. The desktop app (docs/DESKTOP.md) already
has Live, Memories, Timeline, Agents, Settings and the terminal. Phase 3 adds what the spec
asks for that is still missing, plus views for everything Phase 2 added. Same look (the
"AgentSuite Desktop" design canvas), same rules: token only in Rust, hostile text rendered as
text, keyboard-first, every launch in tests on a hidden desktop.

## Brain map (graph view)

- `sigma.js` + `graphology` (WebGL), ForceAtlas2 in a web worker; smooth at 50k nodes.
- Nodes: entities (colored by kind, sized by importance and memory count) and, when toggled,
  memories (small, colored by kind) attached to their entity. Edges: links (labelled by `rel`
  on hover) and memory → entity.
- Filters: kind, agent (created_by), date range (updated_at), project neighbourhood (n hops);
  search box highlights matches; "focus" collapses to a node's neighbourhood.
- Click a node → drawer. Layout positions cached per brain in local app storage so reopening is
  instant; the view stays live (new nodes animate in from LiveEvents).
- Daemon: `GET /api/graph?kinds=&agent=&since=&memories=bool&limit=` →
  `{nodes: [{id, kind, label, importance, size, agent, updated_at}], edges: [{id, src, dst, rel}]}`;
  capped (default 5,000 nodes, max 50,000) with `truncated: true` when cut.

## Drawers (open < 100 ms)

A right-side panel over any view, opened from the map, search, lists or links:

- **Entity / project / person / topic**: summary + status (editable), memories (grouped by
  kind; decisions first), files (project workspaces), tasks (projects), linked items, version
  history with diffs.
- **Agent**: model(s) seen, scopes (grant/revoke), credentials (tokens/keys bound to it), open
  and recent sessions, recent calls, memories written, End session.
- **Memory**: the Memories detail, reusable.
- Versions: side-by-side or inline word diff between any two versions, one-click restore
  (`/api/memories/{id}/revert`, entity equivalent).

## Approvals

Queue of pending approvals (`/api/approvals`, Phase 2): scope requests, bulk deletes, and the
kinds later phases add (plugins, network environments, terminal commands). Each shows who asked,
when, why, the exact subject, and a preview (for deletes: the items; for plugins later: source
and requested capabilities; for edits: a diff). Approve / Deny with optional note; expiry
countdown; badge count in the sidebar; LiveEvent `approval.requested` raises an in-app toast
(no OS notification during tests).

## Tasks board

Columns by status (open, in progress, blocked, done), per project, cards show assignee, claim
holder + lease countdown, priority, dependencies. Human can create, edit, reassign, change
status, release a stale claim. Owner endpoints: `GET/POST /api/tasks`, `PATCH /api/tasks/{id}`,
`POST /api/tasks/{id}/release` (human actions, evented as `human`).

## Files

Per-project workspace browser: tree, preview (text with syntax-light monospace, images),
version list with diff and restore, open folder. Owner endpoints: `GET /api/files/{project}`
(tree), `GET /api/files/{project}/{*path}` (content + versions), `POST
/api/files/{project}/{*path}/restore {version}`.

## Inbox

List of watcher items (Phase 2) with what they concern; dismiss; link to the files.

## Settings additions

- **Agents & keys**: every agent with its scopes (toggle; `files:<project>` per project),
  agent tokens and API keys (create → secret shown once with copy, revoke, expiry, rate limit),
  last used.
- **Watched folders**: list from config `[watcher] folders`, add/remove (folder picker), saved
  to config.toml.
- **Resource limits**: the config keys that exist (writes per agent per minute, forgets per agent per hour, idle
  unload, session idle minutes, snapshot/soft-delete retention).

## Command palette (Ctrl/Cmd+K)

Over everything: memories (hybrid search), entities, agents, tasks, files, approvals, and
actions (Start/Stop daemon, Snapshot, Sync, Export, Open data folder, Settings sections,
switch theme). Arrow keys + Enter; typed prefixes `>` actions, `@` agents, `#` entities.
**Ask mode** (`?` prefix or a toggle): routes a question to a connected agent. The daemon
stores it as a task assigned to that agent with label `question`; the agent's next tool reply
carries a one-line hint ("The human asks (k12): … answer with tasks_update") and its briefing
lists it; the answer (task body + done) appears in the palette and as a toast. If the agent's
MCP client declared the `sampling` capability, the daemon may instead ask through
`sampling/createMessage` (optional; record which was built).

## Done checks

- Map renders 50k synthetic nodes at ≥ 30 fps while panning (measured over CDP on the hidden
  desktop with a seeded brain), first paint of the map < 1.5 s at 5k nodes.
- Every spec viewer item exists and works: brain map, drawers, timeline, live activity with
  stop, approvals with diff/preview, search palette with ask mode, settings (agents/scopes, API
  keys, watched folders, limits, snapshots/restore), editing rules (human edits recorded as
  `human` and win; history with diff and one-click restore).
- Drawer open < 100 ms (measured).
- Tests: vitest for the new logic, cargo tests for new endpoints, the hidden-desktop CDP run
  covering each new view.

## As built (2026-10-24)

Everything above exists; where the code chose or differs (reasons in DECISIONS.md):

- `GET /api/graph` also takes `until` and returns `total`, an entity's `memories` count and
  `untrusted`. Neighbourhood (n hops) and focus are filters in the app, which holds the whole
  graph; kind, agent and dates also go to the daemon whenever the brain is bigger than the map.
- Ask mode is a task plus a hint; `sampling/createMessage` was not built. A question is its
  assignee's to answer: other agents are refused, and its title stays the human's words. The
  answer names who gave it.
- Human edits win: an entity for a minute against `brain_link`, a task for a minute against
  `tasks_update` without `if_version` and `session_end` `done`, memories through proposals.
- The human's inbox leaves out the `approval` items that tell agents the human's decisions.
  `GET /api/tasks?query=` matches every word, in the title or the body.

Done checks, measured on the installed release build (hidden desktop, CDP, hash embedder):

| Check | Result |
| --- | --- |
| Map at 50,000 nodes (49,999 links) while panning, ≥ 30 fps | 94 fps (p95 frame 34.8 ms); zooming 119 fps; while ForceAtlas2 runs 90 fps; fetch and build 1.4 s |
| First paint of the map at 5,000 nodes, < 1.5 s | 462 ms and 251 ms, two opens with no cached layout (5,000 of a 50k-entity brain) |
| Drawer open, < 100 ms | entity drawers: 4.3 ms cold and 1.4 ms warm (the app's mark, medians); click to paint 23.3 ms cold, 19.3 ms warm; every open of the run under 43 ms |
| Every view on the hidden desktop | 90 of 90 checks: approvals with previews and notes, scopes, keys, files with diff and restore, the task board by keyboard and drag, drawers with history and restore, the palette and Ask mode, live stop, inbox, watched folders, limits, both themes, no console errors |
