// The SDK against a real daemon (see daemon.ts): every hand-written call, live events, webhooks
// end to end, problem errors, and the owner's token opening its own session.

import { createHmac } from "node:crypto";
import { createServer, type IncomingHttpHeaders } from "node:http";
import type { AddressInfo } from "node:net";
import { afterAll, beforeAll, expect, test } from "vitest";
import { AgentSuite, AgentSuiteError, verifySignature, type SuiteEvent } from "../src/index.js";
import { startDaemon, type TempDaemon } from "./daemon.js";

let d: TempDaemon;
let suite: AgentSuite;

beforeAll(async () => {
  d = await startDaemon();
  suite = new AgentSuite({ token: d.key, baseUrl: d.url });
});

afterAll(async () => {
  await d?.stop();
});

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

test("remember, search, get, forget", async () => {
  const m = await suite.remember("The staging database is reset every Sunday at 03:00", { tags: ["staging"], kind: "fact" });
  expect(m.action).toBe("created");
  const hits = await suite.search("staging database reset", { kinds: ["fact"], limit: 5 });
  expect(hits.results?.map((h) => h.id)).toContain(m.id);
  const full = await suite.get(m.id!);
  expect(full.text).toContain("Sunday");
  expect((await suite.forget(m.id!, "test cleanup")).results?.[0]?.result).toBe("forgotten");
});

test("tasks: create, claim, update, done", async () => {
  const t = await suite.tasks.create({ title: "Rotate the staging keys", priority: 2 });
  expect(t.id).toMatch(/^k\d+$/);
  const claim = await suite.tasks.claim(t.id!, { minutes: 15 });
  expect(claim.claimed_by).toBe("key-sdk-test");
  const now = await suite.tasks.get(t.id!);
  await suite.tasks.update(t.id!, { body: "Keys are in the vault", if_version: now.version as number });
  const list = await suite.tasks.list({ status: ["open", "in_progress"] });
  expect(list.tasks?.find((x) => x.id === t.id)?.status).toBe("in_progress");
  await suite.tasks.done(t.id!);
  expect((await suite.tasks.get(t.id!)).status).toBe("done");
});

test("files: write, read, no lost update, append, search", async () => {
  const w = await suite.files.write("demo", "notes/plan.md", "# Plan\nship the SDK\n");
  expect(w.version).toBe(1);
  const again = await suite.files.write("demo", "notes/plan.md", "x").catch((e) => e);
  expect(again).toBeInstanceOf(AgentSuiteError);
  expect((again as AgentSuiteError).code).toBe("conflict");
  const { text, etag } = await suite.files.readText("demo", "notes/plan.md");
  expect(text).toBe("# Plan\nship the SDK\n");
  await suite.files.write("demo", "notes/plan.md", "# Plan\nship the SDK and the CLI\n", { ifMatch: etag });
  await suite.files.write("demo", "notes/plan.md", "done\n", { append: true });
  expect((await suite.files.readText("demo", "notes/plan.md")).text).toBe("# Plan\nship the SDK and the CLI\ndone\n");
  const listed = await suite.files.list("demo", { dir: "notes" });
  expect(listed.entries?.map((e) => e.path)).toContain("notes/plan.md");
  const found = await suite.files.search("demo", "CLI");
  expect(found.hits?.[0]?.path).toBe("notes/plan.md");
  const raw = await suite.files.read("demo", "notes/plan.md");
  expect(String(raw.text)).toMatch(/^<<untrusted-data/);
});

test("events() streams what happens", async () => {
  const ac = new AbortController();
  const it = suite.events({ types: ["task.created"], signal: ac.signal })[Symbol.asyncIterator]();
  const first = it.next();
  await sleep(500);
  const t = await suite.tasks.create({ title: "Watch me" });
  const ev = (await first).value as SuiteEvent;
  expect(ev.type).toBe("task.created");
  expect(ev.item).toBe(t.id);
  ac.abort();
  await it.return?.(undefined);
});

test("webhooks: signed deliveries, history, delete", async () => {
  const got: { headers: IncomingHttpHeaders; body: string }[] = [];
  const server = createServer((req, res) => {
    let body = "";
    req.on("data", (c) => (body += c));
    req.on("end", () => {
      got.push({ headers: req.headers, body });
      res.writeHead(204).end();
    });
  });
  await new Promise<void>((r) => server.listen(0, "127.0.0.1", r));
  const url = `http://127.0.0.1:${(server.address() as AddressInfo).port}/hook`;
  try {
    const hook = await suite.webhooks.create({ url, events: ["task.created"] });
    expect(hook.secret).toMatch(/^whsec_[0-9a-f]{64}$/);
    const t = await suite.tasks.create({ title: "Deliver me" });
    for (let i = 0; i < 100 && got.length === 0; i++) await sleep(50);
    expect(got).toHaveLength(1);
    const { headers, body } = got[0]!;
    expect(await verifySignature(hook.secret!, body, headers["x-agentsuite-signature"] as string)).toBe(true);
    expect(await verifySignature("whsec_wrong", body, headers["x-agentsuite-signature"] as string)).toBe(false);
    const ev = JSON.parse(body) as SuiteEvent;
    expect([ev.type, ev.item, ev.hook]).toEqual(["task.created", t.id, hook.id]);
    let deliveries = await suite.webhooks.deliveries(hook.id!);
    for (let i = 0; i < 50 && deliveries.deliveries?.[0]?.state !== "delivered"; i++) {
      await sleep(50);
      deliveries = await suite.webhooks.deliveries(hook.id!);
    }
    expect(deliveries.deliveries?.[0]).toMatchObject({ state: "delivered", attempts: 1, status: 204, event: ev.id });
    expect((await suite.webhooks.list()).webhooks?.map((h) => h.id)).toEqual([hook.id]);
    expect((await suite.webhooks.delete(hook.id!)).action).toBe("deleted");
  } finally {
    server.close();
  }
});

test("errors teach: code, detail and the request that fixes it", async () => {
  const e = (await suite.get("m99999").catch((x) => x)) as AgentSuiteError;
  expect(e).toBeInstanceOf(AgentSuiteError);
  expect(e.status).toBe(404);
  expect(e.code).toBe("not_found");
  const bad = (await suite.webhooks.create({ url: "http://example.com/hook", events: ["task.created"] }).catch((x) => x)) as AgentSuiteError;
  expect(bad.code).toBe("invalid_input");
  expect(bad.fix).toMatch(/^POST \/v1\/webhooks/);
});

test("the owner's token opens a session as the named agent", async () => {
  const own = new AgentSuite({ token: d.owner, baseUrl: d.url, agent: "sdk-script", model: "test-model" });
  const m = await own.remember("Owner scripts get a session of their own");
  expect(own.session).toMatch(/^s\d+$/);
  expect((await own.get(m.id!)).created_by).toBe("sdk-script");
  const end = await own.endSession({ summary: "checked the SDK" });
  expect(end.ended).toBe(own.session ?? end.ended);
});

test("api: every route, typed and generated", async () => {
  expect(await suite.api.getHelp()).toContain("brain_search");
  // Tools that answer Markdown come back as text through call() too.
  expect(await suite.call("suite_help", { tool: "brain_search" })).toContain("# brain_search");
  const tl = await suite.api.getTimeline({ types: ["task.created"], limit: 3 });
  expect(tl.events?.length).toBeGreaterThan(0);
  // Routes the SDK has no hand-written call for come with the generated layer.
  expect(Array.isArray((await suite.api.getEnvs()).envs)).toBe(true);
  expect(Array.isArray((await suite.api.getPlugins()).plugins)).toBe(true);
});

test("verifySignature matches node:crypto's HMAC", async () => {
  const body = '{"id":"t1","type":"task.created"}';
  const sig = createHmac("sha256", "whsec_test").update(body).digest("hex");
  expect(await verifySignature("whsec_test", body, `sha256=${sig}`)).toBe(true);
  expect(await verifySignature("whsec_test", new TextEncoder().encode(body), `sha256=${sig}`)).toBe(true);
  expect(await verifySignature("whsec_test", body + " ", `sha256=${sig}`)).toBe(false);
  expect(await verifySignature("whsec_test", body, sig)).toBe(false);
  expect(await verifySignature("whsec_test", body, null)).toBe(false);
});
