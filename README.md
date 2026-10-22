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
| `brain_remember` | Create or update a memory; near-duplicates are merged |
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
| `audit.log` | One JSON line per tool call (secrets redacted) |
| `snapshots/` | Daily copies of `brain.db`, kept 30 days |
| `models/` | Embedding model cache |
| `logs/agentsuited.log` | Daemon output when the shim started it |

Back up by copying the folder while the daemon is stopped, or take the latest file in
`snapshots/`.

## Configuration

`config.toml`; restart `agentsuited` after editing. Unknown keys are reported in the log.

| Key | Default | Meaning |
| --- | --- | --- |
| `server.bind` | `"127.0.0.1:7878"` | Listen address; keep it on loopback |
| `embedding.model` | `"bge-small-en-v1.5"` | Local embedding model; `"hash"` (offline, no download) or `"none"` (keyword only) |
| `embedding.idle_unload_secs` | `600` | Unload the model after this long unused (keeps idle RAM low) |
| `limits.writes_per_minute` | `60` | Write calls per session per minute |
| `limits.forgets_per_session` | `5` | Items one session may forget |
| `maintenance.snapshot_keep_days` | `30` | Days of daily snapshots to keep |
| `maintenance.soft_delete_days` | `30` | Days before forgotten items are purged |
| `maintenance.session_idle_minutes` | `120` | Idle sessions are closed with a digest after this |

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
