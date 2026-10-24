# summarize-folder (Python)

Summarizes a folder of **your project's workspace** in a few hundred bytes: how many files, their
sizes by extension, the largest ones, total line count, and the first heading of each Markdown
file. It declares the **`files-read`** capability and reads as the calling agent, so the agent's
`files:<project>` scope applies exactly as for `files_read`.

```jsonc
plugin_summarize_folder({"dir":"docs"})
// {"dir":"docs","files":12,"lines":740,"by_extension":{".md":{"files":12,"bytes":81872}},
//  "largest":[{"path":"docs/ARCHITECTURE.md","bytes":81872}],"headings":{"docs/PHASE4.md":"Phase 4 contract: ..."}}
```

- `dir` (default: the workspace root): the folder to summarize.
- `read` (default 50, max 200): how many text files to open (others are only counted).

## Build and install

`node plugins/examples/install.mjs summarize-folder`, then approve it in the app. It builds with
`componentize-py` (in a container when Docker/Podman is running, else from the local toolchain or
PATH). The source is [`app.py`](app.py).

## Test

`cargo test -p agentsuite-plugins --test examples summarize_folder_python` writes a few files into
a temp workspace, installs the plugin, and checks the summary (it also checks that without the
`files:<project>` scope the read is refused, proving the plugin acts as the agent).
