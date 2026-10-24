# Example plugins

Three plugins an AI wrote for AgentSuite, one per language, each a single source file plus a
`plugin.json` (its name, language, manifest and a test example). They show the whole plugin
surface: a pure tool, one that reads the workspace, and one that fetches the web and writes to
the brain.

| Plugin | Language | Capabilities | What it does |
| --- | --- | --- | --- |
| [`word-count`](word-count/) | Rust | none | Counts words, lines and characters; lists the most frequent words. |
| [`summarize-folder`](summarize-folder/) | Python | `files-read` | Summarizes a folder of the project workspace: counts, sizes by type, largest files, Markdown headings. |
| [`rss-digest`](rss-digest/) | JavaScript | `http-fetch`, `brain-remember` | Fetches an RSS/Atom feed and digests its newest items; can save the digest as a memory. |

## Install (one command)

With `agentsuited` running:

```sh
node plugins/examples/install.mjs            # all three
node plugins/examples/install.mjs word-count # just one
```

Setup installs these files too, so without the repo:
`node "%LOCALAPPDATA%\Programs\AgentSuite\plugins\examples\install.mjs"`. The daemon builds each
in Docker/Podman when one runs, else with the toolchain on PATH (`cargo` with the
`wasm32-wasip2` target, `componentize-py`, `jco`); a missing one is named in the reply.

The script POSTs each to `/v1/plugins` (`AGENTSUITE_URL` and `AGENTSUITE_TOKEN` override the
defaults, which read the local data folder) as the agent `plugin-installer`; with your own
`daemon.token` it may create plugins at once, an API key needs `plugins:create`. It waits for each
build and prints the approval to grant. A plugin is built and held `pending`; **you approve
it once in the AgentSuite app** (Approvals), where you see its source, manifest and capabilities.
Then the tool `plugin_<name>` appears in every connected AI's tool list without a restart, e.g.:

```jsonc
plugin_word_count({"text":"the cat sat on the mat","top":3})
// {"words":6,"lines":1,"chars":22,"top":[["the",2],["cat",1],["mat",1]]}
```

An AI can also write any of these itself with `plugins_create` (paste the source), or start from
`suite_help({"tool":"plugins_create"})`, which carries a template for each language.

## How plugins run

Each plugin is compiled to a WebAssembly component against
[`wit/agentsuite-plugin.wit`](../../wit/agentsuite-plugin.wit) and run sandboxed: 256 MB and
about 10 s of CPU per call, no filesystem, network or environment except the capabilities its
manifest declares (and `http-fetch` only reaches the domains the manifest lists, never this
computer or a private network). Whatever a plugin returns reaches the AI wrapped as untrusted
data. See [`docs/PLUGINS.md`](../../docs/PLUGINS.md).
