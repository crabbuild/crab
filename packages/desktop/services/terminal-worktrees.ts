import { execFile } from "node:child_process";
import { lstat, readFile, realpath } from "node:fs/promises";
import path from "node:path";
import { promisify } from "node:util";
import { checkoutSnapshot, type WorkingFile } from "./terminal-checkpoints";

const execute = promisify(execFile);
async function git(cwd: string, ...args: string[]) {
  const { stdout } = await execute("git", ["--no-optional-locks", ...args], {
    cwd, timeout: 15000, maxBuffer: 8 * 1024 * 1024, env: { ...process.env, GIT_NO_LAZY_FETCH: "1" },
  });
  return stdout;
}

export interface RemovalTarget { head: string; branch: string; target: string; }

export async function worktreeStates(root: string, terminals: () => Promise<string[]>) {
  const listing = await git(root, "worktree", "list", "--porcelain", "-z");
  const target = (await git(root, "rev-parse", "--verify", "HEAD")).trim();
  const merged = new Set((await git(root, "for-each-ref", "--merged=" + target, "--format=%(objectname)", "refs/heads")).split("\n"));
  const current = await realpath(root);
  const paths = await Promise.all((await terminals()).map(dir => realpath(dir).catch(() => path.resolve(dir))));
  return listing.split("\0\0").filter(Boolean).map((row, index) => {
    const fields = row.split("\0");
    const field = (key: string) => fields.find(s => s.startsWith(key + " "))?.slice(key.length + 1) ?? "";
    const dir = field("worktree");
    const head = field("HEAD");
    const branch = field("branch").replace(/^refs\/heads\//, "");
    const active = paths.some(cwd => cwd === dir || cwd.startsWith(dir + path.sep));
    const protectedTree = !index || dir === current || fields.some(s => /^(locked|prunable|bare)( |$)/.test(s));
    return { path: dir, branch, head, target, active, protectedTree, merged: !!branch && !!head && merged.has(head) };
  });
}

export async function checkRemoval(root: string, dir: string, terminals: () => Promise<string[]>,
  force: boolean, expected?: RemovalTarget) {
  const tree = (await worktreeStates(root, terminals)).find(row => row.path === dir);
  if (!tree || tree.protectedTree || await realpath(dir) !== dir) throw new Error("Select an unlocked linked worktree.");
  if (tree.active) throw new Error("Stop the active terminal or agent in this worktree before removing it.");
  if (expected && (force || !tree.merged || tree.target !== expected.target ||
      tree.head !== expected.head || tree.branch !== expected.branch)) throw new Error("Worktree changed. Review cleanup again.");
  if (force) return;
  // Opening a native review creates these two ignored seed files in
  // ensure_desktop_layout. Never exempt a directory or modified settings.
  const status = await git(dir, "status", "--porcelain", "-z", "--ignore-submodules=none", "--ignored", "-uall");
  for (const row of status.split("\0").filter(Boolean)) {
    const seed = row === "!! .crab/desktop/.gitignore" ? "*\n" : row === "!! .crab/desktop/worktrees.json" ? "[]" : null;
    if (seed) {
      const file = path.join(dir, row.slice(3));
      const stat = await lstat(file);
      if (stat.isFile() && stat.size === seed.length && await readFile(file, "utf8") === seed) continue;
    }
    throw new Error("Worktree contains changes or ignored files. Review the files before removal.");
  }
}

export async function reviewCheckout(root: string, base?: string, head?: string) {
  const working: WorkingFile[] = [];
  const snapshot = await checkoutSnapshot(root, working);
  if (!snapshot) throw new Error("Cannot verify working files");
  let added = 0, deleted = 0, binary = 0;
  if (base && head && base !== head) {
    if (![base, head].every(id => /^(?:[a-f0-9]{40}|[a-f0-9]{64})$/.test(id))) throw new Error("Invalid revision");
    const stats = await git(root, "-c", "core.bigFileThreshold=1m", "diff", "--no-ext-diff", "--no-textconv",
      "--no-renames", "--numstat", "-z", base, head, "--");
    for (const row of stats.split("\0").filter(Boolean)) {
      const [plus, minus] = row.split("\t");
      if (plus === "-") binary++;
      else { added += Number(plus); deleted += Number(minus); }
    }
  }
  return { snapshot, working, added, deleted, binary };
}
