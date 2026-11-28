# Atoma

A local, persistent, model-agnostic shared brain for the AI agents on your computer, served over MCP.

![Live: connected agents, the live stream and the terminal](docs/screenshots/live.png)

## Features

- One brain for every MCP client: Claude, a local Llama or any other model. Each agent gets a short briefing from `session_start` and leaves what it learned with `session_end`.
- Memories, entities and links in SQLite, with hybrid keyword and semantic search using a local embedding model (no cloud calls).
- Every change records which agent made it and is versioned and reversible; a full timeline of what happened.
- Shared project workspaces (`files_*`), a task board with claims, and an inbox fed by a folder watcher.
- Agent tokens and API keys with scopes you approve; sandboxed environments (Docker/Podman or venv) for running code.
- Agents can write their own tools as WebAssembly plugins you approve once.
- Connectors to calendars, browser bookmarks and history, the clipboard, git repos and the terminal (each command approved).
- A desktop app (Tauri + Svelte), a REST API with OpenAPI, the `atoma` CLI, TypeScript and Python SDKs, and a Markdown mirror you can open in Obsidian.

## Install

There are no published releases yet. Build from source, or build an installer for Windows, macOS or Linux with the scripts below.

## Build from source

Needs Rust stable 1.90 or newer and a C compiler (Visual Studio Build Tools "Desktop development with C++" on Windows, Xcode Command Line Tools on macOS, `gcc` or `clang` on Linux). The first build and the first daemon start need internet access for crates, ONNX Runtime and the embedding model; after that everything runs offline.

```sh
git clone https://github.com/inspectsoftware/AgentSuite.git Atoma
cd Atoma
cargo install --locked --path crates/daemon   # atomad, the daemon
cargo install --locked --path crates/shim     # atoma-mcp, the stdio bridge
cargo install --locked --path crates/cli      # atoma, the CLI (optional)
```

The first MCP client that runs `atoma-mcp` starts the daemon. To run it by hand: `atomad`, then `curl http://127.0.0.1:7878/health`. `atomad stop` stops it.

The desktop app: `cd apps/desktop`, `npx pnpm@9 install`, `npx pnpm@9 tauri dev`. Windows installer: `powershell -ExecutionPolicy Bypass -File scripts\build-installer.ps1`; macOS and Linux: `bash scripts/build-installer.sh`.

## Connect an MCP client

Claude Code:

```sh
claude mcp add --scope user atoma -- atoma-mcp
```

Claude Desktop (`claude_desktop_config.json`; use the full path, since Claude Desktop does not read your shell PATH):

```json
{ "mcpServers": { "atoma": { "command": "C:\\Users\\YOU\\.cargo\\bin\\atoma-mcp.exe" } } }
```

Any HTTP MCP client: Streamable HTTP at `http://127.0.0.1:7878/mcp` with `Authorization: Bearer <token>`, where the token is the content of `daemon.token` in the data folder (`%APPDATA%\Atoma` on Windows, `~/.atoma` elsewhere, or `$ATOMA_HOME`):

```sh
claude mcp add --scope user --transport http atoma http://127.0.0.1:7878/mcp \
  --header "Authorization: Bearer $(cat ~/.atoma/daemon.token)"
```

Then ask the agent to start an Atoma session; it calls `session_start` and gets the briefing.

## Tests

```sh
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo bench -p atoma-tests --locked   # perf targets at 100k memories
```

## Documentation

- [docs/GUIDE.md](docs/GUIDE.md): the full guide (desktop app, installers, REST API, keys and approvals, environments, plugins, connectors, remote access, sync, configuration)
- [docs/TOOLS.md](docs/TOOLS.md): every MCP tool with parameters and examples
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) and [docs/DECISIONS.md](docs/DECISIONS.md): design
- [docs/PLUGINS.md](docs/PLUGINS.md), [docs/DESKTOP.md](docs/DESKTOP.md), [CHANGELOG.md](CHANGELOG.md)
