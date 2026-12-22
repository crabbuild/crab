import { deliveryFailure, type DeliveryFailure } from "../../services/terminal-delivery";
import { efforts, isProvider, modelName, validSession, type ModelChoice, type Provider } from "../../services/terminal-providers";
import { requestConfirmation } from "./application-dialogs";
import { fileDiffCancellable, rpc, type RepoHandle } from "../ipc";

// Persist only checkout identity and outcome. A missing exit code on disk is
// an interrupted run, never permission to replay the original instruction.
export interface TaskRange {
  start: string;
  end: string;
  time: number;
  files: import("../../services/terminal-checkpoints").CheckoutSnapshot["files"];
  truncated: boolean;
}

export const roles = {
  reviewer: "Review the committed changes for regressions. Cite paths and lines. Do not edit.",
  checks: "Run relevant local tests. Report failures and reproduction steps. Do not modify tracked files.",
  storage: "Inspect Git LFS and Crab/Xet pointers and tracking rules. Report integrity risks. Do not hydrate, upload or edit.",
};

export interface AgentRun extends ModelChoice {
  delegatedBy?: string;
  role?: string;
  reviewOf?: { runId: string; base: string; head: string; file?: string; patch?: string };
  taskBase?: string;
  tasks?: TaskRange[];
  keepReport?: boolean;
  savedChat?: boolean;
  savedDraft?: string;
  runId: string;
  name: string;
  agent: Provider;
  session?: string;
  durableId?: string;
  parentId?: string;
  originalParentId?: string;
  seen?: boolean;
  parentLabel?: string;
  rebound?: boolean;
  cwd: string;
  branch?: string;
  base?: string;
  tip?: string;
  startedAt: number;
  exitCode?: number;
  reported: boolean;
  messagingFailed?: boolean;
  messageFailure?: DeliveryFailure;
}

export async function fingerprint(value: string) {
  const bytes = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(value));
  return Array.from(new Uint8Array(bytes), n => n.toString(16).padStart(2, "0")).join("");
}

export function runOutcome(run: AgentRun) {
  if (run.messagingFailed) return "messagingFailed";
  if (run.exitCode !== 0) return "error";
  return run.reported ? "done" : "unreported";
}

export const runLimit = 32;

export function validBranch(branch: unknown): branch is string {
  return typeof branch === "string" && branch.length <= 128 && !branch.includes("..") &&
    /^[\w][\w.-]*(\/[\w][\w.-]*)*$/.test(branch);
}

export function readRuns(value: unknown): AgentRun[] {
  if (!Array.isArray(value)) return [];
  const runs: AgentRun[] = [];
  for (const item of value.slice(0, runLimit)) {
    if (!item || typeof item !== "object") continue;
    const { runId, name, agent, model, effort, session, durableId, parentId, cwd, branch, base, tip, startedAt, exitCode, reported } = item;
    if (!isProvider(agent) || (session !== undefined && !validSession(session, agent)) ||
        (durableId !== undefined && (typeof durableId !== "string" || !/^term-a-[a-f0-9-]{36}$/.test(durableId))) ||
        (parentId !== undefined && typeof parentId !== "string") ||
        typeof runId !== "string" || !/^@[a-f0-9-]{36}$/.test(runId) ||
        typeof name !== "string" || !/^[a-zA-Z0-9][\w-]{0,31}$/.test(name) || name === "parent" ||
        typeof cwd !== "string" || !cwd ||
        (model !== undefined && (typeof model !== "string" || !modelName.test(model))) ||
        (effort !== undefined && !efforts[agent].includes(effort)) ||
        !validBranch(branch) || (tip !== undefined && !isCommit(tip)) || (base !== undefined && !isCommit(base)) ||
        !Number.isSafeInteger(startedAt) || startedAt < 0 || startedAt > 8.64e15 ||
        (exitCode !== undefined && !Number.isInteger(exitCode)) ||
        typeof reported !== "boolean" || runs.some(run => run.runId === runId)) continue;
    const tasks = Array.isArray(item.tasks) ? item.tasks.slice(-16).filter((entry: TaskRange) =>
      entry && isCommit(entry.start) && isCommit(entry.end) && Number.isSafeInteger(entry.time) &&
      Array.isArray(entry.files) && entry.files.length <= 256 &&
      entry.files.every(file => typeof file?.path === "string" && typeof file.code === "string"))
      .map(({ start, end, time, files, truncated }: TaskRange) => ({ start, end, time, truncated: !!truncated,
        files: files.map(({ path, code, fingerprint, partial }) => ({ path, code,
          fingerprint: typeof fingerprint === "string" && /^[a-f0-9]{64}$/.test(fingerprint) ? fingerprint : undefined,
          partial: partial === true || undefined })) })) : undefined;
    const savedDraft = durableId && typeof item.savedDraft === "string" && item.savedDraft.length <= 600 &&
      !/[\p{Cc}\p{Bidi_Control}]/u.test(item.savedDraft) ? item.savedDraft : undefined;
    const link = item.reviewOf;
    const reviewOf = link && typeof link.runId === "string" && /^@[a-f0-9-]{36}$/.test(link.runId) &&
      isCommit(link.base) && isCommit(link.head) && link.head === base &&
      (link.file === undefined || typeof link.file === "string" && !!link.file && link.file.length <= 4096) &&
      (link.patch === undefined || link.file && typeof link.patch === "string" && /^[a-f0-9]{64}$/.test(link.patch))
      ? { runId: link.runId, base: link.base, head: link.head, file: link.file, patch: link.patch } : undefined;
    runs.push({ reviewOf, messageFailure: deliveryFailure(item.messageFailure),
      delegatedBy: typeof item.delegatedBy === "string" && /^@[a-f0-9-]{36}$/.test(item.delegatedBy) ? item.delegatedBy : undefined,
      role: typeof item.role === "string" && Object.hasOwn(roles, item.role) ? item.role : undefined,
      originalParentId: typeof item.originalParentId === "string" ? item.originalParentId.slice(0, 128) : undefined,
      seen: item.seen === true || undefined, parentLabel: typeof item.parentLabel === "string" ? item.parentLabel.slice(0, 100) : undefined,
      rebound: item.rebound === true || undefined, messagingFailed: item.messagingFailed === true || undefined, savedDraft, tasks, taskBase: isCommit(item.taskBase) ? item.taskBase : undefined,
      savedChat: item.savedChat === true || undefined, keepReport: item.keepReport === true || undefined, runId, name, agent, model, effort, session, durableId, parentId, cwd, branch, base, tip, startedAt, exitCode, reported });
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

export function reviewTask(run: AgentRun, file?: string, committed = true) {
  const change = committed ? "commits " + run.base + ".." + run.tip : "the working patch against HEAD";
  return "Review " + change + (file ? " for path " + JSON.stringify(file) : "") + ". Do not edit. Return only JSON " +
    '{"findings":[{"path":"relative/file","line":1,"severity":"issue","message":"What to fix"}]}. ' +
    "Use new file line numbers, issue or suggestion, at most 10 findings. Return an empty list if clean.";
}

export interface Finding {
  path: string;
  line: number;
  severity: "issue" | "suggestion";
  message: string;
  state: "open" | "resolved" | "dismissed";
}

// Reviewer prose and transcripts stay in the mailbox. Only a deliberately
// structured response can annotate a diff, and never supply an approval.
export function parseFindings(text: string, file?: string): Finding[] {
  let body: unknown;
  try { body = JSON.parse(text.trim().replace(/^```(?:json)?\s*|\s*```$/g, "")); } catch { return []; }
  if (!body || typeof body !== "object" || !("findings" in body) || !Array.isArray(body.findings)) return [];
  return body.findings.slice(0, 10).flatMap((row: unknown) => {
    if (!row || typeof row !== "object") return [];
    const { path, line, severity, message } = row as Partial<Finding>;
    if (!path || typeof path !== "string" || path.length > 512 || (file && file !== path) ||
        path.split("/").some(part => !part || part === "." || part === "..") || /[\\\p{Cc}\p{Bidi_Control}]/u.test(path) ||
        !line || !Number.isSafeInteger(line) || line < 1 || line > 100000000 ||
        (severity !== "issue" && severity !== "suggestion") || typeof message !== "string" ||
        !message.trim() || message.length > 400 || /[\p{Cc}\p{Bidi_Control}]/u.test(message)) return [];
    return [{ path, line, severity, message, state: "open" as const }];
  });
}

// A report belongs to the exact scope handed off, never to later edits or
// the whole branch when only one file was selected. It is not an approval.
export async function reviewEvidence(id: string, run: AgentRun, current: string | undefined, runs: (AgentRun & { state?: string })[]) {
  const linked = runs.filter(other => other.reviewOf?.runId === run.runId)
    .sort((a, b) => b.startedAt - a.startedAt);
  if (!linked.length) return;
  const reports = [];
  for (const reviewer of linked) {
    const link = reviewer.reviewOf!;
    const { head, base, file, patch } = link;
    let matches = current === head && run.tip === head;
    if (matches && patch) {
      const text = await window.crab.termPatch(id, { head, staged: false, file }).catch(() => undefined);
      matches = !!text && await fingerprint(text) === patch;
    }
    const scope = patch ? "Working patch" : file ? "Committed file" : base === run.base ? "Commits" : "Commit range";
    const status = !matches ? "Outdated" : reviewer.exitCode === undefined && reviewer.state !== "interrupted" ? "Pending" :
      runOutcome(reviewer) === "done" ? "Reported" : "Incomplete";
    reports.push({ reviewerId: reviewer.runId, agent: reviewer.agent, startedAt: reviewer.startedAt, base, head, file, scope, status });
  }
  return { ...reports[0], reports };
}

export function currentFindings(review: Awaited<ReturnType<typeof reviewEvidence>>,
  changes: Pick<Awaited<ReturnType<typeof runChanges>>["changes"], "committed" | "working">,
  lookup: (id: string, startedAt: number) => Finding[] | undefined) {
  const rows = review?.reports.flatMap(report => {
    const items = lookup(report.reviewerId, report.startedAt);
    const committed = report.scope !== "Working patch";
    const paths = committed ? changes.committed : changes.working;
    return report.status !== "Reported" ? [] : (items ?? []).filter(item => paths?.some(file => file.path === item.path))
      .map(item => ({ item, report, committed }));
  }) ?? [];
  return { rows, open: rows.filter(row => row.item.state === "open").length };
}

// A review owns a separate native handle only for an isolated worktree.
// Both the CLI and the visual diff must read that checkout, never its parent.
export async function runChanges(repoId: string, run: AgentRun, retain = false, peers: AgentRun[] = []) {
  const result = await checkoutChanges(repoId, run, retain);
  const { working: entries, committed, overlaps } = result.changes;
  try {
    const paths = new Set([...entries, ...committed].map(file => file.path));

    for (const peer of peers) {
      if (!paths.size || peer.runId === run.runId || !peer.branch) continue;
      const other = (await checkoutChanges(repoId, peer, false, false)).changes;
      const common = new Set([...other.working, ...other.committed].map(file => file.path).filter(file => paths.has(file)));
      if (common.size) overlaps.push({ name: peer.name, branch: peer.branch, paths: [...common] });
    }
    return result;
  } catch (error) {
    if (result.handle) await rpc.close(result.handle.repo_id);
    throw error;
  }
}

export async function checkoutChanges(repoId: string, run: AgentRun, retain: boolean, summarize = true) {
  let handle: RepoHandle | undefined;
  const current = run.branch ? await verifyRun(repoId, run) : undefined;
  const head = run.tip ?? current;
  if (run.branch) {
    const binding = await rpc.storageConnections(repoId);
    handle = await rpc.openAuxiliaryWorktree(run.cwd, binding.selected_id);
  }
  try {
    const { entries } = await rpc.gitStatus(handle?.repo_id ?? repoId);
    const [committed, commits] = run.base && head && run.base !== head ? await Promise.all([
      rpc.gitDiffNameOnly(repoId, run.base, head).then(result => result.files),
      runCommits(repoId, run, head),
    ]) : [[], []];
    const overlaps: { name: string; branch: string; paths: string[] }[] = [];
    const previous = run.tasks?.at(-1);
    const id = handle?.repo_id ?? repoId;
    const review = summarize ? await window.crab.termReview(id, run.base, head) : undefined;
    const before = new Map(previous?.files.map(file => [file.path, file]));
    const after = new Map(review?.snapshot.files.map(file => [file.path, file]));
    const changedPaths: string[] = [];
    const uncertain: string[] = [];
    if (previous && review) {
      for (const path of new Set([...before.keys(), ...after.keys()])) {
        const left = before.get(path), right = after.get(path);
        if (!left || !right || left.code !== right.code ||
            left.fingerprint && right.fingerprint && left.fingerprint !== right.fingerprint) changedPaths.push(path);
        if (left && (!left.fingerprint || left.partial) || right && (!right.fingerprint || right.partial)) uncertain.push(path);
      }
    }
    const incomplete = !!(previous?.truncated || review?.snapshot.truncated || uncertain.length || run.branch && !previous);
    const changedAfterExit = run.exitCode !== undefined && (current !== head || incomplete || changedPaths.length > 0 ||
      !!run.branch && review?.snapshot.head !== head);
    const paths = new Map(committed.map(file => [file.path, file.status.startsWith("D") ? run.base : head]));
    for (const entry of entries) paths.set(entry.path, entry.code.includes("D") ? head : undefined);
    const storageFiles: { path: string; kind: string; size?: number; hash?: string | null }[] = [];
    const storage = { git: 0, lfs: 0, crab: 0, pointerBytes: 0, unknown: paths.size };
    // Bound native metadata lookups. A deleted path is measured at its source revision.
    if (summarize) {
      const local = new Map(review?.working?.map(file => [file.path, file]));
      const files = [...paths].slice(0, 64);
      for (let i = 0; i < files.length; i += 4) {
        await Promise.all(files.slice(i, i + 4).map(async ([path, rev]) => {
          const info = rev ? await rpc.stat(id, path, rev).catch(() => null) : local.get(path);
          if (info?.kind === "content" || info && "malformed" in info && info.malformed) return;
          storageFiles.push({ path, kind: info?.kind ?? "unknown", size: info?.size, hash: info && "pointer_hash" in info ? info.pointer_hash : undefined });
          if (!info) return;
          storage.unknown--;
          storage[info.kind]++;
          if (info.kind !== "git") storage.pointerBytes += info.size;
        }));
      }
    }
    const summary = { files: paths.size, added: review?.added, deleted: review?.deleted, binary: review?.binary,
      storage, agent: run.agent, exitCode: run.exitCode, reported: run.reported, messagingFailed: run.messagingFailed };
    const merged = !!(retain && run.tip && run.tip !== run.base && current === run.tip && !entries.length &&
      (await window.crab.termWorktrees(repoId)).some(tree => tree.path === run.cwd && tree.branch === run.branch && tree.head === current && tree.merged));
    const changes = { summary, pointers: review?.pointers ?? [], warnings: review?.warnings ?? [], merged, overlaps, changedAfterExit, changedPaths, uncertain, incomplete, tasks: run.tasks,
      staged: entries.filter(e => e.code !== "??" && e.code[0] !== " "),
      unstaged: entries.filter(e => e.code !== "??" && e.code[1] !== " "),
      untracked: entries.filter(e => e.code === "??"), runId: run.runId, cwd: run.cwd, branch: run.branch, shared: !run.branch,
      base: run.base, head, current, working: entries, committed, commits };
    const retained = retain ? handle : undefined;
    if (retain) handle = undefined;
    return { changes, handle: retained, lineStats: review?.lineStats, storageFiles: storageFiles.sort((a, b) => a.path.localeCompare(b.path)) };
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

export function rangeFor(run: AgentRun, latest: boolean) {
  if (!latest) return run;
  if (!run.taskBase) throw new Error("Latest task has no verified starting commit");
  return { ...run, base: run.taskBase };
}

export async function runDiff(repoId: string, run: AgentRun, args: string[], signal: AbortSignal, nativeSession?: string | null) {
  const committed = ["--committed", "--latest", "--all"].includes(args.at(-1) ?? "");
  run = rangeFor(run, args.at(-1) === "--latest");
  const staged = args.at(-1) === "--staged";
  const unstaged = args.at(-1) === "--unstaged";
  const files = committed || staged || unstaged ? args.slice(0, -1) : args;
  if (files.length > 1) throw new Error("Choose a single file");
  const { changes, handle } = await runChanges(repoId, run, true);
  try {
    const paths = committed ? changes.committed : staged ? changes.staged : unstaged ? changes.unstaged : changes.working;
    if (!files.length && paths.length !== 1) return { paths };
    const path = files[0] ?? paths[0].path;
    if (!paths.some(entry => entry.path === path)) throw new Error("Choose a changed file in this checkout");
    const session = handle ? handle.native_session_id : nativeSession;
    if (!session) throw new Error("Worktree session unavailable");
    signal.throwIfAborted();
    const { promise, cancel } = fileDiffCancellable(handle?.repo_id ?? repoId, path, {
      native_session_id: session,
      before: unstaged ? { kind: "index" } : { kind: "revision", rev: committed ? run.base! : "HEAD" },
      after: committed ? { kind: "revision", rev: changes.head! } : staged ? { kind: "index" } : { kind: "working" },
    });
    signal.addEventListener("abort", cancel, { once: true });
    try {
      const result = await promise;
      if (result.kind === "large_file") return { path, kind: result.kind, status: result.status, before: result.before,
        after: result.after, old_size: result.old_size, new_size: result.new_size };
      if (result.kind !== "git") return { path, kind: result.kind, message: "Open review for a rich comparison" };
      return { path, patch: result.patch.slice(0, 131072), truncated: result.patch.length > 131072 };
    } finally { signal.removeEventListener("abort", cancel); }
  } finally { if (handle) await rpc.close(handle.repo_id); }
}

export type Integration = "merge" | "cherry-pick" | "discard";

export async function integrateRun(repoId: string, root: string, run: AgentRun, action: Integration,
  sha: string | undefined, signal: AbortSignal, active: () => boolean, evidence: () => Promise<{ text: string; identity: string }>) {
  const inspect = async () => {
    const { worktrees } = await rpc.gitWorktreeList(repoId);
    const head = await verifyRun(repoId, run, worktrees);
    if (!run.tip) throw new Error("Unverified final commit. Review in Git → Worktrees.");
    if (run.tip !== head) throw Object.assign(new Error("Worktree advanced after exit. Review it in Git → Worktrees."),
      { code: "WORKTREE_CHANGED", suggestedAction: "review" });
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
  const preview = () => window.crab.termIntegration(repoId, before.base, sha ?? before.head, action === "cherry-pick");
  const integration = action === "discard" ? undefined : await preview();
  const summary = integration && await evidence();
  const question = action === "discard"
    ? "Remove the clean worktree at " + run.cwd + "? Git keeps branch " + run.branch + "."
    : `${action === "merge" ? "Merge" : "Cherry-pick"} ${sha ?? before.head} from ${run.branch} into ${before.target} at ${root}?\nOnly committed changes will be included.\nNo conflicts predicted at ${before.base.slice(0, 10)}${run.base !== before.base ? " · Destination differs from task base" : ""}.`;
  if (!active() || !await requestConfirmation(question + (summary ? "\n\n" + summary.text : ""), signal, undefined, integration)) throw new Error("Operation cancelled");
  // A terminal or another editor may have switched branches while the user read the prompt.
  if (summary && (await evidence()).identity !== summary.identity) {
    throw new Error("Review evidence changed. Inspect the task again.");
  }
  if (integration && (await preview()).tree !== integration.tree) throw new Error("Integration result changed. Review again.");
  const after = await inspect();
  if (!active() || signal.aborted || before.head !== after.head || before.base !== after.base || before.target !== after.target) {
    throw new Error("Checkout changed or terminal inactive. Review the changes again.");
  }
  if (action === "discard") return rpc.gitWorktreeRemove(repoId, run.cwd);
  const result = action === "merge" ? await rpc.gitMerge(repoId, before.head) : await rpc.gitCherryPick(repoId, sha!);
  if (result.status !== 0) throw new Error(result.stderr || result.stdout || "Git operation failed. Check Git for conflicts.");
  return { action, source: sha ?? before.head, branch: before.target, head: (await rpc.resolveRef(repoId, "HEAD")).sha };
}
