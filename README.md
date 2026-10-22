# AgentSuite

A local, persistent shared brain for every AI on your computer. Claude, a local Llama or any
other MCP client connects, gets a short briefing in one call, and leaves what it learned for the
next one.

Status: **Phase 1 of 5** (brain core: memories, entities, links, hybrid search, timeline,
sessions, MCP over HTTP and stdio). Files, tasks, the REST API, the viewer app, plugins and
connectors come in later phases; see [AGENTSUITE.md](AGENTSUITE.md).

## Requirements

- Rust stable 1.90 or newer (`rustup update stable`).
- A C compiler for the bundled SQLite and sqlite-vec: Visual Studio Build Tools ("Desktop
  development with C++") on Windows, Xcode Command Line Tools on macOS, `gcc` or `clang` on Linux.
- Internet access for the first build (crates and the ONNX Runtime library) and for the first
  daemon start (the ~35 MB embedding model, downloaded once). After that everything runs offline.
- Git, only for `agentsuited sync` (moving the brain between devices).

## Build and install

```sh
git clone https://github.com/inspectsoftware/AgentSuite.git
cd AgentSuite
cargo install --locked --path crates/daemon   # agentsuited, the daemon
cargo install --locked --path crates/shim     # agentsuite-mcp, the stdio bridge
```

Both land in `~/.cargo/bin` (Windows: `%USERPROFILE%\.cargo\bin`), which rustup puts on your
PATH. The first build takes a few minutes.

## First run

You do not have to start anything: the first MCP client that runs `agentsuite-mcp` starts the
daemon in the background. To start it by hand and watch it:

```sh
agentsuited                              # Ctrl+C stops it
curl http://127.0.0.1:7878/health        # {"service":"agentsuited","embedder":"ready",...}
```

The first start writes `config.toml` and `daemon.token` and begins the model download in the
background; search runs in keyword mode (and says so) until the model is ready a few seconds
later.

## Stopping the daemon

```sh
agentsuited stop
```

It asks the daemon of your data folder to shut down (open sessions are closed with a digest)
and waits up to 10 s until it has. If none is running it says so and exits 0. MCP clients that
were connected lose their session: their AgentSuite tools answer `the MCP session ended` until
you restart the client, which starts the daemon again (so restart them after an `import` or
`sync` has finished). A newly started MCP client also starts it. One daemon serves one data
folder: starting a second one prints `agentsuited is already running for this home (ADDR)` and
exits.

## Connect Claude Desktop

Edit `claude_desktop_config.json` (Claude Desktop: Settings > Developer > Edit Config):

- Windows: `%APPDATA%\Claude\claude_desktop_config.json`
- macOS: `~/Library/Application Support/Claude/claude_desktop_config.json`

```json
{
  "mcpServers": {
    "agentsuite": {
      "command": "C:\\Users\\YOU\\.cargo\\bin\\agentsuite-mcp.exe"
    }
  }
}
```

On macOS use `"/Users/YOU/.cargo/bin/agentsuite-mcp"` (Claude Desktop does not read your shell
PATH, so give the full path). Restart Claude Desktop, then ask it: "Start an AgentSuite session
and show me the briefing." It calls `session_start` and gets the briefing back.

## Connect Claude Code

```sh
claude mcp add --scope user agentsuite -- agentsuite-mcp
```

Run `/mcp` inside Claude Code to check that `agentsuite` is connected.

## Connect any HTTP MCP client

Streamable HTTP at `http://127.0.0.1:7878/mcp`, with the header
`Authorization: Bearer <token>`. The token is the content of `daemon.token` in the data folder
(below). For example, Claude Code over HTTP instead of the shim:

```sh
claude mcp add --scope user --transport http agentsuite http://127.0.0.1:7878/mcp \
  --header "Authorization: Bearer $(cat ~/.agentsuite/daemon.token)"
```

On Windows the data folder is `%APPDATA%\AgentSuite`. In PowerShell:

```powershell
claude mcp add --scope user --transport http agentsuite http://127.0.0.1:7878/mcp `
  --header "Authorization: Bearer $(Get-Content $env:APPDATA\AgentSuite\daemon.token)"
```

Requests must use the host `127.0.0.1` or `localhost`, and browsers are refused (no `Origin`
other than the daemon's own), so web pages cannot reach your brain. Clients that only speak
stdio use `agentsuite-mcp`, which also takes `--url` and `--token`.

## Tools

| Tool | Does |
| --- | --- |
| `session_start` | Call first: registers the agent and returns the briefing |
| `session_end` | Summary, learned facts, decisions and next steps before leaving |
| `brain_search` | Hybrid keyword + semantic search over memories and entities |
| `brain_get` | Full item by id (`m42`, `e7`, `l3`, `t9`, `s5`), with links and history |
| `brain_remember` | Create or update a memory; near-identical text is merged, similar memories are named in the reply |
| `brain_link` | Create or update entities (projects, people, topics, ...) and links |
| `brain_forget` | Soft delete with a reason (5 per session), or restore |
| `timeline_query` | What happened, by time, agent, entity, session or type |
| `suite_help` | Full docs and examples for any tool |

Arguments, examples, resources (`agentsuite://briefing`, `profile`, `project/{id}`,
`entity/{id}`) and prompts (`resume-project`, `daily-review`, `handoff`) are in
[docs/TOOLS.md](docs/TOOLS.md). Design: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) and
[docs/DECISIONS.md](docs/DECISIONS.md).

## Where data lives

`AGENTSUITE_HOME` if set, else `%APPDATA%\AgentSuite` on Windows and `~/.agentsuite` elsewhere.

| Path | What |
| --- | --- |
| `brain.db` | Everything the brain knows (SQLite; open it with any SQLite tool) |
| `config.toml` | Settings, written with comments on first start |
| `daemon.token` | Bearer token for `/mcp` |
| `daemon.addr` | Address of the running daemon |
| `daemon.lock` | Locked by the running daemon (one daemon per data folder) |
| `audit.log` | One JSON line per tool call (secrets redacted) |
| `snapshots/` | Daily copies of `brain.db` and the `pre-import-*.db` copies an import replaced, kept 30 days |
| `models/` | Embedding model cache |
| `logs/agentsuited.log` | Daemon output when the shim started it |
| `sync/`, `sync-state.json` | Clone of your data repo and the state of the last `agentsuited sync` |

Back up by copying the folder while the daemon is stopped, by `agentsuited export DIR`, or by
taking the latest file in `snapshots/`.

## Moving to a new device

The code and the brain travel separately. The code is this repo; the brain goes to a second
**private** repo that holds only exports of it (for example `YOU/AgentSuite-brain`, created
empty on GitHub). Personal memory never goes into the code repo.

### Set up a new device

Install Rust (<https://rustup.rs>) and a C compiler (see Requirements), clone your code repo
and run the setup script. It installs `agentsuited` and `agentsuite-mcp`; the switches add
AgentSuite to Claude Desktop and Claude Code and pull your brain. Running it again is safe.

Windows (PowerShell):

```powershell
git clone https://github.com/YOU/AgentSuite.git; cd AgentSuite
powershell -ExecutionPolicy Bypass -File scripts\setup.ps1 -ClaudeDesktop -ClaudeCode -BrainRepo https://github.com/YOU/AgentSuite-brain
```

macOS and Linux:

```sh
git clone https://github.com/YOU/AgentSuite.git && cd AgentSuite
bash scripts/setup.sh --claude-desktop --claude-code --brain-repo https://github.com/YOU/AgentSuite-brain
```

- `-ClaudeDesktop` / `--claude-desktop` adds `agentsuite` (full path to `agentsuite-mcp`) to
  `claude_desktop_config.json`, creating it if needed and backing it up first; other servers
  stay. On Windows this includes the Microsoft Store build's copy under
  `%LOCALAPPDATA%\Packages\Claude_*`. Restart Claude Desktop afterwards.
- `-ClaudeCode` / `--claude-code` runs `claude mcp add --scope user agentsuite -- agentsuite-mcp`
  unless it is already registered.
- `-BrainRepo URL` / `--brain-repo URL` runs `agentsuited sync --repo URL`.

### Sync through your data repo

```sh
agentsuited sync --repo https://github.com/YOU/AgentSuite-brain   # first time; saved in config.toml
agentsuited sync                                                  # from then on
```

Sync uses your `git` and its credentials (for GitHub: `gh auth login` or Git Credential
Manager). It exports the brain, compares it with the repo's copy and with what the last sync
saw, and then:

| This brain | Data repo | `agentsuited sync` |
| --- | --- | --- |
| changed | unchanged or empty | commits the export and pushes it (while the daemon runs, only with no session open) |
| unchanged or empty | changed | imports the repo's brain (needs `agentsuited stop` first) |
| changed | changed | stops and lists what changed here; `--prefer local` pushes this brain on top (the other stays in git history, and sync prints how to get it back), `--prefer remote` imports the repo's after a snapshot of this one |

What the daemon does on its own (closing idle sessions with a digest, daily digests, purging
forgotten items) does not count as a change here, so a device that was only left running
imports the repo's brain instead of refusing as if both had changed. The repo URL is saved in `config.toml` once the
clone works, so a mistyped one is never saved.

Sync moves one brain between devices; it does not merge two (ids would collide). Use one device
at a time and sync when you switch:

1. Old device: end your agents' sessions (or quit their MCP clients, or run `agentsuited stop`),
   then `agentsuited sync` (pushes). It refuses while the daemon runs with a session open, and
   names the sessions.
2. New device: `agentsuited stop`, then `agentsuited sync` (imports), then restart your MCP
   clients. The next one starts the daemon, which embeds what this device did not already have
   (vectors are not exported; those of memories the import left unchanged are kept).

### By hand

Any folder works: a USB stick, a network share, a cloud drive.

```sh
agentsuited export D:/brain-export     # old device; fine while the daemon runs
agentsuited stop                       # new device
agentsuited import D:/brain-export     # add --yes to replace a brain that has memories
```

`D:/brain-export` is a USB stick on Windows; forward slashes work there in every shell (Git Bash
drops an unquoted `\`). On macOS it would be something like `/Volumes/USB/brain-export`.

An export is `brain/<table>.jsonl` (one JSON object per row: memories, entities, links,
sessions, the timeline, versions, agents) plus `brain/manifest.json` with row counts and a
content hash. Import refuses an export whose files do not match the hash, keeps every id, and
saves the brain it replaces as `snapshots/pre-import-<time>.db` (kept like the daily snapshots).

## Configuration

`config.toml`; restart `agentsuited` after editing. Unknown keys are reported in the log.

| Key | Default | Meaning |
| --- | --- | --- |
| `server.bind` | `"127.0.0.1:7878"` | Listen address; keep it on loopback |
| `embedding.model` | `"bge-small-en-v1.5"` | Local embedding model; `"hash"` (offline, no download) or `"none"` (keyword only) |
| `embedding.idle_unload_secs` | `600` | Unload the model after this long unused (keeps idle RAM low) |
| `limits.writes_per_minute` | `60` | Write calls per session per minute |
| `limits.forgets_per_session` | `5` | Items one session may forget |
| `maintenance.snapshot_keep_days` | `30` | Days of snapshots (daily and pre-import) to keep |
| `maintenance.soft_delete_days` | `30` | Days before forgotten items are purged |
| `maintenance.session_idle_minutes` | `120` | Idle sessions are closed with a digest after this |
| `sync.repo` | (none) | Private data repo for `agentsuited sync`; `sync --repo URL` sets it |

Environment: `AGENTSUITE_HOME` (data folder), `AGENTSUITE_LOG` (log filter, e.g. `debug`),
`AGENTSUITE_TOKEN` (shim token override), `AGENTSUITE_DAEMON_BIN` (daemon the shim starts).

## Troubleshooting

- `curl http://127.0.0.1:7878/health` answers when the daemon runs; `logs/agentsuited.log` says
  why it did not start.
- 401 "wrong bearer token": `daemon.token` was deleted and recreated. Update HTTP clients that
  have the old token in their config; the shim re-reads the file on every request.
- Every error a tool returns ends with `fix:` and the exact call that works.

## Tests and benchmarks

```sh
cargo test --workspace            # unit, end-to-end (real daemon, real MCP clients), conformance, security
cargo bench -p agentsuite-tests   # perf targets at 100k memories; exits non-zero if one is missed
cargo test --workspace --release -- --ignored   # real embedding model (downloaded once) and the brain's 100k search test
```

The bench builds a 100k-memory brain once (cached under `target/agentsuite-bench/`) and checks
cold start < 200 ms, `brain_search` p50 < 50 ms and idle RAM < 80 MB. `docs/TOOLS.md` is
generated: `UPDATE_TOOLS_MD=1 cargo test -p agentsuite-tests --test tools_md`.
