"""The SDK against a real daemon (conftest.py): sync and async clients, live events, webhooks end
to end, problem errors, and the owner's token opening its own session."""

from __future__ import annotations

import asyncio
import hashlib
import hmac
import http.server
import threading
import time

import pytest

from agentsuite import AgentSuite, AgentSuiteError, AsyncAgentSuite, Event, verify_signature


@pytest.fixture
def suite(daemon):
    with AgentSuite(daemon.key, daemon.url) as s:
        yield s


def test_remember_search_get_forget(suite):
    m = suite.remember("The staging database is reset every Sunday at 03:00", tags=["staging"], kind="fact")
    assert m["action"] == "created"
    hits = suite.search("staging database reset", kinds=["fact"], limit=5)
    assert m["id"] in [h["id"] for h in hits["results"]]
    assert "Sunday" in suite.get(m["id"])["text"]
    assert suite.forget(m["id"], "test cleanup")["results"][0]["result"] == "forgotten"


def test_tasks(suite):
    t = suite.tasks.create("Rotate the staging keys", priority=2)
    assert suite.tasks.claim(t["id"], minutes=15)["claimed_by"] == "key-py-test"
    now = suite.tasks.get(t["id"])
    suite.tasks.update(t["id"], body="Keys are in the vault", if_version=now["version"])
    listed = suite.tasks.list(status=["open", "in_progress"])
    assert {x["id"]: x["status"] for x in listed["tasks"]}[t["id"]] == "in_progress"
    suite.tasks.done(t["id"])
    assert suite.tasks.get(t["id"])["status"] == "done"


def test_files(suite):
    assert suite.files.write("demo", "notes/plan.md", "# Plan\nship the SDK\n")["version"] == 1
    with pytest.raises(AgentSuiteError) as e:
        suite.files.write("demo", "notes/plan.md", "x")
    assert e.value.code == "conflict" and e.value.fix
    text, etag = suite.files.read_text("demo", "notes/plan.md")
    assert text == "# Plan\nship the SDK\n"
    suite.files.write("demo", "notes/plan.md", "# Plan\nship the SDK and the CLI\n", if_match=etag)
    suite.files.write("demo", "notes/plan.md", b"done\n", append=True)
    assert suite.files.read_text("demo", "notes/plan.md")[0] == "# Plan\nship the SDK and the CLI\ndone\n"
    assert "notes/plan.md" in [x["path"] for x in suite.files.list("demo", dir="notes")["entries"]]
    assert suite.files.search("demo", "CLI")["hits"][0]["path"] == "notes/plan.md"


def test_events(suite, daemon):
    got: list[Event] = []

    def follow():
        with AgentSuite(daemon.key, daemon.url) as s:
            for ev in s.events(types=["task.created"]):
                got.append(ev)
                return

    t = threading.Thread(target=follow, daemon=True)
    t.start()
    time.sleep(0.5)
    task = suite.tasks.create("Watch me")
    t.join(10)
    assert got and got[0].type == "task.created" and got[0].item == task["id"]


def test_webhooks(suite):
    got: list[tuple[dict, bytes]] = []

    class Hook(http.server.BaseHTTPRequestHandler):
        def do_POST(self):
            body = self.rfile.read(int(self.headers["Content-Length"]))
            got.append(({k.lower(): v for k, v in self.headers.items()}, body))
            self.send_response(204)
            self.end_headers()

        def log_message(self, *a):
            pass

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Hook)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        hook = suite.webhooks.create(f"http://127.0.0.1:{server.server_port}/hook", ["task.created"])
        task = suite.tasks.create("Deliver me")
        for _ in range(100):
            if got:
                break
            time.sleep(0.05)
        headers, body = got[0]
        assert verify_signature(hook["secret"], body, headers["x-agentsuite-signature"])
        assert not verify_signature("whsec_wrong", body, headers["x-agentsuite-signature"])
        ev = Event.from_json(body)
        assert (ev.type, ev.item, ev.hook) == ("task.created", task["id"], hook["id"])
        for _ in range(50):
            d = suite.webhooks.deliveries(hook["id"])["deliveries"][0]
            if d["state"] == "delivered":
                break
            time.sleep(0.05)
        assert (d["state"], d["attempts"], d["status"], d["event"]) == ("delivered", 1, 204, ev.id)
        assert [h["id"] for h in suite.webhooks.list()["webhooks"]] == [hook["id"]]
        assert suite.webhooks.delete(hook["id"])["action"] == "deleted"
    finally:
        server.shutdown()


def test_errors_teach(suite):
    with pytest.raises(AgentSuiteError) as e:
        suite.get("m99999")
    assert (e.value.status, e.value.code) == (404, "not_found")
    with pytest.raises(AgentSuiteError) as e:
        suite.webhooks.create("http://example.com/hook", ["task.created"])
    assert e.value.code == "invalid_input" and e.value.fix.startswith("POST /v1/webhooks")


def test_owner_token_opens_its_own_session(daemon):
    with AgentSuite(daemon.owner, daemon.url, agent="py-script", model="test-model") as own:
        m = own.remember("Owner scripts get a session of their own")
        assert own.session and own.session.startswith("s")
        assert own.get(m["id"])["created_by"] == "py-script"
        assert own.end_session("checked the SDK")["ended"]


def test_generated_api(suite):
    assert "brain_search" in suite.api.get_help()
    # Tools that answer Markdown come back as text through call() too.
    assert "# brain_search" in suite.call("suite_help", {"tool": "brain_search"})
    assert suite.api.get_timeline(types=["task.created"], limit=3)["events"]
    # Routes with no hand-written call come with the generated layer.
    assert isinstance(suite.api.get_envs()["envs"], list)
    assert isinstance(suite.api.get_plugins()["plugins"], list)


def test_async_client(daemon):
    async def main():
        async with AsyncAgentSuite(daemon.key, daemon.url) as s:
            m = await s.remember("Async clients remember too")
            assert (await s.get(m["id"]))["text"] == "Async clients remember too"
            t = await s.tasks.create("Async task")
            assert (await s.tasks.get(t["id"]))["title"] == "Async task"
            await s.files.write("demo", "async.txt", "hi")
            assert (await s.files.read_text("demo", "async.txt"))[0] == "hi"

            async def first():
                async for ev in s.events(types=["task.created"]):
                    return ev

            waiting = asyncio.create_task(first())
            await asyncio.sleep(0.5)
            t2 = await s.tasks.create("Async event")
            ev = await asyncio.wait_for(waiting, 10)
            assert ev.item == t2["id"]

    asyncio.run(main())


def test_verify_signature_matches_hmac():
    body = b'{"id":"t1","type":"task.created"}'
    sig = hmac.new(b"whsec_test", body, hashlib.sha256).hexdigest()
    assert verify_signature("whsec_test", body, f"sha256={sig}")
    assert verify_signature("whsec_test", body.decode(), f"sha256={sig.upper()}")
    assert not verify_signature("whsec_test", body + b" ", f"sha256={sig}")
    assert not verify_signature("whsec_test", body, sig)
    assert not verify_signature("whsec_test", body, None)
