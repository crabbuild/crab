import { execFile } from "node:child_process";
import { constants, open, lstat, readFile, realpath } from "node:fs/promises";
import path from "node:path";
import { promisify } from "node:util";
import { pointerMetadata, checkoutSnapshot, type WorkingFile } from "./terminal-checkpoints";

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

function localPath(file: string) {
  if (!file || path.isAbsolute(file) || file.includes("\\") || file.split("/").some(piece => !piece || piece === ".." || piece === ".")) {
    throw new Error("Choose a repository-relative file");
  }
}

// Read the pointer blobs themselves. A comparison must not smudge content or
// download missing objects, even for a partially cloned repository.
export async function compareStorage(root: string, file: string) {
  localPath(file);
  async function blob(index: boolean) {
    const row = await git(root, "--literal-pathspecs", ...(index ? ["ls-files", "--stage", "-z"] : ["ls-tree", "-z", "HEAD"]), "--", file);
    if (!row) return null;
    if (row.split("\0").length !== 2 || row.slice(row.indexOf("\t") + 1, -1) !== file) throw new Error("Choose a single resolved file");
    const id = row.split(" ")[index ? 1 : 2].split("\t")[0];
    const size = Number(await git(root, "cat-file", "-s", id));
    if (size > 4096) return { kind: "git", size };
    return pointerMetadata(Buffer.from(await git(root, "cat-file", "blob", id)));
  }
  const [head, index] = await Promise.all([blob(false), blob(true)]);
  const target = path.resolve(root, file);
  let working = null;
  try {
    if (await realpath(target) !== path.join(await realpath(root), file)) throw new Error("Cannot inspect a symbolic link");
    const handle = await open(target, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
    try {
      const stat = await handle.stat();
      if (!stat.isFile()) throw new Error("Choose a regular file");
      const buffer = Buffer.alloc(4097);
      const { bytesRead } = await handle.read(buffer);
      working = bytesRead > 4096 ? { kind: "content", size: stat.size } : pointerMetadata(buffer.subarray(0, bytesRead));
    } finally { await handle.close(); }
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code !== "ENOENT") throw error;
  }
  return { path: file, head, index, working, transferBytes: null };
}

export interface PatchSelection { head: string; staged: boolean; file?: string }
export async function selectedPatch(root: string, selection: PatchSelection, apply?: { cwd: string; branch: string; patch: string }) {
  const { head, staged, file } = selection;
  if (file !== undefined) localPath(file);
  if (!file && !staged) throw new Error("Select a changed file");
  if (!/^(?:[a-f0-9]{40}|[a-f0-9]{64})$/.test(head) || (await git(root, "rev-parse", "HEAD")).trim() !== head) {
    throw new Error("The source branch moved. Review the patch again.");
  }
  const patch = await git(root, "--literal-pathspecs", "diff", "--no-ext-diff", "--no-textconv", "--no-renames", "--full-index",
    ...(staged ? ["--cached"] : []), head, "--", ...(file ? [file] : []));
  if (!patch || Buffer.byteLength(patch) > 65536 || /^(?:Binary files |diff --cc |Submodule )/m.test(patch) || patch.includes("\ufffd")) {
    throw new Error("Select a tracked text change up to 64 KiB. Stage new files first.");
  }
  if (apply) {
    // Recompute the reviewed patch and verify the fresh destination. Never
    // accept arbitrary patch text or apply it in the user's parent checkout.
    const tree = (await worktreeStates(root, async () => [])).find(item => item.path === apply.cwd);
    if (patch !== apply.patch || !tree || tree.protectedTree || tree.head !== head || tree.branch !== apply.branch ||
      await realpath(root) === tree.path || await git(tree.path, "status", "--porcelain", "-z")) {
      throw new Error("Patch or target changed. Review again.");
    }
    const process = execute("git", ["apply", "--whitespace=nowarn", "-"], { cwd: tree.path, timeout: 15000 });
    process.child.stdin?.on("error", () => { /* git apply reports rejection through its exit status. */ });
    process.child.stdin?.end(patch);
    await process;
  }
  return patch;
}
