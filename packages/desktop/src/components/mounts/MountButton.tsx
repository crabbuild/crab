import { FolderOpen, HardDrive } from "lucide-react";
import { useState } from "react";
import type { MountCommand, MountEntry } from "../../../services/mount-ipc";
import { requestConfirmation, requestPrompt } from "../../lib/application-dialogs";
import { Button } from "../ui/button";
import { Dialog, DialogContent, DialogTitle, DialogTrigger } from "../ui/dialog";
import { Input } from "../ui/input";

export function MountButton({ repoId }: { repoId: string }) {
  const [entries, setEntries] = useState<MountEntry[]>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [folder, setFolder] = useState("");
  const [ref, setRef] = useState("HEAD");

  async function run(command: MountCommand) {
    setError("");
    setBusy(true);
    try {
      setEntries(await window.crab.mounts(repoId, command));
      if (command.action === "mount") setFolder("");
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally { setBusy(false); }
  }

  return <Dialog key={repoId} onOpenChange={open => { if (open) void run({ action: "list" }); }}>
    <DialogTrigger asChild>
      <Button size="compact" variant="ghost" title="On-demand mounts" aria-label="On-demand mounts"><HardDrive size={14} /></Button>
    </DialogTrigger>
    <DialogContent className="max-h-[85vh] max-w-xl overflow-auto" aria-describedby="mount-hint">
      <DialogTitle>On-demand mounts</DialogTitle>
      <p id="mount-hint" className="text-sm text-muted-foreground">
        Open a read-only snapshot in other apps. Files load as you read them. Refresh manually to see new commits.
        Mounts stay active until unmounted and require a supported system filesystem client. On Windows, enter an unused drive letter (for example, Z:).
      </p>
      <div className="flex gap-2">
        <Input aria-label="Mount folder or drive" placeholder="Empty folder outside the repository or unused drive" value={folder} onChange={e => setFolder(e.target.value)} />
        <Button variant="outline" onClick={async () => {
          const path = await window.crab.workspace.pickDirectory();
          if (path) setFolder(path);
        }}><FolderOpen size={14} /> Browse</Button>
      </div>
      <div className="flex gap-2">
        <Input aria-label="Mount revision" placeholder="Branch or ref" value={ref} onChange={e => setRef(e.target.value)} />
        <Button disabled={busy || !folder || !ref.trim()} onClick={() => void run({ action: "mount", mountpoint: folder, ref: ref.trim() })}>Mount read-only</Button>
      </div>
      {error && <p role="alert" className="break-words text-sm text-destructive">{error}</p>}
      {busy && <p role="status">Checking mounts…</p>}
      {entries.map(({ mountpoint, ref: revision, state, backend, read_only }) =>
        <div key={mountpoint} className="grid gap-2 border-t pt-3 text-sm">
          <span className="break-all">{mountpoint}</span>
          <span className="text-muted-foreground">{revision} · {backend ?? "Unknown backend"} · {state} · {read_only ? "Read-only" : "Writable · manage with the CLI"}</span>
          <div className="flex flex-wrap gap-2">
            <Button variant="outline" size="compact" onClick={() => void window.crab.fsReveal(/^[A-Za-z]:$/.test(mountpoint) ? mountpoint + "\\" : mountpoint)}>Reveal</Button>
            {read_only && <>
              <Button size="compact" variant="outline" disabled={busy} onClick={() => void run({ action: "refresh", mountpoint })}>Refresh</Button>
              <Button size="compact" variant="outline" disabled={busy} onClick={async () => {
                const next = await requestPrompt("Switch mount to branch or ref", revision);
                if (next?.trim()) await run({ action: "switch", mountpoint, ref: next.trim() });
              }}>Switch ref</Button>
              <Button size="compact" variant="outline" disabled={busy} onClick={async () => {
                if (await requestConfirmation("Unmount " + mountpoint + "? Close files in other apps first.")) await run({ action: "unmount", mountpoint });
              }}>Unmount</Button>
            </>}
          </div>
        </div>)}
    </DialogContent>
  </Dialog>;
}
