// A webhook listener that reacts to new tasks. It registers its own webhook (task.created) with
// the API key, checks every delivery's signature, prints each new task, and raises a task whose
// title starts with "urgent:" to priority 1. Ctrl+C deletes the webhook again.
//
//   AGENTSUITE_TOKEN=as_key_… node webhook-listener.ts [--port 8787]
//
// The key needs brain:read (to receive events) and brain:write (to change priorities). Without
// --port it listens on 8787; 0 picks a free port.

import { createServer } from "node:http";
import type { AddressInfo } from "node:net";
import { AgentSuite, verifySignature, type SuiteEvent } from "@agentsuite/sdk";

const at = process.argv.indexOf("--port");
const port = at >= 0 ? Number(process.argv[at + 1]) : 8787;
const suite = new AgentSuite();
let secret = "";

const server = createServer((req, res) => {
  let body = "";
  req.setEncoding("utf8");
  req.on("data", (c) => (body += c));
  req.on("end", async () => {
    // Check the signature over the raw body before trusting anything in it.
    if (!(await verifySignature(secret, body, req.headers["x-agentsuite-signature"]))) {
      res.writeHead(401).end("bad signature");
      return;
    }
    res.writeHead(204).end(); // answer at once: anything else counts as a failure and is retried
    const ev = JSON.parse(body) as SuiteEvent;
    if (ev.type !== "task.created" || !ev.item) return;
    const task = await suite.tasks.get(ev.item);
    console.log(`new task ${ev.item} (p${task.priority}) by ${ev.agent}: ${task.title}`);
    if (String(task.title).toLowerCase().startsWith("urgent:") && task.priority !== 1) {
      await suite.tasks.update(ev.item, { priority: 1 });
      console.log(`  raised ${ev.item} to priority 1`);
    }
  });
});

server.listen(port, "127.0.0.1", async () => {
  const url = `http://127.0.0.1:${(server.address() as AddressInfo).port}/agentsuite`;
  const hook = await suite.webhooks.create({ url, events: ["task.created"] });
  secret = hook.secret!;
  console.log(`listening on ${url} as webhook ${hook.id}`);
  const stop = async () => {
    await suite.webhooks.delete(hook.id!).catch(() => {});
    server.close();
    process.exit(0);
  };
  process.on("SIGINT", stop);
  process.on("SIGTERM", stop);
});
