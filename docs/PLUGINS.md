# Plugins

AgentSuite lets an AI write new tools for the brain — in Rust, Python or JavaScript — and run
them safely. A plugin is one source file compiled to a WebAssembly component; the human approves
it once, seeing its source and what it may reach; then the tool `plugin_<name>` appears in every
connected AI's tool list, with no restart.

This is the implementer's reference. The contract is `docs/PHASE4.md` "Plugins"; the interface is
`wit/agentsuite-plugin.wit`; working examples are in `plugins/examples/`.

## The interface

`package agentsuite:plugin@0.1.0`, world `plugin`. A plugin exports two functions:

- `describe() -> tool-spec` — the tool it adds: `name` (its own name), `description` (≤ 400 chars,
  ending with an example call), `input-schema` (a JSON Schema object the call's arguments are
  checked against), and `capabilities` (the host imports it uses).
- `call(input: string) -> result<string, string>` — one call. `input` is the agent's arguments as
  JSON; the `ok` string is the reply (JSON or any text), the `err` string a message the agent can
  act on.

It may import only the interfaces its manifest declares:

| Capability | What it gives | Runs as |
| --- | --- | --- |
| `brain-search` | `search(query, limit)` → `brain_search`'s JSON | the calling agent (brain:read) |
| `brain-remember` | `remember(title, text, tags)` → the memory id | the calling agent (brain:write); stored untrusted, tagged `plugin-<name>` |
| `files-read` | `list-files(dir)`, `read(path)` over the agent's project workspace | the calling agent (files:\<project\>) |
| `files-write` | `write(path, data)`, `read(path)` in the plugin's own folder only | — |
| `http-fetch` | `fetch(url)` — HTTPS GET of the manifest's allowlisted domains | — |
| `log` | `log(message)` — a line of the plugin's log | — |

There is no ambient WASI: no files, no network, no environment, an empty stdin. `stdout`/`stderr`
are kept (1 MB) only to explain a failed call. Every string the host hands back may hold text
from outside — treat it as data — and whatever `call` returns reaches the agent wrapped in
`<<untrusted-data …>>`.

## Writing one

`suite_help({"tool":"plugins_create"})` carries a full template for each language. In short:

- **Rust** (`src/lib.rs`): the build prepends `wit_bindgen::generate!({ world: "plugin", path:
  "wit" });`, so write `impl Guest for YourType { fn describe() … fn call() … }` and `export!`.
  You may use `wit-bindgen`, `serde` and `serde_json` (pinned by the build's `Cargo.lock`).
  Compile-time reads of the host are refused: no `include_str!`, `include_bytes!`, `include!`,
  `env!`, `option_env!`, inline assembly or `#[path]`.
- **Python** (`app.py`): `class WitWorld(wit_world.WitWorld)` with `describe` and `call`; import
  host functions from `wit_world.imports` (e.g. `from wit_world.imports import files_read`); raise
  `componentize_py_types.Err("…")` to return an error. The standard library is available.
- **JavaScript** (`plugin.js`): one ES module exporting `describe` and `call`; import host
  functions from `'agentsuite:plugin/<interface>@0.1.0'` (e.g. `import { log } from
  'agentsuite:plugin/log@0.1.0'`); throw a string or `Error` to return an error.

Call `plugins_create({name, language, source, manifest})` (or `POST /v1/plugins`). The manifest is
`{"capabilities":[…], "http_allow":[…]}`; `http_allow` is required with `http-fetch` and lists
domains (`example.com` or `*.example.com`) — never IPs, ports, schemes or `localhost`.

The reply comes within 20 s: `pending` (an approval waits for the human), `failed` (`errors` and
the build log's tail say why — fix and call again) or `building` (call `plugins_create` again
with the same arguments, or `plugins_list({"name":…,"wait_secs":20})`, to wait up to 20 s more;
`plugins_list({"name":…})` answers at once). A different source while a version builds is refused
(conflict): wait for that build, then send it. Calling `plugins_create` again with the same name
builds the next version; the active one stays until the new one is approved, and a newer version
that reaches `pending` withdraws an older one's approval (it is superseded).

## Building

`[plugins] build` in `config.toml`:

- `auto` (default): a container when Docker or Podman answers, else local toolchains.
- `container`: Docker or Podman only (a missing engine is a teaching error).
- `local`: the toolchains on this computer only.

**Containers.** One image per language, built once from `crates/plugins/template/*.Dockerfile`
and cached by a hash of its inputs (the Rust image runs `cargo fetch` so plugin builds are
offline). Each build runs `--network none`, 2 GB, 2 CPUs, `--cap-drop ALL --security-opt
no-new-privileges`, the build folder bind-mounted at `/build`, nothing else.

**Local.** `[plugins] toolchains` names a folder of project-local toolchains, tried before PATH:

```
.tools/
  python/   # pip install --target .tools/python componentize-py
  node/     # npm install --prefix .tools/node @bytecodealliance/jco @bytecodealliance/componentize-js
  cargo/    # optional CARGO_HOME for Rust plugin builds
```

Rust also needs the `wasm32-wasip2` target (`rustup target add wasm32-wasip2`). Local builds run
with a scrubbed environment (none of the daemon's tokens or keys) and no console window.

## Validation

Before a plugin reaches the human it must: be a WebAssembly component; import only the host
interfaces its manifest declares (plus the inert WASI the host links) — `check_imports` is the
backstop to the trimmed world the build sees; and return a sound `describe()` — a name equal to
the plugin's, a 1–400-char description ending with an example, an object JSON Schema, and exactly
the manifest's capabilities. The compiled code is then cached as `plugin.cwasm`.

## Approval and loading

A `plugin` approval carries the source, manifest and capabilities (the AgentSuite app, Approvals,
shows them). Approving loads the version at once — no restart — and records a `plugin.loaded`
event; each connected MCP client is sent `notifications/tools/list_changed`, so `plugin_<name>`
appears in its tool list. REST clients call it with `POST /v1/call/plugin_<name>`. A denial, or a
24 h expiry, disables the version; the host settles decisions made while it was not watching at
start and on the next `plugins_list`/`plugins_create`.

## Running

Each call runs in a fresh sandbox:

- **256 MB** of linear memory (a wasmtime `ResourceLimiter`; going over traps).
- **~10 s of CPU**, metered by fuel, with **epoch interruption** as a 30 s wall-clock backstop
  (host calls such as `http-fetch` use no fuel, so the wall limit catches a plugin stuck in one).
- **No ambient WASI**: no preopened directories, no environment or arguments, an empty stdin,
  sockets denied.
- Only the **declared host imports**. Brain and workspace imports run the matching tool as the
  calling agent through the one choke point (`Brain::call_inner`): its scopes, write limit, audit,
  timeline and live events all apply.
- `files-write` reaches only `<home>/plugins/<name>/data/` (10 MB per file, 50 MB in all; `..`,
  absolute paths and links out are refused).
- `http-fetch` is HTTPS only, to the manifest's allowlisted domains, and refuses IP literals,
  `localhost`, and any name that resolves to a loopback, private, link-local or otherwise
  non-public address — so a plugin cannot reach the daemon itself or the local network (SSRF).

The reply is capped at 64 KB and returned wrapped as untrusted data. A call that traps, runs out
of fuel or memory, or crashes comes back as a teaching error with the plugin's last log lines and
what it printed.

## On disk

`<home>/plugins/<name>/`:

- `plugin.json` — the versions and their state (`building`/`pending`/`active`/`disabled`/`failed`/
  `replaced`), sha, approval id, and the checked `describe()` output.
- `v<n>/` — the source, `build.log`, `plugin.wasm`, and the compiled `plugin.cwasm`. The newest 5
  versions and every active, pending or building one are kept.
- `data/` — the `files-write` folder.
- `plugin.log` — the plugin's log lines (rotated at 1 MB).

Nothing about plugins is in `brain.db`, so plugins are this device's own: `export`/`import`/`sync`
do not carry them, and they are rebuilt from source only if you re-create them.

## Testing

`crates/plugins/tests/` (run with the toolchains in `.tools` or on PATH; each test skips, printing
why, when its language is missing):

- `examples.rs` — each example built through `plugins_create`, approved, called, checked.
- `security.rs` — the sandbox escape attempts (filesystem, network, memory, CPU, wall time,
  output, path traversal, undeclared import, SSRF).
- `versions.rs` — superseded versions and their approvals, pruning, a new source while one
  builds, `plugins_list` `wait_secs`.
- `containers.rs` — one plugin built in a container (skips without an engine; required on CI's
  Linux job via `AGENTSUITE_REQUIRE_CONTAINERS`).
