// A throwaway agentsuited for the tests: temp home, free loopback port, hash embeddings, no
// window; an API key made through the owner's /api/credentials. stop() kills it and deletes the home.

import { spawn } from "node:child_process";
import { existsSync, mkdtempSync, openSync, closeSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { once } from "node:events";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

export interface TempDaemon {
  url: string;
  home: string;
  /** daemon.token: the owner. */
  owner: string;
  /** An API key with brain:read, brain:write and files:demo. */
  key: string;
  stop(): Promise<void>;
}

/** `AGENTSUITE_DAEMON_BIN`, else the workspace's debug (then release) build. */
export function daemonBin(): string {
  if (process.env.AGENTSUITE_DAEMON_BIN) return process.env.AGENTSUITE_DAEMON_BIN;
  const exe = process.platform === "win32" ? "agentsuited.exe" : "agentsuited";
  const root = resolve(import.meta.dirname, "../../..");
  const found = ["debug", "release"].map((p) => join(root, "target", p, exe)).find(existsSync);
  if (!found) throw new Error("no agentsuited binary\nfix: cargo build -p agentsuite-daemon (or set AGENTSUITE_DAEMON_BIN)");
  return found;
}

export async function startDaemon(): Promise<TempDaemon> {
  const home = mkdtempSync(join(tmpdir(), "agentsuite-sdk-"));
  writeFileSync(join(home, "config.toml"), '[server]\nbind = "127.0.0.1:0"\n[embedding]\nmodel = "hash"\n');
  const log = openSync(join(home, "daemon.log"), "w");
  const env: NodeJS.ProcessEnv = { ...process.env, AGENTSUITE_HOME: home };
  delete env.AGENTSUITE_LOG;
  delete env.RUST_LOG;
  const child = spawn(daemonBin(), [], { env, stdio: ["ignore", log, log], windowsHide: true });
  closeSync(log);
  const exited = once(child, "exit");
  const until = Date.now() + 30_000;
  let addr = "";
  while (!addr) {
    if (child.exitCode !== null) throw new Error(`agentsuited exited:\n${readFileSync(join(home, "daemon.log"), "utf8")}`);
    if (Date.now() > until) throw new Error("no daemon.addr after 30 s");
    try {
      addr = readFileSync(join(home, "daemon.addr"), "utf8").trim();
    } catch {}
    if (!addr) await new Promise((r) => setTimeout(r, 20));
  }
  const url = `http://${addr}`;
  const owner = readFileSync(join(home, "daemon.token"), "utf8").trim();
  const r = await fetch(`${url}/api/credentials`, {
    method: "POST",
    headers: { Authorization: `Bearer ${owner}`, "Content-Type": "application/json" },
    body: JSON.stringify({ kind: "api_key", name: "sdk-test", scopes: ["brain:read", "brain:write", "files:demo"] }),
  });
  const key = ((await r.json()) as { secret: string }).secret;
  return {
    url,
    home,
    owner,
    key,
    async stop() {
      child.kill();
      await exited;
      rmSync(home, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 });
    },
  };
}
