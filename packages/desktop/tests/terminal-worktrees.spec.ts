import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterEach, beforeEach, expect, it } from "vitest";
import { checkRemoval, compareStorage, previewIntegration, selectedPatch, liveChanges, reviewCheckout, worktreeStates } from "../services/terminal-worktrees";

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

it("reports committed, staged, modified and new paths from the selected worktree", async () => {
  const base = git("rev-parse", "HEAD");
  writeFileSync(path.join(root, "parent-only"), "local");
  writeFileSync(path.join(tree, "added\tfile"), "committed\n");
  git("-C", tree, "add", ".");
  git("-C", tree, "commit", "-qm", "agent");
  writeFileSync(path.join(tree, "added\tfile"), "changed\n");
  writeFileSync(path.join(tree, "new"), "two\nlines");
  writeFileSync(path.join(tree, "binary"), Buffer.from([0, 1]));
  git("-C", tree, "rm", "-q", ".gitignore");
  const result = await liveChanges(tree, base);
  expect(result.committed).toEqual([{ path: "added\tfile", code: "A", added: 1, deleted: 0 }]);
  expect(result.edits).toMatchObject([
    { path: ".gitignore", code: "D ", added: 0, deleted: 1 },
    { path: "added\tfile", code: " M", added: 1, deleted: 1 },
    { path: "binary", code: "??" },
    { path: "new", code: "??", added: 2, deleted: 0 },
  ]);
  expect(result.edits[2].added).toBeUndefined();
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
  expect(result.working).toEqual([{ path: "image", kind: "lfs", size: 34, hash }, { path: "model", kind: "crab", size: 123456789, hash }]);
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

it("transfers only the approved staged patch and rejects intervening edits", async () => {
  const selection = { head: git("rev-parse", "HEAD"), staged: true, file: ".gitignore" };
  const put = (text: string) => writeFileSync(path.join(root, ".gitignore"), text);
  put("first\n");
  git("add", ".gitignore");
  const patch = await selectedPatch(root, selection);
  put("second\n");
  git("add", ".gitignore");
  const destination = { cwd: tree, branch: "topic", patch };
  await expect(selectedPatch(root, selection, destination)).rejects.toThrow("changed");
  put("first\n");
  git("add", ".gitignore");
  put("third\n");
  await selectedPatch(root, selection, destination);
  expect(readFileSync(path.join(tree, ".gitignore"), "utf8")).toBe("first\n");
  expect(git("show", ":.gitignore")).toBe("first");
  expect(readFileSync(path.join(root, ".gitignore"), "utf8")).toBe("third\n");
});

it("compares three local pointer versions without treating broken pointers as valid", async () => {
  const name = "image.bin";
  const put = (text: string) => writeFileSync(path.join(root, name), text);
  const hash = "f".repeat(64);
  put("version https://git-lfs.github.com/spec/v1\noid sha256:" + hash + "\nsize 24\n");
  git("add", name);
  git("commit", "-qm", "lfs");
  put("version https://crab.build/spec/v1\nfile-hash " + hash + "\nsize 80\n");
  git("add", name);
  put("version https://crab.build/spec/v1\nfile-hash missing\nsize 80\n");
  expect(await compareStorage(root, name)).toMatchObject({
    head: { kind: "lfs", hash, size: 24 }, index: { kind: "crab", hash, size: 80 },
    working: { kind: "crab", valid: false }, transferBytes: null,
  });
});

it("diagnoses large Git blobs and pointer replacements without reading or hydrating their content", async () => {
  writeFileSync(path.join(tree, "asset"), "version https://git-lfs.github.com/spec/v1\noid sha256:" + "1".repeat(64) + "\nsize 55\n");
  git("-C", tree, "add", "asset");
  git("-C", tree, "commit", "-qm", "pointer");
  const base = git("-C", tree, "rev-parse", "HEAD");
  writeFileSync(path.join(tree, "asset"), Buffer.alloc(10 * 1024 * 1024));
  writeFileSync(path.join(tree, "bad pointer"), "version https://crab.build/spec/v1\nsize 32\n");
  git("-C", tree, "add", ".");
  git("-C", tree, "commit", "-qm", "tracking changes");
  const head = git("-C", tree, "rev-parse", "HEAD");
  const { warnings, lineStats } = await reviewCheckout(tree, base, head);
  expect(lineStats).toEqual([{ path: "bad pointer", added: 2, deleted: 0 }]);
  expect(warnings).toEqual([
    { path: "asset", message: "Pointer replaced by Git content", committed: true },
    { path: "asset", message: "Large Git blob · check LFS/Xet tracking", committed: true },
    { path: "bad pointer", message: "Malformed Crab/Xet pointer", committed: true },
  ]);
});

it("previews only the picked commit against a diverged destination and predicts conflicts without changing the index", async () => {
  function commit(dir: string, file: string, value: string) {
    writeFileSync(path.join(dir, file), value);
    git("-C", dir, "add", file);
    git("-C", dir, "commit", "-qm", file);
    return git("-C", dir, "rev-parse", "HEAD");
  }
  commit(tree, "earlier", "first");
  const tip = commit(tree, "picked", "second");
  const target = commit(root, "other", "third");
  const pick = await previewIntegration(root, target, tip, true);
  expect(pick.paths).toEqual(["picked"]);
  expect(pick.patch).toContain("+second");
  expect((await previewIntegration(root, target, tip, false)).paths).toEqual(["earlier", "picked"]);
  git("cherry-pick", tip);
  expect(git("write-tree")).toBe(pick.tree);
  const moved = commit(root, "earlier", "conflict");
  await expect(previewIntegration(root, moved, tip, false)).rejects.toThrow(/conflicts.*earlier/);
  expect(git("status", "--porcelain")).toBe("");
  expect(git("rev-parse", "HEAD")).toBe(moved);
});
