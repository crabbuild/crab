import { FileDiff, GitBranch, RefreshCw, X } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { useFileWatcher, useFileWatcherRoot } from "../hooks/useFileWatcher";
import { onAgentEvent, rpc, type RepoHandle } from "../ipc";
import { isCommit, verifyRun } from "../lib/terminal-runs";
import type { LeafTab } from "../lib/terminal-split-tree";
import type { OpenRepo } from "../state";
import { DiffView } from "../views/DiffView";
import type { OpenRun } from "./TerminalRuns";
import { AgentReviewFiles, type ReviewFile } from "./AgentReviewFiles";
import { FileIcon } from "./FileIcon";
import { CodeEditor } from "./LazyEditors";
import { ResizableHandle, ResizablePanel, ResizablePanelGroup } from "./ui/resizable";
import { Button } from "./ui/button";

type Changes = Awaited<ReturnType<typeof window.crab.termLiveChanges>>;

export function AgentChanges({ repo, tab, run, reviewing, onReview, onClose }: {
  repo: OpenRepo;
  tab: LeafTab;
  run?: OpenRun;
  reviewing: boolean;
  onReview: (open: boolean) => void;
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
  const [selection, select] = useState<Pick<ReviewFile, "path" | "committed">>();
  const [viewed, setViewed] = useState(new Set<string>());
  const [split, setSplit] = useState(false);
  const [content, setContent] = useState(false);
  const [compact, setCompact] = useState(false);
  const sidebar = useRef<HTMLElement>(null);
  useEffect(() => {
    const workspace = sidebar.current?.closest("[data-agent-workspace]");
    if (!workspace) return;
    const observer = new ResizeObserver(([entry]) => setCompact(entry.contentRect.width < 880));
    observer.observe(workspace);
    return () => observer.disconnect();
  }, []);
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
    // Opening another view of this checkout can renew all its native readers.
    // Auxiliary handles aren't in the workspace store, so follow our own ID.
    const off = onAgentEvent(event => {
      if (!owned || event.method !== "repo:capabilities-changed") return;
      const next = event.params as Pick<RepoHandle, "repo_id" | "native_session_id">;
      if (next.repo_id !== owned.repo_id) return;
      owned = { ...owned, native_session_id: next.native_session_id };
      setHandle(owned);
      if (next.native_session_id) void update();
    });
    refresh.current = () => void update();
    document.addEventListener("visibilitychange", update);
    return () => {
      disposed = true;
      off();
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

  const rows = useMemo(() => {
    if (!changes) return [];
    const prior = new Set(baseline?.files.map(file => file.path));
    const files: ReviewFile[] = [
      ...changes.edits.map(file => ({ ...file, committed: false, prior: prior.has(file.path),
        revision: JSON.stringify([changes.head, file.code, file.fingerprint]) })),
      ...changes.committed.map(file => ({ ...file, committed: true, revision: changes.head })),
    ];
    return files.map(file => ({ ...file, recent: recent.includes(file.path) }));
  }, [changes, baseline, recent]);

  const selected = reviewing ? rows.find(file => file.path === selection?.path &&
    file.committed === selection.committed) ?? rows[0] : undefined;
  // Pin the first review choice so new edits above it cannot move the diff.
  useEffect(() => {
    if (selected && (selection?.path !== selected.path || selection.committed !== selected.committed)) {
      select({ path: selected.path, committed: selected.committed });
    }
  }, [selected, selection]);

  const target = handle && run ? { ...handle, path: run.cwd, label: run.name, openedAt: run.startedAt } : repo;
  const files = <aside ref={sidebar} aria-label="Agent changes" className="agent-changes flex h-full min-w-0 flex-col overflow-auto bg-card text-xs [body:has([data-agent-tray])_&]:pb-20">
    <div className="flex shrink-0 items-center gap-0.5 px-2 py-1">
      <strong className="mr-auto truncate pl-0.5 font-semibold">Changes <span className="font-normal tabular-nums text-muted-foreground">{changes && new Set(rows.map(file => file.path)).size}</span></strong>
      {!selected && <Button variant="ghost" size="xs" title="Review" aria-label="Review" disabled={!rows.length} onClick={() => onReview(true)}>
        <FileDiff /><span className="review-label">Review</span>
      </Button>}
      <Button variant="ghost" size="icon-xs" title="Refresh agent changes" onClick={() => refresh.current()}><RefreshCw /></Button>
      <Button variant="ghost" size="icon-xs" title="Hide agent changes" onClick={onClose}><X /></Button>
    </div>
    <div className="flex shrink-0 items-center gap-1.5 border-b px-2.5 pb-2 text-muted-foreground" title={[branch, cwd].filter(Boolean).join(" · ")}>
      <GitBranch size={13} aria-hidden className="shrink-0" />
      <span className="truncate">{run?.name ?? tab.presetName} · {branch ?? "Shared checkout"}</span>
    </div>
    {error ? <p role="alert" className="break-words p-2 text-destructive">{error}</p> :
      !changes ? <p role="status" className="p-2">Reading changes…</p> : <>
        {!branch && <p className="p-2 text-muted-foreground">Anyone with access can edit this checkout.</p>}
        {(changes.truncated || baseline?.truncated) && <p className="p-2 text-warning">Partial file list</p>}
        {!rows.length ? <p className="flex items-center gap-2 px-3 py-4 text-muted-foreground"><FileDiff aria-hidden size={14} />No changes yet</p> :
          <AgentReviewFiles source={rows} selection={selected} select={file => {
            select({ path: file.path, committed: file.committed });
            onReview(true);
          }} viewed={viewed} setViewed={setViewed} split={split} onSplit={() => { setContent(false); setSplit(!split); }} />}
      </>}
  </aside>;

  const diff = selected && changes && <section aria-label="Agent diff" className="flex h-full min-w-0 flex-col overflow-auto">
    <div className="flex shrink-0 items-center gap-1 border-b border-border bg-card px-2 py-1 text-xs">
      <FileIcon path={selected.path} kind="file" />
      <span className="mr-auto min-w-0 truncate font-mono" dir="rtl" title={selected.path}><bdi>{selected.path}</bdi></span>
      <Button size="xs" variant="ghost" className="aria-pressed:bg-accent" aria-pressed={!content} onClick={() => setContent(false)}>Diff</Button>
      <Button size="xs" variant="ghost" className="aria-pressed:bg-accent" aria-pressed={content} onClick={() => setContent(true)}>File</Button>
      <Button variant="ghost" size="icon-xs" aria-label="Close agent diff" onClick={() => onReview(false)}><X /></Button>
    </div>
    <div className="min-h-32 flex-1" key={JSON.stringify([target.native_session_id, selected.path, selected.committed, selected.revision])}>
      {!target.native_session_id ? <p role="status" className="p-3 text-xs">File reader unavailable. Check the repository connection.</p> :
        content ? <FileContent repo={target} path={selected.path} rev={selected.code.trim() === "D"
        ? selected.committed ? base : changes.head : selected.committed ? changes.head : undefined} /> :
        <DiffView hidePath repo={target} contextRepoId={repo.repo_id} agentTarget={run?.interactiveTab ? undefined : run?.runId}
          diffStyle={split ? "split" : "unified"} path={selected.path}
          base={selected.committed ? base : undefined} head={selected.committed ? changes.head : undefined} />}
    </div>
  </section>;

  return <>
    <ResizableHandle aria-label={diff ? "Resize chat and diff" : "Resize chat and changed files"} />
    {compact && diff ? <ResizablePanel id="review" order={2} defaultSize={62} minSize={42}>
      <ResizablePanelGroup direction="vertical" autoSaveId="agent-review-stacked">
        <ResizablePanel defaultSize={65} minSize={30}>{diff}</ResizablePanel>
        <ResizableHandle aria-label="Resize diff and changed files" aria-orientation="horizontal" />
        <ResizablePanel minSize={22}>{files}</ResizablePanel>
      </ResizablePanelGroup>
    </ResizablePanel> : <>
      {diff && <>
        <ResizablePanel id="diff" order={2} defaultSize={43} minSize={30}>{diff}</ResizablePanel>
        <ResizableHandle aria-label="Resize diff and changed files" />
      </>}
      <ResizablePanel id="files" order={3} defaultSize={compact ? 32 : 21} minSize={16} maxSize={48}>{files}</ResizablePanel>
    </>}
  </>;
}

function FileContent({ repo, path, rev }: { repo: OpenRepo; path: string; rev?: string }) {
  const [text, setText] = useState<string>();
  const [error, setError] = useState<string>();
  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    void rpc.readText(repo.repo_id, path, { native_session_id: repo.native_session_id ?? undefined, rev, max_bytes: 1024 * 1024, signal })
      .then(result => {
        if (signal.aborted) return;
        if (result.text === null || result.truncated) setError(result.reason || "Preview requires a text file up to 1 MiB.");
        else setText(result.text);
      }).catch(err => { if (!signal.aborted) setError(String(err)); });
    return () => controller.abort();
  }, [repo.repo_id, repo.native_session_id, path, rev]);
  return <div className="flex h-full flex-col">
    <div className="truncate border-b px-3 py-2 text-xs text-muted-foreground">{rev?.slice(0, 8) ?? "Working tree"} · Read only</div>
    {error ? <p role="alert" className="break-words p-3 text-xs text-warning">{error}</p> :
      text === undefined ? <p role="status" className="p-3 text-xs">Reading file…</p> :
        <div className="min-h-0 flex-1"><CodeEditor path={path} value={text} readOnly /></div>}
  </div>;
}
