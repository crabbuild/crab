import { useEffect, useMemo, useRef, useState } from "react";
import { CloudDownload } from "lucide-react";
import { isCancelledError, nextJobId, rpc } from "../ipc";
import { type OpenRepo, repositoryKey, useStore } from "../state";
import type { UseHydrationStatus } from "../hooks/useHydrationStatus";
import { fileBufferKey } from "../hooks/useFileBuffer";
import { fileBuffers } from "../lib/file-buffer-store";
import { formatBytes } from "../lib/format";
import { planOffline, readPolicy } from "../lib/offline-files";
import { Button } from "./ui/button";
import { Input } from "./ui/input";
import { Dialog, DialogContent, DialogTitle, DialogTrigger } from "./ui/dialog";

interface Props {
  repo: OpenRepo;
  hydration: UseHydrationStatus;
  status: Record<string, string>;
}

const MiB = 1024 ** 2;
const paused = () => !navigator.onLine || (window.crabPauseHydration ?? !!window.nsh);

export function OfflineFiles({ repo, hydration, status }: Props) {
  const key = "crab.offline.v1:" + repositoryKey(repo);
  const [policy, setPolicy] = useState(() => readPolicy(key));
  const [draft, setDraft] = useState(policy);
  const [search, setSearch] = useState("");
  const [open, setOpen] = useState(false);
  const [blocked, setBlocked] = useState(paused);
  const [failure, setFailure] = useState("");
  const [busy, setBusy] = useState(false);
  const active = useRef<string | null>(null);
  const interrupted = useRef<string | null>(null);
  const cancelled = useRef(false);
  const { runFileTransfer } = useStore();
  const { byPath, summary, refresh } = hydration;
  const id = repo.repo_id;
  const session = repo.native_session_id;
  const plan = useMemo(() => policy.pins.length || policy.evict
    ? planOffline(byPath.values(), policy, status) : null, [byPath, policy, status]);

  useEffect(() => {
    const route = () => {
      const stop = paused();
      setBlocked(stop);
      if (stop && active.current && session && interrupted.current !== active.current) {
        interrupted.current = active.current;
        void rpc.cancelOperation(id, active.current, session).catch(error => setFailure(String(error)));
      }
    };
    const resume = () => {
      route();
      if (!cancelled.current) setFailure("");
      if (policy.pins.length || policy.evict) refresh();
    };
    route();
    window.addEventListener("crab:network", route);
    window.addEventListener("offline", route);
    window.addEventListener("online", resume);
    window.addEventListener("crab:wake", resume);
    return () => {
      window.removeEventListener("crab:network", route);
      window.removeEventListener("offline", route);
      window.removeEventListener("online", resume);
      window.removeEventListener("crab:wake", resume);
    };
  }, [id, session, refresh, policy]);

  useEffect(() => {
    if (!plan || !summary || !session || blocked || busy || failure || active.current) return;
    const verb = plan.dehydrate.length ? "dehydrate" : "hydrate";
    if (verb === "hydrate" && plan.over) return;
    const paths = plan[verb].slice(0, 32);
    if (!paths.length) return;
    if (verb === "hydrate" ? !repo.capabilities?.canHydrateSelection : !repo.capabilities?.canDehydrateSelection) return;
    // Replan from verified publication receipts after each batch. A rejected
    // transfer stays stopped until the user retries, avoiding a failure loop.
    const timer = window.setTimeout(async () => {
      if (active.current || paused()) return;
      const job = nextJobId(verb);
      active.current = job;
      setBusy(true);
      let release: (() => void) | undefined;
      try {
        release = fileBuffers.protect(paths.map(path => fileBufferKey(repo, path)));
        await runFileTransfer(id, { verb, paths }, session, job);
      } catch (error) {
        if (!paused() && interrupted.current !== job) {
          cancelled.current = isCancelledError(error);
          setFailure(String(error));
        }
      } finally {
        release?.();
        active.current = null;
        interrupted.current = null;
        setBusy(false);
      }
    }, 350);
    return () => window.clearTimeout(timer);
  }, [plan, summary, session, blocked, busy, failure, id, repo, runFileTransfer]);

  const choices = useMemo(() => {
    if (!open) return [];
    const paths = new Set<string>();
    const query = search.toLowerCase();
    for (const path of byPath.keys()) {
      if (!path.toLowerCase().includes(query)) continue;
      for (let i = path.indexOf("/"); i >= 0; i = path.indexOf("/", i + 1)) paths.add(path.slice(0, i + 1));
      paths.add(path);
      if (paths.size >= 100) break;
    }
    return [...paths];
  }, [byPath, search, open]);

  if (!repo.capabilities?.canHydrateSelection && !policy.pins.length) return null;
  const preview = open ? planOffline(byPath.values(), draft, status) : null;
  const note = failure || (blocked ? "Waiting for an unrestricted connection" : busy ? "Updating offline files…" :
    plan?.over ? "Storage budget exceeded" : "Offline files");
  return <Dialog open={open} onOpenChange={value => {
    if (value) { setDraft(policy); setSearch(""); }
    setOpen(value);
  }}>
    <DialogTrigger asChild>
      <Button size="compact" variant="ghost" aria-label="Offline files" title={note}
        className={failure || plan?.over ? "text-warning" : undefined}><CloudDownload size={14} /></Button>
    </DialogTrigger>
    <DialogContent className="max-h-[85vh] max-w-xl overflow-y-auto" aria-describedby="offline-scope">
      <DialogTitle>Offline files · {repo.label}</DialogTitle>
      <p id="offline-scope" className="text-sm text-muted-foreground">Pinned files and folders download while this worktree is active. Background transfers wait on metered and offline connections.</p>
      <label className="grid gap-1 text-sm">Hydrated storage budget in MiB (0 for unlimited)
        <Input type="number" min="0" step="1" value={draft.budget / MiB}
          onChange={e => setDraft({ ...draft, budget: Math.max(0, Math.floor(Number(e.target.value))) * MiB })} />
      </label>
      <label className="flex items-center gap-2 text-sm">
        <input type="checkbox" checked={draft.evict} disabled={!draft.budget || !repo.capabilities?.canDehydrateSelection}
          onChange={e => setDraft({ ...draft, evict: e.target.checked })} />
        Free space automatically from verified, clean, unpinned files
      </label>
      <Input aria-label="Filter offline paths" placeholder="Filter files and folders…" value={search} onChange={e => setSearch(e.target.value)} />
      <div className="max-h-48 overflow-y-auto">
        {[...new Set([...draft.pins, ...choices])].map(path => {
          const checked = draft.pins.includes(path);
          return <label key={path} className="flex items-center gap-2 py-1 text-sm">
            <input type="checkbox" checked={checked} onChange={() => setDraft({ ...draft,
              pins: checked ? draft.pins.filter(p => p !== path) : [...draft.pins, path] })} />
            <span className="min-w-0 flex-1 truncate" title={path}>{path}</span>
            <span className="text-xs text-muted-foreground">{byPath.get(path)?.state}</span>
          </label>;
        })}
      </div>
      {preview && <div className="text-sm">
        {summary && <p>{formatBytes(preview.used)} hydrated · {formatBytes(preview.needed)} to download · {preview.dehydrate.length} to free</p>}
        {preview.over && <p className="text-warning">Increase the budget or unpin files to fit this selection.</p>}
        {!!preview.skipped && <p>Skipping {preview.skipped} modified, incomplete or missing files.</p>}
        <p role="status" className="break-words text-muted-foreground">{hydration.error || note}</p>
      </div>}
      <Button disabled={busy || !summary || !Number.isSafeInteger(draft.budget)} onClick={() => {
        localStorage.setItem(key, JSON.stringify(draft));
        setPolicy(draft);
        cancelled.current = false;
        setFailure("");
        refresh();
        setOpen(false);
      }}>{failure ? "Save and retry" : "Save offline settings"}</Button>
    </DialogContent>
  </Dialog>;
}
