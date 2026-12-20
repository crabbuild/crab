import { rpc, type RepoHandle } from "../ipc";

// Persist only checkout identity and outcome. A missing exit code on disk is
// an interrupted run, never permission to replay the original instruction.
export interface AgentRun {
  runId: string;
  name: string;
  agent: "codex" | "claude";
  model?: string;
  cwd: string;
  branch?: string;
  base?: string;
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
    const { runId, name, agent, model, cwd, branch, base, startedAt, exitCode, reported } = item;
    if (typeof runId !== "string" || !/^@[a-f0-9-]{36}$/.test(runId) ||
        typeof name !== "string" || !/^[a-zA-Z0-9][\w-]{0,31}$/.test(name) || name === "parent" ||
        (agent !== "codex" && agent !== "claude") || typeof cwd !== "string" || !cwd ||
        (model !== undefined && (typeof model !== "string" || !modelName.test(model))) ||
        !validBranch(branch) || (base !== undefined && !isCommit(base)) ||
        !Number.isSafeInteger(startedAt) || startedAt < 0 || startedAt > 8.64e15 ||
        (exitCode !== undefined && !Number.isInteger(exitCode)) ||
        typeof reported !== "boolean" || runs.some(run => run.runId === runId)) continue;
    runs.push({ runId, name, agent, model, cwd, branch, base, startedAt, exitCode, reported });
  }
  return runs;
}

export function isCommit(value: unknown): value is string {
  return typeof value === "string" && /^(?:[a-f0-9]{40}|[a-f0-9]{64})$/.test(value);
}

export async function verifyRun(repoId: string, run: AgentRun) {
  const { worktrees } = await rpc.gitWorktreeList(repoId);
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
  const head = run.branch ? await verifyRun(repoId, run) : undefined;
  if (run.branch) {
    const binding = await rpc.storageConnections(repoId);
    handle = await rpc.openLocal(run.cwd, binding.selected_id);
  }
  try {
    const { entries } = await rpc.gitStatus(handle?.repo_id ?? repoId);
    const committed = run.base && head && run.base !== head
      ? (await rpc.gitDiffNameOnly(repoId, run.base, head)).files : [];
    const changes = { runId: run.runId, cwd: run.cwd, branch: run.branch, shared: !run.branch,
      base: run.base, head, working: entries, committed };
    const retained = retain ? handle : undefined;
    if (retain) handle = undefined;
    return { changes, handle: retained };
  } finally {
    if (handle) await rpc.close(handle.repo_id);
  }
}
