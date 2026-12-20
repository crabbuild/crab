import { useEffect, useState } from "react";
import { History } from "lucide-react";
import type { Checkpoint } from "../../services/git-workspace";
import { rpc } from "../ipc";
import { type OpenRepo, useStore } from "../state";
import { fileBufferKey } from "../hooks/useFileBuffer";
import { fileBuffers } from "../lib/file-buffer-store";
import { requestConfirmation, requestPrompt } from "../lib/application-dialogs";
import { localPathName } from "../lib/local-path-name";
import { Button } from "./ui/button";
import { Dialog, DialogContent, DialogTitle, DialogTrigger } from "./ui/dialog";

function label(entry: Checkpoint) {
  const action = entry.reason === "manual" ? "Manual" : "Before " + entry.reason;
  return [action, entry.branch, new Date(entry.time).toLocaleString()].filter(Boolean).join(" · ");
}

export function Recovery({ repo }: { repo: OpenRepo }) {
  const { addRepo } = useStore();
  const [open, setOpen] = useState(false);
  const [entries, setEntries] = useState<Checkpoint[]>([]);
  const [ref, setRef] = useState("");
  const [other, setOther] = useState("");
  const [changes, setChanges] = useState<Awaited<ReturnType<typeof rpc.compareRecovery>> | null>(null);
  const [message, setMessage] = useState("");
  const [busy, setBusy] = useState(false);
  const id = repo.repo_id;
  const selected = entries.find(entry => entry.ref === ref);

  async function run(action: () => Promise<void>) {
    setBusy(true);
    setMessage("");
    try { await action(); }
    catch (error) { setMessage(String(error)); }
    finally { setBusy(false); }
  }

  async function refresh() {
    const next = await rpc.recovery(id);
    setEntries(next);
    setRef(next[0]?.ref ?? "");
    setOther("");
  }

  useEffect(() => {
    if (!open || !ref) return;
    let current = true;
    setChanges(null);
    void rpc.compareRecovery(id, ref, other).then(result => {
      if (current) setChanges(result);
    }).catch(error => { if (current) setMessage(String(error)); });
    return () => { current = false; };
  }, [id, open, ref, other]);

  async function preview(entry: Checkpoint) {
    const path = repo.path + "-preview-" + entry.time;
    const result = await rpc.gitWorktreeAdd(id, { path, branch: entry.sha, detach: true, hydration: "pointers_only" });
    const cwd = result.worktree?.path || result.path;
    if (!result.created || !cwd) throw new Error("No preview worktree was created.");
    const handle = await rpc.openLocal(cwd);
    addRepo({ ...handle, path: cwd, label: localPathName(cwd), openedAt: Date.now() });
    setOpen(false);
  }

  async function restore(path: string) {
    const release = fileBuffers.protect([fileBufferKey(repo, path)]);
    try {
      if (!await requestConfirmation("Replace " + path + " in the working tree? Crab will save a checkpoint first.")) return;
      await rpc.restoreRecovery(id, ref, path);
      await refresh();
      setMessage("Restored " + path);
    } finally { release(); }
  }

  return (
    <Dialog open={open} onOpenChange={value => {
      setOpen(value);
      if (value) void run(refresh);
    }}>
      <DialogTrigger asChild>
        <Button variant="ghost" size="compact" title="Recovery" aria-label="Recovery"><History size={14} /></Button>
      </DialogTrigger>
      <DialogContent className="max-h-[85vh] max-w-xl overflow-y-auto" aria-describedby="recovery-scope">
        <DialogTitle>Recovery · {repo.label}</DialogTitle>
        <p id="recovery-scope" className="text-sm text-muted-foreground">The last 30 checkpoints for this worktree keep tracked files and branch tips. Untracked files and unsaved editor changes are excluded.</p>
        <Button variant="outline" disabled={busy} onClick={() => void run(async () => {
          await rpc.checkpoint(id);
          await refresh();
        })}>Save checkpoint</Button>
        {!entries.length && !busy && <p>No checkpoints yet.</p>}
        {selected && <>
          <label className="grid gap-1 text-sm">Checkpoint
            <select className="w-full rounded border bg-background p-2" value={ref} onChange={e => setRef(e.target.value)}>
              {entries.map(entry => <option key={entry.ref} value={entry.ref}>{label(entry)}</option>)}
            </select>
          </label>
          <div className="flex flex-wrap gap-2">
            <Button disabled={busy} onClick={() => void run(() => preview(selected))}>Preview in new worktree</Button>
            <Button variant="outline" disabled={busy} onClick={() => void run(async () => {
              const name = await requestPrompt("Create a branch at this checkpoint", selected.reason === "delete" ? selected.branch : "");
              if (!name) return;
              await rpc.gitBranchCreate(id, name, { start_point: selected.sha });
              setMessage("Created branch " + name);
            })}>Recover as branch</Button>
          </div>
          <label className="grid gap-1 text-sm">Compare with
            <select className="w-full rounded border bg-background p-2" value={other} onChange={e => setOther(e.target.value)}>
              <option value="">Working tree</option>
              {entries.map(entry => <option key={entry.ref} value={entry.ref}>{label(entry)}</option>)}
            </select>
          </label>
          <div className="max-h-52 overflow-y-auto text-sm">
            {changes?.length === 0 && <p>No tracked differences.</p>}
            {changes?.map(({ status, path }) => (
              <div key={path} className="flex items-center justify-between gap-2 border-b py-1">
                <span className="break-all font-mono">{status} {path}</span>
                {!other && status !== "A" && <Button size="compact" disabled={busy} onClick={() => void run(() => restore(path))}>Restore file</Button>}
              </div>
            ))}
          </div>
        </>}
        {message && <p role="status" className="break-words text-sm">{message}</p>}
      </DialogContent>
    </Dialog>
  );
}
