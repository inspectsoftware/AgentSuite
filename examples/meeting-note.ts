// Logs a meeting note in the brain: the note becomes a memory (filed under its project), and each
// action item becomes an open task that links back to it.
//
//   AGENTSUITE_TOKEN=as_key_… node meeting-note.ts notes.md [--project webapp]
//   cat notes.md | node meeting-note.ts - --project webapp
//
// The note's first line is its title; lines like "- [ ] Send the invoice" or "TODO: send the
// invoice" are action items. With this computer's daemon.token instead of an API key, the script
// opens a session of its own as agent "meeting-notes".

import { readFileSync } from "node:fs";
import { AgentSuite } from "@agentsuite/sdk";

const args = process.argv.slice(2);
const at = args.indexOf("--project");
const project = at >= 0 ? args.splice(at, 2)[1] : undefined;
const file = args[0];
if (!file) {
  console.error("usage: node meeting-note.ts NOTES.md|- [--project NAME]");
  process.exit(2);
}

const note = readFileSync(file === "-" ? 0 : file, "utf8").trim();
const title = note.split("\n")[0]!.replace(/^#+\s*/, "").trim();
const items = [...note.matchAll(/^\s*(?:[-*]\s*\[ \]|TODO:)\s*(.+)$/gim)].map((m) => m[1]!.trim());

const suite = new AgentSuite({ agent: "meeting-notes", model: "script", project });
// The project, created if new (an existing one is matched by kind and name, and left as it is).
if (project) await suite.api.postEntities({ name: project, kind: "project" });
const memory = await suite.remember(note, { title: `Meeting: ${title}`, kind: "fact", tags: ["meeting"], entity: project });
console.log(`${memory.action} ${memory.id}: Meeting: ${title}`);
for (const item of items) {
  const task = await suite.tasks.create({ title: item, project, body: `Action item from the meeting "${title}" (${memory.id}).` });
  console.log(`task ${task.id}: ${item}`);
}
if (suite.session) await suite.endSession({ summary: `Logged the meeting "${title}" with ${items.length} action item(s)` });
