import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { EventEmitter } from "node:events";
import { PassThrough, Writable } from "node:stream";
import type { ChildProcessWithoutNullStreams } from "node:child_process";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import * as path from "node:path";
import { StorageConnections } from "../services/storage-connections";
import type { StorageConnectionInfo, StorageConnectionInput } from "../services/storage-connection-types";

interface Frame { id: string; method: string; params: Record<string, unknown> }

class NativeProcess extends EventEmitter {
  frames: Frame[] = [];
  repositories = new Set<string>();
  stdout = new PassThrough();
  stderr = new PassThrough();
  exitCode: number | null = null;
  signalCode: NodeJS.Signals | null = null;
  holdPing = false;
  holdOpen: string | undefined;
  holdClose = false;
  methods = ["capabilities", "ping", "open_local", "open_url", "close", "read_text", "file_open", "file_materialize", "file_close", "hydrate", "dehydrate"];
  failedRepository: string | undefined;
  ended = false;
  stdin = new Writable({ write: (bytes, _encoding, done) => {
    const frame = JSON.parse(bytes.toString()) as Frame;
    this.frames.push(frame);
    queueMicrotask(() => this.answer(frame));
    done();
  } });

  constructor() {
    super();
    this.stdin.on("finish", () => { if (!this.ended && !this.holdClose) { this.exit(0, null); this.close(); } });
  }

  answer(frame: Frame) {
    if (this.ended || (frame.method === "ping" && this.holdPing)) return;
    let result: unknown = {};
    if (frame.method === "ping") result = { pong: "test" };
    if (frame.method === "capabilities") result = { protocol: 1, version: "test", methods: this.methods };
    if (frame.method === "open_local" || frame.method === "open_url") {
      if (frame.params.repo_id === this.holdOpen) return;
      if (frame.params.repo_id === this.failedRepository) {
        this.reply(frame.id, undefined, "Repository was removed"); return;
      }
      this.repositories.add(String(frame.params.repo_id));
      result = { repo_id: frame.params.repo_id, url: frame.params.path ?? frame.params.url, is_remote: frame.method === "open_url", cache_dir: "" };
    }
    if (frame.method === "close") this.repositories.delete(String(frame.params.repo_id));
    if (frame.method === "read_text") {
      if (!this.repositories.has(String(frame.params.repo_id))) { this.reply(frame.id, undefined, "Repository is not open"); return; }
      result = { content: "Recovered native content" };
    }
    this.reply(frame.id, result);
  }

  reply(id: string, result: unknown, message?: string) {
    this.stdout.write(JSON.stringify(message ? { jsonrpc: "2.0", id, error: { code: -32000, message } } : { jsonrpc: "2.0", id, result }) + "\n");
  }

  exit(code: number | null, signal: NodeJS.Signals | null) {
    this.ended = true; this.exitCode = code; this.signalCode = signal;
    this.emit("exit", code, signal);
  }

  close() { this.stdout.end(); this.stderr.end(); this.emit("close", this.exitCode, this.signalCode); }
  kill(signal: NodeJS.Signals = "SIGTERM") { this.exit(null, signal); this.close(); return true; }
}

const children: NativeProcess[] = [];
let configure: (child: NativeProcess) => void;
let missingBinary: string | undefined;
vi.mock("node:child_process", () => ({ spawn: () => {
  const child = new NativeProcess(); configure?.(child); children.push(child);
  return child as unknown as ChildProcessWithoutNullStreams;
} }));
vi.mock("../services/host", () => ({ app: { getPath: () => "/native-test-profile" } }));
vi.mock("node:fs", () => ({ existsSync: (file: string) => file !== missingBinary, mkdirSync: vi.fn(), writeFileSync: vi.fn() }));

import { Agent } from "../services/agent";
import { LocalProvider } from "../services/local-provider";

describe("native agent process ownership", () => {
  let agent: Agent;
  let vaultDirectory: string | undefined;
  beforeEach(() => { children.length = 0; configure = () => {}; missingBinary = undefined; agent = new Agent({ agent: "fixture", crab: "fixture-cli" }); });
  afterEach(async () => {
    const stopped = agent.shutdown();
    for (const child of children) { if (!child.ended) child.exit(0, null); child.close(); }
    await stopped;
    if (vaultDirectory) { await rm(vaultDirectory, { recursive: true, force: true }); vaultDirectory = undefined; }
  });

  it("a first clone can recover from failed native startup without dispatching twice", async () => {
    missingBinary = "fixture";
    await expect(agent.start()).rejects.toThrow("Missing Crab v2 runtime");
    missingBinary = undefined;
    configure = child => child.methods.push("clone");
    await agent.request("clone", { url: "https://example.test/org/demo.git", dest: "/fixture/demo", job_id: "clone" });
    expect(children.flatMap(child => child.frames.map(frame => frame.method))).toEqual(["ping", "capabilities", "clone"]);
  });

  it("checks transfer admission at the final local native write boundary", async () => {
    const admit = vi.fn((method: string) => { if (method === "file_materialize") throw new Error("Preparation was cancelled"); });
    agent = new Agent({ agent: "fixture", crab: "fixture-cli" }, process.env, [], undefined, admit);
    await agent.start();
    const opened = await agent.request("open_local", { repo_id: "repository", path: "/fixture/repository" }) as { native_session_id: string };
    await expect(agent.request("file_materialize", { repo_id: "repository", file_id: "captured", op_id: "cancelled", native_session_id: opened.native_session_id })).rejects.toThrow("Preparation was cancelled");
    expect(children[0].frames.filter(frame => frame.method === "file_materialize")).toEqual([]);
    expect(admit).toHaveBeenCalledWith("file_materialize", expect.objectContaining({ op_id: "cancelled" }));
  });

  async function storageAgent(start = true) {
    vaultDirectory = await mkdtemp(path.join(tmpdir(), "crab-agent-storage-"));
    // This fixture exercises lifecycle routing; vault encryption has its own
    // authenticated-encryption tests in storage-connections.spec.ts.
    const encryption = {
      isAsyncEncryptionAvailable: async () => true, getSelectedStorageBackend: () => "gnome_libsecret" as const,
      encryptStringAsync: async (value: string) => Buffer.from(value), decryptStringAsync: async (value: Buffer) => ({ result: value.toString(), shouldReEncrypt: false }),
    };
    const vault = path.join(vaultDirectory, "connections.enc");
    const store = new StorageConnections(vault, encryption, "darwin", (keys, state) => agent.storageIdentityChanged(keys, state));
    agent = new Agent({ agent: "fixture", crab: "fixture-cli" }, process.env, [], store);
    if (start) await agent.start();
    const profile = (name: string): StorageConnectionInput => ({ name, provider: "s3", bucket: "fixture-bucket", region: "fixture-region", endpoint: `https://${name}.invalid`, credentials: { provider: "s3", access_key_id: `fixture-${name}`, secret_access_key: `fixture-secret-${name}` } });
    const first = await agent.request("storage_connections_save", { connection: profile("first") }) as StorageConnectionInfo;
    const second = await agent.request("storage_connections_save", { connection: profile("second") }) as StorageConnectionInfo;
    return { first, second, profile, vault, encryption };
  }

  it("device connection metadata remains editable without starting native services", async () => {
    const { first, second, profile } = await storageAgent(false);
    await agent.request("storage_connections_save", { connection: { ...profile("edited"), id: first.id } });
    await agent.request("storage_connections_remove", { id: second.id });
    const status = await agent.request("storage_connections_list", {}) as { connections: StorageConnectionInfo[] };
    expect(status.connections.map(connection => [connection.id, connection.name])).toEqual([[first.id, "edited"]]);
    expect(children).toHaveLength(0);
  });

  it("connection metadata does not wait for a blocked native handshake", async () => {
    const { first, profile } = await storageAgent(false);
    configure = child => { child.holdPing = true; };
    const starting = agent.start();
    void starting.catch(() => {});
    await vi.waitFor(() => expect(children[0]?.frames.some(frame => frame.method === "ping")).toBe(true));
    let saved = false;
    const saving = agent.request("storage_connections_save", { connection: { ...profile("edited"), id: first.id } }).then(() => { saved = true; });
    void saving.catch(() => {});
    try { await vi.waitFor(() => expect(saved).toBe(true)); }
    finally {
      children[0].holdPing = false;
      children[0].answer(children[0].frames.find(frame => frame.method === "ping")!);
      await Promise.all([starting, saving]);
    }
  });

  it("offline selection is persisted and the next native owner uses that binding", async () => {
    const { first, second } = await storageAgent();
    await agent.request("open_url", { repo_id: "snapshot", url: "crab://fixture-bucket/one", storage_connection_id: first.id });
    await agent.shutdown();
    await agent.request("storage_connections_bind", { repo_id: "snapshot", id: second.id });
    await agent.start();
    expect(children[1].frames.find(frame => frame.method === "open_url")?.params.__storage_auth).toMatchObject({ id: second.id });
  });

  it("native startup failure does not prevent encrypted connection edits", async () => {
    const { first, profile } = await storageAgent(false);
    configure = child => queueMicrotask(() => child.emit("error", Object.assign(new Error("Native execution denied"), { code: "EACCES" })));
    await expect(agent.start()).rejects.toThrow("Native execution denied");
    await agent.request("storage_connections_save", { connection: { ...profile("edited"), id: first.id } });
    await expect(agent.request("storage_connections_list", {})).resolves.toMatchObject({ connections: expect.arrayContaining([expect.objectContaining({ id: first.id, name: "edited" })]) });
    await expect(agent.request("storage_connections_test", { id: first.id })).rejects.toThrow("Native execution denied");
  });

  it.each(["fixture", "fixture-cli"])("requires the paired runtime at native start when %s is missing", async file => {
    missingBinary = file;
    await expect(agent.start()).rejects.toThrow("Missing Crab v2 runtime");
    expect(children).toHaveLength(0);
  });

  it.each(["open_local", "open_url"] as const)("%s storage rebinding revokes the old epoch and publishes the replacement", async method => {
    const { first, second } = await storageAgent();
    const params = method === "open_local" ? { path: "/one" } : { url: "crab://fixture-bucket/one" };
    await agent.request(method, { repo_id: "one", ...params, storage_connection_id: first.id });
    const previous = agent.repositorySession("one");
    children[0].holdOpen = "one";
    const changed = agent.request("storage_connections_bind", { repo_id: "one", id: second.id });
    void changed.catch(() => {});
    try {
      await vi.waitFor(() => expect(children[0].frames.filter(frame => frame.method === method)).toHaveLength(2));
      expect(agent.repositorySession("one")).toBeNull();
      children[0].holdOpen = undefined;
      children[0].answer(children[0].frames.filter(frame => frame.method === method)[1]);
      await changed;
      expect(agent.repositorySession("one")).not.toBe(previous);
      await agent.request("file_open", { repo_id: "one", path: "weights.bin" });
      expect(children[0].frames.at(-1)?.params.__storage_auth).toMatchObject({ id: second.id });
    } finally { children[0].holdOpen = undefined; }
  });

  it.each(["open_local", "open_url"] as const)("%s forgetting its connection closes the native owner and blocks captured reads", async method => {
    const { first } = await storageAgent();
    await agent.request(method, { repo_id: "one", path: "/one", url: "crab://fixture-bucket/one", storage_connection_id: first.id });
    await agent.request("storage_connections_remove", { id: first.id });
    expect(agent.repositorySession("one")).toBeNull();
    expect(children[0].repositories.has("one")).toBe(false);
    await expect(agent.request("read_text", { repo_id: "one", path: "weights.bin" })).rejects.toThrow(/removed/i);
    await expect(agent.request("storage_connections_list", { repo_id: "one" })).resolves.toBeDefined();
    const status = await agent.request("storage_connections_list", { repo_id: "one" }) as { connections: StorageConnectionInfo[] };
    const replacement = status.connections[0];
    await agent.request("storage_connections_bind", { repo_id: "one", id: replacement.id });
    expect(agent.repositorySession("one")).toEqual(expect.any(String));
  });

  it("a saved profile replacement reopens every bound repository under a new epoch", async () => {
    const { first, profile } = await storageAgent();
    for (const repo_id of ["one", "two"]) await agent.request("open_url", { repo_id, url: "crab://fixture-bucket/one", storage_connection_id: first.id });
    const previous = [agent.repositorySession("one"), agent.repositorySession("two")];
    await agent.request("storage_connections_save", { connection: { ...profile("replacement"), id: first.id } });
    expect([agent.repositorySession("one"), agent.repositorySession("two")]).toEqual(previous.map(() => expect.any(String)));
    expect([agent.repositorySession("one"), agent.repositorySession("two")]).not.toEqual(previous);
  });

  it("a cold vault restores local capture credentials before any cloud reader opens", async () => {
    const { first, vault, encryption } = await storageAgent();
    await agent.request("open_local", { repo_id: "one", path: "/one", storage_connection_id: first.id });
    await agent.shutdown();
    agent = new Agent({ agent: "fixture", crab: "fixture-cli" }, process.env, [], new StorageConnections(vault, encryption, "darwin", (keys, state) => agent.storageIdentityChanged(keys, state)));
    await agent.start();
    await agent.request("open_local", { repo_id: "restored", path: "/one" });
    await agent.request("file_open", { repo_id: "restored", path: "weights.bin" });
    expect(children[1].frames.at(-1)?.params.__storage_auth).toMatchObject({ id: first.id });
  });

  it.each(["read_range", "read_text", "read_bytes", "file_diff", "git_diff_index_patch", "git_diff_cached_patch"])("%s queued behind identity replacement cannot enter the replacement native owner", async method => {
    const { first, second } = await storageAgent();
    const initial = await agent.request("open_local", { repo_id: "one", path: "/one", storage_connection_id: first.id }) as { native_session_id: string };
    children[0].holdOpen = "one";
    const changed = agent.request("storage_connections_bind", { repo_id: "one", id: second.id });
    void changed.catch(() => {});
    await vi.waitFor(() => expect(children[0].frames.filter(frame => frame.method === "open_local")).toHaveLength(2));
    const stale = agent.request(method, { repo_id: "one", file_id: "old-reader", native_session_id: initial.native_session_id, offset: 0, length: 1 });
    void stale.catch(() => {});
    children[0].holdOpen = undefined;
    children[0].answer(children[0].frames.filter(frame => frame.method === "open_local")[1]);
    await changed;
    await expect(stale).rejects.toMatchObject({ code: "NATIVE_SESSION_LOST" });
    expect(children[0].frames.some(frame => frame.method === method)).toBe(false);
  });

  it("forgetting credentials joins an admitted first open before retiring its late native owner", async () => {
    const { first } = await storageAgent();
    children[0].holdOpen = "late";
    const opening = agent.request("open_url", { repo_id: "late", url: "crab://fixture-bucket/late", storage_connection_id: first.id });
    void opening.catch(() => {});
    await vi.waitFor(() => expect(children[0].frames.some(frame => frame.method === "open_url")).toBe(true));
    let removed = false;
    const removal = agent.request("storage_connections_remove", { id: first.id }).then(() => { removed = true; });
    void removal.catch(() => {});
    await new Promise<void>(resolve => setImmediate(resolve));
    expect(removed).toBe(false);
    children[0].holdOpen = undefined;
    children[0].answer(children[0].frames.find(frame => frame.method === "open_url")!);
    await Promise.all([opening, removal]);
    expect(agent.repositorySession("late")).toBeNull();
    expect(children[0].repositories.has("late")).toBe(false);
  });

  it("a profile removed during open preparation cannot be restored by stale credential preparation", async () => {
    const { first } = await storageAgent();
    const outcomes = await Promise.allSettled([
      agent.request("storage_connections_remove", { id: first.id }),
      agent.request("open_local", { repo_id: "late", path: "/late", storage_connection_id: first.id }),
    ]);
    expect(outcomes.map(outcome => outcome.status)).toEqual(["fulfilled", "rejected"]);
    expect(children[0].frames.some(frame => frame.method === "open_local")).toBe(false);
  });

  it("sidecar restart uses the current binding after an identity change", async () => {
    const { first, second } = await storageAgent();
    await agent.request("open_local", { repo_id: "one", path: "/one", storage_connection_id: first.id });
    await agent.request("storage_connections_bind", { repo_id: "one", id: second.id });
    children[0].kill("SIGKILL");
    await vi.waitFor(() => expect(children).toHaveLength(2));
    await agent.start();
    expect(children[1].frames.find(frame => frame.method === "open_local")?.params.__storage_auth).toMatchObject({ id: second.id });
  });

  it.each(["unbound", "saved"])("opening an alias preserves a current %s repository owner", async kind => {
    const { first } = await storageAgent();
    const storage_connection_id = kind === "saved" ? first.id : null;
    await agent.request("open_local", { repo_id: "one", path: "/one", storage_connection_id });
    const session = agent.repositorySession("one");
    await agent.request("open_local", { repo_id: "alias", path: "/one", storage_connection_id });
    expect(agent.repositorySession("one")).toBe(session);
  });

  it("opening a worktree with an explicit identity also replaces its other open contexts", async () => {
    const { first, second } = await storageAgent();
    await agent.request("open_local", { repo_id: "one", path: "/one", storage_connection_id: first.id });
    const previous = agent.repositorySession("one");
    await agent.request("open_local", { repo_id: "alias", path: "/one", storage_connection_id: second.id });
    expect(agent.repositorySession("one")).not.toBe(previous);
    await agent.request("file_open", { repo_id: "one", path: "weights.bin" });
    expect(children[0].frames.at(-1)?.params.__storage_auth).toMatchObject({ id: second.id });
  });

  it("changing one connection does not wait for an unrelated pending repository open", async () => {
    const { first, second, profile } = await storageAgent();
    await agent.request("open_url", { repo_id: "one", url: "crab://fixture-bucket/one", storage_connection_id: first.id });
    children[0].holdOpen = "blocked";
    const blocked = agent.request("open_url", { repo_id: "blocked", url: "crab://fixture-bucket/two", storage_connection_id: second.id });
    void blocked.catch(() => {});
    await vi.waitFor(() => expect(children[0].frames.some(frame => frame.method === "open_url" && frame.params.repo_id === "blocked")).toBe(true));
    let updated = false;
    const saving = agent.request("storage_connections_save", { connection: { ...profile("replacement"), id: first.id } }).then(() => { updated = true; });
    void saving.catch(() => {});
    try { await vi.waitFor(() => expect(updated).toBe(true)); }
    finally {
      children[0].holdOpen = undefined;
      children[0].answer(children[0].frames.find(frame => frame.method === "open_url" && frame.params.repo_id === "blocked")!);
      await Promise.all([saving, blocked]);
    }
  });

  it("concurrent starts join one process", async () => {
    await Promise.all([agent.start(), agent.start()]);
    expect(children).toHaveLength(1);
  });

  it("does not send repository work before startup is ready", async () => {
    configure = child => { child.holdPing = true; };
    const started = agent.start();
    const opened = agent.request("open_local", { repo_id: "one", path: "/one" });
    void started.catch(() => {}); void opened.catch(() => {});
    await new Promise<void>(resolve => setImmediate(resolve));
    expect(children[0].frames.map(frame => frame.method)).toEqual(["ping"]);
    children[0].holdPing = false; children[0].answer(children[0].frames[0]);
    await Promise.all([started, opened]);
  });

  it("an explicit repository retry starts a fresh process after failed startup", async () => {
    const notifications = vi.fn();
    agent.on("notification", notifications);
    configure = child => { child.holdPing = true; };
    const failed = expect(agent.start()).rejects.toThrow("Native agent exited");
    await new Promise<void>(resolve => setImmediate(resolve));
    children[0].kill("SIGKILL");
    await failed;
    expect(notifications).not.toHaveBeenCalledWith("agent/ready", expect.anything());
    configure = () => {};
    await expect(agent.request("open_local", { repo_id: "one", path: "/one" })).resolves.toMatchObject({ repo_id: "one", native_session_id: expect.any(String) });
    expect(notifications).toHaveBeenCalledWith("agent/ready", {});
  });

  it("signal crash restores repository identity before later reads", async () => {
    await agent.start();
    await agent.request("open_local", { repo_id: "one", path: "/one" });
    children[0].exit(null, "SIGKILL"); children[0].close();
    await vi.waitFor(() => expect(children).toHaveLength(2));
    await expect(agent.request("read_text", { repo_id: "one", path: "weights.txt" })).resolves.toEqual({ content: "Recovered native content" });
    expect(children[1].frames.filter(frame => frame.method === "open_local").map(frame => frame.params)).toEqual([{ repo_id: "one", path: "/one" }]);
  });

  it("restart waits for old process streams to close", async () => {
    await agent.start();
    children[0].exit(1, null);
    await new Promise<void>(resolve => setImmediate(resolve));
    expect(children).toHaveLength(1);
    children[0].close();
    await vi.waitFor(() => expect(children).toHaveLength(2));
  });

  for (const [method, params] of [
    ["open_local", { repo_id: "one", path: "/one" }],
    ["open_url", { repo_id: "one", url: "s3://fixture/repository" }],
  ] as const) it(`${method} explicitly recovers an exhausted automatic restart budget`, async () => {
    const notifications = vi.fn(); agent.on("notification", notifications);
    const first = await agent.request(method, params) as { native_session_id: string };
    children[0].kill("SIGKILL");
    await vi.waitFor(() => expect(children).toHaveLength(2));
    await agent.request("read_text", { repo_id: "one", path: "note.txt" });
    children[1].kill("SIGKILL");
    await expect(agent.start()).rejects.toThrow("stopped repeatedly");
    await expect(agent.request("read_text", { repo_id: "one", path: "note.txt" })).rejects.toThrow("stopped repeatedly");
    expect(children).toHaveLength(2);
    expect(notifications).toHaveBeenCalledWith("agent/failed", expect.objectContaining({ message: expect.stringContaining("stopped repeatedly") }));
    const replacement = await agent.request(method, params) as { native_session_id: string };
    expect(replacement.native_session_id).not.toBe(first.native_session_id);
    await expect(agent.request("read_text", { repo_id: "one", path: "note.txt" })).resolves.toEqual({ content: "Recovered native content" });
  });

  it("an explicit reopen waiting on old pipes can reset the restart budget after they close", async () => {
    await agent.request("open_local", { repo_id: "one", path: "/one" });
    children[0].kill("SIGKILL");
    await vi.waitFor(() => expect(children).toHaveLength(2));
    await agent.request("read_text", { repo_id: "one", path: "note.txt" });
    children[1].exit(null, "SIGKILL");
    const reopening = agent.request("open_local", { repo_id: "one", path: "/one" });
    await new Promise<void>(resolve => setImmediate(resolve));
    expect(children).toHaveLength(2);
    children[1].close();
    await expect(reopening).resolves.toMatchObject({ repo_id: "one", native_session_id: expect.any(String) });
    expect(children).toHaveLength(3);
  });

  it("a closed repository is not restored on a later start", async () => {
    await agent.start();
    await agent.request("open_local", { repo_id: "one", path: "/one" });
    await agent.request("close", { repo_id: "one" });
    await agent.shutdown(); await agent.start();
    expect(children[1].frames.some(frame => frame.method === "open_local")).toBe(false);
  });

  it("failed repository recovery leaves a sibling usable and reports its identity", async () => {
    await agent.start();
    await agent.request("open_local", { repo_id: "one", path: "/one" });
    await agent.request("open_local", { repo_id: "two", path: "/two" });
    configure = child => { child.failedRepository = "two"; };
    const notices: Array<{ method: string; params: unknown }> = [];
    agent.on("notification", (method, params) => notices.push({ method, params }));
    children[0].exit(1, null); children[0].close();
    await vi.waitFor(() => expect(children).toHaveLength(2));
    await expect(agent.request("read_text", { repo_id: "one", path: "weights.txt" })).resolves.toEqual({ content: "Recovered native content" });
    await expect(agent.request("read_text", { repo_id: "two", path: "weights.txt" })).rejects.toThrow("Repository was removed");
    expect(notices).toContainEqual({ method: "repo/reopen_failed", params: expect.objectContaining({ repo_id: "two", message: "Repository was removed" }) });
  });

  it("one blocked recovery does not block another repository", async () => {
    await agent.start();
    await agent.request("open_local", { repo_id: "one", path: "/one" });
    await agent.request("open_local", { repo_id: "two", path: "/two" });
    configure = child => { child.holdOpen = "one"; };
    children[0].kill("SIGKILL");
    await vi.waitFor(() => expect(children[1]?.frames.some(frame => frame.method === "open_local" && frame.params.repo_id === "one")).toBe(true));
    await expect(agent.request("read_text", { repo_id: "two" })).resolves.toEqual({ content: "Recovered native content" });
    children[1].holdOpen = undefined;
    children[1].answer(children[1].frames.find(frame => frame.method === "open_local" && frame.params.repo_id === "one")!);
    await agent.start();
  });

  it("close during recovery revokes the desired repository and drains its replay", async () => {
    await agent.start();
    await agent.request("open_local", { repo_id: "one", path: "/one" });
    configure = child => { child.holdOpen = "one"; };
    children[0].kill("SIGKILL");
    await vi.waitFor(() => expect(children[1]?.frames.some(frame => frame.method === "open_local")).toBe(true));
    const closing = agent.request("close", { repo_id: "one" });
    children[1].holdOpen = undefined;
    children[1].answer(children[1].frames.find(frame => frame.method === "open_local")!);
    await closing;
    expect(children[1].repositories.has("one")).toBe(false);
    await agent.shutdown(); await agent.start();
    expect(children[2].frames.some(frame => frame.method === "open_local")).toBe(false);
  });

  it("shutdown joins stdio closure and a waiting start cannot resurrect the process", async () => {
    await agent.start();
    children[0].exit(1, null);
    const restarting = agent.start();
    const stopped = agent.shutdown();
    const rejected = expect(restarting).rejects.toThrow("stopped during startup");
    let drained = false;
    void stopped.then(() => { drained = true; });
    await new Promise<void>(resolve => setImmediate(resolve));
    expect(drained).toBe(false);
    children[0].close();
    await Promise.all([stopped, rejected]);
    expect(children).toHaveLength(1);
  });

  it("keeps physical local editing available while revoking native file operations", async () => {
    const provider = new LocalProvider(agent);
    try {
      await agent.start();
      expect((await provider.capabilities("one")).canEdit).toBe(false);
      await agent.request("open_local", { repo_id: "one", path: "/one" });
      expect(await provider.capabilities("one")).toMatchObject({ canEdit: true, canHydrate: true, canMaterialize: true });
      children[0].exit(1, null);
      expect(provider.nativeSession("one")).toBeNull();
      expect(await provider.capabilities("one")).toMatchObject({ canEdit: true, canWatch: true, canHydrate: false, canMaterialize: false, canForge: false });
    } finally { provider.dispose(); }
  });

  it("requires the complete capture and materialization method set", async () => {
    configure = child => { child.methods = child.methods.filter(method => method !== "file_close"); };
    const provider = new LocalProvider(agent);
    try {
      await agent.start();
      await agent.request("open_local", { repo_id: "one", path: "/one" });
      expect(await provider.capabilities("one")).toMatchObject({ canHydrate: true, canMaterialize: false });
    } finally { provider.dispose(); }
  });

  it("SDK URL snapshots keep native reading identity without advertising physical-worktree mutations", async () => {
    const provider = new LocalProvider(agent);
    try {
      await agent.start();
      await agent.request("open_url", { repo_id: "remote", url: "crab://fixture-bucket/one" });
      expect(provider.nativeSession("remote")).toEqual(expect.any(String));
      expect(await provider.capabilities("remote")).toMatchObject({ canEdit: false, canWatch: false, canMaterialize: false, canHydrate: false, canExec: false, canTrash: false });
    } finally { provider.dispose(); }
  });

  it("reopening in the same process replaces the native repository session", async () => {
    await agent.start();
    await agent.request("open_local", { repo_id: "one", path: "/one" });
    const original = agent.repositorySession("one");
    await agent.request("open_local", { repo_id: "one", path: "/one" });
    expect(agent.repositorySession("one")).not.toBe(original);
  });

  it("a failed explicit reopen leaves its former native session unavailable", async () => {
    await agent.start();
    await agent.request("open_local", { repo_id: "one", path: "/one" });
    children[0].failedRepository = "one";
    await expect(agent.request("open_local", { repo_id: "one", path: "/one" })).rejects.toThrow("Repository was removed");
    expect(agent.repositorySession("one")).toBeNull();
  });
});
