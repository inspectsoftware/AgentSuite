# @agentsuite/sdk

The AgentSuite brain from TypeScript or JavaScript, over the daemon's REST API `/v1`. Works in
Node 20+, Deno and Bun (only `fetch` and WebCrypto). Not in web pages: the daemon refuses foreign
`Origin`s and sends no CORS headers (cross-site protection), so a page needs a server-side proxy.

```ts
import { AgentSuite } from "@agentsuite/sdk";

const suite = new AgentSuite({ token: process.env.AGENTSUITE_TOKEN }); // an API key, as_key_…
await suite.remember("The staging DB is reset every Sunday", { tags: ["staging"] });
const { results } = await suite.search("staging reset");
const task = await suite.tasks.create({ title: "Rotate the staging keys", priority: 2 });
await suite.tasks.claim(task.id!);
for await (const ev of suite.events({ types: ["task.created"] })) console.log(ev.type, ev.summary);
```

- `token` (default `AGENTSUITE_TOKEN`): an API key or agent token from the AgentSuite app
  (Settings > Agents and keys), or this computer's `daemon.token`. With `daemon.token`, pass
  `agent: "my-script"` (and `model`, `project`): the first call opens a session as that agent;
  `endSession({summary})` ends it. Keys and agent tokens get an implicit session.
- `baseUrl` (default `AGENTSUITE_URL`, else `http://127.0.0.1:7878`).
- `remember`, `search`, `get(id)` (any id), `forget`, `call(tool, args)` (a string for tools that
  answer Markdown: `suite_help`, `plugin_<name>`);
  `tasks.list|create|get|update|claim|release|done`; `files.list|read|readText|write|search`
  (`write` creates, replaces with `ifMatch: etag`, or appends); `webhooks.create|list|delete|deliveries`;
  `events({types, project, signal})`, an async iterator over Server-Sent Events (`break` closes the
  stream; `job.ended` events carry `env`, `state` and `exit_code` instead of `id` and `summary`).
- `suite.api` has every `/v1` route as a typed method (`getBrainSearch`, `postTasksByIdClaim`, and the
  environments and plugins: `postEnvs`, `postEnvsByNameExec`, `getJobsByJob`, `postPlugins`, …),
  generated from `docs/openapi.json` by `scripts/gen-sdks.mjs`; replies are typed from the
  documented examples, every field optional.
- Errors are `AgentSuiteError` with `status`, `code` (`conflict`, `not_found`, …), `detail` and
  `fix`: the request that fixes it; `unreachable` when no daemon answered. A session the SDK opened
  for `agent` is reopened when the daemon closed it (2 h idle, or a restart).
- Webhook receivers: `await verifySignature(secret, rawBody, req.headers["x-agentsuite-signature"])`
  before trusting a body. File text and untrusted memories come wrapped in
  `<<untrusted-data …>>` delimiters; `unwrap(text)` takes them off when a program (not a model)
  reads it.

Develop: `pnpm install`, `pnpm build`, `pnpm test` (vitest against a temp daemon: build it first
with `cargo build -p agentsuite-daemon`, or set `AGENTSUITE_DAEMON_BIN`). After an API change:
`node ../../scripts/gen-sdks.mjs`.
