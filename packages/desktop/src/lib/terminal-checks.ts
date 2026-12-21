import { onAgentEvent, rpc } from "../ipc";
import { requestConfirmation } from "./application-dialogs";
import { workflowEvent } from "./terminal-events";
import type { CheckEvidence as Evidence } from "../../services/terminal-persistence";
import { programLabels } from "./terminal-program-status";
import { fingerprint, verifyRun, type AgentRun } from "./terminal-runs";
import type { StageRunStatus, WorkflowDefinition, WorkflowRunState } from "./workflow-types";

export function workflowStageUpdate(path: string, schema: string, data: Record<string, unknown>) {
  const statuses: Record<string, StageRunStatus> = {
    "workflow.stage.started": "running",
    "workflow.stage.running": "running",
    "workflow.stage.committed": data.cache_hit ? "cached" : "done",
    "workflow.stage.failed": "failed",
    "workflow.stage.not_started": "skipped",
  };
  const status = statuses[schema];
  if (!status || typeof data.stage !== "string") return;
  // Recursive CLI stage names include the workflow directory/name prefix.
  const parts = path.replace(/\\/g, "/").split("/");
  const filename = parts.pop();
  if (filename?.endsWith(".workflow.yaml")) parts.push(filename.slice(0, -".workflow.yaml".length));
  const prefix = parts.filter(part => part && part !== ".").join(".");
  const stage = prefix && data.stage.startsWith(prefix + ".") ? data.stage.slice(prefix.length + 1) : data.stage;
  const labels: Partial<Record<StageRunStatus, string>> = {
    running: "Started", cached: "Cached", done: "Completed", failed: "Failed", pending: "Not started", skipped: "Skipped",
  };
  const reason = status === "failed" && typeof data.reason === "string" ? `: ${data.reason}` : "";
  return { stage, status, text: stage + ": " + labels[status] + reason };
}

export function executionNames(definition: WorkflowDefinition, stages?: string[]) {
  return definition.executions?.filter(stage => !stages || stages.includes(stage.source) || stages.includes(stage.name))
    .map(stage => stage.name) ?? stages ?? definition.stages.map(stage => stage.name);
}

const evidence: Evidence[] = [];

async function snapshot(id: string) {
  const { snapshot } = await window.crab.termReview(id);
  if (snapshot.truncated || snapshot.files.some(file => file.partial || !file.fingerprint)) return;
  return snapshot;
}

// Keep only local evidence, never infer success from an agent's prose. The
// builder and terminal use the same runner and invalidate on checkout edits.
export async function runWithEvidence(id: string, cwd: string | undefined, definition: WorkflowDefinition, runId: string, stages?: string[], approved?: Awaited<ReturnType<typeof snapshot>>, failedStage?: () => string | undefined) {
  const path = definition.path;
  const names = executionNames(definition, stages);
  const entry: Evidence = { cwd: cwd ?? "", path, id: runId, stages: names, status: "running" };
  async function persist() {
    if (!cwd) return;
    // A crash during a rerun must not resurrect the previous pass.
    const record = entry.status === "running" ? { ...entry, status: "stale" as const } : entry;
    try { await window.crab.termChecks(cwd, record); }
    catch (error) { console.warn("Cannot persist workflow evidence", error); }
  }
  if (cwd) {
    evidence.unshift(entry);
    evidence.splice(32);
  }
  try {
    const before = approved ?? (cwd ? await snapshot(id).catch(() => undefined) : undefined);
    entry.head = before?.head;
    await persist();
    const result = await rpc.workflowRun(id, path, runId, stages);
    const after = before && await snapshot(id).catch(() => undefined);
    entry.stages = result.stage_names;
    entry.status = "stale";
    if (before && after && before.head === after.head && before.branch === after.branch && result.stage_names.length) {
      // A declared output may be new. A concurrent edit to a source file
      // during execution must not be attributed to the checked revision.
      const outputs = new Set(definition.stages.flatMap(stage => stage.outs.map(out => out.path)));
      // Bootstrap creates untracked workflow metadata alongside outputs.
      // Keep it in the final snapshot so later edits still invalidate checks.
      const initial = new Set(before.files.map(file => file.path));
      const inputs = (state: typeof before) => JSON.stringify(state.files.filter(({ path, code }) => {
        if (outputs.has(path) || path === "crab.lock") return false;
        return code !== "??" || initial.has(path) || (path !== ".gitignore" && !path.startsWith(".crab/cache/"));
      }));
      if (inputs(before) === inputs(after)) {
        entry.snapshot = await fingerprint(JSON.stringify([after, definition]));
        entry.status = "passed";
      }
    }
    return result;
  } catch (error) {
    entry.status = "failed";
    entry.failedStage = failedStage?.();
    throw error;
  } finally {
    await persist();
  }
}

export function reviewReadiness(changes: Awaited<ReturnType<typeof import("./terminal-runs").runChanges>>["changes"],
  checks?: Awaited<ReturnType<typeof checkResults>>,
  review?: Awaited<ReturnType<typeof import("./terminal-runs").reviewEvidence>>,
  task?: { state: string; activity?: keyof typeof programLabels }, openFindings = 0) {
  if (task?.state === "running") return programLabels[task.activity ?? "working"];
  if (changes.summary.exitCode === undefined) return "Exit unverified";
  if (changes.shared) return "Shared checkout";
  // A clean, verified tip can already be merged even when the user has
  // removed scratch files since the exit snapshot.
  if (changes.merged) return "Integrated";
  if (changes.changedAfterExit || changes.incomplete) return "Recheck changes";
  if (changes.summary.exitCode !== 0) return "Agent failed";
  if (changes.summary.messagingFailed || !changes.summary.reported) return "Check report";
  if (!changes.summary.files) return "No changes";
  if (changes.warnings.length) return "Check large files";
  if (changes.summary.storage.unknown) return "Verify file metadata";
  if (changes.overlaps.length) return "Overlapping changes";
  if (checks?.checks.some(check => check.status === "failed")) return "Checks failed";
  if (checks?.status === "running") return "Checks running";
  if (checks?.status === "stale") return "Recheck workflow";
  if (openFindings) return "Review findings";
  if (review?.status === "Outdated" || review?.status === "Incomplete") return "Request re-review";
  if (review?.status === "Pending") return "Review pending";
  if (changes.working.length) return "Review local edits";
  return checks?.status === "passed" ? "Ready for review" : "Checks unverified";
}

export async function checkResults(id: string, cwd: string, failed = false) {
  const seen = new Set<string>();
  const savedChecks = await window.crab.termChecks(cwd).catch(() => []);
  const latest = [...evidence, ...savedChecks].filter(entry => {
    const key = JSON.stringify([entry.path, entry.stages]);
    if (entry.cwd !== cwd || seen.has(key)) return false;
    seen.add(key);
    return true;
  }).slice(0, 8);
  const current = latest.length ? await snapshot(id).catch(() => undefined) : undefined;
  const checks: Omit<Evidence, "snapshot" | "cwd">[] = [];
  for (const { snapshot: saved, cwd: _, ...check } of latest) {
    if (check.status === "passed") {
      const definition = current && await rpc.workflowGet(id, check.path).catch(() => null);
      const matches = definition && current?.head === check.head && saved === await fingerprint(JSON.stringify([current, definition]));
      const status = matches ? await rpc.workflowStatus(id, check.path).catch(() => null) : null;
      if (!check.stages.every(name => status?.stages.some(stage => stage.name === name && stage.status === "up_to_date"))) {
        check.status = "stale";
      }
    }
    checks.push(check);
  }
  const status = (["running", "failed", "stale", "passed"] as const).find(value => checks.some(check => check.status === value)) ?? "unverified";
  return { status, checks: failed ? checks.filter(check => check.status === "failed") : checks };
}

interface Owner { repoId: string; root: string; foreground: () => boolean; controller: AbortController }
export async function terminalCheck(owner: Owner, run: AgentRun | undefined, args: string[],
  remember: (id: string, path: string, state: WorkflowRunState) => void) {
  const query = args[0] === "checks";
  const path = args[2];
  const stage = args[4];
  if (query ? args.length !== 2 && !(args.length === 3 && path === "--failed") :
    !path || (args.length !== 3 && !(args.length === 5 && args[3] === "--stage" && stage))) {
    throw new Error("Choose a workflow and optional stage, or checks <run> [--failed]");
  }
  if (run && !run.branch) throw new Error("Choose an isolated agent checkout");
  if (run) await verifyRun(owner.repoId, run);
  const cwd = run?.cwd ?? owner.root;
  const handle = run ? await rpc.openAuxiliaryWorktree(cwd, (await rpc.storageConnections(owner.repoId)).selected_id) : undefined;
  const id = handle?.repo_id ?? owner.repoId;
  let started = false;
  const close = async () => { if (handle) await rpc.close(id); };
  try {
    if (query) return await checkResults(id, cwd, path === "--failed");
    if (run && (run.exitCode === undefined || !run.tip)) throw new Error("Finish the isolated task before running checks");
    if (!(await rpc.workflowList(id)).files.includes(path)) throw new Error("Choose a listed workflow");
    const def = await rpc.workflowGet(id, path);
    if (stage && !def.stages.some(item => item.name === stage)) throw new Error("Choose a listed stage");
    const before = await snapshot(id);
    if (!before || run && before.head !== run.tip) throw new Error("Checkout changed or unverifiable. Review the worktree.");
    const commands = def.stages.map(item => item.name + " · " + item.cmd.value).join("\n");
    const question = "Run " + path + (stage ? " · " + stage : "") + " in " + cwd + " at " + before.head +
      "? Workflow commands and dependencies can write files and use the network.\n\n" + commands;
    if (!await requestConfirmation(question, owner.controller.signal)) throw new Error("Workflow declined");
    if (JSON.stringify(await rpc.workflowGet(id, path)) !== JSON.stringify(def) ||
      JSON.stringify(await snapshot(id)) !== JSON.stringify(before) || !owner.foreground() || owner.controller.signal.aborted) {
      throw new Error("Checkout or selection changed. Review the workflow again.");
    }
    if (evidence.some(entry => entry.cwd === cwd && entry.status === "running")) throw new Error("Checks already running");
    const run_id = crypto.randomUUID();
    const selection = stage ? [stage] : undefined;
    const state: WorkflowRunState = { run_id, status: "running", output: [], started_at: Date.now(),
      stages: executionNames(def, selection).map(name => ({ name, status: "pending" })) };
    const emit = () => {
      remember(owner.repoId, path, state);
      workflowEvent(owner.repoId, { path, runId: run_id, status: state.status });
    };
    const off = onAgentEvent(event => {
      if (event.method !== "progress/line" && event.method !== "workflow/event") return;
      const { job_id, line, schema, data } = event.params as {
        job_id: string; line?: string; schema?: string; data?: Record<string, unknown>;
      };
      if (job_id !== run_id) return;
      if (event.method === "workflow/event" && schema && data) {
        const update = workflowStageUpdate(path, schema, data);
        if (!update) return;
        const { stage, status, text } = update;
        const current = state.stages.find(item => item.name === stage);
        if (current) current.status = status;
        state.output.push({ id: Date.now(), stage, text, error: status === "failed" });
        workflowEvent(owner.repoId, { path, runId: run_id, stage, status });
      } else if (typeof line === "string") {
        state.output.push({ id: Date.now(), text: line.slice(-1024) });
      }
      if (state.output.length > 100) state.output.shift();
      remember(owner.repoId, path, state);
    });
    emit();
    // The workflow owns its worktree handle after approval. A long run must
    // survive the short terminal request and release its handle on failure.
    started = true;
    void runWithEvidence(id, cwd, def, run_id, selection, before,
      () => state.stages.find(stage => stage.status === "failed")?.name).then(
      () => { state.status = "done"; },
      error => { state.status = "failed"; state.error = String(error); },
    ).finally(async () => {
      off();
      state.finished_at = Date.now();
      for (const item of state.stages) {
        if (item.status === "running" || item.status === "pending") {
          item.status = state.status === "done" ? "done" : item.status === "pending" ? "skipped" : "failed";
        }
      }
      emit();
      await close();
    }).catch(console.error);
    return { run_id, status: "running", head: before.head, path, stage };
  } finally { if (!started) await close(); }
}
