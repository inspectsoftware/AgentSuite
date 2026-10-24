#!/usr/bin/env node
// Installs an example plugin through the AgentSuite REST API: reads its plugin.json and source,
// POSTs /v1/plugins, and prints what to do next (the human approves it in the app). One command:
//
//   node plugins/examples/install.mjs word-count
//   node plugins/examples/install.mjs            # every example
//
//   AGENTSUITE_URL    default: http://<daemon.addr> of the data folder, else http://127.0.0.1:7878
//   AGENTSUITE_TOKEN  default: that folder's daemon.token; an API key with plugins:create works too
//
// It only creates the plugin; approval is the human's, in the AgentSuite app (Approvals).

import { readFileSync, existsSync } from 'node:fs';
import { homedir } from 'node:os';
import { join, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));

function dataHome() {
  if (process.env.AGENTSUITE_HOME) return process.env.AGENTSUITE_HOME;
  if (process.platform === 'win32' && process.env.APPDATA) return join(process.env.APPDATA, 'AgentSuite');
  return join(homedir(), '.agentsuite');
}

function base() {
  if (process.env.AGENTSUITE_URL) return process.env.AGENTSUITE_URL.replace(/\/$/, '');
  const addr = join(dataHome(), 'daemon.addr');
  return existsSync(addr) ? `http://${readFileSync(addr, 'utf8').trim()}` : 'http://127.0.0.1:7878';
}

function token() {
  if (process.env.AGENTSUITE_TOKEN) return process.env.AGENTSUITE_TOKEN;
  const f = join(dataHome(), 'daemon.token');
  if (existsSync(f)) return readFileSync(f, 'utf8').trim();
  throw new Error(`no token: set AGENTSUITE_TOKEN, or run where ${f} exists`);
}

/** One JSON request; a non-2xx answer throws its problem detail and fix. */
async function call(url, auth, session, method, path, body) {
  const headers = { authorization: `Bearer ${auth}` };
  if (session) headers['AgentSuite-Session'] = session;
  if (body) headers['content-type'] = 'application/json';
  const res = await fetch(`${url}${path}`, { method, headers, body: body && JSON.stringify(body) });
  const text = await res.text();
  let out;
  try {
    out = JSON.parse(text);
  } catch {
    throw new Error(`HTTP ${res.status}: ${text.slice(0, 300)}`);
  }
  if (!res.ok) throw new Error(`${out.detail || out.error || text}
  ${out.fix || ''}`);
  return out;
}

async function install(api, dir) {
  const meta = JSON.parse(readFileSync(join(here, dir, 'plugin.json'), 'utf8'));
  const source = readFileSync(join(here, dir, meta.source), 'utf8');
  const body = { name: meta.name, language: meta.language, source, manifest: meta.manifest };
  let out = await api('POST', '/v1/plugins', body);
  // The build runs in the background; wait for it so the line below names the approval.
  const until = Date.now() + 10 * 60_000;
  while (out.state === 'building' && Date.now() < until) {
    const row = (await api('GET', `/v1/plugins?name=${encodeURIComponent(meta.name)}&wait_secs=20`)).plugins?.[0] ?? {};
    out = { ...out, ...(row.latest ?? row) };
  }
  const state = out.state;
  const line =
    state === 'pending'
      ? `approve ${out.approval} in the AgentSuite app (Approvals); then call ${out.tool}`
      : state === 'active'
        ? `active: call ${out.tool}`
        : `state ${state}${out.errors ? `: ${JSON.stringify(out.errors)}` : ''}`;
  console.log(`${meta.name} v${out.version}: ${line}`);
  return state === 'pending' || state === 'active';
}

const dirs = process.argv.slice(2);
const which = dirs.length ? dirs : ['word-count', 'summarize-folder', 'rss-digest'];
const url = base();
const auth = token();
console.log(`AgentSuite at ${url}`);
const agent = 'plugin-installer';
let failed = 0;
try {
  const { session } = await call(url, auth, null, 'POST', '/v1/sessions', { agent_name: agent, model: 'install.mjs', purpose: 'install example plugins' });
  const api = (method, path, body) => call(url, auth, session, method, path, body);
  // With the owner's token (yours) the installer may create plugins at once: the approval that
  // matters is each plugin's. An API key needs plugins:create itself.
  if ((await fetch(`${url}/api/status`, { headers: { authorization: `Bearer ${auth}` } })).ok) {
    await call(url, auth, null, 'POST', `/api/agents/${agent}/scopes`, { grant: ['plugins:create'] });
  }
  const done = [];
  for (const d of which) {
    try {
      if (await install(api, d)) done.push(d);
      else failed++;
    } catch (e) {
      failed++;
      console.error(`${d}: ${e.message || e}`);
    }
  }
  await api('POST', `/v1/sessions/${session}/end`, { summary: `install.mjs: created ${done.join(', ') || 'no'} example plugin(s)` });
} catch (e) {
  failed++;
  console.error(String(e.message || e));
}
// exitCode, not process.exit(): exiting while fetch sockets close trips a libuv assertion on Windows.
process.exitCode = failed ? 1 : 0;
