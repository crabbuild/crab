import { FileDiff, RefreshCw, X } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { useFileWatcher, useFileWatcherRoot } from "../hooks/useFileWatcher";
import { rpc, type RepoHandle } from "../ipc";
import { isCommit, verifyRun } from "../lib/terminal-runs";
import type { LeafTab } from "../lib/terminal-split-tree";
import type { OpenRepo } from "../state";
import { DiffView } from "../views/DiffView";
import type { OpenRun } from "./TerminalRuns";
import { Button } from "./ui/button";

type Changes = Awaited<ReturnType<typeof window.crab.termLiveChanges>>;
type Row = Changes["edits"][number] & { committed?: boolean };

export function AgentChanges({ repo, tab, run, onReview, onClose }: {
  repo: OpenRepo;
  tab: LeafTab;
  run?: OpenRun;
  onReview: () => void;
  onClose: () => void;
}) {
  const { baseline } = tab;
  const branch = run?.branch;
  const cwd = branch ? run.cwd : repo.path;
  const start = branch ? run.base : baseline?.head;
  const base = isCommit(start) ? start : undefined;
  const [handle, setHandle] = useState<RepoHandle>();
  const [changes, setChanges] = useState<Changes>();
  const [error, setError] = useState<string>();
  const [selection, select] = useState<string>();
  const [recent, setRecent] = useState<string[]>([]);
  const refresh = useRef(() => {});
  const running = run?.state === "running";

  // RepoDetail already owns the main watcher. Only subscribe separately for
  // a verified auxiliary checkout and release its native handle on tab change.
  useFileWatcherRoot(handle ? cwd : undefined);
  useFileWatcher(cwd, () => refresh.current(), 400);
  useEffect(() => {
    let disposed = false, busy = false, queued = false;
    let owned: RepoHandle | undefined;
    let previous: Changes | undefined;
    let timer: ReturnType<typeof setTimeout>;
    async function update() {
      if (disposed || document.hidden) return;
      if (busy) { queued = true; return; }
      busy = true;
      try {
        if (branch && run && !owned) {
          await verifyRun(repo.repo_id, run);
          const binding = await rpc.storageConnections(repo.repo_id);
          if (disposed) return;
          owned = await rpc.openAuxiliaryWorktree(run.cwd, binding.selected_id);
          if (disposed) { await rpc.close(owned.repo_id); return; }
          setHandle(owned);
        }
        const next = await window.crab.termLiveChanges(owned?.repo_id ?? repo.repo_id, base);
        if (disposed) return;
        if (branch && next.branch !== branch) throw new Error("Worktree branch changed. Check Git → Worktrees.");
        const before = previous?.edits ?? baseline?.files ?? [];
        const touched = next.edits.filter(file => !before.some(old => old.path === file.path &&
          old.code === file.code && old.fingerprint === file.fingerprint)).map(file => file.path);
        if (previous && previous.head !== next.head) touched.push(...next.committed.map(file => file.path));
        if (touched.length) {
          setRecent(touched);
          clearTimeout(timer);
          timer = setTimeout(() => setRecent([]), 6000);
        }
        previous = next;
        setChanges(next);
        setError(undefined);
      } catch (err) {
        if (!disposed) { setChanges(undefined); setError(String(err)); }
      } finally {
        busy = false;
        if (queued) { queued = false; void update(); }
      }
    }
    refresh.current = () => void update();
    document.addEventListener("visibilitychange", update);
    return () => {
      disposed = true;
      clearTimeout(timer);
      document.removeEventListener("visibilitychange", update);
      if (owned) void rpc.close(owned.repo_id).catch(err => console.error("Closing live worktree failed", err));
    };
    // The run object includes volatile activity. Its checkout is fixed for this tab.
  }, [repo.repo_id, repo.native_session_id, branch, cwd, base, baseline]);
  useEffect(() => {
    refresh.current();
    // Commits can touch only Git metadata, outside the file watcher's scope.
    if (!running) return;
    const interval = setInterval(() => refresh.current(), 10000);
    return () => clearInterval(interval);
  }, [running, repo.repo_id, repo.native_session_id, branch, cwd, base, baseline]);

  const rows: Row[] = [...(changes?.edits ?? []), ...(changes?.committed ?? []).map(file => ({ ...file, committed: true }))];
  const key = (file: Row) => (file.committed ? "commit:" : "edit:") + file.path;
  const selected = rows.find(file => key(file) === selection);
  const target = handle && run ? { ...handle, path: run.cwd, label: run.name, openedAt: run.startedAt } : repo;
  const prior = new Set(baseline?.files.map(file => file.path));
  return <>
    {selected && changes && <section aria-label="Agent diff" className="flex min-w-0 basis-[44%] flex-col border-l border-border">
      <div className="flex items-center justify-between border-b border-border px-2 py-1 text-xs">
        {selected.committed ? "Committed changes" : "Working changes"}
        <Button variant="ghost" size="icon-xs" aria-label="Close agent diff" onClick={() => select(undefined)}><X /></Button>
      </div>
      <div className="min-h-0 flex-1">
        <DiffView key={JSON.stringify([selection, changes.head, selected.fingerprint])} repo={target}
          agentTarget={run?.runId} path={selected.path} base={selected.committed ? base : undefined} head={selected.committed ? changes.head : undefined} />
      </div>
    </section>}
    <aside aria-label="Agent changes" className="flex w-64 max-w-[32%] shrink-0 flex-col border-l border-border bg-card text-xs">
      <div className="flex items-center gap-1 px-2 py-1">
        <strong className="mr-auto truncate">Changes {changes && new Set(rows.map(file => file.path)).size}</strong>
        {run && <Button variant="ghost" size="xs" onClick={onReview}><FileDiff />Review</Button>}
        <Button variant="ghost" size="icon-xs" aria-label="Refresh agent changes" onClick={() => refresh.current()}><RefreshCw /></Button>
        <Button variant="ghost" size="icon-xs" aria-label="Hide agent changes" onClick={onClose}><X /></Button>
      </div>
      <div className="truncate border-b border-border px-2 pb-2 text-muted-foreground" title={cwd}>
        {run?.name ?? tab.presetName} · {branch ?? "Shared checkout"}
      </div>
      <div className="min-h-0 flex-1 overflow-auto p-1">
        {error ? <p role="alert" className="break-words p-2 text-destructive">{error}</p> :
          !changes ? <p role="status" className="p-2">Reading changes…</p> : <>
            {!branch && <p className="p-1 text-muted-foreground">Anyone with access can edit this checkout.</p>}
            {(changes.truncated || baseline?.truncated) && <p className="p-1 text-warning">Partial file list</p>}
            {!rows.length && <p className="p-2 text-muted-foreground">No changes yet</p>}
            {rows.map(file => <Button key={key(file)} variant="ghost" size="xs" title={file.path}
              aria-pressed={selection === key(file)} onClick={() => select(key(file))}
              className="h-auto w-full justify-start gap-1.5 py-1 aria-pressed:bg-accent">
              <span className="font-mono text-muted-foreground">{file.code === "??" ? "New" : file.code.trim()}</span>
              <span className="min-w-0 flex-1 text-left">
                <span className="block truncate" dir="rtl"><bdi>{file.path}</bdi></span>
                <span className="block text-[10px] text-muted-foreground">
                  {file.committed ? "Committed" : "Working"}{prior.has(file.path) && " · Pre-existing"}
                  {recent.includes(file.path) && <span className="text-info"> · Recent</span>}
                </span>
              </span>
              {file.added !== undefined && <span className="tabular-nums text-success">+{file.added} <span className="text-destructive">−{file.deleted}</span></span>}
            </Button>)}
          </>}
      </div>
    </aside>
  </>;
}
