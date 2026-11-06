// Checks what an installer installed: the daemon starts in a temp home and answers /health, the
// CLI remembers and finds a memory through it, the shim reports its version, the daemon stops.
// Never touches the real brain (a temp home, its own port, the offline "hash" embedder).
//
//   node scripts/smoke-installed.mjs <atomad> <atoma-mcp> <atoma>
//   e.g. node scripts/smoke-installed.mjs /usr/bin/atomad /usr/bin/atoma-mcp /usr/lib/Atoma/cli/atoma
import { spawn, spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const [atomad, shim, cli] = process.argv.slice(2);
if (!cli) {
  console.error("usage: node scripts/smoke-installed.mjs <atomad> <atoma-mcp> <atoma>");
  process.exit(2);
}
const home = mkdtempSync(join(tmpdir(), "atoma-smoke-"));
const port = 7979;
const log = join(home, "daemon.log");

function fail(what) {
  console.error(`smoke: ${what}`);
  if (existsSync(log)) console.error(readFileSync(log, "utf8").split("\n").slice(-40).join("\n"));
  cleanup();
  process.exit(1);
}
function cleanup() {
  spawnSync(atomad, ["--home", home, "stop"], { stdio: "ignore" });
  rmSync(home, { recursive: true, force: true, maxRetries: 5 });
}
/** Runs a binary to completion; its stdout, or fail() naming it. */
function run(bin, args) {
  const r = spawnSync(bin, args, { encoding: "utf8" });
  if (r.error || r.status !== 0) fail(`${bin} ${args.join(" ")} failed (${r.error ?? `exit ${r.status}`}): ${r.stderr ?? ""}`);
  return r.stdout;
}

for (const b of [atomad, shim, cli]) if (!existsSync(b)) fail(`${b} was not installed`);
writeFileSync(join(home, "config.toml"), `[server]\nbind = "127.0.0.1:${port}"\n[embedding]\nmodel = "hash"\n`);
console.log(run(atomad, ["--version"]).trim());
console.log(run(shim, ["--version"]).trim());
run(cli, ["--help"]);

const out = openSync(log, "w");
const daemon = spawn(atomad, ["--home", home], { stdio: ["ignore", out, out] });
daemon.on("exit", (code) => code && fail(`atomad exited with ${code}`));
let health = null;
for (let i = 0; i < 100 && !health; i++) {
  health = await fetch(`http://127.0.0.1:${port}/health`).then((r) => r.json()).catch(() => null);
  if (!health) await new Promise((r) => setTimeout(r, 200));
}
if (health?.service !== "atomad") fail(`the installed atomad did not answer /health (${JSON.stringify(health)})`);

run(cli, ["--home", home, "remember", "The installer smoke test ran", "--tags", "smoke"]);
if (!run(cli, ["--home", home, "search", "installer smoke"]).includes("installer smoke test")) fail("atoma search did not find the memory");
daemon.removeAllListeners("exit");
run(atomad, ["--home", home, "stop"]);
cleanup();
console.log(`smoke: ok (atomad ${health.version}, embedder ${health.embedder})`);
