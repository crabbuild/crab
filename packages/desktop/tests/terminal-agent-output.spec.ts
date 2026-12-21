import { expect, it } from "vitest";
import { AgentOutput } from "../services/terminal-agent-output";

it("reads a split Codex stream and reports only a completed turn's last answer", () => {
  const stream = new AgentOutput("codex");
  const session = crypto.randomUUID();
  const start = JSON.stringify({ type: "thread.started", thread_id: session });
  stream.feed("\x1b[32m" + start.slice(0, 10));
  stream.feed(start.slice(10) + "\x1b[0m\r\n");
  for (const text of ["thinking", "final"]) {
    stream.feed(JSON.stringify({ type: "item.completed", item: { type: "agent_message", text } }) + "\r\n");
  }
  stream.feed('{"type":"turn.completed"}');
  stream.finish(0);
  expect(stream.result).toMatchObject({ session, report: "final", exitCode: 0 });
});

it("keeps tool diagnostics available to read without flooding the task terminal", () => {
  const stream = new AgentOutput("codex");
  const event = (type: string, item: object) => stream.feed(JSON.stringify({ type, item: { type: "command_execution", ...item } }) + "\n");
  const start = event("item.started", { command: "cat manifest" });
  const output = event("item.completed", { aggregated_output: "first\nnext\nanother\nlast\u001b]0;injected\u0007" });
  expect(stream.result.messages).toEqual([{ at: expect.any(Number), kind: "tool", text: "cat manifest" }]);
  expect(start).toContain("cat manifest");
  expect(output).toContain("last");
  expect(output).not.toMatch(/first|injected/);
  expect(stream.result.output).toContain("first\r\nnext\r\nanother\r\nlast");
});

it("does not treat command output or an unfinished turn as a conversation or report", () => {
  const stream = new AgentOutput("codex");
  const output = JSON.stringify({ type: "thread.started", thread_id: crypto.randomUUID() });
  stream.feed(JSON.stringify({ type: "item.completed", item: { type: "command_execution", aggregated_output: output } }) + "\n");
  stream.feed('{"type":"item.completed","item":{"type":"agent_message","text":"interim"}}\n{"type":"turn.failed"}');
  stream.finish(0);
  expect([stream.result.session, stream.result.report]).toEqual([undefined, undefined]);
});

it("displays Claude's answer once while retaining its final report", () => {
  const stream = new AgentOutput("claude");
  const preview = stream.feed('{"type":"assistant","message":{"content":[{"type":"text","text":"ready"}]}}\n');
  const result = stream.feed('{"type":"result","result":"ready"}\n');
  stream.finish(0);
  expect(stream.result.messages).toEqual([{ at: expect.any(Number), kind: "assistant", text: "ready" }]);
  expect([preview + result, stream.result.report]).toEqual(["ready\r\n", "ready"]);
});

it("retains Claude's init ID on failure without delivering an error as an answer", () => {
  const stream = new AgentOutput("claude");
  const session = crypto.randomUUID();
  stream.feed(JSON.stringify({ type: "system", subtype: "init", session_id: session }) + "\n");
  stream.feed('{"type":"assistant","message":{"content":[null,{"text":"partial"}]}}\n');
  stream.feed('{"type":"result","is_error":true,"result":"failed"}');
  stream.finish(1);
  expect(stream.result).toEqual({ session, exitCode: 1, messages: [
    { at: expect.any(Number), kind: "assistant", text: "partial" }, { at: expect.any(Number), kind: "error", text: "failed" },
  ], output: "Session started\r\npartial\r\nfailed\r\n" });
});

it("bounds output and discards overlong envelopes without parsing their suffix", () => {
  const stream = new AgentOutput("claude");
  stream.feed("x".repeat(1024 * 1024 + 1));
  stream.feed('{"type":"result","result":"not a report"}\n');
  stream.feed("a".repeat(80000) + "\n");
  stream.finish(0);
  expect([stream.result.output.length, stream.result.report]).toEqual([65536, undefined]);
});

it.each([
  ["/bin/zsh -lc 'crab agent receive'", 1, true],
  ["crab agent send parent reply", 1, true],
  ["crab agent receive", 0, undefined],
  ["echo crab agent receive", 1, undefined],
  ["crab agent status worker", 1, undefined],
])("tracks only failed Codex messaging commands (%s, exit %d)", (command, exit_code, failed) => {
  const stream = new AgentOutput("codex");
  stream.feed(JSON.stringify({ type: "item.completed", item: { type: "command_execution", command, exit_code } }) + "\n");
  stream.feed('{"type":"item.completed","item":{"type":"agent_message","text":"crab agent receive failed"}}\n{"type":"turn.completed"}');
  stream.finish(0);
  expect(stream.result.messagingFailed).toBe(failed);
});

it("matches Claude Code messaging failures to their Bash tool IDs", () => {
  const stream = new AgentOutput("claude");
  stream.feed('{"type":"assistant","message":{"content":[{"type":"tool_use","id":"m","name":"Bash","input":{"command":"crab agent send parent reply"}}]}}\n');
  const failed = (id: string) => stream.feed(JSON.stringify({ type: "user", message: {
    content: [{ type: "tool_result", tool_use_id: id, is_error: true }],
  } }) + "\n");
  failed("other");
  expect(stream.result.messagingFailed).toBeUndefined();
  failed("m");
  stream.feed('{"type":"result","result":"fallback"}\n');
  stream.finish(0);
  expect(stream.result).toMatchObject({ messagingFailed: true, messageFailure: "send", exitCode: 0, report: "fallback" });
});

it("accepts only the final OpenCode step and never an intermediate tool explanation", () => {
  const stream = new AgentOutput("opencode");
  const session = "ses_0123456789abcdef";
  const step = JSON.stringify({ type: "step_start", sessionID: session }) + "\n";
  stream.feed(step + '{"type":"text","part":{"text":"partial"}}\n{"type":"step_finish","part":{"reason":"tool-calls"}}\n');
  stream.feed(step + '{"type":"text","part":{"text":"final"}}\n{"type":"step_finish","part":{"reason":"stop"}}');
  stream.finish(0);
  expect(stream.result).toMatchObject({ session, report: "final" });
});

it("keeps Pi reasoning and tool results out of reports", () => {
  const stream = new AgentOutput("pi");
  stream.feed(JSON.stringify({ type: "agent_end", messages: [{ role: "toolResult", content: [{ type: "text", text: "tool" }] },
    { role: "assistant", stopReason: "stop", content: [{ type: "thinking", thinking: "private" }, { type: "text", text: "done" }] }] }));
  stream.finish(0);
  expect(stream.result).toEqual({ messages: [{ at: expect.any(Number), kind: "assistant", text: "done" }], output: "done\r\n", exitCode: 0, report: "done", finalAnswer: "done" });
});

it.each([
  ["opencode", { type: "step_finish", part: { reason: "length" } }],
  ["pi", { type: "agent_end", messages: [{ role: "assistant", stopReason: "error", content: [{ type: "text", text: "partial" }] }] }],
  ["antigravity", { event: "result", result: { response: "partial", status: "ERROR", conversation_id: "../file" } }],
] as const)("does not publish unfinished %s output as a successful report", (agent, event) => {
  const stream = new AgentOutput(agent);
  stream.feed('{"type":"text","part":{"text":"partial"}}\n' + JSON.stringify(event));
  stream.finish(0);
  expect([stream.result.session, stream.result.report]).toEqual([undefined, undefined]);
});

it("discards the entire oversized event and parses the next fragmented event once", () => {
  const stream = new AgentOutput("codex");
  const answer = JSON.stringify({ type: "item.completed", item: { type: "agent_message", text: "ready" } });
  for (let i = 0; i < 1025; i++) stream.feed("x".repeat(1024));
  stream.feed("discard");
  stream.feed(" this too\n" + answer.slice(0, 10));
  stream.feed(answer.slice(10) + '\r\n{"type":"turn.completed"}\n');
  stream.finish(0);
  expect(stream.result).toMatchObject({ output: "ready\r\n", finalAnswer: "ready" });
});

it("keeps Claude tool arguments, tool output and thinking out of chat", () => {
  const stream = new AgentOutput("claude");
  stream.feed(JSON.stringify({ type: "assistant", message: { content: [
    { type: "thinking", thinking: "private" },
    { type: "text", text: "Looking up the files" },
    { type: "tool_use", id: "read", name: "Read", input: { path: "private.txt" } },
  ] } }) + "\n");
  stream.feed('{"type":"user","message":{"content":[{"type":"tool_result","content":"file contents"}]}}\n');
  stream.feed('{"type":"result","result":"Done"}\n');
  expect(stream.result.messages?.map(({ kind, text }) => [kind, text])).toEqual([
    ["assistant", "Looking up the files"], ["tool", "Read"], ["assistant", "Done"],
  ]);
});

it("bounds chat independently of the terminal buffer and keeps the latest reply", () => {
  const stream = new AgentOutput("codex");
  const feed = (text: string) => stream.feed(JSON.stringify({ type: "item.completed", item: { type: "agent_message", text } }) + "\n");
  for (let i = 0; i < 100; i++) feed("update " + i);
  expect(stream.result.messages).toHaveLength(64);
  feed("x".repeat(40000));
  expect(stream.result.messages?.map(m => m.text.length)).toEqual([32768]);
  feed("ready");
  expect(stream.result.messages?.map(m => m.text)).toEqual(["ready"]);
});
