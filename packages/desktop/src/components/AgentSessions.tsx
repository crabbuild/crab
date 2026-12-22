import { useEffect, useState } from "react";
import { GitBranch, Columns2 } from "lucide-react";
import { providers } from "../../services/terminal-providers";
import type { AgentComposerStore, Destination, Receipt } from "../lib/agent-composer";
import { checkoutChanges, runDiff } from "../lib/terminal-runs";
import { Button } from "./ui/button";
import { Dialog, DialogContent, DialogTitle } from "./ui/dialog";

export function AgentReceipt({ store, run, receipt }: {
  store: AgentComposerStore; run?: Destination; receipt: Receipt;
}) {
  const [state, setState] = useState("");
  const exited = run?.state === "exited";
  const active = run?.startedAt === receipt.startedAt && "tabId" in run ? run : undefined;
  useEffect(() => {
    let closed = false;
    let timer: ReturnType<typeof setTimeout>;
    const read = async () => {
      if (!active) return;
      const result = await store.receipt?.(active).catch(() => undefined);
      if (closed) return;
      const message = result?.deliveries.find(row => row.id === receipt.delivery);
      const readContext = receipt.contextId && result?.contextReads?.includes(receipt.contextId);
      const status = receipt.delivery ? "Last message · " + (message?.state ?? "Receipt unavailable")
        : receipt.steer ? "Steering accepted" : exited ? "" : "Started";
      const context = readContext ? "Context read (agent acknowledged)" : receipt.contextId ? "Read unconfirmed" : "";
      setState([status, context].filter(Boolean).join(" · "));
      if (!exited && (message?.state === "Queued" || receipt.contextId && !readContext || !result)) timer = setTimeout(read, 2000);
    };
    void read();
    return () => { closed = true; clearTimeout(timer); };
    // The run object also changes on unrelated terminal activity.
  }, [store, receipt, active?.tabId, exited]);
  return <p role="status" className="break-words text-muted-foreground">
    {providers[receipt.agent].name} · {receipt.name} · {active ? state : "Session unavailable"}
    {active && exited && (run.exitCode === 0 ? " · Run completed" : " · Run failed")}
  </p>;
}

export function SessionInfo({ run, repoId }: { run: Destination; repoId: string }) {
  const [files, setFiles] = useState<string[] | null>();
  const [expanded, setExpanded] = useState(false);
  const load = expanded || run.state === "running";
  useEffect(() => {
    let active = true;
    let timer: ReturnType<typeof setTimeout>;
    // A completed run already has a Changes panel. Avoid reopening the
    // auxiliary worktree just to put the cursor in the reply field.
    if (!load) return;
    const update = async () => {
      if (!document.hidden) {
        const changes = await checkoutChanges(repoId, run, false, false).catch(() => null);
        if (!active) return;
        setFiles(changes && [...new Set([...changes.changes.working, ...changes.changes.committed].map(f => f.path))]);
      }
      if (active && run.state === "running") timer = setTimeout(update, 10000);
    };
    void update();
    return () => { active = false; clearTimeout(timer); };
  }, [repoId, run.runId, run.startedAt, run.state, load]);
  return <details className="min-w-0 text-muted-foreground" onToggle={event => setExpanded(event.currentTarget.open)}>
    <summary className="cursor-pointer truncate hover:text-foreground" title={"Folder and changed files · " + run.cwd}>
      <GitBranch className="inline-block" size={12} /> {run.branch || "Shared checkout"} · {run.model || providers[run.agent].name}{run.effort && " · " + run.effort + " effort"}
    </summary>
    <div className="mt-1 break-all font-mono">{run.cwd}</div>
    <div className="mt-1 max-h-20 overflow-auto break-all">
      {files === undefined ? "Loading changes…" : files === null ? "Changes unavailable" :
        files.length ? <>{files.length} changed files{files.map(file => <div key={file} className="font-mono">{file}</div>)}</> : "No changed files"}
    </div>
  </details>;
}

function TaskResult({ repoId, run }: { repoId: string; run: Destination }) {
  const [paths, setPaths] = useState<{ path: string; committed: boolean }[]>([]);
  const [index, select] = useState(0);
  const [patch, setPatch] = useState("");
  const [error, setError] = useState("");
  const [version, refresh] = useState(0);
  useEffect(() => {
    let active = true;
    setError("");
    setPaths([]);
    void checkoutChanges(repoId, run, false, false).then(({ changes }) => {
      if (!active) return;
      const entries = [...changes.working.map(({ path }) => ({ path, committed: false })),
        ...changes.committed.map(({ path }) => ({ path, committed: true }))];
      setPaths(entries);
      if (!entries.length) setPatch("No changes");
      select(0);
    }).catch(err => { if (active) setError(String(err)); });
    return () => { active = false; };
  }, [repoId, run.runId, run.state, version]);
  useEffect(() => {
    const row = paths[index];
    if (!row) return;
    const controller = new AbortController();
    const args = row.committed ? [row.path, "--committed"] : [row.path];
    setPatch("Loading…");
    void runDiff(repoId, run, args, controller.signal).then(result => {
      if (!controller.signal.aborted) setPatch(result.patch ? result.patch + (result.truncated ? "\nPartial preview" : "")
        : "Open Agent runs for a rich comparison.");
    }).catch(err => { if (!controller.signal.aborted) setPatch(String(err)); });
    return () => controller.abort();
  }, [repoId, run.runId, paths, index]);
  const output = "finalAnswer" in run && run.finalAnswer;
  return <section className="grid min-w-0 content-start gap-2 rounded border p-3 text-xs">
    <header className="flex items-center gap-2"><strong>{run.name}</strong>{run.state === "running" ? "Running" : run.exitCode ? "Failed" : "Completed"}
      <Button type="button" size="xs" variant="ghost" className="ml-auto" onClick={() => refresh(version + 1)}>Refresh</Button>
    </header>
    <span className="truncate font-mono" title={run.cwd}>{run.branch}</span>
    <pre className="h-32 overflow-auto whitespace-pre-wrap break-words bg-muted p-2">{output || (run.state === "running" ? "Awaiting final answer…" : "Final answer unavailable")}</pre>
    {error ? <p role="alert">{error}</p> : <>
      {!!paths.length && <select className="h-8 w-full bg-card" aria-label={"Changed file for " + run.name} value={index} onChange={e => select(Number(e.target.value))}>
        {paths.map((row, i) => <option key={i} value={i}>{row.committed ? "Committed" : "Working"} · {row.path}</option>)}
      </select>}
      <pre className="max-h-[40vh] overflow-auto">{patch}</pre>
    </>}
  </section>;
}

export function CompareTasks({ batch, targets, repoId }: { batch: Receipt[]; targets: Destination[]; repoId: string }) {
  const [open, show] = useState(false);
  const runs = batch.flatMap(task => targets.filter(run => run.runId === task.runId && run.startedAt === task.startedAt));
  if (runs.length < 2) return null;
  return <>
    <Button type="button" size="xs" variant="ghost" onClick={() => show(true)}><Columns2 />Compare tasks</Button>
    <Dialog open={open} onOpenChange={show}>
      <DialogContent aria-describedby={undefined} className="max-h-[90vh] overflow-auto sm:max-w-[92vw]">
        <DialogTitle>Compare parallel tasks</DialogTitle>
        <div className="grid auto-cols-[minmax(20rem,1fr)] grid-flow-col gap-2 overflow-x-auto">
          {runs.map(run => <TaskResult key={run.runId + run.startedAt} run={run} repoId={repoId} />)}
        </div>
      </DialogContent>
    </Dialog>
  </>;
}
