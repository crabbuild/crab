import { useEffect, useRef, useState } from "react";
import { Button } from "./ui/button";
import { Dialog, DialogContent, DialogTitle } from "./ui/dialog";
import { checkResults } from "../lib/terminal-checks";
import { rpc } from "../ipc";
import { rangeFor, runChanges, type AgentRun, type Integration } from "../lib/terminal-runs";
import { programLabels } from "../lib/terminal-program-status";
import type { TerminalHelpers } from "../lib/terminal-helpers";
import type { OpenRepo } from "../state";
import { DiffView } from "../views/DiffView";

interface Props {
  repo: OpenRepo;
  runs: ReturnType<TerminalHelpers["runs"]>;
  selected: AgentRun | null;
  reports: ReturnType<TerminalHelpers["reports"]>;
  onRead: (id: string) => void;
  onCheck?: (path: string) => Promise<void>;
  onContinue?: (run: AgentRun, resume?: boolean, clear?: boolean) => void;
  onIntegrate?: (action: Integration, sha?: string) => void;
  onSelect: (run: AgentRun | null) => void;
  onClose: () => void;
}

export function TerminalRuns({ repo, runs, reports, onRead, onCheck, selected, onContinue, onIntegrate, onSelect, onClose }: Props) {
  return (
    <Dialog open onOpenChange={open => { if (!open) onClose(); }}>
      <DialogContent aria-describedby={undefined} className={selected
        ? "flex h-[80vh] max-w-[90vw] flex-col gap-3 p-4" : "max-w-xl"}>
        <DialogTitle className="truncate pr-8 text-sm">
          {selected ? `${selected.name} · ${selected.agent} · ${selected.branch ?? "Shared checkout"}` : "Agent runs"}
        </DialogTitle>
        {selected ? (
          <RunReview runs={runs} key={selected.runId} run={selected} repo={repo} onCheck={onCheck} integrate={selected.branch && selected.tip && selected.exitCode !== undefined ? onIntegrate : undefined} back={() => onSelect(null)} />
        ) : (
          <div className="max-h-[65vh] space-y-2 overflow-auto">
            {reports.map((message, index) => <details key={message.runId + ":" + index} className="text-xs">
              <summary className="cursor-pointer text-primary">Report · {message.from} · {message.runId?.slice(1, 9)}</summary>
              <p className="my-2 whitespace-pre-wrap break-words select-text">{message.text}</p>
              {message.runId && reports.find(m => m.runId === message.runId) === message &&
                <Button size="compact" onClick={() => onRead(message.runId!)}>Mark read</Button>}
            </details>)}
            {runs.map(run => (
              <div key={run.runId} className="flex items-center gap-3 rounded border border-border p-3 text-xs">
                <div className="min-w-0 flex-1 space-y-1">
                  <div className="flex flex-wrap items-center gap-2">
                    <strong>{run.name}</strong>
                    <span>{run.agent}{run.durableId ? " · Durable" : ""}</span>
                    <span className="text-muted-foreground">
                      {run.state === "running"
                        ? run.activity && programLabels[run.activity]
                        : run.state === "interrupted" ? "Interrupted"
                        : run.exitCode !== 0 ? `Exit ${run.exitCode}` : run.reported ? "Done" : "No report"}
                    </span>
                    {"unread" in run && run.unread > 0 && <span className="text-primary">{run.unread} unread</span>}
                  </div>
                  <p className="truncate font-mono" title={run.cwd}>{run.branch ?? "Shared checkout"}</p>
                  <p className="text-muted-foreground">{new Date(run.startedAt).toLocaleString()}</p>
                </div>
                {run.draft && <Button size="compact" variant="ghost" disabled={!onContinue}
                  onClick={() => onContinue?.(run, false, true)}>Clear draft</Button>}
                {run.state === "running" && run.durableId && (
                  <Button size="compact" variant="outline" disabled={!onContinue} onClick={() => onContinue?.(run, true)}>
                    {run.draft ? "Edit draft" : "Draft follow-up"}
                  </Button>
                )}
                {run.branch && run.state !== "running" && run.session && (
                  <Button size="compact" variant="outline" disabled={!onContinue}
                    aria-label={`Resume ${run.name}`} onClick={() => onContinue?.(run, true)}>{run.draft ? "Review draft" : "Resume"}</Button>
                )}
                {!("unread" in run) && (
                  <Button size="compact" variant="outline" disabled={!onContinue}
                    aria-label={`Continue ${run.name}`} onClick={() => onContinue?.(run)}>Continue</Button>
                )}
                <Button size="compact" aria-label={`Review changes for ${run.name}`} onClick={() => onSelect(run)}>Review changes</Button>
              </div>
            ))}
            <p className="text-xs text-muted-foreground">Resume reopens the CLI conversation. Close the helper tab to continue with a fresh task.</p>
          </div>
        )}
      </DialogContent>
    </Dialog>
  );
}

function RunReview({ repo, run, runs, back, integrate, onCheck }: { onCheck?: Props["onCheck"]; runs: Props["runs"]; repo: OpenRepo; run: AgentRun; back: () => void; integrate?: Props["onIntegrate"] }) {
  const peers = useRef(runs);
  peers.current = runs;
  const [latest, setLatest] = useState(false);
  const [revision, refresh] = useState(0);
  const [result, setResult] = useState<Awaited<ReturnType<typeof runChanges>>>();
  const [error, setError] = useState<string>();
  const [selection, select] = useState<{ path: string; committed: boolean }>();
  useEffect(() => {
    let disposed = false;
    let owned: string | undefined;
    setResult(undefined);
    setError(undefined);
    select(undefined);
    const release = (id: string) => void rpc.close(id).catch(error => console.error("Closing agent worktree failed", error));
    void runChanges(repo.repo_id, rangeFor(run, latest), true, peers.current.filter(peer => "unread" in peer && peer.cwd !== run.cwd)).then(next => {
      owned = next.handle?.repo_id;
      if (!disposed) setResult(next);
      else if (owned) release(owned);
    }).catch(err => { if (!disposed) setError(err instanceof Error ? err.message : String(err)); });
    return () => { disposed = true; if (owned) release(owned); };
  }, [repo.repo_id, repo.native_session_id, run, revision, latest]);

  const [checks, setChecks] = useState<Awaited<ReturnType<typeof checkResults>>>();
  const [workflows, setWorkflows] = useState<string[]>([]);
  const [file, setFile] = useState("");
  const [notice, setNotice] = useState("");
  const canCheck = !!integrate;
  useEffect(() => {
    if (!result) return;
    const id = result.handle?.repo_id ?? repo.repo_id;
    let live = true;
    let sequence = 0;
    const update = (event?: Event) => {
      if (event instanceof CustomEvent && (event.detail.repoId !== repo.repo_id || event.detail.event.stage)) return;
      const request = ++sequence;
      void checkResults(id, run.cwd).then(value => { if (live && request === sequence) setChecks(value); });
    };
    setChecks(undefined);
    update();
    if (canCheck) void rpc.workflowList(id).then(({ files }) => {
      if (live) setWorkflows(files);
    }).catch(err => { if (live) setNotice(String(err)); });
    window.addEventListener("crab:workflow-progress", update);
    return () => { live = false; window.removeEventListener("crab:workflow-progress", update); };
  }, [result, repo.repo_id, run.cwd, canCheck]);

  const target = result?.handle ? { ...result.handle, path: run.cwd, label: run.name, openedAt: run.startedAt } : repo;
  return (
    <>
      <div className="flex items-center gap-3 text-xs">
        <Button size="compact" onClick={back}>All runs</Button>
        <span className="min-w-0 flex-1 truncate font-mono text-muted-foreground" title={run.cwd}>{run.cwd}</span>
        {run.taskBase && run.taskBase !== run.base && (
          <Button size="compact" variant="outline" onClick={() => setLatest(value => !value)}>
            {latest ? "Show all tasks" : "Show latest task"}
          </Button>
        )}
        {result && result.changes.current !== result.changes.head && <span>Branch changed since exit. Review in Git → Worktrees.</span>}
        {latest && <span>Latest task · switch to all tasks to merge</span>}
        {result && !latest && integrate && result.changes.current === result.changes.head && <>
          {!!result.changes.commits.length && <Button size="compact" onClick={() => integrate("merge")}>Merge commits</Button>}
          <Button variant="outline" size="compact" disabled={!!result.changes.working.length}
            onClick={() => integrate("discard")}>Remove worktree</Button>
        </>}
        <Button size="compact" disabled={!result && !error} onClick={() => refresh(n => n + 1)}>Refresh changes</Button>
      </div>
      {run.branch && run.exitCode !== undefined && !run.tip && <p className="text-xs text-warning">Final commit unverified. Review in Git → Worktrees.</p>}
      {result && <div className="flex flex-wrap gap-3 text-xs text-muted-foreground">
        <span>{run.agent} · {run.exitCode === undefined ? "Exit unverified" : "Exit " + run.exitCode}
          {run.reported ? " · Agent report received" : ""} · Checks {checks?.status ?? "unverified"}</span>
        {checks?.checks.map(check => <span key={check.id} title={check.head}>{check.path} · {check.stages.join(", ")} · {check.status}</span>)}
        {!!workflows.length && onCheck && integrate && <>
          {workflows.length > 1 && <select aria-label="Check workflow" className="max-w-44 bg-background"
            value={file || workflows[0]} onChange={event => setFile(event.target.value)}>
            {workflows.map(path => <option key={path}>{path}</option>)}
          </select>}
          <Button size="compact" variant="outline" disabled={checks?.status === "running"} onClick={() => {
            setNotice("");
            void onCheck(file || workflows[0]).catch(err => setNotice(String(err)));
          }}>Run checks</Button>
        </>}
        {notice && <span role="alert" className="text-warning">{notice}</span>}
        <span>{result.changes.summary.files} paths · Committed +{result.changes.summary.added} −{result.changes.summary.deleted}
          {" · "}{result.changes.summary.binary} binary</span>
        <span>Git {result.changes.summary.storage.git} · LFS {result.changes.summary.storage.lfs} · Crab/Xet {result.changes.summary.storage.crab}
          {" · "}{result.changes.summary.storage.pointerBytes.toLocaleString()} logical pointer bytes
          {!!result.changes.summary.storage.unknown && " · " + result.changes.summary.storage.unknown + " unknown"}</span>
        {result.changes.overlaps.map(peer => <span key={peer.branch} className="text-warning">
          Overlaps {peer.name} ({peer.branch}) on {peer.paths.slice(0, 5).join(", ")}</span>)}
        <span>{result.changes.staged.length} staged · {result.changes.unstaged.length} unstaged · {result.changes.untracked.length} untracked</span>
        {result.changes.changedAfterExit && <span className="text-warning">Checkout differs from exit snapshot or snapshot incomplete
          {!!result.changes.changedPaths.length && " · Changed " + result.changes.changedPaths.slice(0, 5).join(", ")}
          {!!result.changes.uncertain.length && " · Unverified " + result.changes.uncertain.slice(0, 5).join(", ")}</span>}
        {!!run.tasks?.length && <details className="max-h-24 overflow-auto"><summary>{run.tasks.length} task snapshots</summary>
          {run.tasks.map(task => <p key={task.time}>{new Date(task.time).toLocaleString()} · {task.start.slice(0, 8)}…{task.end.slice(0, 8)} · {task.files.length}{task.truncated ? "+" : ""} local changes</p>)}
        </details>}
      </div>}
      {!run.branch && <p className="text-xs text-warning">Shared checkout. Changes can include your edits and work by other agents.</p>}
      {error ? <p role="alert" className="break-words text-xs text-destructive">{error}</p> : !result
        ? <p role="status" className="text-xs">Checking worktree…</p>
        : <div className="flex min-h-0 flex-1 overflow-hidden rounded border border-border">
            <div className="w-1/4 min-w-40 overflow-auto border-r border-border p-2">
              {result.changes.commits.map(commit => (
                <div key={commit.sha} className="flex items-center gap-1 py-1 text-xs" title={commit.sha + " " + commit.subject}>
                  <span className="min-w-0 flex-1 truncate"><code>{commit.sha.slice(0, 8)}</code> {commit.subject}</span>
                  {integrate && result.changes.current === result.changes.head && <Button variant="outline" size="compact" onClick={() => integrate("cherry-pick", commit.sha)}>Cherry-pick</Button>}
                </div>
              ))}
              {[false, true].map(committed => {
                const files = committed ? result.changes.committed : result.changes.working;
                if (committed && !run.base) return null;
                return <div key={String(committed)} className="mb-3 text-xs">
                  <h3 className="px-1 py-2 font-medium">{committed ? "Committed since launch" : "Working changes"} · {files.length}</h3>
                  {files.map((file, index) => (
                    <Button key={index} size="compact" variant="ghost" title={file.path}
                      aria-pressed={selection?.path === file.path && selection.committed === committed}
                      className="w-full justify-start gap-2 px-1 font-mono aria-pressed:bg-accent"
                      onClick={() => select({ path: file.path, committed })}>
                      <span className="whitespace-pre text-muted-foreground">{"code" in file ? file.code : file.status}</span>
                      <span className="truncate">{file.path}</span>
                    </Button>
                  ))}
                </div>;
              })}
            </div>
            <div className="min-w-0 flex-1">
              {selection ? <DiffView key={selection.committed ? "committed:" + selection.path : selection.path} repo={target} contextRepoId={repo.repo_id} path={selection.path}
                base={selection.committed ? result.changes.base : undefined} head={selection.committed ? result.changes.head : undefined} />
                : <p className="p-4 text-xs text-muted-foreground">{result.changes.working.length || result.changes.committed.length
                  ? "Select a file to compare versions." : "No changes in this checkout."}</p>}
            </div>
          </div>}
    </>
  );
}
