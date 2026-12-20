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

it("does not treat command output or an unfinished turn as a conversation or report", () => {
  const stream = new AgentOutput("codex");
  const output = JSON.stringify({ type: "thread.started", thread_id: crypto.randomUUID() });
  stream.feed(JSON.stringify({ type: "item.completed", item: { type: "command_execution", aggregated_output: output } }) + "\n");
  stream.feed('{"type":"item.completed","item":{"type":"agent_message","text":"interim"}}\n{"type":"turn.failed"}');
  stream.finish(0);
  expect([stream.result.session, stream.result.report]).toEqual([undefined, undefined]);
});

it("retains Claude's init ID on failure without delivering an error as an answer", () => {
  const stream = new AgentOutput("claude");
  const session = crypto.randomUUID();
  stream.feed(JSON.stringify({ type: "system", subtype: "init", session_id: session }) + "\n");
  stream.feed('{"type":"assistant","message":{"content":[null,{"text":"partial"}]}}\n');
  stream.feed('{"type":"result","is_error":true,"result":"failed"}');
  stream.finish(1);
  expect(stream.result).toEqual({ session, exitCode: 1, output: "Session started\r\npartial\r\nfailed\r\n" });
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
  ["/bin/zsh -lc 'crab terminal receive'", 1, true],
  ["crab terminal send parent reply", 1, true],
  ["crab terminal receive", 0, undefined],
  ["echo crab terminal receive", 1, undefined],
  ["crab terminal status worker", 1, undefined],
])("tracks only failed Codex messaging commands (%s, exit %d)", (command, exit_code, failed) => {
  const stream = new AgentOutput("codex");
  stream.feed(JSON.stringify({ type: "item.completed", item: { type: "command_execution", command, exit_code } }) + "\n");
  stream.feed('{"type":"item.completed","item":{"type":"agent_message","text":"crab terminal receive failed"}}\n{"type":"turn.completed"}');
  stream.finish(0);
  expect(stream.result.messagingFailed).toBe(failed);
});

it("matches Claude Code messaging failures to their Bash tool IDs", () => {
  const stream = new AgentOutput("claude");
  stream.feed('{"type":"assistant","message":{"content":[{"type":"tool_use","id":"m","name":"Bash","input":{"command":"crab terminal send parent reply"}}]}}\n');
  const failed = (id: string) => stream.feed(JSON.stringify({ type: "user", message: {
    content: [{ type: "tool_result", tool_use_id: id, is_error: true }],
  } }) + "\n");
  failed("other");
  expect(stream.result.messagingFailed).toBeUndefined();
  failed("m");
  stream.feed('{"type":"result","result":"fallback"}\n');
  stream.finish(0);
  expect(stream.result).toMatchObject({ messagingFailed: true, exitCode: 0, report: "fallback" });
});
