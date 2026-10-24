// The examples in examples/ run against a real daemon: the meeting-note script, the webhook
// listener and the GitHub Action. They import the built SDK through examples/node_modules
// (cd examples && pnpm install; the SDK's dist from pnpm build).

import { spawn, spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { afterAll, beforeAll, expect, test } from "vitest";
import { AgentSuite, unwrap } from "../src/index.js";
import { startDaemon, type TempDaemon } from "./daemon.js";

const examples = resolve(import.meta.dirname, "../../../examples");
const ready = existsSync(join(examples, "node_modules/@agentsuite/sdk/dist/index.js"));
let d: TempDaemon;
let suite: AgentSuite;
let tmp: string;

beforeAll(async () => {
  if (!ready) throw new Error("examples/node_modules/@agentsuite/sdk/dist is missing\nfix: pnpm build here, then cd examples && pnpm install");
  d = await startDaemon();
  suite = new AgentSuite({ token: d.key, baseUrl: d.url });
  tmp = mkdtempSync(join(tmpdir(), "agentsuite-examples-"));
});

afterAll(async () => {
  await d?.stop();
  if (tmp) rmSync(tmp, { recursive: true, force: true });
});

const env = (extra: Record<string, string> = {}) => ({ ...process.env, AGENTSUITE_TOKEN: d.key, AGENTSUITE_URL: d.url, ...extra });

test("meeting-note.ts: the note becomes a memory, action items tasks", () => {
  const note = join(tmp, "standup.md");
  writeFileSync(note, "# Standup 10-24\nShipped the SDKs.\n- [ ] Write the release notes\nTODO: tag v0.1.0\n");
  const r = spawnSync(process.execPath, ["meeting-note.ts", note, "--project", "agentsuite"], { cwd: examples, env: env(), encoding: "utf8", windowsHide: true });
  expect(r.stderr).toBe("");
  expect(r.status).toBe(0);
  expect(r.stdout).toMatch(/^created m\d+: Meeting: Standup 10-24\ntask k\d+: Write the release notes\ntask k\d+: tag v0.1.0\n$/);
});

test("webhook-listener.ts: hears new tasks and raises urgent ones", async () => {
  const child = spawn(process.execPath, ["webhook-listener.ts", "--port", "0"], { cwd: examples, env: env(), windowsHide: true });
  let out = "";
  child.stdout.on("data", (c) => (out += c));
  child.stderr.on("data", (c) => (out += c));
  try {
    for (let i = 0; i < 200 && !out.includes("listening on"); i++) await new Promise((r) => setTimeout(r, 50));
    expect(out).toContain("listening on http://127.0.0.1:");
    const t = await suite.tasks.create({ title: "urgent: the build is red", priority: 3 });
    for (let i = 0; i < 200 && !out.includes(`raised ${t.id}`); i++) await new Promise((r) => setTimeout(r, 50));
    expect(out).toContain(`new task ${t.id} (p3) by key-sdk-test: urgent: the build is red`);
    expect((await suite.tasks.get(t.id!)).priority).toBe(1);
  } finally {
    child.kill();
  }
});

test("github-action: a release becomes a memory", async () => {
  const event = join(tmp, "release.json");
  const release = { tag_name: "v0.1.0", name: "First release", body: "- SDKs\n- CLI", html_url: "https://github.com/me/agentsuite/releases/v0.1.0", published_at: "2026-10-24T10:00:00Z" };
  writeFileSync(event, JSON.stringify({ release }));
  const output = join(tmp, "github-output");
  const vars = { INPUT_TOKEN: d.key, INPUT_URL: d.url, INPUT_PROJECT: "agentsuite", GITHUB_EVENT_PATH: event, GITHUB_REPOSITORY: "me/agentsuite", GITHUB_OUTPUT: output };
  const r = spawnSync(process.execPath, ["github-action/index.mjs"], { cwd: examples, env: { ...process.env, ...vars }, encoding: "utf8", windowsHide: true });
  expect(r.status, r.stdout + r.stderr).toBe(0);
  const id = r.stdout.match(/created (m\d+)/)![1]!;
  const m = await suite.get(id);
  expect(unwrap(String(m.title))).toBe("me/agentsuite v0.1.0 released"); // release notes are outside text: wrapped
  expect(m.tags).toEqual(["release", "agentsuite"]);
  const bad = spawnSync(process.execPath, ["github-action/index.mjs"], { cwd: examples, env: { ...process.env, ...vars, INPUT_TOKEN: "as_key_nope" }, encoding: "utf8", windowsHide: true });
  expect(bad.status).toBe(1);
  expect(bad.stdout).toMatch(/^::error::bearer token .* not accepted/);
});
