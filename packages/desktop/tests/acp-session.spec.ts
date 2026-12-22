import { acpFixture } from "./e2e/acp-fixture";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { expect, it, vi } from "vitest";
import { AcpSessions } from "../services/acp-session";
import { applyUpdate, type AcpMessage } from "../services/acp-chat";
import { AgentOutput } from "../services/terminal-agent-output";

it("merges partial ACP tool updates by ID across interleaved messages", () => {
  const rows: AcpMessage[] = [];
  applyUpdate({ messages: rows }, { sessionUpdate: "tool_call", toolCallId: "one", title: "Inspect", status: "pending", rawInput: "secret" });
  applyUpdate({ messages: rows }, { sessionUpdate: "tool_call", toolCallId: "two", title: "Other" });
  applyUpdate({ messages: rows }, { sessionUpdate: "agent_thought_chunk", content: { type: "text", text: "secret" } });
  for (const text of ["See ", "below."]) applyUpdate({ messages: rows }, { sessionUpdate: "agent_message_chunk", content: { type: "text", text } });
  applyUpdate({ messages: rows }, { sessionUpdate: "tool_call_update", toolCallId: "one", status: "completed", rawOutput: "secret",
    content: [{ type: "diff", path: "notes", newText: "updated" }] });
  expect(rows).toMatchObject([
    { title: "Inspect", status: "completed", content: [{ type: "diff", path: "notes", newText: "updated" }] },
    { title: "Other" }, { content: { text: "See below." } },
  ]);
  expect(JSON.stringify(rows)).not.toContain("secret");
});

it("preserves omitted tool fields and clears explicitly replaced collections", () => {
  const messages: AcpMessage[] = [];
  const tool = { toolCallId: "late", sessionUpdate: "tool_call_update" } as const;
  applyUpdate({ messages }, { ...tool, name: "inspect", kind: "read", locations: [{ path: "notes", line: 1 }],
    content: [{ type: "terminal", terminalId: "term" }] });
  applyUpdate({ messages }, { ...tool, name: null, title: null, status: "completed" });
  expect(messages).toMatchObject([{ name: "inspect", title: "inspect", kind: "read", status: "completed",
    locations: [{ path: "notes", line: 1 }], content: [{ type: "terminal", terminalId: "term" }] }]);
  applyUpdate({ messages }, { ...tool, locations: [], content: [] });
  expect(messages).toMatchObject([{ name: "inspect", locations: [], content: [] }]);
});

it("keeps diagnostics around oversized results without showing a partial diff", () => {
  const messages: AcpMessage[] = [];
  const output = (text: string) => ({ type: "content", content: { type: "text", text } } as const);
  applyUpdate({ messages }, { toolCallId: "test", sessionUpdate: "tool_call", title: "Test", status: "failed",
    content: [output("start" + "a".repeat(50000) + "end"), { type: "diff", path: "big", newText: "b".repeat(40000) },
      ...Array.from({ length: 9 }, () => output("log")), output("missing fixture")] });
  const row = messages[0];
  if (row.sessionUpdate !== "tool_call") throw new Error("Missing tool");
  expect(Buffer.byteLength(JSON.stringify(row.content))).toBeLessThanOrEqual(16384);
  expect(row.content?.[0]).toMatchObject({ content: { text: expect.stringMatching(/^start.*shortened.*end$/s) } });
  expect(row.content?.[1]).toMatchObject({ content: { text: expect.stringContaining("diff omitted") } });
  expect(row.content?.at(-1)).toEqual(output("missing fixture"));
});

it("retains mixed ACP output in order without leaking raw media or metadata", () => {
  const messages: AcpMessage[] = [];
  applyUpdate({ messages }, { sessionUpdate: "tool_call", toolCallId: "result", title: "Analyze", rawOutput: "secret",
    content: [
      { type: "content", content: { type: "image", mimeType: "image/png", data: "AQ==", _meta: { key: "secret" } } },
      { type: "content", content: { type: "audio", mimeType: "audio/wav", data: "Ag==" } },
      { type: "content", content: { type: "image", mimeType: "image/svg+xml", data: "secret" } },
      { type: "content", content: { type: "resource", resource: { uri: "file:///sample", blob: "secret" } } },
      { type: "terminal", terminalId: "build", _meta: { key: "secret" } },
    ] });
  expect(messages).toMatchObject([{ content: [
    { content: { type: "image", data: "AQ==" } }, { content: { type: "audio", data: "Ag==" } },
    { content: { type: "text", text: "[image preview unavailable]" } },
    { content: { type: "resource_link", uri: "file:///sample" } }, { terminalId: "build" },
  ] }]);
  expect(JSON.stringify(messages)).not.toContain("secret");
});

it("bounds the live transcript independently of the terminal output", () => {
  const rows: AcpMessage[] = [];
  for (let i = 0; i < 100; i++) applyUpdate({ messages: rows }, { sessionUpdate: "tool_call", title: "Read", toolCallId: String(i) });
  expect(rows).toHaveLength(64);
  applyUpdate({ messages: rows }, { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "a".repeat(40000) } });
  applyUpdate({ messages: rows }, { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "ready" } });
  expect(rows.at(-1)).toMatchObject({ content: { text: "a".repeat(32763) + "ready" } });
});

it("routes only matching permission choices to the stdio agent and ignores foreign sessions", async () => {
  const cwd = mkdtempSync(path.join(tmpdir(), "crab-acp-"));
  const script = path.join(cwd, "agent.cjs");
  writeFileSync(script, `
    const sessionId = "opaque/session";
    const send = data => console.log(JSON.stringify({ jsonrpc: "2.0", ...data }));
    const text = (sessionId, text) => send({ method: "session/update", params: {
      sessionId, update: { sessionUpdate: "agent_message_chunk", content: { type: "text", text } }
    } });
    let prompt;
    require("node:readline").createInterface({ input: process.stdin }).on("line", line => {
      const { id, method, result } = JSON.parse(line);
      if (method === "initialize") send({ id, result: { protocolVersion: 1, agentCapabilities: { loadSession: true } } });
      else if (method === "session/new") {
        send({ method: "session/update", params: { sessionId, update: { sessionUpdate: "current_mode_update", currentModeId: "read" } } });
        text(sessionId, "replayed");
        send({ id, result: { sessionId } });
      }
      else if (method === "session/prompt") {
        prompt = id;
        text("foreign", "untrusted");
        for (const name of ["note", "file"]) send({ id: name, method: "session/request_permission", params: { sessionId,
          toolCall: { toolCallId: name, title: "Read " + name }, options: [{ optionId: "deny", name: "Reject", kind: "reject_once", _meta: { "agy.security.warning": { message: "Risky" }, private: true } }] } });
      } else if (id === "note") {
        text(sessionId, result.outcome.optionId);
      } else if (id === "file") {
        if (result.outcome.outcome !== "cancelled") process.exit(2);
        send({ id: prompt, result: { stopReason: "end_turn", usage: { inputTokens: 3, outputTokens: 2, totalTokens: 5 } } });
      }
    });
  `);
  const output = new AgentOutput("codex");
  const proc = new AcpSessions().spawn(process.execPath, [script], cwd, {}, { prompt: "task" }, output);
  proc.onData(() => {});
  const exit = new Promise<number>(done => proc.onExit(done));
  try {
    await vi.waitFor(() => expect(output.result.acp?.permission?.title).toBe("Read note"), { timeout: 5000 });
    expect(output.result.acp?.permission?.warning).toBe("Risky");
    expect(JSON.stringify(output.result.acp)).not.toContain("private");
    const id = output.result.acp!.permission!.id;
    proc.write("foreign:deny");
    proc.write(id + ":unknown");
    expect(output.result.acp?.permission?.id).toBe(id);
    proc.write(id + ":deny");
    await vi.waitFor(() => expect(output.result.acp?.permission?.title).toBe("Read file"));
    proc.write(id + ":deny");
    proc.write(output.result.acp!.permission!.id + ":");
    output.finish(await exit);
    expect(output.result).toMatchObject({ exitCode: 0, finalAnswer: "deny", acp: { session: "opaque/session", mode: "read", usage: { totalTokens: 5 } } });
    expect(output.result.session).toBeUndefined();
    expect(output.result.output).not.toMatch(/untrusted|replayed/);
  } finally {
    proc.kill();
    rmSync(cwd, { recursive: true, force: true });
  }
});

it("tracks named plans, child sessions, compactions and streamed session messages by ID", () => {
  const chat = { messages: [] as AcpMessage[] };
  const text = (text: string) => ({ type: "text" as const, text });
  applyUpdate(chat, { sessionUpdate: "plan_update", plan: { type: "markdown", planId: "p", content: "Read" } });
  applyUpdate(chat, { sessionUpdate: "plan_update", plan: { type: "file", planId: "b", uri: "file:///plan" } });
  applyUpdate(chat, { sessionUpdate: "plan_removed", planId: "p" });
  applyUpdate(chat, { sessionUpdate: "subagent_update", sessionId: "s", title: "Research", state: { state: "running" } });
  applyUpdate(chat, { sessionUpdate: "compaction_summary_chunk", compactionId: "a", content: text("Done") });
  applyUpdate(chat, { sessionUpdate: "session_message", messageId: "m", senderSessionId: "s", content: [text("Re")] });
  applyUpdate(chat, { sessionUpdate: "session_message_chunk", messageId: "m", content: text("ady") });
  applyUpdate(chat, { sessionUpdate: "subagent_update", sessionId: "s", state: { state: "idle" } });
  applyUpdate(chat, { sessionUpdate: "compaction_update", compactionId: "a", status: "completed" });
  expect(chat.messages).toMatchObject([
    { plan: { planId: "b" } }, { title: "Research", state: { state: "idle" } },
    { status: "completed", summary: [text("Done")] }, { senderSessionId: "s", content: [text("Ready")] },
  ]);
  applyUpdate(chat, { sessionUpdate: "compaction_update", compactionId: "a", status: "completed", summary: null });
  applyUpdate(chat, { sessionUpdate: "session_message", messageId: "m", content: null });
  expect(JSON.stringify(chat)).not.toMatch(/Done|Ready/);
});

it("isolates message IDs and strips hidden metadata, binary blobs and remote previews", () => {
  const chat = { messages: [] as AcpMessage[] };
  for (const messageId of ["a", "b"]) applyUpdate(chat, { sessionUpdate: "agent_message_chunk", messageId,
    content: { type: "text", text: messageId, _meta: { key: "private" } } });
  applyUpdate(chat, { sessionUpdate: "user_message_chunk", content: { type: "text", text: "private" } });
  applyUpdate(chat, { sessionUpdate: "agent_message_chunk", content: { type: "image", data: "AAAA", mimeType: "image/png", uri: "https://private" } });
  applyUpdate(chat, { sessionUpdate: "agent_message_chunk", content: { type: "image", data: "private", mimeType: "image/svg+xml" } });
  applyUpdate(chat, { sessionUpdate: "agent_message_chunk", content: { type: "audio", data: "AAAA", mimeType: "audio/wav" } });
  applyUpdate(chat, { sessionUpdate: "agent_message_chunk", content: { type: "resource", resource: { uri: "file:///a", blob: "private" } } });
  expect(chat.messages).toMatchObject([{ messageId: "a" }, { messageId: "b" }, { content: { type: "image" } },
    { content: { text: "[image preview unavailable]" } }, { content: { type: "audio" } }, { content: { type: "resource_link" } }]);
  expect(JSON.stringify(chat)).not.toContain("private");
});

it("retains displayable session state without the provider's raw configuration", () => {
  const chat = { messages: [] };
  applyUpdate(chat, { sessionUpdate: "session_info_update", title: "Explore" });
  applyUpdate(chat, { sessionUpdate: "available_commands_update", availableCommands: [{ name: "test", description: "Run tests" }] });
  applyUpdate(chat, { sessionUpdate: "config_option_update", configOptions: [
    { id: "fast", type: "boolean", currentValue: true, name: "Fast", _meta: { key: "private" } },
  ] });
  applyUpdate(chat, { sessionUpdate: "current_mode_update", currentModeId: "read" });
  applyUpdate(chat, { sessionUpdate: "usage_update", used: 100, size: 500, cost: { amount: 0.05, currency: "USD" } });
  expect(chat).toMatchObject({ title: "Explore", mode: "read", context: { used: 100, size: 500, cost: "0.05 USD" },
    settings: [{ name: "Fast", value: "true" }], commands: [{ name: "test" }] });
  expect(JSON.stringify(chat)).not.toContain("private");
});

it("replaces grouped model and thought level choices using ACP categories", () => {
  const chat = { messages: [] };
  applyUpdate(chat, { sessionUpdate: "config_option_update", configOptions: [
    { id: "engine", category: "model", name: "Model", type: "select", currentValue: "one",
      options: [{ group: "group", name: "Models", options: [{ value: "one", name: "One" }, { value: "--invalid", name: "Invalid" }] }] },
    { id: "depth", category: "thought_level", name: "Effort", type: "select", currentValue: "deep",
      options: [{ value: "deep", name: "Deep" }] },
  ] });
  expect(chat).toMatchObject({ models: [{ id: "one", label: "One" }], levels: ["deep"] });
  applyUpdate(chat, { sessionUpdate: "config_option_update", configOptions: [] });
  expect(chat).toMatchObject({ models: undefined, levels: undefined });
});

it("normalizes execution fields and tracks background shells separately from launch calls", () => {
  const chat = { messages: [] as AcpMessage[] };
  applyUpdate(chat, { sessionUpdate: "tool_call", toolCallId: "cmd", title: "Build", kind: "execute", status: "completed",
    rawInput: { CommandLine: "make", WorkingDirectory: "src", credential: "private" },
    rawOutput: { metadata: { shellID: "s", status: "running", output: "started", private: true } } });
  expect(chat).toMatchObject({ tasks: [{ status: "running" }], messages: [{ status: "completed",
    execution: { command: "make", cwd: "src", output: "started" } }] });
  applyUpdate(chat, { sessionUpdate: "tool_call_update", toolCallId: "cmd",
    rawOutput: { metadata: { shellID: "s", exit: 1 } }, _meta: { terminal_output: { data: " failed" }, token: "private" } });
  expect(chat).toMatchObject({ tasks: [{ status: "failed" }], messages: [{ execution: { output: "started failed", exit: 1 } }] });
  expect(JSON.stringify(chat)).not.toContain("private");
});

it("handles typed elicitation, ordered prompts, steering, interrupt and cancellation over stdio", async () => {
  const cwd = mkdtempSync(path.join(tmpdir(), "crab-turns-"));
  const file = path.join(cwd, "agent.cjs");
  writeFileSync(file, `
    const send = data => console.log(JSON.stringify({ jsonrpc: "2.0", ...data }));
    const sessionId = "conversation";
    const text = text => send({ method: "session/update", params: { sessionId, update: {
      sessionUpdate: "agent_message_chunk", content: { type: "text", text } } } });
    let active;
    require("node:readline").createInterface({ input: process.stdin }).on("line", line => {
      const { id, method, params, result } = JSON.parse(line);
      if (method === "initialize") send({ id, result: { protocolVersion: 1, agentCapabilities: { loadSession: true }, _meta: { steering: { supported: true } } } });
      if (method === "session/new") send({ id, result: { sessionId } });
      if (method === "session/load") send({ id, result: {} });
      if (method === "session/prompt") {
        active = id;
        const task = params.prompt[0].text;
        text(task);
        if (task === "first") send({ id: "form", method: "elicitation/create", params: {
          requestId: id, mode: "form", message: "Choose", requestedSchema: { type: "object", required: ["n", "colors"],
            properties: { n: { type: "integer", minimum: 1 }, colors: { type: "array", items: { type: "string", enum: ["red","blue"] }, minItems: 1 } } } } });
        if (task === "finish" || task === "after") send({ id, result: { stopReason: "end_turn", usage: { inputTokens: 3, outputTokens: 2, totalTokens: 5 } } });
      }
      if (id === "form") {
        if (result.content.n !== 2 || result.content.colors[0] !== "red") process.exit(2);
        send({ id: active, result: { stopReason: "end_turn", usage: { inputTokens: 1, outputTokens: 1, totalTokens: 2 } } });
      }
      if (method === "_session/steering") send({ id, result: { outcome: "injected" } });
      if (method === "session/cancel") send({ id: active, result: { stopReason: "cancelled" } });
    });
  `);
  const sessions = new AcpSessions(1000);
  function run(prompt: string, session?: string, account = "one") {
    const out = new AgentOutput("pi");
    const handle = sessions.spawn(process.execPath, [file], cwd, { account }, { prompt, session, conversationId: "chat" }, out);
    const finished = new Promise<number>(done => handle.onExit(done));
    return { handle, out, chat: out.result.acp!, finished };
  }
  try {
    const first = run("first");
    await vi.waitFor(() => expect(first.chat.form?.fields).toHaveLength(2), { timeout: 5000 });
    const id = first.chat.form!.id;
    first.handle.write(id + ':' + JSON.stringify({ n: 0, colors: ["red"] }));
    expect(first.chat.form?.id).toBe(id);
    await first.out.steer("finish", { display: "next", mode: "queue" });
    first.handle.write(id + ':' + JSON.stringify({ n: 2, colors: ["red"] }));
    expect(await first.finished).toBe(0);
    expect(first.chat.usage?.totalTokens).toBe(7);
    expect(first.chat.messages).toMatchObject([{ content: { text: "first" } }, { content: { text: "finish" } }]);
    const second = run("hang", first.chat.session);
    first.handle.kill();
    await vi.waitFor(() => expect(second.chat.messages.length).toBe(1));
    expect(second.handle.pid).toBe(first.handle.pid);
    await second.out.steer("hint", { display: "hint", mode: "steer" });
    await second.out.steer("after", { display: "after", mode: "interrupt" });
    expect(await second.finished).toBe(0);
    expect(second.chat.inputs?.map(i => i.state)).toEqual(["sent", "sent"]);
    const third = run("hang", first.chat.session, "two");
    expect(third.handle.pid).not.toBe(first.handle.pid);
    await vi.waitFor(() => expect(third.chat.messages.length).toBe(1));
    await third.out.steer("finish", { display: "unsent", mode: "queue" });
    third.handle.kill();
    expect(await third.finished).toBe(130);
    expect(third.chat.inputs?.[0].state).toBe("failed");
  } finally {
    sessions.close();
    rmSync(cwd, { recursive: true, force: true });
  }
});

it("evicts idle adapters and recovers on the next prompt without replaying an interrupted task", async () => {
  const cwd = mkdtempSync(path.join(tmpdir(), "crab-recovery-"));
  const sessions = new AcpSessions(100);
  const file = acpFixture(cwd, "id", `
    require("node:fs").appendFileSync("prompts", prompt + " ");
    if (prompt === "disconnect") process.exit(1);
    text(resumed ? "loaded" : "new");
  `);
  const turn = async (prompt: string, session?: string) => {
    const output = new AgentOutput("codex");
    const child = sessions.spawn(process.execPath, [file], cwd, {}, { prompt, session, conversationId: "chat" }, output);
    const code = await new Promise<number>(done => child.onExit(done));
    output.finish(code);
    return { pid: child.pid, ...output.result };
  };
  try {
    const first = await turn("open");
    expect(first.finalAnswer).toBe("new");
    await vi.waitFor(() => expect(() => process.kill(first.pid, 0)).toThrow(), { timeout: 4000 });
    const interrupted = await turn("disconnect", first.acp?.session);
    expect(interrupted.exitCode).toBe(1);
    expect(interrupted.acp?.error).toMatch(/disconnect|closed/i);
    const recovered = await turn("verify", interrupted.acp?.session);
    expect(recovered.finalAnswer).toBe("loaded");
    expect(readFileSync(path.join(cwd, "prompts"), "utf8")).toBe("open disconnect verify ");
  } finally {
    sessions.close();
    rmSync(cwd, { recursive: true, force: true });
  }
});
