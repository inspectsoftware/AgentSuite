"""A throwaway agentsuited for the tests: temp home, free loopback port, hash embeddings, no
window; an API key made through the owner's /api/credentials. Killed and deleted afterwards."""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.request
from dataclasses import dataclass
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[3]


@dataclass
class Daemon:
    url: str
    home: Path
    owner: str
    key: str


def daemon_bin() -> str:
    """``AGENTSUITE_DAEMON_BIN``, else the workspace's debug (then release) build."""
    if os.environ.get("AGENTSUITE_DAEMON_BIN"):
        return os.environ["AGENTSUITE_DAEMON_BIN"]
    exe = "agentsuited.exe" if sys.platform == "win32" else "agentsuited"
    for profile in ("debug", "release"):
        p = ROOT / "target" / profile / exe
        if p.exists():
            return str(p)
    pytest.fail("no agentsuited binary\nfix: cargo build -p agentsuite-daemon (or set AGENTSUITE_DAEMON_BIN)")


@pytest.fixture(scope="session")
def daemon():
    home = Path(tempfile.mkdtemp(prefix="agentsuite-py-"))
    (home / "config.toml").write_text('[server]\nbind = "127.0.0.1:0"\n[embedding]\nmodel = "hash"\n')
    env = {k: v for k, v in os.environ.items() if k not in ("AGENTSUITE_LOG", "RUST_LOG")}
    env["AGENTSUITE_HOME"] = str(home)
    log = open(home / "daemon.log", "wb")
    flags = subprocess.CREATE_NO_WINDOW if sys.platform == "win32" else 0
    proc = subprocess.Popen([daemon_bin()], env=env, stdin=subprocess.DEVNULL, stdout=log, stderr=log, creationflags=flags)
    try:
        addr, until = "", time.monotonic() + 30
        while not addr:
            assert proc.poll() is None, (home / "daemon.log").read_text()
            assert time.monotonic() < until, "no daemon.addr after 30 s"
            try:
                addr = (home / "daemon.addr").read_text().strip()
            except OSError:
                time.sleep(0.02)
        url = f"http://{addr}"
        owner = (home / "daemon.token").read_text().strip()
        body = json.dumps({"kind": "api_key", "name": "py-test", "scopes": ["brain:read", "brain:write", "files:demo"]}).encode()
        req = urllib.request.Request(f"{url}/api/credentials", body, {"Authorization": f"Bearer {owner}", "Content-Type": "application/json"})
        key = json.loads(urllib.request.urlopen(req).read())["secret"]
        yield Daemon(url, home, owner, key)
    finally:
        proc.kill()
        proc.wait()
        log.close()
        shutil.rmtree(home, ignore_errors=True)
