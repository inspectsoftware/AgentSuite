# Examples

Small programs that use AgentSuite from outside an AI: each one runs as it is, against the
daemon on this computer, and the SDK tests run them all (`sdks/typescript/test/examples.test.ts`,
`sdks/python/tests/test_examples.py`).

Make an API key first (AgentSuite app, Settings > Agents and keys, or
`agentsuite keys create scripts --scopes brain:read,brain:write`) and export it:
`AGENTSUITE_TOKEN=as_key_…`. The TypeScript ones need `pnpm install` here once (they use the SDK
in `../sdks/typescript`, built with `pnpm build` there); Node 22.18+ runs `.ts` files directly.

| Example | What it does | Run it |
| --- | --- | --- |
| [meeting-note.ts](meeting-note.ts) | Logs a meeting note: the note becomes a memory filed under its project, each `- [ ]` or `TODO:` line an open task linking back to it | `node meeting-note.ts notes.md --project webapp` |
| [search-brain.ipynb](search-brain.ipynb) | A notebook that searches the brain, reads the best hit in full, narrows by kind and date, and shows the timeline | `pip install -e ../sdks/python`, then open it in Jupyter or VS Code |
| [github-action/](github-action/) | A GitHub Action that records a published release's notes as a memory (marked untrusted: outside text). Runs on a self-hosted runner on the computer running agentsuited; [release-notes.yml](github-action/release-notes.yml) is the workflow (copy it and the action into your repo: its first lines say where) | `INPUT_TOKEN=as_key_… GITHUB_EVENT_PATH=release.json node github-action/index.mjs` |
| [webhook-listener.ts](webhook-listener.ts) | Registers a webhook for `task.created`, checks each delivery's signature, prints new tasks and raises those titled `urgent: …` to priority 1; Ctrl+C deletes the webhook | `node webhook-listener.ts --port 8787` |
