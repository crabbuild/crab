import { writeFileSync } from "node:fs";
import path from "node:path";

// Standalone stdio peer. Exercise the packaged SDK and its wire format
// independently of the desktop implementation and the user's login.
export function acpFixture(root: string, sessionId: string, action: string) {
  const file = path.join(root, "fixture-acp.cjs");
  writeFileSync(file, `#!${process.execPath}
const { execFileSync } = require("node:child_process");
const { writeFileSync } = require("node:fs");
const sessionId = ${JSON.stringify(sessionId)};
const send = data => console.log(JSON.stringify({ jsonrpc: "2.0", ...data }));
const update = update => send({ method: "session/update", params: { sessionId, update } });
const text = text => update({ sessionUpdate: "agent_message_chunk", content: { type: "text", text } });
const configOptions = ["model", "thought_level"].map(id => ({
  id, name: id, category: id, currentValue: "default", type: "select",
  options: ["default", "test-model", "low", "medium", "high"].map(value => ({ value, name: value }))
}));
const calls = [];
let resumed = false;
let permission;
function requestPermission() {
  send({ id: "choice", method: "session/request_permission", params: { sessionId,
    toolCall: { toolCallId: "call" },
    options: [{ optionId: "once", name: "Allow once", kind: "allow_once" },
      { optionId: "always", name: "Allow", kind: "allow_always" }] } });
  return new Promise(done => { permission = done; });
}
require("node:readline").createInterface({ input: process.stdin }).on("line", async line => {
  const { id, method, params, result } = JSON.parse(line);
  if (id === "question") return permission(result);
  if (id === "choice") return permission(result.outcome.optionId);
  const reply = result => send({ id, result });
  calls.push({ method, params });
  switch (method) {
    case "initialize": return reply({ protocolVersion: 1, agentCapabilities: { loadSession: true } });
    case "session/new": return reply({ sessionId, configOptions });
    case "session/load":
      if (params.sessionId !== sessionId) process.exit(2);
      resumed = true;
      text("do not duplicate history");
      return reply({ configOptions });
    case "session/set_config_option":
      configOptions.find(option => option.id === params.configId).currentValue = params.value;
      return reply({ configOptions });
    case "session/prompt": {
      if (params.sessionId !== sessionId) process.exit(3);
      const prompt = params.prompt[0].text;
      ${action}
      return reply({ stopReason: "end_turn" });
    }
    case "session/cancel": return process.exit(0);
    default: process.exit(4);
  }
});
`, { mode: 0o755 });
  return file;
}
