import { requestConfirmation } from "./application-dialogs";
import { fileDiffCancellable, rpc, type RepoHandle } from "../ipc";

// Persist only checkout identity and outcome. A missing exit code on disk is
// an interrupted run, never permission to replay the original instruction.
export interface AgentRun {
  runId: string;
  name: string;
  agent: "codex" | "claude";
  model?: string;
  session?: string;
  durableId?: string;
  parentId?: string;
  cwd: string;
  branch?: string;
  base?: string;
  tip?: string;
  startedAt: number;
  exitCode?: number;
  reported: boolean;
}

export const runLimit = 32;
export const modelName = /^[a-zA-Z0-9][\w./:-]{0,127}$/;

export function validBranch(branch: unknown): branch is string {
  return typeof branch === "string" && branch.length <= 128 && !branch.includes("..") &&
    /^[\w][\w.-]*(\/[\w][\w.-]*)*$/.test(branch);
}

export function readRuns(value: unknown): AgentRun[] {
  if (!Array.isArray(value)) return [];
  const runs: AgentRun[] = [];
  for (const item of value.slice(0, runLimit)) {
    if (!item || typeof item !== "object") continue;
    const { runId, name, agent, model, session, durableId, parentId, cwd, branch, base, tip, startedAt, exitCode, reported } = item;
    if ((session !== undefined && (typeof session !== "string" || !/^[a-f0-9]{8}-(?:[a-f0-9]{4}-){3}[a-f0-9]{12}$/i.test(session))) ||
        (durableId !== undefined && (typeof durableId !== "string" || !/^term-a-[a-f0-9-]{36}$/.test(durableId))) ||
        (parentId !== undefined && typeof parentId !== "string") ||
        typeof runId !== "string" || !/^@[a-f0-9-]{36}$/.test(runId) ||
        typeof name !== "string" || !/^[a-zA-Z0-9][\w-]{0,31}$/.test(name) || name === "parent" ||
        (agent !== "codex" && agent !== "claude") || typeof cwd !== "string" || !cwd ||
        (model !== undefined && (typeof model !== "string" || !modelName.test(model))) ||
        !validBranch(branch) || (tip !== undefined && !isCommit(tip)) || (base !== undefined && !isCommit(base)) ||
        !Number.isSafeInteger(startedAt) || startedAt < 0 || startedAt > 8.64e15 ||
        (exitCode !== undefined && !Number.isInteger(exitCode)) ||
        typeof reported !== "boolean" || runs.some(run => run.runId === runId)) continue;
    runs.push({ runId, name, agent, model, session, durableId, parentId, cwd, branch, base, tip, startedAt, exitCode, reported });
  }
  return runs;
}

export function isCommit(value: unknown): value is string {
  return typeof value === "string" && /^(?:[a-f0-9]{40}|[a-f0-9]{64})$/.test(value);
}

export async function verifyRun(repoId: string, run: AgentRun, trees?: Awaited<ReturnType<typeof rpc.gitWorktreeList>>["worktrees"]) {
  const worktrees = trees ?? (await rpc.gitWorktreeList(repoId)).worktrees;
  const entry = worktrees.find(tree => tree.path === run.cwd);
  if (!run.branch || !entry || entry.is_main || entry.is_prunable || entry.is_detached ||
      entry.branch.replace(/^refs\/heads\//, "") !== run.branch || !isCommit(entry.head)) {
    throw new Error("The original worktree or branch is unavailable. Check Git → Worktrees.");
  }
  return entry.head;
}

// A review owns a separate native handle only for an isolated worktree.
// Both the CLI and the visual diff must read that checkout, never its parent.
export async function runChanges(repoId: string, run: AgentRun, retain = false) {
  let handle: RepoHandle | undefined;
  const current = run.branch ? await verifyRun(repoId, run) : undefined;
  const head = run.tip ?? current;
  if (run.branch) {
    const binding = await rpc.storageConnections(repoId);
    handle = await rpc.openLocal(run.cwd, binding.selected_id);
  }
  try {
    const { entries } = await rpc.gitStatus(handle?.repo_id ?? repoId);
    const [committed, commits] = run.base && head && run.base !== head ? await Promise.all([
      rpc.gitDiffNameOnly(repoId, run.base, head).then(result => result.files),
      runCommits(repoId, run, head),
    ]) : [[], []];
    const changes = { runId: run.runId, cwd: run.cwd, branch: run.branch, shared: !run.branch,
      base: run.base, head, current, working: entries, committed, commits };
    const retained = retain ? handle : undefined;
    if (retain) handle = undefined;
    return { changes, handle: retained };
  } finally {
    if (handle) await rpc.close(handle.repo_id);
  }
}

export async function runCommits(repoId: string, run: AgentRun, tip?: string) {
  if (!run.base || !run.branch) throw new Error("A starting commit and isolated worktree are required");
  const head = run.tip ?? tip ?? await verifyRun(repoId, run);
  if (head === run.base) return [];
  const { commits } = await rpc.gitLog(repoId, { from: run.base + ".." + head, max: 100 });
  return commits.map(({ sha, subject, author }) => ({ sha, subject, author }));
}

export async function runDiff(repoId: string, run: AgentRun, args: string[], signal: AbortSignal, nativeSession?: string | null) {
  const committed = args.at(-1) === "--committed";
  const files = committed ? args.slice(0, -1) : args;
  if (files.length > 1) throw new Error("Choose a single file");
  const { changes, handle } = await runChanges(repoId, run, true);
  try {
    const paths = committed ? changes.committed : changes.working;
    if (!files.length && paths.length !== 1) return { paths };
    const path = files[0] ?? paths[0].path;
    if (!paths.some(entry => entry.path === path)) throw new Error("Choose a changed file in this checkout");
    const session = handle ? handle.native_session_id : nativeSession;
    if (!session) throw new Error("Worktree session unavailable");
    signal.throwIfAborted();
    const { promise, cancel } = fileDiffCancellable(handle?.repo_id ?? repoId, path, {
      native_session_id: session,
      before: { kind: "revision", rev: committed ? run.base! : "HEAD" },
      after: committed ? { kind: "revision", rev: changes.head! } : { kind: "working" },
    });
    signal.addEventListener("abort", cancel, { once: true });
    try {
      const result = await promise;
      if (result.kind !== "git") return { path, kind: result.kind, message: "Open review for a rich comparison" };
      return { path, patch: result.patch.slice(0, 131072), truncated: result.patch.length > 131072 };
    } finally { signal.removeEventListener("abort", cancel); }
  } finally { if (handle) await rpc.close(handle.repo_id); }
}

export type Integration = "merge" | "cherry-pick" | "discard";

export async function integrateRun(repoId: string, root: string, run: AgentRun, action: Integration,
  sha: string | undefined, signal: AbortSignal, active: () => boolean) {
  const inspect = async () => {
    const { worktrees } = await rpc.gitWorktreeList(repoId);
    const head = await verifyRun(repoId, run, worktrees);
    if (run.tip && run.tip !== head) throw new Error("Worktree advanced after exit. Review it in Git → Worktrees.");
    const target = worktrees.find(tree => tree.path === root);
    if (!target || target.path === run.cwd || !target.branch || target.is_detached || !isCommit(target.head)) {
      throw new Error("Select the parent checkout on a local branch");
    }
    // Pointer-only worktree creation writes an untracked local hydration
    // policy in the parent, even when the user started from a clean checkout.
    if (action !== "discard" && (await rpc.gitStatus(repoId)).entries.some(({ code, path }) =>
      code !== "??" || !/^\.crab\/worktrees\/[^/]+\/hydration-policy\.toml$/.test(path))) {
      throw new Error("Commit or stash changes in the parent checkout first");
    }
    if (action === "cherry-pick" && (!isCommit(sha) || !(await runCommits(repoId, run, head)).some(row => row.sha === sha))) {
      throw new Error("Choose a full commit SHA from the run's commit list");
    }
    return { head, target: target.branch, base: target.head };
  };
  const before = await inspect();
  const question = action === "discard"
    ? "Remove the clean worktree at " + run.cwd + "? Git keeps branch " + run.branch + "."
    : `${action === "merge" ? "Merge" : "Cherry-pick"} ${sha ?? before.head} from ${run.branch} into ${before.target} at ${root}?\nOnly committed changes will be included.`;
  if (!active() || !await requestConfirmation(question, signal)) throw new Error("Operation cancelled");
  // A terminal or another editor may have switched branches while the user read the prompt.
  const after = await inspect();
  if (!active() || signal.aborted || before.head !== after.head || before.base !== after.base || before.target !== after.target) {
    throw new Error("Checkout changed or terminal inactive. Review the changes again.");
  }
  if (action === "discard") return rpc.gitWorktreeRemove(repoId, run.cwd);
  const result = action === "merge" ? await rpc.gitMerge(repoId, before.head) : await rpc.gitCherryPick(repoId, sha!);
  if (result.status !== 0) throw new Error(result.stderr || result.stdout || "Git operation failed. Check Git for conflicts.");
  return { action, source: sha ?? before.head, branch: before.target, head: (await rpc.resolveRef(repoId, "HEAD")).sha };
}
