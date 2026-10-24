// The client's own logic against a stand-in fetch, no daemon: the session it opens (and opens
// again after a failure or once the daemon closed it), text replies, a daemon that is not running,
// and an events() loop that breaks out closing its stream.

import { createHmac } from "node:crypto";
import { expect, test } from "vitest";
import { AgentSuite, AgentSuiteError, verifySignature } from "../src/index.js";

interface Seen {
  method: string;
  path: string;
  session: string | null;
}

/** A fetch that records each request and answers with `answer`. */
function fake(answer: (r: Seen) => Response) {
  const seen: Seen[] = [];
  const fetch = (async (input: string | URL | Request, init?: RequestInit) => {
    const r = { method: init?.method ?? "GET", path: new URL(String(input)).pathname, session: new Headers(init?.headers).get("AgentSuite-Session") };
    seen.push(r);
    return answer(r);
  }) as typeof globalThis.fetch;
  return { seen, fetch };
}

const json = (v: unknown, status = 200) => new Response(JSON.stringify(v), { status, headers: { "content-type": "application/json" } });
const closed = (sid: string) =>
  json({ type: "urn:agentsuite:problem:not_found", detail: `session '${sid}' is not open on /v1 for this credential`, fix: "POST /v1/sessions" }, 404);

test("a failed first session open is tried again by the next call", async () => {
  let down = true;
  const f = fake((r) => {
    if (down) {
      down = false;
      throw Object.assign(new TypeError("fetch failed"), { cause: new Error("connect ECONNREFUSED 127.0.0.1:1") });
    }
    return r.path === "/v1/sessions" ? json({ session: "s1" }) : json({ action: "created", id: "m1" });
  });
  const suite = new AgentSuite({ token: "owner-token", baseUrl: "http://127.0.0.1:1", agent: "bot", fetch: f.fetch });
  const e = (await suite.remember("x").catch((x) => x)) as AgentSuiteError;
  expect(e).toBeInstanceOf(AgentSuiteError);
  expect([e.code, e.detail, e.fix]).toEqual(["unreachable", "cannot reach agentsuited at http://127.0.0.1:1: connect ECONNREFUSED 127.0.0.1:1", expect.stringMatching(/^start it/)]);
  expect((await suite.remember("x")).id).toBe("m1");
  expect(f.seen.map((r) => r.path)).toEqual(["/v1/sessions", "/v1/sessions", "/v1/memories"]);
});

test("a session the SDK opened is opened again once the daemon closed it; a pinned one is not", async () => {
  let open = "s1";
  let next = 1;
  const f = fake((r) => {
    if (r.path === "/v1/sessions") return json({ session: (open = `s${next++}`) });
    return r.session === open ? json({ action: "created", id: "m1" }) : closed(String(r.session));
  });
  const suite = new AgentSuite({ token: "owner-token", agent: "bot", fetch: f.fetch });
  await suite.remember("before");
  open = "gone"; // the daemon restarted
  await Promise.all([suite.remember("after"), suite.remember("after, too")]);
  expect(suite.session).toBe("s2");
  expect(f.seen.filter((r) => r.path === "/v1/sessions")).toHaveLength(2);

  const pinned = new AgentSuite({ token: "owner-token", agent: "bot", session: "s9", fetch: f.fetch });
  expect(((await pinned.remember("x").catch((x) => x)) as AgentSuiteError).code).toBe("not_found");
});

test("call() gives a tool's Markdown as a string", async () => {
  const f = fake(() => new Response("# AgentSuite\n", { headers: { "content-type": "text/markdown; charset=utf-8" } }));
  const suite = new AgentSuite({ token: "as_key_test", fetch: f.fetch });
  expect(await suite.call("suite_help")).toBe("# AgentSuite\n");
});

test("events(): breaking out of the loop closes the stream", async () => {
  let cancelled = false;
  const body = new ReadableStream<Uint8Array>({
    start(c) {
      const ev = { ts: "2026-10-24T00:00:00Z", type: "job.ended", agent: "bot", session: null, item: "j2", entity: null, env: "py", state: "done", exit_code: 4 };
      c.enqueue(new TextEncoder().encode(`: ping\n\nevent: job.ended\ndata: ${JSON.stringify(ev)}\n\n`));
    },
    cancel() {
      cancelled = true;
    },
  });
  const f = fake(() => new Response(body, { headers: { "content-type": "text/event-stream" } }));
  const suite = new AgentSuite({ token: "as_key_test", fetch: f.fetch });
  for await (const ev of suite.events({ types: ["job.ended"] })) {
    expect([ev.item, ev.state, ev.exit_code, ev.id]).toEqual(["j2", "done", 4, undefined]);
    break;
  }
  expect(cancelled).toBe(true);
});

test("verifySignature takes Node's header type as it comes", async () => {
  const sig = `sha256=${createHmac("sha256", "whsec_test").update("{}").digest("hex")}`;
  const headers: Record<string, string | string[] | undefined> = { "x-agentsuite-signature": [sig] };
  expect(await verifySignature("whsec_test", "{}", headers["x-agentsuite-signature"])).toBe(true);
  expect(await verifySignature("whsec_test", "{}", headers["missing"])).toBe(false);
});
