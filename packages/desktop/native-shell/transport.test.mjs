import assert from "node:assert/strict";
import { once } from "node:events";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import test from "node:test";
import WebSocket from "ws";
import { serve } from "./transport.mjs";

const invoke = async (ws, channel, ...args) => {
  ws.send(JSON.stringify({ id: 1, channel, args }));
  return JSON.parse((await once(ws, "message"))[0].toString());
};

async function fixture(t, rpc) {
  const directory = mkdtempSync(path.join(tmpdir(), "desktop-transport-"));
  writeFileSync(path.join(directory, "index.html"), "<head><script>init()</script></head>");
  const server = await serve({
    directory,
    profile: directory,
    invoke(channel, args) {
      if (channel === "crab:rpc" && rpc) return rpc(...args);
      if (channel === "echo") return args.map(v => typeof v);
      throw new Error("unregistered");
    },
    media: request => new Response(request.headers.get("range"), {
      status: 206, headers: { "Access-Control-Allow-Origin": "*" },
    }),
    disconnected() {},
  });
  t.after(() => {
    server.close();
    rmSync(directory, { recursive: true, force: true });
  });
  const { origin, host, pathname } = new URL(server.url);
  const connect = (from = origin, key = pathname.slice(1)) => new WebSocket("ws://" + host + "/ipc", key, { origin: from });
  return { server, origin, connect, directory };
}

test("only the private launch URL can bootstrap one same-origin client", async t => {
  const { connect, origin, server } = await fixture(t);
  await assert.rejects(once(connect(), "open"));
  assert.equal((await fetch(origin + "/index.html")).status, 404);
  const page = await fetch(server.url);
  assert.match(page.headers.get("content-security-policy"), /frame-ancestors 'none'/);
  assert.match(await page.text(), /bridge\.js.*<script nonce=/);
  assert.equal((await fetch(server.url)).status, 404);
  await assert.rejects(once(connect("https://example.invalid"), "open"));
  await assert.rejects(once(connect(origin, "wrong"), "open"));
  await once(connect(), "open");
  await assert.rejects(once(connect(), "open"));
});

test("service replies preserve omitted arguments, errors, events and settings", async t => {
  const { connect, directory, server } = await fixture(t);
  await fetch(server.url);
  const client = connect();
  await once(client, "open");
  const next = async () => JSON.parse((await once(client, "message"))[0].toString());
  client.send(JSON.stringify({ id: 1, channel: "echo", args: [null, null], omitted: [0] }));
  assert.deepEqual(await next(), { id: 1, value: ["undefined", "object"] });
  client.send(JSON.stringify({ id: 2, channel: "unknown", args: [] }));
  assert.deepEqual(await next(), { id: 2, error: "unregistered" });
  server.send("status", "ready");
  assert.deepEqual(await next(), { channel: "status", args: ["ready"] });
  const settings = { project: "🦀" };
  client.send(JSON.stringify({ id: 3, channel: "native:settings", args: [settings] }));
  await next();
  assert.deepEqual(JSON.parse(readFileSync(path.join(directory, "renderer.json"), "utf8")), settings);
});

test("local media forwards ranges without granting cross-origin access", async t => {
  const { connect, origin, server } = await fixture(t);
  await fetch(server.url);
  await once(connect(), "open");
  const url = origin + "/media/reader";
  const response = await fetch(url, { headers: { Range: "bytes=12-34" } });
  assert.equal(response.status, 206);
  assert.equal(await response.text(), "bytes=12-34");
  assert.equal(response.headers.get("access-control-allow-origin"), null);
  assert.equal((await fetch(url, { headers: { Origin: "https://example.invalid" } })).status, 404);
});

test("reload rotates the launch URL and revokes the prior bridge", async t => {
  const { connect, origin, server } = await fixture(t);
  const page = await (await fetch(server.url)).text();
  const next = /data-reload="([a-f0-9]+)"/.exec(page)[1];
  const first = connect();
  await once(first, "open");
  const closed = once(first, "close");
  assert.equal((await fetch(origin + "/" + next)).status, 200);
  await closed;
  await assert.rejects(once(connect(), "open"));
  await once(connect(origin, next), "open");
  assert.equal((await fetch(origin + "/" + next)).status, 404);
});

test("closing a detached terminal leaves its owner live and preserves the main profile", async t => {
  const { server, origin, connect, directory } = await fixture(t);
  await fetch(server.url);
  const main = connect();
  await once(main, "open");
  await invoke(main, "native:settings", { theme: "light" });
  const { value: key } = await invoke(main, "native:detach", { kind: "terminal", id: "test" }, {});
  const url = origin + "/" + key;
  const html = await (await fetch(url)).text();
  assert.match(html, /data-pane="[A-Za-z0-9+/=]+"/);
  assert.equal(html.includes(server.url), false);
  assert.equal((await fetch(url)).status, 404);
  server.send("crab:term-data", { id: "other", data: "other" });
  server.send("crab:term-data", { id: "test", data: "before" });
  const child = connect(origin, key);
  await once(child, "open");
  await assert.rejects(once(connect(origin, key), "open"));
  assert.equal((await invoke(child, "native:ready")).value, "before");
  assert.match((await invoke(child, "native:settings", { theme: "dark" })).error, /workspace/);
  assert.match((await invoke(child, "native:terminal-focus", "test")).error, /workspace/);
  assert.match((await invoke(child, "native:terminal-reply", 1, { value: {} })).error, /workspace/);
  assert.match((await invoke(child, "crab:term-write", "other", "text")).error, /workspace/);
  const live = once(child, "message");
  server.send("crab:term-data", { id: "test", data: "after" });
  assert.equal(JSON.parse((await live)[0].toString()).args[0].data, "after");
  child.close();
  await once(child, "close");
  assert.deepEqual((await invoke(main, "echo", 42)).value, ["number"]);
  assert.deepEqual(JSON.parse(readFileSync(path.join(directory, "renderer.json"), "utf8")), { theme: "light" });
});

test("closing a preview releases owned handles including late replies", async t => {
  const closed = [];
  let complete;
  const started = Promise.withResolvers();
  const { server, origin, connect } = await fixture(t, (method, params) => {
    if (method === "file_open") return { ok: true, value: { file_id: "file" } };
    if (method === "media_open") {
      started.resolve();
      return new Promise(resolve => { complete = resolve; });
    }
    closed.push([method, params]);
    return { ok: true };
  });
  await fetch(server.url);
  const main = connect();
  await once(main, "open");
  const repo = { repo_id: "repo", native_session_id: "session" };
  const { value: key } = await invoke(main, "native:detach", { kind: "file", repo }, {});
  await fetch(origin + "/" + key);
  const child = connect(origin, key);
  await once(child, "open");
  assert.match((await invoke(child, "crab:rpc", "file_close", { ...repo, file_id: "other" })).error, /workspace/);
  await invoke(child, "crab:rpc", "file_open", repo);
  child.send(JSON.stringify({ id: 2, channel: "crab:rpc", args: ["media_open", { ...repo, op_id: "read" }] }));
  await started.promise;
  child.close();
  await once(child, "close");
  complete({ ok: true, value: { media_id: "media" } });
  await t.waitFor(() => closed.length === 3);
  assert.deepEqual(closed, [
    ["file_close", { ...repo, file_id: "file" }],
    ["rpc/cancel", { ...repo, op_id: "read" }],
    ["media_close", { media_id: "media" }],
  ]);
});

test("only the foreground terminal can request a repository view", async t => {
  const { connect, origin, server } = await fixture(t);
  await fetch(server.url);
  const client = connect();
  await once(client, "open");
  const request = (id, view, headers = {}) => fetch(origin + "/terminal/" + view, {
    method: "POST",
    headers: { authorization: "Bearer " + server.terminalEnv(id).CRAB_DESKTOP_TOKEN, ...headers },
  });
  assert.equal((await request("one", "changes")).status, 404);
  client.send(JSON.stringify({ id: 1, channel: "native:terminal-focus", args: ["one"] }));
  await once(client, "message");
  assert.equal((await request("two", "changes")).status, 404);
  assert.equal((await request("one", "settings")).status, 404);
  assert.equal((await request("one", "changes", { Origin: "https://example.invalid" })).status, 404);
  const message = once(client, "message");
  assert.equal((await request("one", "large-files")).status, 202);
  assert.deepEqual(JSON.parse((await message)[0]), { channel: "crab:term-show", args: ["one", "large-files"] });
  assert.equal((await request("one", "changes")).status, 404);
});

test("helper messages are bound to the calling terminal and only foreground launches reach confirmation", async t => {
  const { connect, origin, server } = await fixture(t);
  await fetch(server.url);
  const client = connect();
  await once(client, "open");
  const env = server.terminalEnv("helper");
  const post = (args, headers = {}) => fetch(origin + "/terminal/helper", {
    method: "POST", body: JSON.stringify(args),
    headers: { authorization: "Bearer " + env.CRAB_DESKTOP_TOKEN, "x-crab-terminal": env.CRAB_DESKTOP_TERMINAL_ID, ...headers },
  });
  assert.equal((await post(["receive"], { "x-crab-terminal": "another" })).status, 404);
  assert.equal((await post(["receive"], { Origin: "https://example.invalid" })).status, 404);
  for (const action of ["capabilities", "follow-up", "run", "continue", "resume", "history", "review", "merge", "cherry-pick", "discard", "show", "workflow"]) {
    assert.equal((await post([action, "other"])).status, 404);
  }
  assert.equal((await post(["send", "parent", "x".repeat(8192)])).status, 404);
  const event = once(client, "message");
  const response = post(["send", "parent", "ready"]);
  const { channel, args } = JSON.parse((await event)[0]);
  assert.equal(channel, "crab:term-helper");
  assert.deepEqual(args.slice(1), ["helper", ["send", "parent", "ready"]]);
  client.send(JSON.stringify({ id: 1, channel: "native:terminal-reply", args: [args[0], { value: { queued: true } }] }));
  assert.deepEqual(await (await response).json(), { queued: true });
});
