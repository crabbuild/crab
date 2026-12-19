import { useState } from "react";
import { ChevronDown } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { rpc } from "../ipc";
import { localPathName } from "../lib/local-path-name";
import type { StartupCommand } from "../lib/terminal-presets";
import { type OpenRepo, useStore } from "../state";
import { TerminalPresetMenu } from "./PresetDropdown";

interface Props {
  repo: OpenRepo;
  onClose: () => void;
  onLaunch: (id: string, preset: StartupCommand | null) => void;
}

export function AgentWorktree({ repo, onClose, onLaunch }: Props) {
  const [branch, setBranch] = useState("");
  const [preset, setPreset] = useState<StartupCommand | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [created, setCreated] = useState("");
  const { addRepo } = useStore();
  const name = branch.trim();
  const path = (repo.path ?? "").replace(/[\\/]+$/, "") + "-" + name.replaceAll("/", "-");
  const invalid = !repo.path || repo.is_remote || !repo.capabilities?.canWorktree ||
    !name || name.startsWith("-") || /[\\\s]/.test(name);

  async function launch() {
    if (invalid || busy) return;
    setBusy(true);
    setError("");
    try {
      // Reopening a newly created checkout can fail independently. Keep it
      // available for retry without rerunning worktree add or deleting files.
      let cwd = created;
      if (!cwd) {
        const result = await rpc.gitWorktreeAdd(repo.repo_id, {
          branch: name, path, create_branch: true, hydration: "pointers_only",
        });
        if (!result.created) throw new Error("No new worktree was created.");
        cwd = result.worktree?.path || result.path;
        if (!cwd) throw new Error("Git did not return the new worktree path.");
        setCreated(cwd);
      }
      const handle = await rpc.openLocal(cwd);
      addRepo({ ...handle, path: cwd, label: "↳ worktree:" + localPathName(cwd), openedAt: Date.now() });
      // A saved preset can override cwd. An isolated launch always targets
      // the checkout returned by Git, never the original repository.
      onLaunch(handle.repo_id, preset && { ...preset, cwd, preferDaemon: true });
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally { setBusy(false); }
  }

  return (
    <Dialog open onOpenChange={open => { if (!open && !busy) onClose(); }}>
      <DialogContent aria-describedby="worktree-destination">
        <DialogTitle>New worktree with agent</DialogTitle>
        <label className="grid gap-2 text-sm">New branch
          <Input autoFocus value={branch} disabled={busy || !!created}
            onChange={event => setBranch(event.target.value)} placeholder="feature/my-task" />
        </label>
        <div id="worktree-destination" className="break-all text-xs text-muted-foreground">
          {created ? "Created " + created : name ? path : "Create a sibling checkout from HEAD in " + repo.label}.
          {" "}Large files stay as pointers.
        </div>
        <TerminalPresetMenu onSelect={setPreset} onSpawnPlain={() => setPreset(null)}>
          <Button variant="outline" className="justify-between" disabled={busy} aria-label="Choose worktree CLI">
            {preset?.name ?? "Choose CLI or use a shell"} <ChevronDown size={14} />
          </Button>
        </TerminalPresetMenu>
        {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
        <Button disabled={busy || invalid} onClick={() => void launch()}>
          {busy ? "Opening…" : (created ? "Retry opening " : "Create and launch ") + (preset?.name ?? "terminal")}
        </Button>
      </DialogContent>
    </Dialog>
  );
}
