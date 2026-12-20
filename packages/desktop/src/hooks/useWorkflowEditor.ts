import { rememberWorkflow } from "../lib/terminal-context";
import { useCallback, useEffect, useReducer, useRef, useState } from "react";
import {
  WorkflowDefinition,
  WorkflowRunState,
  WorkflowStage,
  StageRunState,
  StageRunStatus,
  WorkflowLayout,
  NodePosition,
  WorkflowStatusReport,
} from "../lib/workflow-types";
import type { WorkflowTab } from "../components/workflow/WorkflowTabs";
import { workflowEvent } from "../lib/terminal-events";
import { renameStages } from "../lib/workflow-graph";
import { isCancelledError, mainProcess, onAgentEvent, rpc } from "../ipc";

// Auto-save debounce delay in milliseconds.
const AUTO_SAVE_DELAY_MS = 800;

// ── State machine ───────────────────────────────────────────────────

export type WorkflowEditorPhase =
  | "loading"
  | "empty"
  | "editing"
  | "running"
  | "done"
  | "error";

export interface WorkflowEditorState {
  phase: WorkflowEditorPhase;
  workflow: WorkflowDefinition | null;
  runState: WorkflowRunState | null;
  dirty: boolean;
  error: string | null;
  /** Available workflow files in the repo. */
  availableFiles: string[];
  /** Currently loaded file path. */
  activeFile: string | null;
}

type Action =
  | { type: "set_loading" }
  | { type: "set_empty"; files: string[] }
  | { type: "loaded"; workflow: WorkflowDefinition; files: string[] }
  | { type: "update_stage"; stage: WorkflowStage }
  | { type: "rename_stage"; oldName: string; newName: string }
  | { type: "add_stage"; stage: WorkflowStage }
  | { type: "remove_stage"; name: string }
  | { type: "set_stages"; stages: WorkflowStage[] }
  | { type: "run_started"; run_id: string; stages: string[] }
  | { type: "stage_status"; name: string; status: StageRunStatus; duration_ms?: number; error?: string }
  | { type: "run_output"; stage?: string; text: string; error?: boolean }
  | { type: "clear_output" }
  | { type: "run_done"; status: "done" | "failed" | "cancelled"; error?: string }
  | { type: "set_error"; message: string }
  | { type: "reset_run" }
  | { type: "set_files"; files: string[]; path: string | null }
  | { type: "saved"; workflow: WorkflowDefinition; resolved: WorkflowDefinition };

function initState(): WorkflowEditorState {
  return {
    phase: "loading",
    workflow: null,
    runState: null,
    dirty: false,
    error: null,
    availableFiles: [],
    activeFile: null,
  };
}

function reducer(state: WorkflowEditorState, action: Action): WorkflowEditorState {
  switch (action.type) {
    case "set_loading":
      return { ...state, phase: "loading", error: null };

    case "set_empty":
      return { ...state, phase: "empty", workflow: null, activeFile: null, runState: null, dirty: false, availableFiles: action.files, error: null };

    case "loaded":
      return {
        ...state,
        phase: "editing",
        workflow: action.workflow,
        runState: null,
        availableFiles: action.files,
        activeFile: action.workflow.path,
        dirty: false,
        error: null,
      };

    case "update_stage":
    case "rename_stage":
    case "add_stage":
    case "remove_stage":
    case "set_stages": {
      if (!state.workflow || state.phase === "running") return state;
      let stages = state.workflow.stages;
      switch (action.type) {
        case "update_stage": stages = stages.map(s => s.name === action.stage.name ? action.stage : s); break;
        case "rename_stage": stages = renameStages(stages, action.oldName, action.newName); break;
        case "add_stage": stages = [...stages, action.stage]; break;
        case "remove_stage": stages = stages.filter(s => s.name !== action.name); break;
        case "set_stages": stages = action.stages; break;
      }
      // Results belong to the definition that ran, including stage names.
      return {
        ...state,
        phase: "editing",
        runState: null,
        workflow: { ...state.workflow, executions: undefined, stages },
        dirty: true,
      };
    }

    case "run_started": {
      const stages: StageRunState[] = action.stages.map((name) => ({
        name,
        status: "pending",
      }));
      return {
        ...state,
        phase: "running",
        runState: {
          run_id: action.run_id,
          status: "running",
          stages,
          output: [],
          started_at: Date.now(),
        },
      };
    }

    case "stage_status": {
      if (!state.runState) return state;
      const update = { name: action.name, status: action.status, duration_ms: action.duration_ms, error: action.error };
      const exists = state.runState.stages.some(stage => stage.name === action.name);
      const stages = exists ? state.runState.stages.map(stage => stage.name === action.name ? update : stage) : [...state.runState.stages, update];
      return {
        ...state,
        runState: { ...state.runState, stages },
      };
    }

    case "run_output":
      if (!state.runState) return state;
      return {
        ...state,
        runState: {
          ...state.runState,
          output: [...state.runState.output, {
            id: (state.runState.output.at(-1)?.id ?? 0) + 1,
            stage: action.stage,
            text: action.text,
            error: action.error,
          }].slice(-500),
        },
      };

    case "clear_output":
      if (!state.runState) return state;
      return { ...state, runState: { ...state.runState, output: [] } };

    case "run_done":
      if (!state.runState) return state;
      return {
        ...state,
        phase: "done",
        runState: {
          ...state.runState,
          status: action.status,
          stages: state.runState.stages.map(stage => action.status !== "done" && ["pending", "queued", "running"].includes(stage.status) ? { ...stage, status: "skipped" } : stage),
          finished_at: Date.now(),
          error: action.error,
        },
      };

    case "reset_run":
      return { ...state, phase: "editing", runState: null };

    case "set_error":
      return { ...state, phase: "error", error: action.message };

    case "set_files":
      return { ...state, availableFiles: action.files, activeFile: action.path, workflow: null, dirty: false };

    case "saved":
      return state.workflow === action.workflow ? { ...state, workflow: action.resolved, dirty: false } : state;

    default:
      return state;
  }
}

// ── Hook ────────────────────────────────────────────────────────────

export function useWorkflowEditor(repoId: string, repoPath: string | undefined, active: boolean, target?: string) {
  const [state, dispatch] = useReducer(reducer, undefined, initState);
  useEffect(() => {
    if (state.runState && state.activeFile) rememberWorkflow(repoId, state.activeFile, state.runState);
  }, [repoId, state.activeFile, state.runState]);
  const runIdRef = useRef<string | null>(null);
  const stateRef = useRef(state);
  stateRef.current = state;
  const [catalog, setCatalog] = useState<WorkflowDefinition[]>([]);
  const [fileErrors, setFileErrors] = useState<Record<string, string>>({});
  const [operationError, setOperationError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [busy, setBusy] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const saveQueue = useRef<Promise<unknown>>(Promise.resolve());
  const lastSaved = useRef<WorkflowDefinition | null>(null);
  const preparingRun = useRef(false);
  const loadVersion = useRef(0);
  const autoSaveTimer = useRef<ReturnType<typeof setTimeout> | null>(null);

  // Serialize disk writes. A slow autosave must not overwrite a newer edit or
  // clear its dirty flag; navigation flushes the same queue before loading.
  const persist = useCallback(async (workflow: WorkflowDefinition) => {
    setSaving(true);
    const saved = saveQueue.current.catch(() => {}).then(async () => {
      await rpc.workflowSave(repoId, workflow);
      return rpc.workflowGet(repoId, workflow.path);
    });
    saveQueue.current = saved;
    const resolved = await saved.finally(() => {
      if (saveQueue.current === saved) setSaving(false);
    });
    lastSaved.current = workflow;
    dispatch({ type: "saved", workflow, resolved });
    setCatalog(files => files.map(file => file.path === workflow.path ? resolved : file));
  }, [repoId]);

  const flush = useCallback(async () => {
    if (autoSaveTimer.current) clearTimeout(autoSaveTimer.current);
    await saveQueue.current.catch(() => {});
    const current = stateRef.current;
    if (current.dirty && current.workflow && current.workflow !== lastSaved.current) await persist(current.workflow);
  }, [persist]);

  // Layout state (persisted in localStorage per workflow file).
  const [layout, setLayout] = useState<WorkflowLayout>({ positions: {} });

  // One report drives both the status tab and the outdated badge.
  const [statusReport, setStatusReport] = useState<WorkflowStatusReport | null>(null);
  const [statusError, setStatusError] = useState<string | null>(null);
  const [statusLoading, setStatusLoading] = useState(false);
  const statusRequest = useRef(0);
  const [activeTab, setActiveTab] = useState<WorkflowTab>("editor");

  const loadLayout = useCallback((filePath: string) => {
    try {
      const key = `crab.workflow.layout.v2.${repoId}.${filePath}`;
      const raw = localStorage.getItem(key);
      if (raw) setLayout(JSON.parse(raw));
      else setLayout({ positions: {} });
    } catch {
      setLayout({ positions: {} });
    }
  }, [repoId]);

  const saveLayout = useCallback((filePath: string, positions: Record<string, NodePosition>) => {
    const key = `crab.workflow.layout.v2.${repoId}.${filePath}`;
    const l: WorkflowLayout = { positions };
    setLayout(l);
    localStorage.setItem(key, JSON.stringify(l));
  }, [repoId]);

  // Keep malformed workflows in the sidebar so another file remains reachable.
  const load = useCallback(async (filePath?: string) => {
    if (stateRef.current.phase === "running") return;
    const version = ++loadVersion.current;
    setBusy(true);
    setOperationError(null);
    let flushed = false;
    try {
      await flush();
      flushed = true;
      dispatch({ type: "set_loading" });
      const { files } = await rpc.workflowList(repoId);
      const entries = await Promise.all(files.map(async path => {
        try { return { path, workflow: await rpc.workflowGet(repoId, path) }; }
        catch (error) { return { path, error: error instanceof Error ? error.message : String(error) }; }
      }));
      if (version !== loadVersion.current) return;
      setCatalog(entries.flatMap(entry => entry.workflow ? [entry.workflow] : []));
      setFileErrors(Object.fromEntries(entries.flatMap(entry => entry.error ? [[entry.path, entry.error]] : [])));
      setStatusReport(null);

      runIdRef.current = null;
      if (!files.length) { dispatch({ type: "set_empty", files }); return; }
      const target = filePath ?? (files.includes(stateRef.current.activeFile ?? "") ? stateRef.current.activeFile : files[0]);
      const entry = entries.find(entry => entry.path === target);
      dispatch({ type: "set_files", files, path: target });
      if (!entry?.workflow) throw new Error(entry?.error ?? `Workflow not found: ${target}`);
      dispatch({ type: "loaded", workflow: entry.workflow, files });
      loadLayout(entry.path);
    } catch (error) {
      if (version === loadVersion.current) {
        const message = error instanceof Error ? error.message : String(error);
        if (!flushed) setOperationError(message);
        else dispatch({ type: "set_error", message });
      }
    } finally { if (version === loadVersion.current) setBusy(false); }
  }, [repoId, loadLayout, flush]);

  useEffect(() => {
    const current = stateRef.current;
    if (!active || preparingRun.current) return;
    if (target) setActiveTab("editor");
    if (target && current.phase !== "running" && current.activeFile !== target) void load(target);
    else if (!current.dirty && !current.runState) void load();
  }, [active, load, target]);

  const save = useCallback(async () => {
    try { await flush(); setOperationError(null); return true; }
    catch (error) { setOperationError(`Save failed: ${error instanceof Error ? error.message : String(error)}`); return false; }
  }, [flush]);

  // Auto-save: debounce saves when dirty.
  useEffect(() => {
    if (!state.dirty || !state.workflow) return;
    if (autoSaveTimer.current) clearTimeout(autoSaveTimer.current);
    autoSaveTimer.current = setTimeout(() => {
      save();
    }, active ? AUTO_SAVE_DELAY_MS : 0);
    return () => {
      if (autoSaveTimer.current) clearTimeout(autoSaveTimer.current);
    };
  }, [active, state.dirty, state.workflow, save]);

  const fetchStatus = useCallback(async () => {
    const current = stateRef.current;
    if (!current.workflow || current.dirty || current.phase === "running") return;
    const request = ++statusRequest.current;
    setStatusLoading(true);
    setStatusError(null);
    setStatusReport(null);
    try {
      const result = await rpc.workflowStatus(repoId, current.workflow.path);
      if (request === statusRequest.current) setStatusReport(result);
    } catch (error) {
      if (request === statusRequest.current) setStatusError(error instanceof Error ? error.message : String(error));
    } finally {
      if (request === statusRequest.current) setStatusLoading(false);
    }
  }, [repoId]);

  useEffect(() => {
    // An earlier report must never supply run targets for a new definition.
    statusRequest.current++;
    setStatusLoading(false);
    if (!active || busy || state.dirty || !state.workflow || (state.phase !== "editing" && state.phase !== "done")) {
      setStatusReport(null);
      setStatusError(null);
      return;
    }
    if (activeTab === "status") void fetchStatus();
  }, [active, activeTab, busy, state.workflow, state.dirty, state.phase, fetchStatus]);

  // Run workflow. Auto-saves if dirty before running.
  const run = useCallback(async (stages?: string[]) => {
    if (!state.workflow?.stages.length || busy || preparingRun.current || state.phase === "running") return;
    preparingRun.current = true;
    setBusy(true);
    setOperationError(null);
    let definition: WorkflowDefinition;
    try {
      await flush();
      definition = await rpc.workflowGet(repoId, state.workflow.path);
    } catch (error) {
      setOperationError(`Cannot run workflow: ${error instanceof Error ? error.message : String(error)}`);
      return;
    } finally {
      preparingRun.current = false;
      setBusy(false);
    }
    dispatch({ type: "loaded", workflow: definition, files: state.availableFiles });
    setCatalog(files => files.map(file => file.path === definition.path ? definition : file));

    const stageNames = definition.executions?.filter(stage => !stages || stages.includes(stage.source) || stages.includes(stage.name)).map(stage => stage.name)
      ?? stages ?? definition.stages.map(stage => stage.name);
    const tempRunId = crypto.randomUUID();
    runIdRef.current = tempRunId;
    const progress = (status: WorkflowRunState["status"]) => workflowEvent(repoId, { runId: tempRunId, path: definition.path, status });
    progress("running");
    dispatch({ type: "run_started", run_id: tempRunId, stages: stageNames });

    try {
      await rpc.workflowRun(repoId, state.workflow.path, tempRunId, stages);
      if (runIdRef.current !== tempRunId) return;
      progress("done");
      dispatch({ type: "run_done", status: "done" });
    } catch (err) {
      if (runIdRef.current !== tempRunId) return;
      const status = isCancelledError(err) ? "cancelled" : "failed";
      progress(status);
      dispatch({ type: "run_done", status, error: status === "cancelled" ? undefined : err instanceof Error ? err.message : String(err) });
    } finally { setCancelling(false); }
  }, [repoId, state.workflow, state.phase, state.availableFiles, busy, flush]);

  // Run outdated stages only.
  const runOutdated = useCallback(async (stages: string[]) => {
    if (!state.workflow || stages.length === 0) return;
    await run(stages);
  }, [state.workflow, run]);

  // Cancel running workflow.
  const cancel = useCallback(async () => {
    if (!state.runState?.run_id) return;
    setCancelling(true);
    try {
      const { cancelled } = await rpc.workflowCancel(repoId, state.runState.run_id);
      if (!cancelled) setCancelling(false);
    } catch (error) {
      setCancelling(false);
      setOperationError(`Cancel failed: ${error instanceof Error ? error.message : String(error)}`);
    }
  }, [repoId, state.runState]);

  const manage = async (operation: () => Promise<unknown>, target?: string) => {
    if (stateRef.current.phase === "running") return false;
    setBusy(true);
    setOperationError(null);
    try {
      await flush();
      await operation();
      await load(target);
      return true;
    } catch (error) {
      setOperationError(error instanceof Error ? error.message : String(error));
      return false;
    } finally { setBusy(false); }
  };

  const deleteWorkflow = (path: string) => manage(() => rpc.workflowDelete(repoId, path));
  const createWorkflow = (path: string) => manage(() => rpc.workflowCreate(repoId, path), path);
  const renameWorkflow = (oldPath: string, newPath: string) => manage(async () => {
    if (!repoPath) throw new Error("Rename requires a local working directory.");
    const prefix = repoPath.replace(/[\\/]$/, "") + "/";
    await mainProcess.fsRename(repoId, prefix + oldPath, prefix + newPath);
  }, newPath);

  // Subscribe to workflow execution events.
  useEffect(() => {
    if (!state.workflow) return;
    const unsub = onAgentEvent((evt) => {
      // Own logs alongside run state: fast CLI notifications can arrive before
      // the output pane renders, and another repository's jobs must stay separate.
      if (evt.method === "progress/line") {
        const line = evt.params as { job_id?: string; line?: string };
        if (line.job_id === runIdRef.current && typeof line.line === "string") {
          dispatch({ type: "run_output", text: line.line });
        }
        return;
      }
      if (evt.method !== "workflow/event") return;
      const { job_id, schema, data } = evt.params as { job_id: string; schema: string; data: Record<string, unknown> | null };
      // Terminal error frames carry `error` instead of stage `data`; the RPC
      // rejection reports them without treating them as a stage update.
      if (job_id !== runIdRef.current || !data) return;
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
      const parts = state.workflow?.path.replace(/\\/g, "/").split("/") ?? [];
      const filename = parts.pop();
      if (filename?.endsWith(".workflow.yaml")) parts.push(filename.slice(0, -".workflow.yaml".length));
      const prefix = parts.filter(part => part && part !== ".").join(".");
      const stage = prefix && data.stage.startsWith(prefix + ".") ? data.stage.slice(prefix.length + 1) : data.stage;
      const labels: Partial<Record<StageRunStatus, string>> = {
        running: "Started", cached: "Cached", done: "Completed", failed: "Failed", pending: "Not started", skipped: "Skipped",
      };
      const reason = status === "failed" && typeof data.reason === "string" ? `: ${data.reason}` : "";
      dispatch({ type: "run_output", stage, text: `${stage}: ${labels[status]}${reason}`, error: status === "failed" });
      if (state.workflow) workflowEvent(repoId, { runId: job_id, path: state.workflow.path, stage, status });
      dispatch({ type: "stage_status", name: stage, status,
        duration_ms: data.duration_ms as number | undefined,
        error: data.reason as string | undefined });
    });
    return unsub;
  }, [state.workflow, repoId]);

  return {
    state,
    catalog,
    fileErrors,
    operationError,
    busy,
    cancelling,
    dispatch,
    layout,
    statusReport,
    statusLoading,
    statusError,
    saving,
    activeTab,
    saveLayout: (positions: Record<string, NodePosition>) => {
      if (state.activeFile) saveLayout(state.activeFile, positions);
    },
    actions: {
      load,
      save,
      run,
      cancel,
      deleteWorkflow,
      createWorkflow,
      renameWorkflow,
      addStage: (stage: WorkflowStage) => dispatch({ type: "add_stage", stage }),
      updateStage: (stage: WorkflowStage) => dispatch({ type: "update_stage", stage }),
      renameStage: (oldName: string, newName: string) => dispatch({ type: "rename_stage", oldName, newName }),
      removeStage: (name: string) => dispatch({ type: "remove_stage", name }),
      setStages: (stages: WorkflowStage[]) => dispatch({ type: "set_stages", stages }),
      resetRun: () => dispatch({ type: "reset_run" }),
      clearOutput: () => dispatch({ type: "clear_output" }),
      switchFile: load,
      fetchStatus,
      setActiveTab,
      runOutdated,
    },
  };
}
