# Atoma

A local, persistent shared brain for every AI on your computer. Claude, a local Llama or any
other MCP client connects, gets a short briefing in one call, and leaves what it learned for the
next one.

Status: **all five phases built**. Phase 1 is the brain core (memories, entities, links, hybrid search,
timeline, sessions, MCP over HTTP and stdio) with the Windows desktop app and its installer.
Phase 2 adds shared project workspaces (files), a task board with claims, agent tokens and API
keys with scopes the human approves, the REST API `/v1`, a watcher that tells agents what changed
on disk, and a Markdown mirror of the brain you can open in Obsidian. Phase 3 completes the app:
The Border (the brain as a map), drawers with version diffs, approvals, the task board, files, the inbox, and a
command palette that can ask an agent a question. Phase 4 lets agents run code in sandboxed
environments and write their own tools as WebAssembly plugins you approve once, and adds webhooks,
TypeScript and Python SDKs and the `atoma` CLI. Phase 5 adds connectors to this computer
(calendars, browser bookmarks and history, the clipboard, the terminal with an approval per
command, git repositories), remote access over TLS for other computers, macOS and Linux
installers, and starting the daemon at sign-in on every OS. The plan: [ATOMA.md](ATOMA.md);
what each phase built: `docs/PHASE2.md` … `docs/PHASE5.md`; what using it as an agent was like:
[docs/AGENT_FEEDBACK.md](docs/AGENT_FEEDBACK.md).

## The desktop app

![Live: connected agents, the live stream and the terminal](docs/screenshots/live.png)

Atoma (`Atoma.exe`) shows what your agents do with the brain, as they do it:

- **Live**: daemon, search mode, brain size, sessions, memory use and last sync; Start/Stop
  daemon, Sync, Snapshot and Open data folder; each connected agent with what it is doing now
  and an End button; and the live stream of every tool call, with its arguments and result one
  click away. Agents can narrate their work with `session_note`; notes show in italics. Filter by
  agent or writes, or pause the stream.
- **Memories**: hybrid search, kinds, flagged and forgotten; each memory with its history and
  links; edit, pin, forget, restore, revert to an older version, or write a new one.
- **The Border**: the brain as a terrain where your agents live. Each agent is a peak, as tall
  as the memories it wrote; its memories are points on its slopes (the more important, the
  higher), the projects sit on the ridges between the agents that worked on them, and dashed
  borders run where one agent's ground meets another's. Select a peak for its model, sessions,
  calls and projects; new writes land as you watch. **Graph** switches to every entity, and
  with a switch every memory, as a graph (WebGL, smooth at 50,000 nodes) with links between
  them; filter by kind, agent, dates or a project's neighbourhood, search to highlight, focus
  on one node. Both stay live while agents write.
- **Tasks**: the board by status and project, with assignee, claim and lease countdown,
  priority and dependencies; create, edit, reassign, cancel (with Undo) or release a stale claim.
- **Files**: each project's workspace as a tree, with a preview, versions with a diff and restore.
- **Approvals**: what agents ask of you (a scope, a bulk forget) with who, why, a preview of
  what it allows or forgets and the time left; approve or deny with a note the agent reads.
- **Inbox**: what the watcher saw (files changed in a workspace, new downloads, edited notes).
- **Timeline** of everything that happened, **Agents** (open and recent sessions) and
  **Settings** (connect Claude Desktop and Claude Code, agents and keys with their scopes,
  watched folders, connectors (calendars, git repos, the browsers found), remote access, sync
  repo, export and import, snapshots and restore, engine and limits, start at sign-in).
- A **drawer** opens over any view for an entity, an agent or a memory: its memories, files,
  tasks, links and every version with a word diff and one-click restore; an agent's scopes,
  keys and sessions.
- A **terminal** at the bottom runs `atomad` commands (`status`, `export`, `import`,
  `sync`, `restore`, `stop`, `--help`) and shows the daemon log.

![Memories: search, kinds, a memory with its details and history](docs/screenshots/memories.png)

![The Border: each agent a peak, its memories on the slopes, one agent selected](docs/screenshots/border.png)

![Approvals: a scope request with its preview, and a note for the agent](docs/screenshots/approvals.png)

![An agent's drawer: its harness (scopes, the agent, the tools of its recent calls), sessions and scopes](docs/screenshots/agent-drawer.png)

**Ctrl+K** opens the command palette over everything: memories, entities, agents, tasks, files,
approvals and actions (`>` actions, `@` agents, `#` entities). `?` asks a connected agent a
question: it becomes a task for that agent, its next reply and briefing carry it, and the answer
shows in the palette and as a toast.

![The command palette](docs/screenshots/palette.png)

When the daemon is not running, every view says so and offers **Start daemon**. Ctrl+1–9 and
Ctrl+0 switch views, Ctrl+` opens the terminal, Esc closes a drawer. The app never holds the
daemon's token in the page: its Rust side makes every call. Contract and details:
[docs/DESKTOP.md](docs/DESKTOP.md).

## Install on Windows

Run `Atoma-Setup-<version>.exe` (Windows 10 version 1903 or later, 64-bit). It installs
for your account (no admin rights; pick "all users" in its first dialog if you want that) into
`%LOCALAPPDATA%\Programs\Atoma`: the Atoma app, the daemon `atomad`, the MCP shim
`atoma-mcp`, the `atoma` CLI (in `cli\`), the example plugins (`plugins\examples\`, with
the WIT they implement in `wit\`) and the Visual C++ runtime they need. Setup offers:

- a desktop shortcut, and `atomad`, `atoma-mcp` and `atoma` on your PATH for
  terminals;
- connecting Claude Desktop, and Claude Code when `claude` is on your PATH (restart them
  afterwards). These two are offered only when installing for your account; with "all users",
  connect them from the app's Settings;
- starting the daemon when you sign in (also a switch in Settings). Without it, the first MCP
  client starts it, or Start daemon in the app.

The app needs the Microsoft Edge WebView2 Runtime, which Windows 11 includes; Setup links the
download if it is missing. The installer is not code-signed yet, so SmartScreen warns: click
"More info", then "Run anyway".

To upgrade, run the newer installer: it stops the daemon and closes the app first, and keeps
what you changed in Settings (it does not reconnect Claude or turn the sign-in start back on).
Uninstalling (Settings > Apps) does the same; an install for your account also removes itself
from Claude Desktop and Claude Code. Your brain in `%APPDATA%\Atoma` stays unless you
choose to delete it.

Unattended: `Atoma-Setup-<version>.exe /VERYSILENT /SUPPRESSMSGBOXES /TASKS="addtopath,claudedesktop"`
(tasks: `desktopicon`, `addtopath`, `claudedesktop`, `claudecode`, `autostart`; `/ALLUSERS` for
every user). `unins000.exe /VERYSILENT` in the install folder uninstalls and never deletes the
brain.

## Install on macOS and Linux

- macOS 11 or later: open `Atoma_<version>_<arch>.dmg` and drag Atoma to Applications. The app
  is not signed or notarized yet: the first time, right-click it and choose Open (or run
  `xattr -dr com.apple.quarantine /Applications/Atoma.app`). The daemon `atomad` and the shim
  `atoma-mcp` are inside the app (`Atoma.app/Contents/MacOS/`), the CLI in
  `Atoma.app/Contents/Resources/cli/atoma`.
- Debian, Ubuntu and derivatives: `sudo apt install ./atoma_<version>_<arch>.deb` puts the app,
  `atomad` and `atoma-mcp` in `/usr/bin` and the CLI in `/usr/lib/Atoma/cli/atoma`. Other
  distributions: the `.AppImage` (`chmod +x`, then run it). To connect Claude Desktop, use the
  `.deb`: an AppImage's shim lives in a temporary mount whose path changes each run.

Then open Atoma: Settings connects Claude Desktop and Claude Code and turns on starting the
daemon when you sign in (a LaunchAgent on macOS, an XDG autostart entry on Linux). The brain is in
`~/.atoma`.

### Installers for every change

The Installers workflow (`.github/workflows/installers.yml`) builds all three installers for
every push to `main`, every pull request and every `v*` tag, then installs each on its own OS
and runs what it installed (`node scripts/smoke-installed.mjs <atomad> <atoma-mcp> <atoma>`:
the daemon starts in a temp home, the CLI writes and finds a memory, the shim answers; on
Windows and Debian the uninstall is checked too). Download them from the run's page (Actions >
Installers, artifacts `atoma-<OS>-<run>`, file names carry the commit); a tag attaches them to
its GitHub release. To build one on your own machine: `bash scripts/build-installer.sh` (macOS,
Linux) or the PowerShell script below (Windows).

### Build the installer

Needs the [Requirements](#requirements) below (the Build Tools' "Desktop development with C++"
also supplies the VC++ runtime Setup ships) plus Node.js and
[Inno Setup 6](https://jrsoftware.org/isdl.php); pnpm is fetched with `npx` if it is missing:

```powershell
powershell -ExecutionPolicy Bypass -File scripts\build-installer.ps1
```

It release-builds the daemon, the shim, the CLI and the app, then writes
`dist\Atoma-Setup-<version>.exe` (version from `Cargo.toml`) and prints its size and
SHA-256. The wizard images come from `installer\images\make.py`; rerun it after changing the
logo. To work on the app itself: `cd apps\desktop`, `npx pnpm@9 install`, then
`npx pnpm@9 tauri dev`.

## Requirements

To build from source:

- Rust stable 1.90 or newer (`rustup update stable`).
- A C compiler for the bundled SQLite and sqlite-vec: Visual Studio Build Tools ("Desktop
  development with C++") on Windows, Xcode Command Line Tools on macOS, `gcc` or `clang` on Linux.
- Internet access for the first build (crates and the ONNX Runtime library) and for the first
  daemon start (the ~35 MB embedding model, downloaded once). After that everything runs offline.
- Git, only for `atomad sync` (moving the brain between devices).

## Build and install

```sh
git clone https://github.com/inspectsoftware/Atoma.git
cd Atoma
cargo install --locked --path crates/daemon   # atomad, the daemon
cargo install --locked --path crates/shim     # atoma-mcp, the stdio bridge
```

Both land in `~/.cargo/bin` (Windows: `%USERPROFILE%\.cargo\bin`), which rustup puts on your
PATH. The first build takes a few minutes.

## First run

You do not have to start anything: the first MCP client that runs `atoma-mcp` starts the
daemon in the background. To start it by hand and watch it:

```sh
atomad                              # Ctrl+C stops it
curl http://127.0.0.1:7878/health        # {"service":"atomad","embedder":"ready",...}
```

The first start writes `config.toml` and `daemon.token` and begins the model download in the
background; search runs in keyword mode (and says so) until the model is ready a few seconds
later.

## Stopping the daemon

```sh
atomad stop
```

It asks the daemon of your data folder to shut down (open sessions are closed with a digest)
and waits up to 10 s until it has. If none is running it says so and exits 0. MCP clients that
were connected lose their session: their Atoma tools answer `the MCP session ended` until
you restart the client, which starts the daemon again (so restart them after an `import` or
`sync` has finished). A newly started MCP client also starts it. One daemon serves one data
folder: starting a second one prints `atomad is already running for this home (ADDR)` and
exits.

## Connect Claude Desktop

Edit `claude_desktop_config.json` (Claude Desktop: Settings > Developer > Edit Config):

- Windows: `%APPDATA%\Claude\claude_desktop_config.json`
- macOS: `~/Library/Application Support/Claude/claude_desktop_config.json`

```json
{
  "mcpServers": {
    "atoma": {
      "command": "C:\\Users\\YOU\\.cargo\\bin\\atoma-mcp.exe"
    }
  }
}
```

On macOS use `"/Users/YOU/.cargo/bin/atoma-mcp"` (Claude Desktop does not read your shell
PATH, so give the full path). Restart Claude Desktop, then ask it: "Start an Atoma session
and show me the briefing." It calls `session_start` and gets the briefing back.

## Connect Claude Code

```sh
claude mcp add --scope user atoma -- atoma-mcp
```

Run `/mcp` inside Claude Code to check that `atoma` is connected.

## Connect any HTTP MCP client

Streamable HTTP at `http://127.0.0.1:7878/mcp`, with the header
`Authorization: Bearer <token>`. The token is the content of `daemon.token` in the data folder
(below). For example, Claude Code over HTTP instead of the shim:

```sh
claude mcp add --scope user --transport http atoma http://127.0.0.1:7878/mcp \
  --header "Authorization: Bearer $(cat ~/.atoma/daemon.token)"
```

On Windows the data folder is `%APPDATA%\Atoma`. In PowerShell:

```powershell
claude mcp add --scope user --transport http atoma http://127.0.0.1:7878/mcp `
  --header "Authorization: Bearer $(Get-Content $env:APPDATA\Atoma\daemon.token)"
```

Requests must use the host `127.0.0.1` or `localhost`, and browsers are refused (no `Origin`
other than the daemon's own), so web pages cannot reach your brain. Clients that only speak
stdio use `atoma-mcp`, which also takes `--url` and `--token`.

## REST API

Everything the MCP tools do is also plain HTTP at `http://127.0.0.1:7878/v1`, with the same
bearer token (or an agent token or API key), scopes and audit: open a session with
`POST /v1/sessions`, then send its id in the `Atoma-Session` header (API keys may skip
that). Errors are RFC 9457 problem details whose `fix` is the request to send. Browse and try
every route at `http://127.0.0.1:7878/docs` (offline); the OpenAPI 3.1 description is
`/v1/openapi.json` and [docs/openapi.json](docs/openapi.json). API changes are listed in
[CHANGELOG.md](CHANGELOG.md).

```sh
T=$(cat "$APPDATA/Atoma/daemon.token")        # ~/.atoma/daemon.token on macOS/Linux
curl -s -H "Authorization: Bearer $T" -H 'Content-Type: application/json' \
  -d '{"agent_name":"my-script","model":"none","project":"webapp"}' http://127.0.0.1:7878/v1/sessions
# {"session":"s12","briefing":"# Atoma briefing ..."}; then, with -H 'Atoma-Session: s12':
#   GET  /v1/brain/search?query=deploy        POST /v1/memories {"text":"..."}
#   GET  /v1/tasks                            POST /v1/tasks {"title":"..."}   POST /v1/tasks/k3/claim
#   PUT  /v1/files/webapp/notes/plan.md (raw body; If-Match: "<etag>" to replace)
#   GET  /v1/events?types=task.changed        (Server-Sent Events)
#   POST /v1/sessions/s12/end {"summary":"...","next":["..."]}
```

`scripts/curl-demo.sh` (bash and curl) and `scripts/curl-demo.ps1` (PowerShell) run the whole
sequence (sessions, memories, links, files with `If-Match`, tasks, timeline, live events)
against the running daemon: `bash scripts/curl-demo.sh`, or with a key,
`ATOMA_TOKEN=as_key_... PROJECT=webapp bash scripts/curl-demo.sh` (the key needs
`"scopes":["brain:read","brain:write","files:webapp"]`).

## Agent tokens, API keys and approvals

`daemon.token` is yours: the app, the CLI and the stdio shim use it, and over MCP or `/v1` it may
act as any agent. To give a script or another program less, create a credential (owner only,
with `daemon.token`); its secret is shown once:

```sh
curl -s -H "Authorization: Bearer $T" -H 'Content-Type: application/json' \
  -d '{"kind":"api_key","name":"ci","scopes":["brain:read","files:webapp"],"rate_limit_per_min":60}' \
  http://127.0.0.1:7878/api/credentials        # -> {"secret":"as_key_...", ...}
curl -s -H "Authorization: Bearer $T" -H 'Content-Type: application/json' \
  -d '{"kind":"agent","agent":"codex"}' http://127.0.0.1:7878/api/credentials   # as_agt_...: acts only as codex
```

An API key acts as agent `key-<name>` with exactly its scopes; an agent token as its agent. Both
work on `/mcp` and `/v1` only. `GET /api/credentials` lists them (never the secret) and
`POST /api/credentials/{id}/revoke` stops one at once. Scopes: `brain:read`, `brain:write`,
`files:<project>`. When an agent lacks one, the call fails with "Approval a7 waits for the
human" and the request waits for you (24 h):

```sh
curl -s -H "Authorization: Bearer $T" "http://127.0.0.1:7878/api/approvals?status=pending"
curl -s -X POST -H "Authorization: Bearer $T" http://127.0.0.1:7878/api/approvals/a7/approve   # or /deny
```

Approving grants the scope (the agent's retry works), and the decision shows in every agent's
next briefing. A forget beyond an agent's budget (5 items per hour) is filed the same way
(`delete`); approving it forgets the items. The app's Approvals view does the same, with a note
the agent's next briefing shows (`POST .../approve {"note":"..."}` here).

## Command line, SDKs, webhooks

`atoma` (built with the daemon: `cargo build --release -p atoma-cli`) is the brain on
the command line, with this computer's `daemon.token` (or `--token`/`ATOMA_TOKEN`):

```sh
atoma remember "The staging DB is reset every Sunday" --tags staging
atoma search "staging reset"
atoma tasks create "Rotate the staging keys" --priority 2 && atoma tasks
echo "# Plan" | atoma files write webapp notes/plan.md -
atoma events --types task.created          # follow live; --json for one JSON object per line
atoma keys create ci --scopes brain:read,brain:write
atoma approvals && atoma approvals approve a7 --note "ok"
atoma --help                               # every command
```

SDKs, generated from `docs/openapi.json` with a small hand-written client:
[TypeScript `@atoma/sdk`](sdks/typescript/README.md) (`new Atoma({token}).remember(...)`,
`for await (const ev of suite.events())`) and [Python `atoma`](sdks/python/README.md)
(sync `Atoma` and async `AsyncAtoma`). [examples/](examples/README.md) has a
meeting-note script, a notebook that searches the brain, a GitHub Action that records release
notes, and a webhook listener.

Webhooks send the brain's events to your URL as they happen, for programs with an API key:
`POST /v1/webhooks {"url":"https://example.com/hook","events":["task.created"]}` answers a
`secret` once; every POST carries `X-Atoma-Signature: sha256=<HMAC-SHA256 of the body>`,
and failures are retried 8 times over about 12 hours. The app's Settings > Webhooks shows every
hook and its deliveries.

## Files, tasks and the inbox

Each project has a workspace, `workspaces/<project>/` in the data folder, that agents share
through `files_read`/`files_write`/`files_list`/`files_search` (and `/v1/files/...`). Using it
needs the `files:<project>` scope, so the first call of each agent asks you for it. Writes never
clobber: replacing a file needs the `etag` from the last read (`if_match`), so of two agents
writing at once one gets a Conflict telling it to read again, and the last 10 versions of every
file are kept. Paths are checked (no `..`, absolute paths, drive letters, device names, links out
of the workspace); file text always reaches models marked as untrusted.

The task board (`tasks_list`, `tasks_update`, `tasks_claim`) holds the project's work. Claiming a
task leases it to the agent's session (30 min by default, renewable); while it is held, other
agents can only flag it `blocked` with a note. Leases end on release, when the task is done, and
when the session ends (an agent whose client restarted takes its own back with `takeover`).
`session_end`'s next steps become open tasks and its `done` list closes finished ones, and each
briefing lists the open tasks for the agent and its project. What you change on a task in the
app stands for a minute: an agent's change in that minute is refused until it has read yours.

The inbox collects what changed while agents were away: files you edit in a workspace
(re-indexed for `files_search`), new files in folders you list under `[watcher] folders` (e.g.
Downloads), notes you edit (below) and your approval decisions. Each agent's next briefing shows
the new items under **Inbox**, once.

## Environments

Agents run code in named environments (`env_create`, `env_exec`, `env_list`; `/v1/envs`). With
Docker Desktop or Podman running, each command gets a fresh container: no network, the project
workspace mounted at `/work` and nothing else, limits from `config.toml` `[envs]` (2 CPUs,
2048 MB, 300 s by default), a non-root user. Without one, environments are Python venvs (made by
`uv` if installed, else `python -m venv`), which do not isolate anything; the briefing and
`env_list` say which you have. Running code needs the `env:exec` scope, so each agent asks you
once; an environment with network asks you again, and so does one that wants secrets. Secrets are
kept in the OS keychain (Settings › Secrets), given only to the environments you approved for
them, and blanked out of everything the agent sees. Output streams live in the app; replies carry
its first 1 KB and last 3 KB, and the full log is a workspace file
(`.atoma/logs/j5.log`).

## Plugins

Agents can write their own tools: `plugins_create` takes one Rust, Python or JavaScript file and
a manifest of what it may use (`brain-search`, `brain-remember`, `files-read`, `files-write` in
its own folder, `http-fetch` to listed domains, `log`), builds it into a WebAssembly component
(in Docker/Podman when one runs, else with local toolchains) and holds it until you approve it in
the app, where you see its source and capabilities. Then `plugin_<name>` appears in every
connected agent's tool list without a restart. Each call is sandboxed: 256 MB, about 10 s of CPU,
30 s of wall time, nothing from your computer beyond what it declared. Three examples, one command
to install: [plugins/examples](plugins/examples/README.md) (installed builds have them too:
`node "%LOCALAPPDATA%\Programs\Atoma\plugins\examples\install.mjs"`); details in
[docs/PLUGINS.md](docs/PLUGINS.md).

## Connectors

Agents reach this computer beyond the brain through one tool, `connector`
(`POST /v1/connectors/{name}`). Each connector is a scope you grant per agent; the first use
without it asks you in Approvals, like any scope.

| Connector | What an agent can do | Set up in Settings > Connectors (`[connectors]`) |
| --- | --- | --- |
| `calendar` | `events` between two dates, recurring ones expanded | ICS files or `https://`/`webcal://` feed URLs (`calendars`) |
| `browser` | `bookmarks`, `history` (read-only, from copies of the files) | found on their own: Chrome, Edge, Brave, Chromium, Vivaldi, Firefox (`browser_profiles` to pick) |
| `clipboard` | `read`, `write` (text) | nothing |
| `terminal` | `run` one command (PowerShell on Windows, `sh` elsewhere) | nothing; **you approve every command**, which then runs once |
| `git` | `repos`, `status`, `log`, `diff`, `show` (read-only) | repository folders (`git_repos`) |

```sh
connector({"name":"calendar","action":"events","until":"2026-11-13"})
connector({"name":"git","action":"log","repo":"webapp","limit":5})
connector({"name":"terminal","cmd":"npm test","cwd":"C:\\code\\webapp"})   # waits for your approval
```

What a connector reads reaches the agent wrapped as untrusted data. An agent's first terminal
command asks you once for both the command and the terminal scope; each later command asks
again. Details: `suite_help({"tool":"connector"})` or [docs/TOOLS.md](docs/TOOLS.md).

## Remote access

Off by default. Settings > Remote access (or `config.toml` `[remote] enabled = true`) adds a
second listener, `0.0.0.0:7879` unless you pick another, that serves `/mcp` and `/v1` over TLS
to agent tokens and API keys only: `daemon.token` and the app's `/api` never leave this
computer, browsers (any `Origin`) are refused, and the Host must be one of the certificate's
names. Without your own `cert` and `key`, Atoma makes a self-signed certificate in `tls/` for
this computer's name, `localhost` and its addresses; Settings shows its file and SHA-256
fingerprint. On the other computer, trust that file and connect with a key:

```sh
NODE_EXTRA_CA_CERTS=cert.pem claude mcp add --scope user --transport http atoma https://mypc:7879/mcp \
  --header "Authorization: Bearer as_key_..."
atoma --url https://mypc:7879 --ca cert.pem --token as_key_... search "deploy"
```

Your firewall may ask to allow `atomad` the first time.

## The Markdown mirror

`notes/` in the data folder is the brain as Markdown, kept current within about a second: one
note per entity (`notes/<Name>.md`) and per memory (`notes/memories/<title> (m42).md`), with YAML
frontmatter and `[[wikilinks]]`, so it opens as an Obsidian vault. Edit a note and save: the
memory changes as `human`, with a new version (an agent's later change to it becomes a proposal
you review). A new `.md` file without an `id:` becomes a memory; deleting a note forgets its item
(restorable; it moves to `notes/.trash/`). A note that cannot be read changes nothing and says why
in the inbox. `atomad mirror --rebuild` writes every note again.

## Tools

| Tool | Does |
| --- | --- |
| `session_start` | Call first: registers the agent and returns the briefing |
| `session_end` | Summary, learned facts, decisions and next steps before leaving |
| `session_note` | A short note on what the agent is doing, shown live in the app |
| `files_read` / `files_write` | Read (paged) or write a file in a project workspace; replacing needs the last read's `etag` |
| `files_list` / `files_search` | List a workspace folder, or search its files' text and paths |
| `tasks_list` | The task board: open tasks by project, status, assignee or yours |
| `tasks_update` | Create a task, or change one (status, priority, assignee, ...; `if_version` for safe edits) |
| `tasks_claim` | Claim a task for a while (a lease), renew or release it |
| `env_create` / `env_list` | Make a named environment (container or venv, packages installed once), or list them |
| `env_exec` | Run a command in an environment as a job: exit code, output head and tail, the full log's path; poll a long one by its `j5` id |
| `plugins_create` / `plugins_list` | Write a new tool (Rust, Python or JS, built to a sandboxed WebAssembly plugin); it appears as `plugin_<name>` once you approve it |
| `connector` | Calendars, browser bookmarks and history, the clipboard, the terminal (each command approved) and git repos of this computer, each a scope you grant |
| `brain_search` | Hybrid keyword + semantic search over memories and entities |
| `brain_get` | Full item by id (`m42`, `e7`, `l3`, `t9`, `s5`, `k12` task, `a7` approval, `i30` inbox item), with links and history |
| `brain_remember` | Create or update a memory; near-identical text is merged, similar memories are named in the reply |
| `brain_link` | Create or update entities (projects, people, topics, ...) and links |
| `brain_forget` | Soft delete with a reason (5 per agent per hour), or restore |
| `timeline_query` | What happened, by time, agent, entity, session or type |
| `suite_help` | Full docs and examples for any tool |

Arguments, examples, resources (`atoma://briefing`, `profile`, `project/{id}`,
`entity/{id}`) and prompts (`resume-project`, `daily-review`, `handoff`) are in
[docs/TOOLS.md](docs/TOOLS.md). Design: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) and
[docs/DECISIONS.md](docs/DECISIONS.md).

## Where data lives

`ATOMA_HOME` if set, else `%APPDATA%\Atoma` on Windows and `~/.atoma` elsewhere.

| Path | What |
| --- | --- |
| `brain.db` | Everything the brain knows (SQLite; open it with any SQLite tool) |
| `config.toml` | Settings, written with comments on first start |
| `daemon.token` | Your bearer token for `/mcp`, `/v1` and `/api` |
| `daemon.addr` | Address of the running daemon (trusted only while `daemon.lock` is held) |
| `daemon.lock` | Locked by the running daemon (one daemon per data folder) |
| `audit.log` | One JSON line per tool call (secrets redacted) |
| `snapshots/` | Daily copies of `brain.db` and the `pre-import-*.db` copies an import replaced, kept 30 days |
| `models/` | Embedding model cache |
| `workspaces/<project>/` | Project workspaces the agents share through `files_*` |
| `notes/` | The Markdown mirror (an Obsidian vault); edits come back to the brain |
| `logs/atomad.log` | Daemon output when the shim started it |
| `sync/`, `sync-state.json` | Clone of your data repo and the state of the last `atomad sync` |
| `tls/` | Remote access's self-signed certificate and key (only once you turn it on) |

Back up by copying the folder while the daemon is stopped, by `atomad export DIR`, or by
taking the latest file in `snapshots/`. An export (and so `sync`) carries memories, entities,
links, sessions, the timeline, tasks and the files in `workspaces/` (up to 10 MB each;
`.git`-like folders, `node_modules` and links stay behind). What is this device's own stays on
it, and an `import` or `restore` keeps it as it is: agent tokens and API keys (a revoked one is
never revived), approvals, task claims, file versions, the inbox and the mirror's state.

## Moving to a new device

The code and the brain travel separately. The code is this repo; the brain goes to a second
**private** repo that holds only exports of it (for example `YOU/Atoma-brain`, created
empty on GitHub). Personal memory never goes into the code repo.

### Set up a new device

Install Rust (<https://rustup.rs>) and a C compiler (see Requirements), clone your code repo
and run the setup script. It installs `atomad` and `atoma-mcp`; the switches add
Atoma to Claude Desktop and Claude Code and pull your brain. Running it again is safe.

Windows (PowerShell):

```powershell
git clone https://github.com/YOU/Atoma.git; cd Atoma
powershell -ExecutionPolicy Bypass -File scripts\setup.ps1 -ClaudeDesktop -ClaudeCode -BrainRepo https://github.com/YOU/Atoma-brain
```

macOS and Linux:

```sh
git clone https://github.com/YOU/Atoma.git && cd Atoma
bash scripts/setup.sh --claude-desktop --claude-code --brain-repo https://github.com/YOU/Atoma-brain
```

- `-ClaudeDesktop` / `--claude-desktop` adds `atoma` (full path to `atoma-mcp`) to
  `claude_desktop_config.json`, creating it if needed and backing it up first; other servers
  stay. On Windows this includes the Microsoft Store build's copy under
  `%LOCALAPPDATA%\Packages\Claude_*`. Restart Claude Desktop afterwards.
- `-ClaudeCode` / `--claude-code` runs `claude mcp add --scope user atoma -- atoma-mcp`
  unless it is already registered.
- `-BrainRepo URL` / `--brain-repo URL` runs `atomad sync --repo URL`.

### Sync through your data repo

```sh
atomad sync --repo https://github.com/YOU/Atoma-brain   # first time; saved in config.toml
atomad sync                                                  # from then on
```

Sync uses your `git` and its credentials (for GitHub: `gh auth login` or Git Credential
Manager). It exports the brain, compares it with the repo's copy and with what the last sync
saw, and then:

| This brain | Data repo | `atomad sync` |
| --- | --- | --- |
| changed | unchanged or empty | commits the export and pushes it (while the daemon runs, only with no session open) |
| unchanged or empty | changed | imports the repo's brain (needs `atomad stop` first) |
| changed | changed | stops and lists what changed here; `--prefer local` pushes this brain on top (the other stays in git history, and sync prints how to get it back), `--prefer remote` imports the repo's after a snapshot of this one |

What the daemon does on its own (closing idle sessions with a digest, daily digests, purging
forgotten items) does not count as a change here, so a device that was only left running
imports the repo's brain instead of refusing as if both had changed. A workspace file changed
since the last sync does count, also one edited while no daemon watched. The repo URL is saved
in `config.toml` once the clone works, so a mistyped one is never saved.

An `import` or `restore` resets what the last sync saw, so the next sync with a brain on both
sides asks for `--prefer` instead of guessing.

Sync moves one brain between devices; it does not merge two (ids would collide). Use one device
at a time and sync when you switch:

1. Old device: end your agents' sessions (or quit their MCP clients, or run `atomad stop`),
   then `atomad sync` (pushes). It refuses while the daemon runs with a session open, and
   names the sessions.
2. New device: `atomad stop`, then `atomad sync` (imports), then restart your MCP
   clients. The next one starts the daemon, which embeds what this device did not already have
   (vectors are not exported; those of memories the import left unchanged are kept).

### By hand

Any folder works: a USB stick, a network share, a cloud drive.

```sh
atomad export D:/brain-export     # old device; fine while the daemon runs
atomad stop                       # new device
atomad import D:/brain-export     # add --yes to replace a brain that has memories
```

`D:/brain-export` is a USB stick on Windows; forward slashes work there in every shell (Git Bash
drops an unquoted `\`). On macOS it would be something like `/Volumes/USB/brain-export`.

An export is `brain/<table>.jsonl` (one JSON object per row: memories, entities, links,
sessions, the timeline, versions, agents, tasks), the workspace files under
`brain/workspaces/<project>/` listed with their sha256 in `brain/workspaces.jsonl`, and
`brain/manifest.json` with counts, a content hash and the workspace files left out (over
10 MB). Import refuses an export whose files do not match the hash or the listing, keeps every
id, and saves the brain it replaces as `snapshots/pre-import-<time>.db` (kept like the daily
snapshots). It makes the workspaces match the export: a file it replaces or removes is kept as
a file version (`files_read` with `version`), and files that never travel are left alone.

## Configuration

`config.toml`; restart `atomad` after editing. Unknown keys are reported in the log.

| Key | Default | Meaning |
| --- | --- | --- |
| `server.bind` | `"127.0.0.1:7878"` | Listen address; keep it on loopback |
| `embedding.model` | `"bge-small-en-v1.5"` | Local embedding model; `"hash"` (offline, no download) or `"none"` (keyword only) |
| `embedding.idle_unload_secs` | `600` | Unload the model after this long unused (keeps idle RAM low) |
| `limits.writes_per_minute` | `60` | Write calls one agent may make per rolling minute |
| `limits.forgets_per_session` | `5` | Items one agent may forget per rolling hour (more files a `delete` approval) |
| `maintenance.snapshot_keep_days` | `30` | Days of snapshots (daily and pre-import) to keep |
| `maintenance.soft_delete_days` | `30` | Days before forgotten items are purged |
| `maintenance.session_idle_minutes` | `120` | Idle sessions are closed with a digest after this (1 or more) |
| `sync.repo` | (none) | Private data repo for `atomad sync`; `sync --repo URL` sets it |
| `watcher.folders` | `[]` | Folders (absolute paths) whose new files become inbox items, e.g. `['C:\Users\you\Downloads']` |
| `connectors.calendars` | `[]` | ICS files (absolute paths) and `https://`/`webcal://` feeds for the calendar connector |
| `connectors.git_repos` | `[]` | Repository folders the git connector reads |
| `connectors.browser_profiles` | `[]` | Browser profile folders to read; `[]` = every one found |
| `connectors.terminal_timeout_secs` | `120` | Longest a terminal command may run |
| `remote.enabled` | `false` | Remote access over TLS for agent tokens and API keys |
| `remote.bind` | `"0.0.0.0:7879"` | Its address (the loopback listener stays as it is) |
| `remote.cert`, `remote.key` | `""` | Your PEM certificate chain and key; both `""` = a self-signed pair in `tls/` |
| `remote.hostnames` | `[]` | Names clients use (the certificate's names, the Hosts accepted); `[]` = this computer's name, `localhost` and its addresses |

Environment: `ATOMA_HOME` (data folder), `ATOMA_LOG` (log filter, e.g. `debug`),
`ATOMA_TOKEN` (shim token override), `ATOMA_DAEMON_BIN` (daemon the shim starts).

## Troubleshooting

- `curl http://127.0.0.1:7878/health` answers when the daemon runs; `logs/atomad.log` says
  why it did not start.
- 401 "wrong bearer token": `daemon.token` was deleted and recreated. Update HTTP clients that
  have the old token in their config; the shim re-reads the file on every request.
- Every error a tool returns ends with `fix:` and the exact call that works (on `/v1`, the
  problem's `fix` is the request to send).
- "Approval a7 waits for the human": approve it with `/api/approvals/a7/approve` (see
  [Agent tokens, API keys and approvals](#agent-tokens-api-keys-and-approvals)), then retry.

## Tests and benchmarks

```sh
cargo test --workspace            # unit, end-to-end (real daemon, real MCP clients), conformance, security
cargo bench -p atoma-tests   # perf targets at 100k memories; exits non-zero if one is missed
cargo test --workspace --release -- --ignored   # real embedding model (downloaded once) and the brain's 100k search test
```

The desktop app has its own tests: in `apps/desktop`, `npx pnpm@9 test` (vitest) and
`npx pnpm@9 check` (svelte-check), and `cargo test` in `apps/desktop/src-tauri`.

The SDKs and examples run against a temp daemon (`cargo build -p atoma-daemon` first):
`node scripts/gen-sdks.mjs --check`; in `sdks/typescript`, `npx pnpm@9 install`,
`npx pnpm@9 build`, then (after `npx pnpm@9 install` in `examples/`) `npx pnpm@9 test`; for
Python, `python -m venv .tools/venv`, `.tools/venv/Scripts/pip install -e "sdks/python[test]"`
and `.tools/venv/Scripts/python -m pytest sdks/python`.

The bench builds a 100k-memory brain once (cached under `target/atoma-bench/`) and checks
cold start < 200 ms, `brain_search` p50 < 50 ms and idle RAM < 80 MB (also once the Markdown mirror
holds all 100k notes, which a first start takes a few minutes to write). `docs/TOOLS.md` is
generated: `UPDATE_TOOLS_MD=1 cargo test -p atoma-tests --test tools_md`.
