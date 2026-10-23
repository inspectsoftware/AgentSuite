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
