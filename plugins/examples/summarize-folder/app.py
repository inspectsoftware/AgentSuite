"""summarize-folder: what a folder of the project's workspace holds, in a few hundred bytes.

Reads the workspace of the calling agent's session project through the files-read
capability, as that agent: its files:<project> scope applies, as for files_read.
"""
import json
import os

import wit_world
from componentize_py_types import Err
from wit_world.imports import files_read

TEXT = {".md", ".txt", ".rs", ".py", ".js", ".ts", ".json", ".toml", ".yaml", ".yml", ".html", ".css", ".sh", ".csv"}


class WitWorld(wit_world.WitWorld):
    def describe(self) -> wit_world.ToolSpec:
        return wit_world.ToolSpec(
            name="summarize-folder",
            description=(
                "Summarizes a folder of your project's workspace: file count, sizes by extension, the largest files, "
                "line counts and each Markdown file's first heading. dir defaults to the root; read caps how many "
                'files are opened (default 50). Example: plugin_summarize_folder({"dir":"docs"})'
            ),
            input_schema=json.dumps({
                "type": "object",
                "properties": {
                    "dir": {"type": "string", "description": "Folder relative to the workspace root"},
                    "read": {"type": "integer", "minimum": 0, "maximum": 200, "description": "Most files to open"},
                },
                "additionalProperties": False,
            }),
            capabilities=["files-read"],
        )

    def call(self, input: str) -> str:
        args = json.loads(input)
        folder = args.get("dir", "")
        budget = args.get("read", 50)
        try:
            paths = files_read.list_files(folder)
        except Err as e:
            raise Err(f"cannot list '{folder}': {e.value}")
        by_ext = {}
        lines = 0
        headings = {}
        sizes = []
        for path in paths:
            ext = os.path.splitext(path)[1].lower() or "(none)"
            entry = by_ext.setdefault(ext, {"files": 0, "bytes": 0})
            entry["files"] += 1
            if budget <= 0 or ext not in TEXT:
                continue
            budget -= 1
            try:
                data = files_read.read(path)
            except Err:
                continue
            entry["bytes"] += len(data)
            sizes.append((len(data), path))
            text = data.decode("utf-8", "replace")
            lines += text.count("\n") + (1 if text and not text.endswith("\n") else 0)
            if ext == ".md":
                for line in text.splitlines():
                    if line.startswith("#"):
                        headings[path] = line.lstrip("#").strip()[:80]
                        break
        sizes.sort(reverse=True)
        return json.dumps({
            "dir": folder or ".",
            "files": len(paths),
            "lines": lines,
            "by_extension": dict(sorted(by_ext.items(), key=lambda kv: (-kv[1]["files"], kv[0]))),
            "largest": [{"path": p, "bytes": n} for n, p in sizes[:5]],
            "headings": headings,
        })
