"""examples/search-brain.ipynb runs: its code cells, in order, against a real daemon."""

from __future__ import annotations

import json
from pathlib import Path

from agentsuite import AgentSuite

NOTEBOOK = Path(__file__).resolve().parents[3] / "examples" / "search-brain.ipynb"


def test_search_notebook_runs(daemon, monkeypatch, capsys):
    with AgentSuite(daemon.key, daemon.url) as s:
        m = s.remember("To deploy, run scripts/deploy.sh from main after CI is green", kind="howto", tags=["deploy"])
    monkeypatch.setenv("AGENTSUITE_TOKEN", daemon.key)
    monkeypatch.setenv("AGENTSUITE_URL", daemon.url)
    cells = [c for c in json.loads(NOTEBOOK.read_text(encoding="utf-8"))["cells"] if c["cell_type"] == "code"]
    scope: dict = {}
    for cell in cells:
        exec(compile("".join(cell["source"]), str(NOTEBOOK), "exec"), scope)
    out = capsys.readouterr().out
    assert m["id"] in out and "hit(s) for 'how do we deploy'" in out
    assert "scripts/deploy.sh" in out, "the best hit's full text"
    scope["suite"].close()
