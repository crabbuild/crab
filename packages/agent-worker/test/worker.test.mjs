import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { createInterface } from "node:readline";
import { test } from "node:test";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";

const worker = fileURLToPath(new URL("../worker.ts", import.meta.url));
function start(t) {
  const child = spawn(process.execPath, [worker], { env: {}, timeout: 20000 });
  t.after(() => child.kill());
  const frames = [];
  createInterface({ input: child.stdout }).on("line", (line) =>
    frames.push(JSON.parse(line)),
  );
  const exit = once(child, "exit");
  return { child, frames, exit };
}
function frame(seq, type, data) {
  return JSON.stringify({ v: 1, attempt: "probe", seq, type, data }) + "\n";
}
const first = frame(0, "start", { model: "fixture" });
const call = { id: "call-1", name: "read", arguments: { path: "hello.txt" } };
const decision = {
  content: [{ type: "toolCall", ...call }],
  input: 10,
  output: 3,
};

test("Pi waits for the saved decision before invoking a tool", async (t) => {
  const { child, frames, exit } = start(t);
  const next = once(child.stdout, "data");
  child.stdin.write(first.slice(0, 6));
  child.stdin.write(first.slice(6));
  await next;
  await delay(100);
  assert.deepEqual(
    frames.map((f) => f.type),
    ["model.request"],
  );
  const second = once(child.stdout, "data");
  child.stdin.write(frame(1, "model.complete", decision));
  await second;
  assert.deepEqual(frames[1].data, call);
  child.stdin.end();
  assert.equal((await exit)[0], 1);
});

for (const [name, input] of [
  ["unsupported version", first.replace('"v":1', '"v":2')],
  ["partial frame", first.slice(0, -1)],
  ["oversized input", "x".repeat(1024 * 1024 + 1)],
  [
    "wrong attempt",
    first + frame(1, "model.complete", decision).replace("probe", "other"),
  ],
  ["out of order", first + frame(2, "model.complete", decision)],
  [
    "preview followed by a tool",
    first +
      frame(1, "model.delta", "text") +
      frame(1, "model.complete", decision),
  ],
  ["abort", first + frame(1, "abort", {})],
]) {
  test("stops on " + name, async (t) => {
    const { child, frames, exit } = start(t);
    child.stdin.end(input);
    assert.equal((await exit)[0], 1);
    assert.ok(frames.every((f) => f.type === "model.request"));
  });
}

test("a slow reader can drain a large finish without losing bytes", async (t) => {
  const { child, frames, exit } = start(t);
  const firstRequest = once(child.stdout, "data");
  child.stdin.write(first);
  await firstRequest;
  child.stdout.pause();
  const content = [{ type: "text", text: "x".repeat(768 * 1024) }];
  child.stdin.end(
    frame(1, "model.complete", { content, input: 10, output: 3 }) +
      frame(2, "finished", null),
  );
  await delay(150);
  assert.equal(child.exitCode, null);
  child.stdout.resume();
  assert.equal((await exit)[0], 0);
  assert.deepEqual(frames[1].data, content);
});

test("a saved turn continues with the same tool schema, observation and assistant decision", async (t) => {
  const { child, frames, exit } = start(t);
  const tool = {
    name: "read_workspace",
    description: "Read a workspace file",
    parameters: {
      type: "object",
      properties: { path: { type: "string" } },
      required: ["path"],
      additionalProperties: false,
    },
  };
  const ask = { system: "Read only.", prompt: "Find it", tools: [tool] };
  const read = { ...call, name: tool.name };
  const answer = (text) => ({
    input: 13,
    output: 7,
    content: [{ type: "text", text }],
  });
  child.stdin.end(
    frame(0, "start", { model: "deepseek-flash", ask }) +
      frame(1, "model.complete", {
        ...decision,
        content: [{ type: "toolCall", ...read }],
      }) +
      frame(2, "tool.result", "saved observation") +
      frame(3, "model.complete", answer("First answer")) +
      frame(4, "finished", "Follow-up") +
      frame(5, "model.complete", answer("Next answer")) +
      frame(6, "finished", null),
  );
  assert.equal((await exit)[0], 0);
  assert.deepEqual(frames[1].data, read);
  const requests = frames.filter((f) => f.type === "model.request");
  assert.equal(requests.length, 3);
  assert.deepEqual(requests[2].data.tools, [
    { type: "function", function: tool },
  ]);
  assert.deepEqual(requests[2].data.messages.slice(3), [
    { role: "tool", tool_call_id: call.id, content: "saved observation" },
    { role: "assistant", content: "First answer" },
    { role: "user", content: "Follow-up" },
  ]);
});

test("a fresh Pi process delivers only the saved clarification answer", async (t) => {
  const tool = {
    name: "ask_user",
    description: "Ask a question",
    parameters: {
      type: "object",
      properties: {
        question: { type: "string" },
        choices: {
          type: "array",
          uniqueItems: true,
          items: { type: "string" },
        },
      },
      required: ["question", "choices"],
      additionalProperties: false,
    },
  };
  const ask = { system: "Read only.", prompt: "Choose a view", tools: [tool] };
  const question = {
    id: "view",
    name: tool.name,
    arguments: { question: "Which view?", choices: ["Summary", "Details"] },
  };
  const prefix =
    frame(0, "start", { model: "deepseek-flash", ask }) +
    frame(1, "model.complete", {
      ...decision,
      content: [{ type: "toolCall", ...question }],
    });
  const waiting = start(t);
  waiting.child.stdin.end(prefix);
  assert.equal((await waiting.exit)[0], 1);
  assert.deepEqual(
    waiting.frames.map((f) => f.type),
    ["model.request", "tool.call"],
  );
  assert.deepEqual(waiting.frames[1].data, question);

  const resumed = start(t);
  const result = JSON.stringify({ answer: "Details" });
  resumed.child.stdin.end(
    prefix +
      frame(2, "tool.result", result) +
      frame(3, "model.complete", {
        ...decision,
        content: [{ type: "text", text: "Showing details." }],
      }) +
      frame(4, "finished", null),
  );
  assert.equal((await resumed.exit)[0], 0);
  assert.deepEqual(resumed.frames.slice(0, 2), waiting.frames);
  assert.deepEqual(resumed.frames[2].data.messages.at(-1), {
    role: "tool",
    tool_call_id: question.id,
    content: result,
  });
});
