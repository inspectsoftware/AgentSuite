# Agent feedback

ATOMA.md's definition of done: "connect yourself as an agent, use the suite for a real task, and
write what felt clumsy. Fix the top three items."

## The session (2026-11-06)

The agent: Claude (claude-opus-5-5), as `claude-code`, over Streamable HTTP MCP (`/mcp` with
`daemon.token`), from a shell script that speaks JSON-RPC, against a debug `atomad` in a temp
home with a calendar file and this repository set up as connectors. The human's side (approvals)
went through `/api` with the same token.

The task: write the Phase 5 as-built notes. In order: `session_start` (project `atoma`),
`connector({})`, `connector` git `status`, `log` and `diff` of one file (to see what Phase 5
touched), calendar `events` for the review week, `brain_remember` of the connector design
decision, `tasks_update` for a follow-up, `connector` terminal `run` of `cargo --version`,
`files_write` of the draft, `session_end` with summary, learned and next.

What worked without friction: the briefing and instructions oriented me in one call; every
refusal named the approval and the exact call to retry; calendar times came back in the
human's own offset with recurrences expanded; untrusted text was always fenced; `session_end`
turned my next step into a task.

## What felt clumsy, ranked

1. **The first terminal command needed two human decisions.** `connector:terminal` was a
   scope request (approve), then the command was a terminal request (approve again), then the
   retry ran it. The human sees the exact command the second time only; the first decision is
   blind. **Fixed:** without the scope, the command's own approval asks for both at once
   (`details.grants`), shows the command, and approving it grants `connector:terminal`; later
   commands each still ask. One decision, made with the command in view.
2. **Connector replies were JSON inside a JSON string.** Every list item was a JSON object
   on its own line inside the untrusted block, so every quote came back escaped (`{\"path\":…}`):
   hard to read, about a third more tokens, and `git status` of this repo (50 entries) came to
   about 3.3 KB, over the 2 KB target. **Fixed:** one plain line per item (`M src/main.rs`,
   `50d9d96 2026-10-24 ada: Phase 4 …`, `2026-11-09 10:00–10:30 +02:00 · Weekly sync · Work`),
   and `git status` lists 20 files by default (`limit`, `more` counts the rest). The same status
   now fits in about 1 KB.
3. **A long diff could not be read past 6,000 chars.** `diff` cut the patch and the note said
   "pass path to see one file's changes", although I had passed `path` (one big file). There was
   no way on. **Fixed:** `diff` and `show` page their patch: a longer one answers `next_offset`
   and a `note` holding the exact call that reads the next page (`offset`); the stat comes with
   the first page only.
4. **Approving from PowerShell failed.** The error told me to `POST /api/approvals/a1/approve`;
   PowerShell's `Invoke-RestMethod -Method Post` sends an empty body with a form Content-Type,
   which was refused ("Expected request with `Content-Type: application/json`"). **Fixed:** an
   empty body decides without a note, whatever its Content-Type.
5. **The human could not tell what a connector scope request was for.** The reason read
   "connector needs it". **Fixed:** it names the connector and action ("connector git status
   needs it"), and so does the agent's error.
6. Not fixed: the briefing does not say which connectors are ready or granted; `connector({})`
   is one call away and the tool list describes them, so the briefing stays short. Keys in JSON
   replies come back sorted alphabetically (`actions` before `name`), as everywhere in the API.
7. Not fixed: `files_write` to the project workspace needed its own `files:atoma` approval in
   the same session. That is the Phase 2 design (a workspace is a scope), and the error said so.

The fixes are covered by `crates/brain/tests/connectors.rs` (one approval for the first
terminal command; rows without JSON), `crates/connectors/src/git.rs` (paging reads every line
of a 1,000-line patch once) and `crates/daemon/tests/api.rs` (an empty, form-typed POST to
`/api/approvals/a2/deny` decides).
