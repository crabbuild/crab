import { once } from "node:events";
import { Agent, type StreamFn } from "@earendil-works/pi-agent-core";
import type { AssistantMessage, Message, Model } from "@earendil-works/pi-ai";
import { AssistantMessageEventStream } from "@earendil-works/pi-ai/utils/event-stream";
import { Type, type TSchema } from "typebox";

const limit = 1024 * 1024;

function check(ok: unknown): asserts ok {
  if (!ok) throw new Error("invalid supervisor frame");
}

// Keep a partial line bounded even if the sender never writes a newline.
async function* frames() {
  let pending = Buffer.alloc(0);
  for await (const chunk of process.stdin) {
    const data = Buffer.concat([pending, chunk]);
    let start = 0;
    for (;;) {
      const end = data.indexOf(10, start);
      if (end < 0) break;
      check(end - start < limit);
      const value: unknown = JSON.parse(
        new TextDecoder("utf8", { fatal: true }).decode(
          data.subarray(start, end),
        ),
      );
      check(value && typeof value === "object" && !Array.isArray(value));
      yield value as Record<string, unknown>;
      start = end + 1;
    }
    check(data.length - start < limit);
    pending = data.subarray(start);
  }
  check(!pending.length);
}

const input = frames();
let attempt: string;
let seq = 0;

async function receive(type: string) {
  let preview = "";
  for (;;) {
    const { value: frame } = await input.next();
    check(
      frame &&
        frame.v === 1 &&
        frame.seq === seq &&
        typeof frame.attempt === "string",
    );
    if (seq === 0) attempt = frame.attempt;
    check(frame.attempt === attempt && attempt.length > 0);
    if (type === "model.complete" && frame.type === "model.delta") {
      check(typeof frame.data === "string");
      preview += frame.data;
      check(preview.length <= limit);
      continue;
    }
    check(frame.type === type);
    const data = frame.data;
    if (preview) {
      check(
        data &&
          typeof data === "object" &&
          "content" in data &&
          Array.isArray(data.content) &&
          data.content[0]?.type === "text" &&
          data.content[0].text === preview,
      );
    }
    return data;
  }
}

async function send(type: string, data: unknown) {
  const line = JSON.stringify({ v: 1, attempt, seq: ++seq, type, data });
  check(Buffer.byteLength(line) < limit);
  if (!process.stdout.write(line + "\n")) await once(process.stdout, "drain");
}

const read = Type.Object(
  { path: Type.Literal("hello.txt") },
  { additionalProperties: false },
);
const edit = Type.Object(
  {
    path: Type.Literal("hello.txt"),
    version: Type.Integer({ minimum: 0 }),
    text: Type.String({ maxLength: 128 }),
  },
  { additionalProperties: false },
);

async function execute(id: string, name: string, args: unknown) {
  await send("tool.call", { id, name, arguments: args });
  const result = await receive("tool.result");
  check(typeof result === "string");
  return {
    content: [{ type: "text" as const, text: result }],
    details: result,
  };
}

// The transcript digest must not depend on a replay's wall clock.
function message(m: Message) {
  if (m.role === "system" || m.role === "user") {
    const content = m.content;
    if (typeof content === "string") return { role: m.role, content };
    check(content.length === 1 && content[0].type === "text");
    return { role: m.role, content: content[0].text };
  }
  const part = m.content[0];
  check(m.content.length === 1);
  if (m.role === "toolResult") {
    check(part.type === "text" && !m.isError);
    return { role: "tool", tool_call_id: m.toolCallId, content: part.text };
  }
  if (part.type === "text") return { role: "assistant", content: part.text };
  check(part.type === "toolCall");
  return {
    role: "assistant",
    content: null,
    tool_calls: [
      {
        id: part.id,
        type: "function",
        function: {
          name: part.name,
          arguments: JSON.stringify(part.arguments),
        },
      },
    ],
  };
}

async function main() {
  check(!process.env.DEEPSEEK_API_KEY);
  const start = await receive("start");
  check(
    start &&
      typeof start === "object" &&
      "model" in start &&
      typeof start.model === "string",
  );
  const cost = { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 };
  const model: Model<"openai-completions"> = {
    id: start.model,
    name: start.model,
    api: "openai-completions",
    provider: "deepseek",
    baseUrl: "https://unused.invalid",
    reasoning: false,
    input: ["text"],
    contextWindow: "ask" in start ? 200000 : 8192,
    maxTokens: "ask" in start ? 2048 : 512,
    cost,
  };
  function askInput(ask: unknown) {
    if (ask === undefined) return;
    check(
      ask &&
        typeof ask === "object" &&
        "system" in ask &&
        typeof ask.system === "string" &&
        "prompt" in ask &&
        typeof ask.prompt === "string" &&
        "tools" in ask &&
        Array.isArray(ask.tools),
    );
    return {
      tools: ask.tools as unknown[],
      system: ask.system,
      prompt: ask.prompt,
    };
  }
  const ask = askInput("ask" in start ? start.ask : undefined);
  const tools = ask
    ? ask.tools.map((tool: unknown) => {
        check(
          tool &&
            typeof tool === "object" &&
            "name" in tool &&
            typeof tool.name === "string" &&
            [
              "search_code",
              "read_file",
              "read_issue",
              "ask_user",
              "list_files",
              "read_workspace",
              "edit_files",
              "propose_changes",
              "run_command",
              "import_files",
            ].includes(tool.name) &&
            "description" in tool &&
            typeof tool.description === "string" &&
            "parameters" in tool &&
            typeof tool.parameters === "object",
        );
        const name = tool.name;
        return {
          name,
          label: name,
          description: tool.description,
          parameters: tool.parameters as TSchema,
          execute: (id: string, args: unknown) => execute(id, name, args),
        };
      })
    : [
        {
          name: "read",
          label: "Read",
          description: "Read hello.txt and its version",
          parameters: read,
          execute: (id: string, args: unknown) => execute(id, "read", args),
        },
        {
          name: "edit",
          label: "Edit",
          description: "Replace hello.txt at the observed version",
          parameters: edit,
          execute: (id: string, args: unknown) => execute(id, "edit", args),
        },
      ];
  const streamFn: StreamFn = async (_, context) => {
    await send("model.request", {
      messages: context.messages.map(message),
      tools: tools.map(({ name, description, parameters }) => ({
        type: "function",
        function: { name, description, parameters },
      })),
    });
    // Only the acknowledged complete response may release Pi's tool loop.
    const saved = await receive("model.complete");
    check(
      saved &&
        typeof saved === "object" &&
        "content" in saved &&
        Array.isArray(saved.content) &&
        saved.content.length === 1 &&
        "input" in saved &&
        typeof saved.input === "number" &&
        "output" in saved &&
        typeof saved.output === "number",
    );
    const reason = saved.content[0].type === "toolCall" ? "toolUse" : "stop";
    const result: AssistantMessage = {
      role: "assistant",
      content: saved.content,
      stopReason: reason,
      timestamp: 0,
      durationMs: 0,
      model: model.id,
      api: model.api,
      provider: model.provider,
      usage: {
        input: saved.input,
        output: saved.output,
        cacheRead: 0,
        cacheWrite: 0,
        totalTokens: saved.input + saved.output,
        cost: { ...cost, total: 0 },
      },
    };
    const stream = new AssistantMessageEventStream();
    stream.push({ type: "done", reason, message: result });
    stream.end(result);
    return stream;
  };
  const agent = new Agent({
    initialState: {
      model,
      tools,
      systemPrompt:
        ask?.system ??
        "Use read once, then edit once with the observed version. Report both results.",
    },
    streamFn,
    toolExecution: "sequential",
  });
  let prompt =
    ask?.prompt ??
    "Change hello.txt from red to blue. Report the original text, new text and saved version.";
  for (;;) {
    await agent.prompt(prompt);
    const last = agent.state.messages.at(-1);
    check(
      !agent.state.errorMessage &&
        last?.role === "assistant" &&
        last.stopReason === "stop",
    );
    await send("finish", last.content);
    const next = await receive("finished");
    if (!ask || next === null) break;
    check(typeof next === "string" && next.length > 0);
    prompt = next;
  }
}

try {
  await main();
} catch {
  process.stderr.write("Pi worker stopped before completion\n");
  process.exitCode = 1;
} finally {
  await input.return();
  process.stdin.destroy();
}
