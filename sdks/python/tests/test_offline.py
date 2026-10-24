"""The client's own logic against httpx.MockTransport, no daemon: the session it opens again once
the daemon closed it (a pinned one is left alone), text replies, a daemon that is not running, and
job.ended events."""

from __future__ import annotations

import asyncio
import json

import httpx
import pytest

from agentsuite import AgentSuite, AgentSuiteError, AsyncAgentSuite, Event, _events


class Daemon:
    """Answers like agentsuited across a restart: sessions it forgot are 404 ``is not open on /v1``."""

    def __init__(self) -> None:
        self.open: set[str] = set()
        self.opened = 0
        self.down = False

    def __call__(self, req: httpx.Request) -> httpx.Response:
        if self.down:
            raise httpx.ConnectError("[WinError 10061] No connection could be made", request=req)
        if req.url.path == "/v1/sessions":
            self.opened += 1
            sid = f"s{self.opened}"
            self.open.add(sid)
            return httpx.Response(200, json={"session": sid, "briefing": "…"})
        if req.url.path == "/v1/call/suite_help":
            return httpx.Response(200, text="# AgentSuite\n", headers={"content-type": "text/markdown; charset=utf-8"})
        sid = req.headers.get("AgentSuite-Session")
        if sid not in self.open:
            problem = {"type": "urn:agentsuite:problem:not_found", "detail": f"session '{sid}' is not open on /v1 for this credential", "fix": "POST /v1/sessions"}
            return httpx.Response(404, json=problem)
        if req.url.path == "/v1/events":
            return httpx.Response(200, text='data: {"id":"t1","ts":"…","type":"task.created","agent":"bot","summary":"k1"}\n\n', headers={"content-type": "text/event-stream"})
        return httpx.Response(200, json={"action": "created", "id": "m1"})


def test_a_closed_session_is_opened_again_once():
    d = Daemon()
    with AgentSuite("owner-token", "http://daemon", agent="bot", http=httpx.Client(transport=httpx.MockTransport(d))) as s:
        s.remember("before")
        d.open.clear()  # the daemon restarted
        assert s.remember("after")["id"] == "m1"
        assert (s.session, d.opened) == ("s2", 2)
        d.open.clear()
        assert next(s.events(types=["task.created"])).id == "t1"
        assert (s.session, d.opened) == ("s3", 3)
    with AgentSuite("owner-token", "http://daemon", agent="bot", session="s9", http=httpx.Client(transport=httpx.MockTransport(d))) as pinned:
        with pytest.raises(AgentSuiteError) as e:
            pinned.remember("x")
        assert e.value.code == "not_found" and d.opened == 3


def test_async_reopens_too():
    d = Daemon()

    async def main():
        async with AsyncAgentSuite("owner-token", "http://daemon", agent="bot", http=httpx.AsyncClient(transport=httpx.MockTransport(d))) as s:
            await s.remember("before")
            d.open.clear()
            assert (await s.remember("after"))["id"] == "m1"
            assert await s.call("suite_help") == "# AgentSuite\n"

    asyncio.run(main())
    assert d.opened == 2


def test_text_replies_and_an_unreachable_daemon():
    d = Daemon()
    with AgentSuite("as_key_test", "http://daemon", http=httpx.Client(transport=httpx.MockTransport(d))) as s:
        assert s.call("suite_help") == "# AgentSuite\n"
        d.down = True
        with pytest.raises(AgentSuiteError) as e:
            s.search("x")
        assert e.value.code == "unreachable" and "cannot reach agentsuited at http://daemon" in e.value.detail
        assert e.value.fix.startswith("start it")


def test_job_ended_keeps_its_fields():
    data = {"ts": "2026-10-24T00:00:00Z", "type": "job.ended", "agent": "bot", "session": "s1", "item": "j2", "entity": None, "env": "py", "state": "done", "exit_code": 4}
    (ev,) = _events([": ping", "", "event: job.ended", f"data: {json.dumps(data)}", ""])
    assert (ev.item, ev.env, ev.state, ev.exit_code, ev.id, ev.summary) == ("j2", "py", "done", 4, None, None)
    assert Event.from_json(json.dumps({**data, "later": 1})).exit_code == 4
