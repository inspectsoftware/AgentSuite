# Phase 4 contract: environments, plugins, webhooks, SDKs, CLI

Spec: AGENTSUITE.md "Plugins, environments, connectors", "Public API and SDKs", Phase 4.
Everything runs sandboxed; anything an AI adds is approved by the human once.

## Environments (`crates/envs`)

- `env_create({name, image? | python_version?, packages?[], network?})` → named, reusable
  environment. Runtime order: Docker/Podman via `bollard` (named pipe on Windows, socket on
  Unix); without a container runtime, `uv` venvs if `uv` is on PATH, else `python -m venv`
  (say which in the briefing's header line and in `env_list`).
- Containers: no network by default (`network: true` files an `env_network` approval first);
  the project workspace mounted at `/work` (read-write), nothing else from the host; CPU and RAM
  limits from config `[envs] cpus = 2, memory_mb = 2048, timeout_secs = 300`; a non-root user;
  labels `agentsuite.env=<name>` so the suite only ever touches its own containers.
- `env_exec({name, cmd, cwd?, timeout_secs?, stdin?})` → job: streams stdout/stderr
  (LiveEvents `job.output`), response holds exit code + the last 4 KB of output (head + tail
  when cut) and the path of the full log under the project workspace (`.agentsuite/logs/…`,
  readable with `files_read`). Long runs return `{job: "j5", state: "running"}` after 20 s;
  agents poll with `env_exec({job: "j5"})` (no extra tool), REST clients with
  `GET /v1/jobs/{id}`. Plugin builds are jobs too.
- `env_list({})` → environments with runtime, image/python, size, last used, running jobs.
- Secrets: OS keychain (`keyring` crate) only, injected as named env vars an approved env
  requested; never stored in the brain, redacted in logs and audit.
- Ids: `j5` jobs (`ItemId::Job`), env names are slugs.

## Plugins (`crates/plugins`, `wit/agentsuite-plugin.wit`)

- WIT world `plugin`: exports `describe() -> tool-spec` (name, description ≤ 400 chars with an
  example, input JSON Schema, requested capabilities) and `call(input-json) -> result-json`.
  Imports (only those declared in the manifest are linked): `brain-search`, `brain-remember`,
  `files-read`, `files-write` (the plugin's own folder `<home>/plugins/<name>/data/` only),
  `http-fetch` (manifest allowlist of domains; HTTPS only; size and time caps), `log`.
- `plugins_create({name, language: rust|python|js, source, manifest})`: builds inside a build
  environment (container images with `cargo component`, `componentize-py`, `jco`; images built
  once and cached; without containers, the toolchain on PATH if present, else a teaching error),
  validates (component model, exports, imports ⊆ declared capabilities, describe() output),
  stores it as `pending`, files a `plugin` approval showing source, manifest and requested
  capabilities. Approved → hot-loaded (no restart), tool `plugin_<name>` appears, MCP
  `notifications/tools/list_changed` sent, LiveEvent `plugin.loaded`.
- `plugins_list({})` → name, state (pending/active/disabled/failed), version, capabilities, calls.
- Runtime: `wasmtime` component model; per call 256 MB memory limit, 10 s CPU via fuel (and
  epoch interruption as a backstop), no WASI filesystem/network/env beyond the linked imports.
  Plugin output is untrusted content (stored/returned wrapped).
- Example plugins in `plugins/examples/`: `word-count` (Rust), `summarize-folder` (Python),
  `rss-digest` (JS); each has a README, a test, and is installable with one command.
- Security tests: escape attempts (WASI fs, network without allowlist, memory bomb, infinite
  loop, huge output, importing an undeclared host function, path traversal through files-write).

## Webhooks

Registered per API key (`/v1/webhooks`: create/list/delete; events filter), payloads signed
`X-AgentSuite-Signature: sha256=<HMAC of body>` with a per-hook secret shown once, retries with
exponential backoff (1 m … 6 h, 8 tries), delivery history (status, attempts, last error)
visible in the app (Settings › Webhooks) and `/v1/webhooks/{id}/deliveries`.

## SDKs and CLI

- OpenAPI-generated typed clients plus a thin hand-written layer:
  - TypeScript `sdks/typescript` (`@agentsuite/sdk`): `const suite = new AgentSuite({token})`,
    `suite.remember(...)`, `suite.search(...)`, `suite.tasks.claim(...)`, `suite.events()` (async
    iterator over SSE). Built with tsc, tested with vitest against a temp daemon.
  - Python `sdks/python` (`agentsuite`): same surface, sync + async, typed (pydantic or
    dataclasses), tested with pytest against a temp daemon.
- CLI `agentsuite` (`crates/cli`, Rust, on the same `/v1`): `agentsuite search|remember|get|
  tasks|files|events|env|plugins|keys …`, `--json` for scripts; token from `AGENTSUITE_TOKEN`,
  `--token`, or the local owner token.
- `examples/`: TypeScript script that logs a meeting note; Python notebook that searches the
  brain; GitHub Action that records release notes as memories; webhook listener that reacts to
  new tasks.

## Done checks

- A model creates a Python env, runs code in it, reads the full log; network env needs approval.
- A model writes each example plugin through `plugins_create`, the human approves in the app,
  the tool appears without restart in an already-connected MCP client, and calling it works.
- All sandbox escape tests fail safely; limits enforced.
- Webhook delivery signed, retried, visible; SDK and CLI tests pass; examples run.

## As built (2026-10-24)

Everything above exists; where the code chose or differs (reasons in DECISIONS.md, the
"Phase 4" entries):

- Environments: `env_create` also takes `secrets` (keychain names, approved as `env_secrets`)
  and `wait_secs`; creating an env is a job too (`j5`, kind `create`). Replies carry the first
  1 KB and last 3 KB of output. Containers also get `cap_drop ALL`, `no-new-privileges` and 512
  pids, one container per job, removed after. `[envs] runtime` is `auto`, `container` or `venv`.
  Venvs isolate nothing, and the briefing and `env_list` say so. An env whose venv or image is
  gone fails, and its error names the `env_create` call that builds it again. The human makes
  envs in the app without an approval.
- Plugins: a build is a thread per version, not a `j` job (the contract's "plugin builds are
  jobs too" was not built). `plugins_create` again with the same arguments, or
  `plugins_list({name, wait_secs})`, waits up to 20 s for it, and a different source while one
  builds is a Conflict. Rust builds use cargo with the `wasm32-wasip2` target and wit-bindgen,
  which emit a component directly (no `cargo component`). Local builds look in `[plugins]
  toolchains` (`.tools`) before PATH. Each call also has a 30 s wall limit: epochs, plus sleeps
  and fetches cut at the deadline. State is `<home>/plugins/<name>/plugin.json`, not SQLite. A
  version that reaches `pending` disables older pending versions and withdraws their approvals.
  REST clients call a plugin with `POST /v1/call/plugin_<name>`.
- Webhooks: the owner's token may register one too (as a key would), and the app adds hooks for
  keys and retries or resends deliveries. Finished deliveries are kept 7 days, at most 200 per
  hook.
- SDKs and CLI: the typed layer comes from `scripts/gen-sdks.mjs` (no third-party generator).
  Python replies are TypedDicts and events a dataclass. Text replies (`suite_help`,
  `plugin_<name>`) are strings. The CLI also has `approvals`, `webhooks` and `call`. `env
  exec` and `env job` exit with the command's exit code.
- The installer ships the CLI (`{app}\cli`), the example plugins and the WIT. The daemon needs
  neither of the last two (it embeds the WIT and the build templates); they let
  `node plugins\examples\install.mjs` run without the repo.
- Container paths (env images, the plugin build images) run on CI's Linux job, where Docker
  answers (`AGENTSUITE_REQUIRE_CONTAINERS=1`). The Windows machine this was built on has no
  running engine, so they skip there, printing why.

Done checks, measured on Windows 11 (debug daemon, temp homes, `[envs] runtime = "venv"`, the
`.tools` toolchains):

| Check | Result |
| --- | --- |
| A model creates a Python env, runs code, reads the full log; a network env needs approval | `tests/phase4.rs`: a model speaking raw JSON-RPC through the shim gets `env:exec` and the workspace approved, runs Python (head and tail in the reply), reads `.agentsuite/logs/j….log` with `files_read`; `network: true` waits on an `env_network` approval. `tests/envs.rs` (REST jobs, `job.ended`, secrets never shown, stop ends a job) 6.3 s; `crates/brain/tests/envs.rs` 13 tests in 17.3 s. Container paths: CI's Linux job |
| Each example plugin through `plugins_create`, approved, appears without restart, works | Same test and the same stdio connection: word-count (Rust) built in 14.2 s, summarize-folder (Python) 23.6 s, rss-digest (JS) 32.3 s; each `plugin_<name>` listed 25, 41 and 24 ms after the approval, after `notifications/tools/list_changed`, and answered its `plugin.json` `expect`. `install.mjs` installs with the home's token. From the installed build: `plugins\examples\install.mjs` built word-count in 13.7 s and the installed CLI approved and called it |
| Sandbox escapes fail safely; limits enforced | `crates/plugins/tests/security.rs`, 6 tests in 67.4 s: no file read without a capability, no socket, a memory bomb stops at 256 MB, a busy loop at the CPU budget, a 200 KB reply refused, a 10 h sleep in `call()` or `describe()` stops at the 30 s wall limit, an undeclared import fails the build, `files-write` paths out of its folder (`../../brain.db`, absolute, drive letters) refused, `http-fetch` refuses the daemon, `localhost` and private addresses. `versions.rs` 4 tests in 24.7 s |
| Webhooks signed, retried, visible; SDK and CLI tests pass; examples run | `crates/webhooks/tests/deliver.rs` 6 tests; `tests/phase4.rs`: a delivery to a listener that fails once is signed, retried on the daemon's own 1-minute schedule with the same id and body, and shows as delivered in `/v1/webhooks/{id}/deliveries` and `/api/webhooks/{id}/deliveries`. TypeScript SDK: vitest 17 of 17 (the three TypeScript examples included), `tsc` clean. Python SDK: pytest 15 of 15 (the notebook's cells included). CLI: 5 unit and 2 integration tests on a temp daemon. `node scripts/gen-sdks.mjs --check`: 36 operations, no diff |
| Mission targets still hold (`cargo bench -p agentsuite-tests`, release, 100k memories) | cold start 25.2 ms (6.5 ms in-process), idle RAM 31.0 MB, 48.4 MB with the mirror settled, 71.1 MB with bge-small unloaded; `brain_search` p50 23.1 ms (p95 39.4 ms) |
| Installer | `dist\AgentSuite-Setup-0.1.0.exe`, 21.2 MB, built in 550 s; on a hidden desktop with a temp home: silent install 2.8 s (app, daemon, shim, `cli\agentsuite.exe`, the examples, the WIT; Claude Desktop connected in a throwaway config), the installed daemon, CLI and example installer work, silent uninstall 2.2 s removes everything but the brain |
