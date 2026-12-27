// External provider counts survive SIGKILL of all three processes under test.
import assert from "node:assert/strict";
import { spawn, execFileSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import { once } from "node:events";
import { access, mkdir, mkdtemp, readdir, rm } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";

const live = process.argv.includes("--live");
let liveKey = live ? process.env.DEEPSEEK_API_KEY : undefined;
// Only the supervisor making a new model decision needs the credential.
delete process.env.DEEPSEEK_API_KEY;
if (live)
  assert.ok(liveKey, "set DEEPSEEK_API_KEY in the supervisor environment");

const binary = fileURLToPath(
  new URL("../../../target/debug/examples/qualify_agent", import.meta.url),
);
const worker = fileURLToPath(new URL("../worker.ts", import.meta.url));
await access(binary);
const root = await mkdtemp(join(tmpdir(), "crab-agent-"));
const children = new Map();

async function until(check, label, ms = 90000) {
  const end = Date.now() + ms;
  while (Date.now() < end) {
    const value = await check();
    if (value) return value;
    await delay(50);
  }
  throw new Error("timed out waiting for " + label);
}

function launch(args, env) {
  const child = spawn(binary, args, {
    cwd: root,
    env: { TMPDIR: root, ...env },
    stdio: ["ignore", "pipe", "pipe"],
  });
  let log = "";
  child.once("error", (error) => {
    log += error.message;
  });
  const exited = new Promise((resolve) =>
    child.once("close", (code, signal) => {
      children.delete(child);
      resolve({ code, signal });
    }),
  );
  children.set(child, exited);
  for (const pipe of [child.stdout, child.stderr])
    pipe.on("data", (chunk) => {
      log = (log + chunk).slice(-8192);
    });
  function match(pattern) {
    return until(() => {
      const found = pattern.exec(log);
      if (!found && !children.has(child)) throw new Error(log);
      return found;
    }, pattern);
  }
  return { child, exited, match, log: () => log };
}

let generation = 0;
async function startOwner() {
  const data = join(root, "data-" + ++generation);
  await mkdir(data);
  assert.deepEqual(await readdir(data), []);
  const host = launch(
    ["--listen", "127.0.0.1:0", "--internal-listen", "127.0.0.1:0"],
    {
      CELLULE_NODE: "probe-" + generation,
      CELLULE_TEST_DATA_DIR: data,
      CELLULE_BUCKET: "cellule-dev",
      CELLULE_INTERNAL_DEV_STORE: join(root, "bucket.sqlite"),
      CELLULE_DURABILITY: "bucket",
      CELLULE_TTL_MS: "2000",
      CELLULE_TOKIO_THREADS: "2",
      CELLULE_PLACEMENT_WEIGHT: "1",
      CELLULE_REBALANCE_INTERVAL_MS: "0",
      RUST_LOG: "warn",
    },
  );
  const port = (
    await host.match(/cellule listening on 127\.0\.0\.1:(\d+)\s/)
  )[1];
  const address = "http://127.0.0.1:" + port;
  await until(
    async () => (await fetch(address + "/.well-known/cellule/health")).ok,
    "owner health",
  );
  return { ...host, data, port, address };
}

let host;
async function read(session) {
  return until(async () => {
    const response = await fetch(host.address + "/" + session);
    if (response.ok) return response.json();
    if (response.status !== 503 && response.status !== 500)
      throw new Error("unexpected owner status " + response.status);
  }, "owner recovery");
}

async function restart() {
  host.child.kill("SIGKILL");
  assert.equal((await host.exited).signal, "SIGKILL");
  await rm(host.data, { recursive: true });
  host = await startOwner();
}

const calls = [];
const fixture = createServer(async (req, res) => {
  let body = "";
  for await (const chunk of req) body += chunk;
  const request = JSON.parse(body);
  assert.equal(req.headers.authorization, undefined);
  assert.equal(request.model, "fixture");
  assert.deepEqual(request.thinking, { type: "disabled" });
  assert.equal(request.stream_options.include_usage, true);
  assert.equal(request.messages[0].role, "system");
  assert.equal(request.messages[1].role, "user");
  const history = request.messages
    .filter((m) => m.role === "tool")
    .map((m) => JSON.parse(m.content));
  const step = history.length;
  calls.push(step);
  assert.deepEqual(
    history,
    [
      { text: "red", version: 0 },
      { text: "blue", version: 1 },
    ].slice(0, step),
  );
  assert.deepEqual(
    request.tools.map((t) => t.function.name),
    ["read", "edit"],
  );
  res.writeHead(200, { "content-type": "text/event-stream" });
  const event = (delta, finish_reason = null) =>
    res.write(
      "data: " +
        JSON.stringify({
          choices: [{ index: 0, delta, finish_reason }],
          usage: finish_reason
            ? { prompt_tokens: 32, completion_tokens: 12 }
            : null,
        }) +
        "\n\n",
    );
  if (step < 2) {
    const name = step === 0 ? "read" : "edit";
    assert.equal(request.tool_choice.function.name, name);
    const args = JSON.stringify(
      step === 0
        ? { path: "hello.txt" }
        : { path: "hello.txt", version: 0, text: "blue" },
    );
    event({
      tool_calls: [
        {
          index: 0,
          id: "call-" + step,
          type: "function",
          function: { name, arguments: args.slice(0, 4) },
        },
      ],
    });
    event({
      tool_calls: [{ index: 0, function: { arguments: args.slice(4) } }],
    });
    event({}, "tool_calls");
  } else {
    assert.equal(request.tool_choice, "none");
    event({ content: history[0].text + " to " });
    event({ content: history[1].text + " version " + history[1].version });
    event({}, "stop");
  }
  res.end("data: [DONE]\n\n");
});

function run(session, pause) {
  return launch(
    [
      "--owner-port",
      host.port,
      "--session",
      session,
      "--node",
      process.execPath,
      "--worker",
      worker,
      ...(live
        ? ["--live"]
        : ["--fixture-port", String(fixture.address().port)]),
      ...(pause ? ["--pause", pause] : []),
    ],
    live
      ? { DEEPSEEK_API_KEY: liveKey }
      : { DEEPSEEK_API_KEY: "fixture-sentinel" },
  );
}

function rss(pid) {
  return Number(
    execFileSync("ps", ["-p", String(pid), "-o", "rss="], {
      encoding: "utf8",
    }).trim(),
  );
}

async function complete(session) {
  const attempt = run(session);
  const result = await attempt.exited;
  assert.equal(result.code, 0, attempt.log());
  assert.match(attempt.log(), /completed 1/);
  const journal = await read(session);
  assert.equal(journal.version, 1);
  assert.equal(journal.text, "blue");
  assert.equal(journal.pending, null);
  const entries = journal.receipts.map((r) => r.result);
  assert.equal(entries.length, 6);
  assert.deepEqual(entries[1], { text: "red", version: 0 });
  assert.deepEqual(entries[3], { text: "blue", version: 1 });
  assert.deepEqual(entries[5], entries[4].content);
  const answer = entries[5][0].text;
  if (live) {
    assert.match(answer, /\bred\b/i);
    assert.match(answer, /\bblue\b/i);
    assert.match(answer, /\b(?:1|one)\b/i);
  } else {
    assert.equal(answer, "red to blue version 1");
  }
  return {
    journal,
    log: attempt.log(),
    usage: [0, 2, 4].map((i) => [entries[i].input, entries[i].output]),
  };
}

async function interrupt(session, target, point) {
  const child = run(session, point);
  const pid = Number((await child.match(/worker (\d+)\s/))[1]);
  await child.match(new RegExp("paused " + point + "\\s"));
  const saved = await read(session);
  const ordinal = Number(point.at(-1));
  assert.equal(
    saved.receipts.length,
    ordinal + Number(point.startsWith("after-")),
  );
  if (point === "before-0") {
    await delay(150);
    assert.deepEqual(await read(session), saved);
    assert.ok(
      children.has(child.child),
      "worker failed to wait at the barrier",
    );
  }
  if (target === "pi") process.kill(pid, "SIGKILL");
  if (target === "supervisor") child.child.kill("SIGKILL");
  if (target === "owner") await restart();

  const exit = await child.exited;
  if (target === "supervisor") assert.equal(exit.signal, "SIGKILL");
  else assert.equal(exit.code, 1, child.log());
  await until(
    () => {
      try {
        process.kill(pid, 0);
        return false;
      } catch (error) {
        return error.code === "ESRCH";
      }
    },
    "Pi retirement",
    10000,
  );
  if (target !== "owner") await restart();
  assert.deepEqual(await read(session), saved);
}

try {
  if (!live) {
    fixture.listen(0, "127.0.0.1");
    await once(fixture, "listening");
  }
  host = await startOwner();
  const idle = rss(host.child.pid);
  const session = randomUUID();
  const paused = run(session, "after-3");
  const pid = Number((await paused.match(/worker (\d+)\s/))[1]);
  await paused.match(/paused after-3/);
  console.log("RSS KiB", {
    idleOwner: idle,
    activeOwner: rss(host.child.pid),
    worker: rss(pid),
    supervisor: rss(paused.child.pid),
  });
  paused.child.kill("SIGINT");
  assert.equal((await paused.exited).code, 1, paused.log());
  const edited = await read(session);
  assert.equal(edited.receipts.length, 4);
  assert.equal(edited.text, "blue");
  assert.equal(edited.version, 1);
  await restart();
  assert.deepEqual(await read(session), edited);
  const { journal, log, usage } = await complete(session);
  const deltas = log.match(/^delta [1-9]\d*$/gm);
  assert.ok(deltas?.length, "expected a streamed answer after recovery");
  // A completed session must replay even if the provider key is gone.
  liveKey = undefined;
  assert.deepEqual((await complete(session)).journal, journal);
  console.log(
    "PASS streamed answer and keyless replay, text deltas",
    deltas.length,
  );
  console.log(
    "PASS cold replay after edit and final answer, usage [input,output]",
    usage,
  );
  if (!live) {
    assert.deepEqual(calls, [0, 1, 2]);
    calls.length = 0;
    const uninterrupted = await complete(randomUUID());
    assert.deepEqual(uninterrupted.journal, journal);
    assert.deepEqual(calls, [0, 1, 2]);
    const divergent = randomUUID();
    const changed = await fetch(host.address + "/" + divergent, {
      method: "POST",
      body: JSON.stringify({
        position: 0,
        digest: "different",
        command: { op: "reserve" },
      }),
    });
    assert.equal(changed.status, 200);
    const replay = run(divergent);
    assert.equal((await replay.exited).code, 1);
    assert.match(replay.log(), /diverged/);
    assert.deepEqual(calls, [0, 1, 2]);
    console.log("PASS changed request refused before dispatch");
    const points = [];
    for (let i = 0; i < 6; i++) {
      if (i % 2 === 0) points.push("reserve-before-" + i, "reserve-after-" + i);
      points.push("before-" + i, "after-" + i);
    }
    for (const target of ["pi", "supervisor", "owner"]) {
      for (const point of points) {
        calls.length = 0;
        const id = randomUUID();
        await interrupt(id, target, point);
        const { journal: recovered } = await complete(id);
        assert.deepEqual(recovered, journal);
        const expected = [0, 1, 2];
        // Only a model response lost before its save can be requested twice.
        if (/^before-[024]$/.test(point)) {
          const i = Number(point.at(-1)) / 2;
          expected.splice(i, 0, i);
        }
        assert.deepEqual(calls, expected);
        console.log("PASS", target, point, calls.length, "provider calls");
      }
    }
  }
} finally {
  for (const child of children.keys()) child.kill("SIGKILL");
  await Promise.all(children.values());
  fixture.close();
  await rm(root, { recursive: true, force: true });
}
