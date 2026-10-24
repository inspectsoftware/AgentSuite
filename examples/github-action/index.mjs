// The action: the release from the event payload becomes a memory (kind fact, tags "release" and
// the repository, marked untrusted: release notes are outside text), filed under `project`.
// No dependencies: Node's own fetch on /v1. Runs as-is outside Actions too:
//   INPUT_TOKEN=as_key_… INPUT_PROJECT=webapp GITHUB_EVENT_PATH=release.json node index.mjs

import { appendFileSync, readFileSync } from "node:fs";

const input = (name, fallback = "") => (process.env[`INPUT_${name.toUpperCase()}`] ?? "").trim() || fallback;
const fail = (msg, fix) => {
  console.log(`::error::${msg}${fix ? ` (fix: ${fix})` : ""}`);
  process.exit(1);
};

const token = input("token");
const url = input("url", "http://127.0.0.1:7878").replace(/\/+$/, "");
const project = input("project");
if (!token) fail("no token", "pass with: token: ${{ secrets.AGENTSUITE_TOKEN }} (an API key with brain:write)");
const event = JSON.parse(readFileSync(process.env.GITHUB_EVENT_PATH ?? fail("GITHUB_EVENT_PATH is not set", "run it on a release event"), "utf8"));
const release = event.release ?? fail("this event has no release", "trigger the workflow on: release: types: [published]");
const repo = process.env.GITHUB_REPOSITORY ?? event.repository?.full_name ?? "unknown/repo";

async function call(method, path, body) {
  const resp = await fetch(url + path, {
    method,
    headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json" },
    body: JSON.stringify(body),
  }).catch((e) => fail(`cannot reach AgentSuite at ${url}: ${e.cause?.message ?? e.message}`, "run the job on the computer running agentsuited (runs-on: self-hosted)"));
  const reply = await resp.json().catch(() => ({}));
  if (!resp.ok) fail(reply.detail ?? `HTTP ${resp.status}`, reply.fix);
  return reply;
}

const name = release.name || release.tag_name;
const day = (release.published_at ?? new Date().toISOString()).slice(0, 10);
const text = `${repo} ${release.tag_name} was released on ${day}: ${name}.\n\n${(release.body ?? "").trim() || "(no release notes)"}\n\n${release.html_url ?? ""}`.trim();
if (project) await call("POST", "/v1/entities", { name: project, kind: "project" });
const memory = await call("POST", "/v1/memories", {
  text,
  title: `${repo} ${release.tag_name} released`,
  kind: "fact",
  tags: ["release", repo.split("/").pop()],
  untrusted: true,
  ...(project ? { entity: project } : {}),
});
console.log(`${memory.action} ${memory.id}: ${repo} ${release.tag_name}`);
if (process.env.GITHUB_OUTPUT) appendFileSync(process.env.GITHUB_OUTPUT, `memory=${memory.id}\n`);
