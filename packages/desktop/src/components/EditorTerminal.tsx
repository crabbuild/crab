import { useSession } from "../lib/session-context";
import { createContext, useCallback, useContext, useLayoutEffect, useState } from "react";
import { Maximize2, Minimize2, Terminal, X } from "lucide-react";
import { Button } from "./ui/button";

export interface AgentSource {
  path: string;
  selection?: { start: number; end: number; text: string };
}

type Request = { cwd: string } | { source: AgentSource };

export function useTerminalDock(repoKey: string | null) {
  const sessions = useSession();
  const [dock, setDock] = useState<{ id: string; maximized: boolean; request?: Request }>();
  const [height, setHeight] = useState(40);
  const active = dock?.id === repoKey ? dock : undefined;
  // Persist visibility only. Editor selections and launch requests never replay.
  useLayoutEffect(() => {
    setDock(repoKey && sessions.activate(repoKey)?.terminalPanel ? { id: repoKey, maximized: false } : undefined);
  }, [sessions, repoKey]);
  const open = useCallback((request?: Request) => {
    if (!repoKey) return;
    sessions.update(repoKey, { terminalPanel: true });
    setDock({ id: repoKey, maximized: false, request });
  }, [repoKey, sessions]);
  const close = useCallback(() => {
    if (repoKey && sessions.activate(repoKey)?.terminalPanel) sessions.update(repoKey, { terminalPanel: false });
    setDock(undefined);
  }, [repoKey, sessions]);
  return {
    active, height, open,
    close,
    toggle: () => active ? close() : open(),
    maximize: () => active && setDock({ ...active, maximized: !active.maximized }),
    consume: () => setDock(current => current && current === active ? { ...current, request: undefined } : current),
    resize: (value: number) => setHeight(Math.max(20, Math.min(80, Math.round(value)))),
  };
}

export const EditorTerminal = createContext<ReturnType<typeof useTerminalDock> | null>(null);

export function EditorTerminalButton() {
  const dock = useContext(EditorTerminal);
  if (!dock) return null;
  return <Button variant="ghost" size="icon-xs" className="sticky right-1 ml-auto shrink-0 bg-card"
    aria-label="Toggle terminal panel" title="Toggle terminal panel (Ctrl+`)" aria-pressed={!!dock.active}
    onClick={dock.toggle}><Terminal /></Button>;
}

export function DockControls() {
  const dock = useContext(EditorTerminal);
  if (!dock?.active) return null;
  const label = dock.active.maximized ? "Restore terminal panel" : "Maximize terminal panel";
  return <>
    <Button variant="ghost" size="icon-xs" title={label} aria-label={label} onClick={dock.maximize}>
      {dock.active.maximized ? <Minimize2 /> : <Maximize2 />}
    </Button>
    <Button variant="ghost" size="icon-xs" title="Hide terminal panel" aria-label="Hide terminal panel" onClick={dock.close}><X /></Button>
  </>;
}

export function DockResizeHandle() {
  const dock = useContext(EditorTerminal);
  if (!dock?.active || dock.active.maximized) return null;
  return <div role="separator" aria-label="Resize terminal panel" aria-orientation="horizontal"
    aria-valuemin={20} aria-valuemax={80} aria-valuenow={dock.height} tabIndex={0}
    className="absolute inset-x-0 -top-0.5 z-10 h-1 cursor-row-resize touch-none hover:bg-primary focus-visible:bg-primary"
    onPointerDown={event => event.currentTarget.setPointerCapture(event.pointerId)}
    onPointerMove={event => {
      if (!event.currentTarget.hasPointerCapture(event.pointerId)) return;
      const bounds = event.currentTarget.closest("main")!.getBoundingClientRect();
      dock.resize(100 * (bounds.bottom - event.clientY) / bounds.height);
    }}
    onKeyDown={event => {
      if (event.key !== "ArrowUp" && event.key !== "ArrowDown") return;
      event.preventDefault();
      dock.resize(dock.height + (event.key === "ArrowUp" ? 5 : -5));
    }} />;
}
