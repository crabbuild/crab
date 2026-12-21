import { mkdtemp, readFile, rm, stat } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { expect, it, vi } from "vitest";
import { attachmentStore } from "../services/agent-attachments";
import { fileBufferKey } from "../src/hooks/useFileBuffer";
import { AgentComposerStore, combineSnapshots, fileSnapshot, maxContext } from "../src/lib/agent-composer";
import { diffSnapshot } from "../src/lib/agent-diff";
import { fileBuffers } from "../src/lib/file-buffer-store";

const repo = { repo_id: "r", path: "/repo", label: "repo", is_remote: false, native_session_id: null, url: "", cache_dir: "", openedAt: 1 };

it("previews the unsaved buffer and keeps the approved snapshot stable during further edits", async () => {
  const store = new AgentComposerStore(repo);
  const key = fileBufferKey(repo, "current.ts");
  const release = fileBuffers.subscribe(key, () => {});
  try {
    fileBuffers.edit(key, "draft");
    await store.open(() => fileSnapshot(repo, "current.ts"));
    fileBuffers.edit(key, "changed");
    expect(store.snapshot().items).toEqual([{ repository: "repo", label: "current.ts · unsaved", path: "current.ts", text: "draft" }]);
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
