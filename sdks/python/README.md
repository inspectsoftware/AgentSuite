# agentsuite (Python)

The AgentSuite brain from Python 3.11+, over the daemon's REST API `/v1`, sync and async
(`httpx`).

```python
from agentsuite import AgentSuite

with AgentSuite(token="as_key_…") as suite:         # or AGENTSUITE_TOKEN
    suite.remember("The staging DB is reset every Sunday", tags=["staging"])
    for hit in suite.search("staging reset")["results"]:
        print(hit["id"], hit.get("title") or hit.get("snippet", ""))
    task = suite.tasks.create("Rotate the staging keys", priority=2)
    suite.tasks.claim(task["id"])
    for ev in suite.events(types=["task.created"]):
        print(ev.type, ev.summary)
```

```python
import asyncio
from agentsuite import AsyncAgentSuite

async def main():
    async with AsyncAgentSuite() as suite:
        await suite.remember("Async clients remember too")
        async for ev in suite.events(types=["memory.created"]):
            print(ev.summary)

asyncio.run(main())
```

- `token` (default `AGENTSUITE_TOKEN`): an API key or agent token from the AgentSuite app
  (Settings > Agents and keys), or this computer's `daemon.token`; with `daemon.token` pass
  `agent="my-script"` (and `model`, `project`): the first call opens a session as that agent,
  `end_session(summary)` ends it. `base_url` defaults to `AGENTSUITE_URL`, else
  `http://127.0.0.1:7878`.
- `remember`, `search` (each hit has `id`, `kind` and `score`; `title` is left out when the snippet
  starts with it, `snippet` for an entity with no summary), `get(id)` (any id), `forget`,
  `call(tool, args)` (a string for tools that answer Markdown: `suite_help`, `plugin_<name>`);
  `tasks.list|create|get|update|claim|release|done`; `files.list|read|read_text|write|search`;
  `webhooks.create|list|delete|deliveries`; `events(types, project)` yields `Event` dataclasses
  (`job.ended` carries `env`, `state` and `exit_code`, and no `id` or `summary`).
- `suite.api` has every `/v1` route as a typed method (`get_brain_search`, `post_tasks_by_id_claim`, and the
  environments and plugins: `post_envs`, `post_envs_by_name_exec`, `get_jobs_by_job`, `post_plugins`, …),
  generated from `docs/openapi.json` by `scripts/gen-sdks.mjs`. Requests and replies are
  `TypedDict`s (`agentsuite.g`), so replies stay plain dicts and a field the daemon adds later never
  breaks a client.
- Errors are `AgentSuiteError` with `status`, `code`, `detail` and `fix` (the request that fixes it);
  `code` is `unreachable` when no daemon answered. A session the SDK opened for `agent` is reopened
  when the daemon closed it (2 h idle, or a restart).
- Webhook receivers: `verify_signature(secret, raw_body, headers["X-AgentSuite-Signature"])`;
  `Event.from_json(raw_body)` parses the body. `unwrap(text)` takes the untrusted-data delimiters
  off file text when a program (not a model) reads it.

Develop: `python -m venv .tools/venv`, `.tools/venv/Scripts/pip install -e "sdks/python[test]"`
(`bin/pip` on macOS and Linux), then `pytest` in `sdks/python` (against a temp daemon: build it
with `cargo build -p agentsuite-daemon`, or set `AGENTSUITE_DAEMON_BIN`).
