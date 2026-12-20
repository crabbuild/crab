import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterEach, beforeEach, expect, it } from "vitest";
import { checkRemoval, reviewCheckout, worktreeStates } from "../services/terminal-worktrees";

let root: string, tree: string;
const git = (...args: string[]) => execFileSync("git", ["-c", "user.name=Test", "-c", "user.email=test@example.invalid",
  "-c", "commit.gpgsign=false", ...args], { cwd: root, encoding: "utf8" }).trim();
const inactive = async () => [] as string[];
beforeEach(() => {
  root = mkdtempSync(path.join(tmpdir(), "crab-tree-"));
  tree = root + " linked";
  git("init", "-q", "--initial-branch=main");
  writeFileSync(path.join(root, ".gitignore"), "cache\n");
  git("add", ".");
  git("commit", "-qm", "base");
  git("worktree", "add", "-qb", "topic", tree);
});
afterEach(() => {
  for (const dir of [tree, root]) rmSync(dir, { recursive: true, force: true });
});

it("refuses active, main and locked trees even with force", async () => {
  await expect(checkRemoval(root, tree, async () => [path.join(tree, "src")], true)).rejects.toThrow("active terminal");
  await expect(checkRemoval(root, root, inactive, true)).rejects.toThrow("unlocked linked");
  git("worktree", "lock", tree);
  await expect(checkRemoval(root, tree, inactive, true)).rejects.toThrow("unlocked linked");
});

it("checks ignored files, merge ancestry and both revisions again after confirmation", async () => {
  const [, target] = await worktreeStates(root, inactive);
  await checkRemoval(root, tree, inactive, false, target);
  writeFileSync(path.join(tree, "cache"), "ignored");
  await expect(checkRemoval(root, tree, inactive, false, target)).rejects.toThrow("ignored files");
  rmSync(path.join(tree, "cache"));
  git("commit", "-qm", "moved", "--allow-empty");
  await expect(checkRemoval(root, tree, inactive, false, target)).rejects.toThrow("changed");
  git("-C", tree, "commit", "-qm", "other", "--allow-empty");
  const [, advanced] = await worktreeStates(root, inactive);
  await expect(checkRemoval(root, tree, inactive, false, advanced)).rejects.toThrow("changed");
});

it("distinguishes a staged rewrite with identical status and bounds large working files", async () => {
  const file = path.join(tree, "partial");
  const snapshot = async () => (await reviewCheckout(tree)).snapshot.files;
  writeFileSync(file, "one");
  git("-C", tree, "add", "partial");
  const [before] = await snapshot();
  writeFileSync(file, "two");
  git("-C", tree, "add", "partial");
  const [after] = await snapshot();
  expect(after.code).toBe(before.code);
  expect(after.fingerprint).not.toBe(before.fingerprint);
  writeFileSync(file, Buffer.alloc(1024 * 1024 + 1));
  expect(await snapshot()).toMatchObject([{ code: "AM", partial: true }]);
});

it("reports the actual pointer sizes for staged and unstaged edits without fetching content", async () => {
  const hash = "a".repeat(64);
  const lfs = "version https://git-lfs.github.com/spec/v1\n" + "oid sha256:" + hash + "\nsize ";
  writeFileSync(path.join(tree, "image"), lfs + "12\n");
  writeFileSync(path.join(tree, "model"), "version https://crab.build/spec/v1\nfile-hash " + hash + "\nsize 123456789\n");
  git("-C", tree, "add", "image", "model");
  writeFileSync(path.join(tree, "image"), lfs + "34\n");
  const result = await reviewCheckout(tree);
  expect(result.working).toEqual([{ path: "image", kind: "lfs", size: 34 }, { path: "model", kind: "crab", size: 123456789 }]);
});

it("permits only pristine native review seeds and preserves other ignored Desktop data", async () => {
  const desktop = path.join(tree, ".crab", "desktop");
  mkdirSync(desktop, { recursive: true });
  writeFileSync(path.join(desktop, ".gitignore"), "*\n");
  writeFileSync(path.join(desktop, "worktrees.json"), "[]");
  await checkRemoval(root, tree, inactive, false);
  writeFileSync(path.join(desktop, "worktrees.json"), "{}");
  await expect(checkRemoval(root, tree, inactive, false)).rejects.toThrow("ignored files");
  writeFileSync(path.join(desktop, "worktrees.json"), "[]");
  writeFileSync(path.join(desktop, "settings.json"), "{}");
  await expect(checkRemoval(root, tree, inactive, false)).rejects.toThrow("ignored files");
});
