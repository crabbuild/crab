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

// Model Git's result without touching the parent index. A cherry-pick
// replays only the delta from the picked commit's own parent.
export async function previewIntegration(root: string, target: string, source: string, pick: boolean) {
  const oid = /^(?:[a-f0-9]{40}|[a-f0-9]{64})$/;
  if (!oid.test(target) || !oid.test(source)) throw new Error("Invalid revision");
  const args = ["merge-tree", "--write-tree", "--name-only", "--no-messages", "-z"];
  if (pick) {
    const parent = (await git(root, "show", "-s", "--format=%P", source)).trim();
    if (!oid.test(parent)) throw new Error("Select a commit with one parent for cherry-pick");
    args.push("--merge-base=" + parent);
  }
  const output = await git(root, ...args, target, source).catch(error => {
    if (error.code !== 1) throw error;
    const paths = String(error.stdout).split("\0").slice(1).filter(Boolean);
    throw new Error("Predicted conflicts. Review in Git before integrating. " + paths.slice(0, 8).join(", "));
  });
  const tree = output.split("\0")[0].trim();
  if (!oid.test(tree)) throw new Error("Cannot verify integration tree");
  const diff = ["-c", "core.bigFileThreshold=1m", "diff", "--no-ext-diff", "--no-textconv", "--no-renames", "--no-color"];
  const stats = await git(root, ...diff, "--numstat", "-z", target, tree, "--");
  let added = 0, deleted = 0;
  const paths = stats.split("\0").filter(Boolean).map(row => {
    const [plus, minus] = row.split("\t");
    if (plus !== "-") { added += Number(plus); deleted += Number(minus); }
    return row.slice(plus.length + minus.length + 2);
  });
  if (pick && !paths.length) throw new Error("This commit has no remaining changes to apply");
  const patch = await git(root, ...diff, target, tree, "--").catch(error => {
    if (error.code !== "ERR_CHILD_PROCESS_STDIO_MAXBUFFER") throw error;
    return null;
  });
  return { tree, files: paths.length, added, deleted, patch: patch?.slice(0, 262144),
    truncated: patch === null || patch.length > 262144, paths: paths.slice(0, 256) };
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
  // Opening a full workspace creates two ignored seeds in ensure_desktop_layout.
  // Never exempt a directory or user settings.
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

// Limit review to local object metadata and pointer-sized blobs. Reading a
// large blob or invoking a filter just to classify a path would hydrate it.
async function revisionFiles(root: string, rev: string, paths: string[]) {
  const files = new Map<string, WorkingFile>();
  if (!paths.length) return files;
  const listing = await git(root, "--literal-pathspecs", "ls-tree", "-zl", rev, "--", ...paths);
  const small: { oid: string; path: string; size: number }[] = [];
  for (const entry of listing.split("\0")) {
    const tab = entry.indexOf("\t");
    if (tab < 0) continue;
    const [, type, oid, bytes] = entry.slice(0, tab).split(/ +/);
    const path = entry.slice(tab + 1);
    const size = Number(bytes);
    if (type !== "blob" || !Number.isSafeInteger(size)) continue;
    files.set(path, { path, size, kind: "git" });
    if (size <= 4096) small.push({ oid, path, size });
  }
  if (!small.length) return files;
  const batch = execute("git", ["cat-file", "--batch"], { cwd: root, encoding: "buffer",
    timeout: 10000, maxBuffer: 512 * 1024, env: { ...process.env, GIT_NO_LAZY_FETCH: "1" } });
  batch.child.stdin?.on("error", () => { /* cat-file reports early termination on exit. */ });
  batch.child.stdin?.end(small.map(item => item.oid).join("\n") + "\n");
  const { stdout } = await batch;
  let offset = 0;
  for (const { oid, path, size } of small) {
    const start = stdout.indexOf(10, offset) + 1;
    if (!start || stdout.toString("ascii", offset, start - 1) !== oid + " blob " + size) {
      throw new Error("Cannot verify pointer metadata");
    }
    const info = pointerMetadata(stdout.subarray(start, start + size));
    if (info.kind !== "git") files.set(path, { path, kind: info.kind, size: info.size, hash: info.hash, malformed: !info.valid });
    offset = start + size + 1;
  }
  return files;
}

export interface ReviewPointer {
  path: string;
  rev?: string;
  kind: "lfs" | "crab";
  hash: string;
  size: number;
}

async function storageWarnings(root: string, base: string, head: string, committed: string[], working: WorkingFile[],
  snapshot: NonNullable<Awaited<ReturnType<typeof checkoutSnapshot>>>) {
  const paths = [...new Set([...committed, ...snapshot.files.map(file => file.path)])].slice(0, 64);
  const pointers: ReviewPointer[] = [];
  const warnings: { path: string; message: string; committed: boolean }[] = [];
  const [before, after] = await Promise.all([base, head].map(rev => revisionFiles(root, rev, paths)));
  function inspect(path: string, old: WorkingFile | undefined, next: WorkingFile | undefined, committed: boolean) {
    const warn = (message: string) => warnings.push({ path, message, committed });
    if (path.split("/").at(-1) === ".gitattributes") warn("Review tracking rules");
    if (!next) return;
    if (next.hash && (next.kind === "lfs" || next.kind === "crab")) {
      pointers.push({ path, rev: committed ? head : undefined, kind: next.kind, hash: next.hash, size: next.size });
    }
    if (next.malformed) warn("Malformed " + (next.kind === "lfs" ? "LFS" : "Crab/Xet") + " pointer");
    else if (next.kind === "git" || next.kind === "content") {
      if (old && old.kind !== "git") warn(committed ? "Pointer replaced by Git content" : "Pointer now has local content · verify hydration");
      if (next.size >= 10 * 1024 * 1024) warn(committed ? "Large Git blob · check LFS/Xet tracking" : "Large local file · check tracking before staging");
    } else if (old && old.kind !== next.kind) warn("Storage format changed");
  }
  for (const path of paths) {
    if (committed.includes(path)) inspect(path, before.get(path), after.get(path), true);
    const local = snapshot.files.find(file => file.path === path);
    if (local) {
      const file = working.find(item => item.path === path);
      if (!file && !local.code.includes("D")) warnings.push({ path, message: "Storage unverified", committed: false });
      inspect(path, after.get(path), file, false);
    }
  }
  return { warnings, pointers };
}

// Keep live reads local. Unlike a full review this does not inspect storage,
// scan peer worktrees or walk commit history.
export async function liveChanges(root: string, base?: string) {
  const working: WorkingFile[] = [];
  const snapshot = await checkoutSnapshot(root, working);
  if (!snapshot) throw new Error("Cannot verify working files");
  const oid = /^(?:[a-f0-9]{40}|[a-f0-9]{64})$/;
  if (base && !oid.test(base)) throw new Error("Invalid starting revision");
  const { head, branch, files } = snapshot;
  const stats = async (...refs: string[]) => {
    const rows = (await git(root, "-c", "core.bigFileThreshold=1m", "diff", "--no-ext-diff", "--no-textconv",
      "--no-renames", "--raw", "--numstat", "-z", ...refs, "--")).split("\0");
    const result = new Map<string, { code: string; added?: number; deleted?: number }>();
    // With -z and renames disabled Git emits metadata/path pairs followed by
    // numstat rows. Only the first two tabs in a numstat row are separators.
    for (let i = 0; i < rows.length && rows[i]; i++) {
      const row = rows[i];
      if (row.startsWith(":")) {
        result.set(rows[++i], { code: row.slice(-1) });
        continue;
      }
      const [plus, minus] = row.split("\t", 2);
      const file = result.get(row.slice(plus.length + minus.length + 2));
      if (file && plus !== "-") Object.assign(file, { added: Number(plus), deleted: Number(minus) });
    }
    return result;
  };
  const local = files.some(file => file.code !== "??") && oid.test(head) ? await stats(head) : undefined;
  const committed = base && base !== head && oid.test(head) ? await stats(base, head) : new Map<never, never>();
  const lines = new Map(working.map(file => [file.path, file.lines]));
  const edits = files.map(file => {
    const count = lines.get(file.path);
    return { ...local?.get(file.path), ...file, ...(count === undefined ? {} : { added: count, deleted: 0 }) };
  });
  return { head, branch, edits, truncated: snapshot.truncated || committed.size > 256,
    committed: Array.from(committed, ([path, change]) => ({ path, ...change })).slice(0, 256) };
}

export async function reviewCheckout(root: string, base?: string, head?: string) {
  const working: WorkingFile[] = [];
  const snapshot = await checkoutSnapshot(root, working);
  if (!snapshot) throw new Error("Cannot verify working files");
  let added = 0, deleted = 0, binary = 0;
  const committed: string[] = [];
  const lineStats: { path: string; added: number; deleted: number }[] = [];
  if (base && head && ![base, head].every(id => /^(?:[a-f0-9]{40}|[a-f0-9]{64})$/.test(id))) throw new Error("Invalid revision");
  if (base && head && base !== head) {
    const stats = await git(root, "-c", "core.bigFileThreshold=1m", "diff", "--no-ext-diff", "--no-textconv",
      "--no-renames", "--numstat", "-z", base, head, "--");
    for (const row of stats.split("\0").filter(Boolean)) {
      const [plus, minus] = row.split("\t");
      const path = row.slice(plus.length + minus.length + 2);
      if (committed.length < 64) committed.push(path);
      if (plus !== "-") lineStats.push({ path, added: Number(plus), deleted: Number(minus) });
      if (plus === "-") binary++;
      else { added += Number(plus); deleted += Number(minus); }
    }
  }
  const storage = base && head ? await storageWarnings(root, base, head, committed, working, snapshot)
    : { warnings: [], pointers: [] };
  return { snapshot, working, added, deleted, binary, lineStats, ...storage };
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
