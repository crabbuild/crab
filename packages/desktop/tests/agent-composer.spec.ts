import { mkdtemp, readFile, rm, stat } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { expect, it, vi } from "vitest";
import { attachmentStore } from "../services/agent-attachments";
import { fileBufferKey } from "../src/hooks/useFileBuffer";
import { applyTemplate, templates, declarationEnd, sensitive, sources, suggested } from "../src/lib/agent-context";
import { DeliveryQueue } from "../services/terminal-delivery";
import { origin, reusable, AgentComposerStore, combineSnapshots, fileSnapshot, maxContext } from "../src/lib/agent-composer";
import { diffSnapshot } from "../src/lib/agent-diff";
import { fileBuffers } from "../src/lib/file-buffer-store";

const repo = { repo_id: "r", path: "/repo", label: "repo", is_remote: false, native_session_id: null, url: "", cache_dir: "", openedAt: 1 };

it("remembers direct launches only for the same local checkout and provider", () => {
  const values = new Map<string, string>();
  vi.stubGlobal("localStorage", {
    getItem: values.get.bind(values), setItem: values.set.bind(values), removeItem: values.delete.bind(values),
  });
  try {
    const original = new AgentComposerStore(repo);
    expect(original.directLaunch("codex")).toBe(false);
    original.setDirectLaunch("codex", true);
    const reopened = new AgentComposerStore({ ...repo, repo_id: "new" });
    expect(reopened.directLaunch("codex")).toBe(true);
    expect(reopened.directLaunch("claude")).toBe(false);
    expect(new AgentComposerStore({ ...repo, path: "/other" }).directLaunch("codex")).toBe(false);
    reopened.setDirectLaunch("codex", false);
    expect(original.directLaunch("codex")).toBe(false);
  } finally {
    vi.unstubAllGlobals();
  }
});

it("previews the unsaved buffer and keeps the approved snapshot stable during further edits", async () => {
  const store = new AgentComposerStore(repo);
  const key = fileBufferKey(repo, "current.ts");
  const release = fileBuffers.subscribe(key, () => {});
  try {
    fileBuffers.edit(key, "draft");
    await store.open(() => fileSnapshot(repo, "current.ts"));
    fileBuffers.edit(key, "changed");
    expect(store.snapshot().items).toEqual([{ [origin]: { id: "r", root: "/repo", file: true }, repository: "repo", label: "current.ts · unsaved", path: "current.ts", text: "draft" }]);
  } finally {
    fileBuffers.reload(key, "");
    release();
  }
});

it("rejects binary data and counts encoded bytes across the entire context", () => {
  const item = { label: "a", text: "file" };
  expect(combineSnapshots([item], [{ ...item }])).toEqual([item]);
  expect(() => combineSnapshots([item], [{ label: "b", text: "\0" }])).toThrow("Binary");
  expect(() => combineSnapshots([item], [{ label: "b", text: "é".repeat(maxContext / 2) }])).toThrow("512 KiB");
  expect(() => combineSnapshots([], Array.from({ length: 33 }, (_, n) => ({ label: String(n), text: "" })))).toThrow("32 items");
});

it("shares only the hunk intersecting the requested side of a diff", () => {
  const patch = "diff --git a/name b/name\n--- a/name\n+++ b/name\n@@ -1 +1,2 @@\n-a\n+b\n+c\n@@ -15 +16 @@\n-secret\n+private\n";
  const selected = diffSnapshot("name", patch, "working", { side: "additions", start: 2, end: 2 });
  expect(selected.text).toBe("@@ -1,1 +1,2 @@\n-a\n+b\n+c\n");
  expect(() => diffSnapshot("name", patch, "working", { side: "deletions", start: 2, end: 2 })).toThrow("changed hunk");
});

it("restricts attachment permissions and expires shared copies", async () => {
  const profile = await mkdtemp(path.join(tmpdir(), "agent-context-"));
  vi.useFakeTimers();
  try {
    const write = attachmentStore(profile);
    const data = JSON.stringify([{ label: "private", text: "data" }]);
    const file = await write(data);
    expect(await readFile(file, "utf8")).toBe(data);
    if (process.platform !== "win32") {
      expect((await stat(file)).mode & 0o777).toBe(0o600);
      expect((await stat(path.dirname(file))).mode & 0o777).toBe(0o700);
    }
    await expect(write("[]".repeat(maxContext))).rejects.toThrow("512 KiB");
    vi.setSystemTime(Date.now() + 25 * 3600000);
    await vi.advanceTimersByTimeAsync(3600000);
    await vi.waitFor(async () => { await expect(stat(file)).rejects.toMatchObject({ code: "ENOENT" }); });
  } finally {
    vi.useRealTimers();
    await rm(profile, { recursive: true, force: true });
  }
});

it("keeps unrelated hunks out when a selection crosses gutters after an insertion", () => {
  const patch = "diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1,0 +1,20 @@\n" + "+extra\n".repeat(20) +
    "@@ -50 +70 @@\n-old\n+intended\n@@ -60 +80 @@\n-old\n+unrelated\n";
  for (const side of ["deletions", "additions"] as const) {
    const forward = side === "deletions";
    const snapshot = diffSnapshot("a", patch, "working", { side, endSide: forward ? "additions" : "deletions",
      start: forward ? 50 : 70, end: forward ? 70 : 50 });
    expect(snapshot.text).toBe("@@ -50,1 +70,1 @@\n-old\n+intended\n");
  }
});

it("never retargets the previous draft on a failed or incompatible follow-up", async () => {
  const store = new AgentComposerStore(repo);
  await store.open(() => ({ label: "a", text: "draft" }), true, { instruction: "first", target: "A" });
  const { items, instructions, target } = store.snapshot();
  for (const text of ["x".repeat(maxContext), "other task"]) {
    await store.open(() => ({ label: "b", text }), true, { instruction: "second", target: "B" });
    expect(store.snapshot()).toMatchObject({ items, instructions, target, error: expect.any(String) });
  }
});

it("keeps a parallel draft intact when a follow-up would switch its destination", async () => {
  const store = new AgentComposerStore(repo);
  store.set({ instructions: ["", ""] });
  await store.open(() => ({ label: "edit", text: "patch" }), true, { target: "A" });
  expect(store.snapshot()).toMatchObject({ instructions: ["", ""], items: [], target: "", error: expect.any(String) });
});

it("reuses reference material without routing a task to a reply or starting at a stale PR head", async () => {
  const store = new AgentComposerStore(repo);
  await store.open(() => ({ label: "a", text: "comment", reviewHead: "abc" }), true, { instruction: "reply", target: "", replyKey: "thread" });
  const saved = reusable(store.snapshot().items);
  store.newTask();
  await store.open(() => saved, false);
  expect(store.snapshot()).toMatchObject({ items: [{ revision: "abc" }], reply: undefined, instructions: [""], target: "" });
  expect(store.snapshot().items[0].reviewHead).toBeUndefined();
});

it("preserves distinct origins for same-name checkouts without sharing their absolute paths", () => {
  const item = { repository: "repo", path: "a", label: "a", text: "identical" };
  const items = combineSnapshots([{ ...item, [origin]: { id: "a", root: "/first/repo" } }],
    [{ ...item, [origin]: { id: "b", root: "/second/repo" } }]);
  const shared = sources(items, "/first/repo", "repo");
  expect(JSON.parse(JSON.stringify(shared))).toEqual([item, { ...item, repository: "repo (2)" }]);
});

it("separates message retrieval from the agent's acknowledgement of one context", () => {
  const queue = new DeliveryQueue();
  const first = queue.send("one");
  const second = queue.send("two");
  queue.receive();
  const token = "context-" + crypto.randomUUID();
  queue.ack(token);
  expect(queue.status).toMatchObject({ contextReads: [token], deliveries: [
    { id: first.id, receivedAt: expect.any(Number) }, { id: second.id, receivedAt: expect.any(Number) },
  ] });
});

it("switches templates without accumulating instructions or replacing edited text", () => {
  const task = applyTemplate("Use the current branch.", templates.Review);
  expect(applyTemplate(task, templates.Fix)).toBe(templates.Fix + " Use the current branch.");
  expect(applyTemplate(task, templates.Review)).toBe(task);
  const edited = task.replace("bugs", "security issues");
  expect(applyTemplate(edited, templates.Explain)).toBe(templates.Explain + " " + edited);
});

it("offers related tests, imports, callers and local edits", () => {
  const paths = ["x.ts", "x.test.ts", "util.ts", "caller.js", "edited.md"];
  expect(suggested(paths, { path: paths[0], label: "x", text: "import { foo } from './util'" },
    ["caller.js"], ["edited.md"])).toEqual(paths.slice(1));
});

it("captures complete nested definitions up to their closing brace or dedent", () => {
  expect(declarationEnd(["class C {", "  method() {", "  }", "}", "other()"], 0, false)).toBe(3);
  expect(declarationEnd(["def x():", "  if True:", "    return 42", "other()"], 0, true)).toBe(2);
});

it("warns on sensitive paths, configuration entries and key material without flagging ordinary code", () => {
  expect(sensitive({ label: ".env.local", text: "" })).toBe(true);
  expect(sensitive({ label: "settings", text: "API_KEY=example-only" })).toBe(true);
  expect(sensitive({ label: "log", text: "-----BEGIN PRIVATE KEY-----" })).toBe(true);
  expect(sensitive({ label: "a.ts", text: "export const x = 42" })).toBe(false);
});

it("opens a chat reply without redirecting an existing draft to another agent", async () => {
  const store = new AgentComposerStore(repo);
  await store.open(undefined, true, { target: "first" });
  expect(store.snapshot().target).toBe("first");
  store.set({ instructions: ["keep this"], open: false });
  await store.open(undefined, true, { target: "second" });
  expect(store.snapshot()).toMatchObject({ target: "first", instructions: ["keep this"], error: expect.stringContaining("draft") });
});
