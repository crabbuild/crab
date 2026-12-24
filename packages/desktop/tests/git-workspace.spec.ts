import { afterEach, beforeEach, expect, it } from "vitest";
import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { GitWorkspace } from "../services/git-workspace";
import { LocalProvider } from "../services/local-provider";
import { EventEmitter } from "node:events";
import type { Agent } from "../services/agent";

let root: string;
let workspace: GitWorkspace;
const git = (...args: string[]) => execFileSync("git", args, { cwd: root, encoding: "utf8" }).trim();
const put = (value: string) => writeFileSync(join(root, "test.txt"), value);

beforeEach(() => {
  root = mkdtempSync(join(tmpdir(), "crab-recovery-"));
  workspace = new GitWorkspace(root);
  git("init", "-q", "-b", "main");
  git("config", "user.name", "Test");
  git("config", "user.email", "test@example.invalid");
  git("config", "commit.gpgsign", "false");
  put("base");
  git("add", ".");
  git("commit", "-qm", "First");
});

afterEach(() => rmSync(root, { recursive: true, force: true }));

it("restores tracked edits across restart without changing the index, stash or untracked files", async () => {
  put("staged");
  git("add", ".");
  put("working");
  writeFileSync(join(root, "private"), "untracked");
  await workspace.checkpoint("discard");
  git("restore", "test.txt");
  const reopened = new GitWorkspace(root);
  const [point] = await reopened.checkpoints();
  expect(await reopened.compare(point.ref)).toEqual([{ status: "M", path: "test.txt" }]);
  expect(git("ls-tree", "--name-only", point.sha)).toBe("test.txt");
  await reopened.restore(point.ref, "test.txt");
  expect(readFileSync(join(root, "test.txt"), "utf8")).toBe("working");
  expect(git("show", ":test.txt")).toBe("staged");
  expect(git("stash", "list")).toBe("");
  expect(await reopened.compare(point.ref, (await reopened.checkpoints())[0].ref)).toHaveLength(1);
});

it("checkpoints the clean tip after an edit is reverted outside Git", async () => {
  put("manual edit");
  put("base");
  utimesSync(join(root, "test.txt"), 1, 1);
  await workspace.checkpoint("merge");
  expect(await workspace.checkpoints()).toMatchObject([{ sha: git("rev-parse", "HEAD"), reason: "merge" }]);
});

it("saves conflict markers before agent launch without resolving the index or adding private files", async () => {
  git("switch", "-qc", "topic");
  put("incoming");
  git("commit", "-qam", "incoming");
  git("switch", "-q", "main");
  put("ours");
  git("commit", "-qam", "ours");
  expect(() => git("merge", "topic")).toThrow();
  const stages = git("ls-files", "--unmerged");
  const markers = readFileSync(join(root, "test.txt"), "utf8");
  writeFileSync(join(root, "private"), "untracked");
  await workspace.checkpoint("agent");
  const [point] = await workspace.checkpoints();
  expect(git("ls-tree", "--name-only", point.sha)).toBe("test.txt");
  expect(git("show", point.sha + ":test.txt")).toBe(markers.trim());
  expect(git("ls-files", "--unmerged")).toBe(stages);
  expect(readFileSync(join(root, "test.txt"), "utf8")).toBe(markers);
});

it("retains deleted branch tips in their owning worktree", async () => {
  const path = join(root, "second");
  git("worktree", "add", "-qb", "feature/test", path);
  git("-C", path, "commit", "--allow-empty", "-qm", "second");
  const tip = git("rev-parse", "feature/test");
  git("worktree", "remove", path);
  await workspace.checkpoint("delete", "feature/test");
  git("branch", "-D", "feature/test");
  const [point] = await workspace.checkpoints();
  expect(point).toMatchObject({ sha: tip, branch: "feature/test" });
  git("worktree", "add", "-q", "--detach", path, point.sha);
  expect(await new GitWorkspace(path).checkpoints()).toEqual([]);
  expect(git("-C", path, "rev-parse", "HEAD")).toBe(tip);
});

it("previews local push and checkout risks without switching or changing the index", async () => {
  git("update-ref", "refs/remotes/origin/main", "HEAD");
  git("branch", "previous");
  put("next");
  writeFileSync(join(root, "weights"), "version https://crab.build/spec/v1\nfile-hash " + "a".repeat(64) + "\nsize 1000000\n");
  git("add", ".");
  git("commit", "-qm", "Update");
  const preview = await workspace.preview("push", "main", "origin");
  expect(preview).toMatchObject({ hydration: 1000000, paths: ["test.txt", "weights"], large: 1 });
  expect(preview.commits[0]).toContain("Update");
  put("unsafe");
  const result = await workspace.preview("checkout", "previous", "origin");
  expect(result.warnings.length).toBeGreaterThan(0);
  expect(git("show", ":test.txt")).toBe("next");
  expect(readFileSync(join(root, "test.txt"), "utf8")).toBe("unsafe");
});

it("uses the upstream destination for Crab and the explicit branch for Git", async () => {
  git("config", "branch.main.merge", "refs/heads/published");
  git("update-ref", "refs/remotes/backup/published", "HEAD");
  git("commit", "--allow-empty", "-qm", "Next");
  const publish = await workspace.preview("publish", "HEAD", "backup");
  expect(publish.target).toBe("backup/published");
  expect(publish.commits).toHaveLength(1);
  const push = await workspace.preview("push", "main", "backup");
  expect(push.target).toBe("backup/main");
  expect(push.base).toBe("");
  expect(push.commits).toHaveLength(1);
});

it("previews a unique remote checkout without creating the branch", async () => {
  git("remote", "add", "origin", ".");
  git("update-ref", "refs/remotes/origin/topic", "HEAD");
  const preview = await workspace.preview("checkout", "topic", "origin");
  expect(preview.tip).toBe(git("rev-parse", "HEAD"));
  expect(git("branch", "--list", "topic")).toBe("");
});

it("reports why a manual checkpoint cannot be saved on an unborn branch", async () => {
  git("switch", "--orphan", "new");
  await expect(workspace.checkpoint("manual")).rejects.toThrow("Commit once");
  await workspace.checkpoint("agent");
  expect(await workspace.checkpoints()).toEqual([]);
});

it("rejects a push if HEAD changed during review", async () => {
  const agent = Object.assign(new EventEmitter(), { worktreePath: () => root, repositorySession: () => "current" });
  const provider = new LocalProvider(agent as unknown as Agent);
  const preview = await workspace.preview("push", "main", "origin");
  git("commit", "--allow-empty", "-qm", "Moved");
  await expect(provider.request("git_push_branch", { repo_id: "test", branch: "main", preview })).rejects.toThrow("branch moved");
});

it("refuses to replace an untracked file with checkpoint data", async () => {
  await workspace.checkpoint("manual");
  const [saved] = await workspace.checkpoints();
  git("rm", "--cached", "test.txt");
  put("new");
  await expect(workspace.restore(saved.ref, "test.txt")).rejects.toThrow("untracked");
  expect(readFileSync(join(root, "test.txt"), "utf8")).toBe("new");
});

it("reports Git's own result when Git exits before reading its input", async () => {
  // Too large to buffer, so the write always outlives these commands.
  const unread = "x".repeat(8 * 1024 * 1024);
  await expect(workspace["run"](["--version"], unread)).resolves.toBeDefined();
  await expect(workspace["run"](["rev-parse", "--verify", "missing"], unread)).rejects.toThrow("Needed a single revision");
});
