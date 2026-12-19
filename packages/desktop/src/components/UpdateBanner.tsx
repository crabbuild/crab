import { useEffect, useState } from "react";
import type { UpdateState } from "../../services/updater";
import { Button } from "@/components/ui/button";

export function useUpdateState() {
  const [state, setState] = useState<UpdateState>();
  useEffect(() => {
    const updater = window.crab?.updater;
    if (!updater) return;
    let changed = false;
    const unsubscribe = updater.onState(next => { changed = true; setState(next); });
    void updater.state().then(next => { if (!changed) setState(next); });
    return () => { changed = true; unsubscribe(); };
  }, []);
  return state;
}

export function UpdateBanner() {
  const state = useUpdateState();
  const [dismissed, dismiss] = useState<string>();
  if (!state || state.status === "disabled" || state.status === "checking" ||
      state.status === "current" || state.status === "idle") return null;
  const { version, status } = state;
  if (status === "available" && dismissed === version) return null;
  return (
    <div role="status" className="flex items-center gap-3 border-b border-border bg-card px-4 py-1.5 text-xs">
      {status === "available" && <>
        <span>Crab Desktop {version} is available.</span>
        <Button size="compact" className="ml-auto" onClick={() => window.crab.updater.download()}>Download</Button>
        <Button size="compact" variant="ghost" onClick={() => dismiss(version)}>Later</Button>
      </>}
      {status === "downloading" && <>
        <span>Downloading Crab Desktop {version}… {state.percent}%</span>
        <progress className="ml-auto" value={state.percent} max={100} />
      </>}
      {status === "ready" && <>
        <span>Crab Desktop {version} is ready. Save your work before closing.</span>
        <Button size="compact" className="ml-auto" onClick={() =>
          window.dispatchEvent(new CustomEvent("crab:close-request", { detail: "install" }))
        }>{state.installer ? "Quit and open installer" : "Install and restart"}</Button>
      </>}
      {status === "error" && <>
        <span>{state.message}</span>
        <Button size="compact" variant="outline" className="ml-auto" onClick={() => window.crab.updater.check()}>Check again</Button>
        <a href="https://github.com/crabbuild/crab/releases" className="underline">View releases</a>
      </>}
    </div>
  );
}
