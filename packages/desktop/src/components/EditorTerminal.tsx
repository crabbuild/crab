import { useSession } from "../lib/session-context";
import { createContext, useCallback, useContext, useLayoutEffect, useRef, useState } from "react";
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
    active, open,
    close,
    toggle: () => active ? close() : open(),
    maximize: () => active && setDock({ ...active, maximized: !active.maximized }),
    consume: () => setDock(current => current && current === active ? { ...current, request: undefined } : current),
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
  const visible = !!dock?.active && !dock.active.maximized;
  const handle = useRef<HTMLDivElement>(null);
  const drag = useRef<{ y: number; height: number; total: number }>();
  const [height, setHeight] = useState(40);

  // Size both siblings in one layout pass without rendering the app on every move.
  useLayoutEffect(() => {
    const main = handle.current?.closest("main");
    if (!main) return;
    main.style.setProperty("--terminal-panel-height", height + "%");
    return () => { main.style.removeProperty("--terminal-panel-height"); };
  }, [height, visible]);

  if (!visible) return null;
  const resize = (value: number) => setHeight(Math.max(20, Math.min(80, value)));
  return <div ref={handle} role="separator" aria-label="Resize terminal panel" aria-orientation="horizontal"
    aria-valuemin={20} aria-valuemax={80} aria-valuenow={Math.round(height)} tabIndex={0}
    className="absolute inset-x-0 -top-1 z-10 h-2 cursor-row-resize touch-none select-none focus-visible:outline-none
      after:absolute after:inset-x-0 after:top-1/2 after:h-px after:-translate-y-1/2 after:bg-muted-foreground/75
      hover:after:bg-primary active:after:bg-primary focus-visible:after:bg-primary focus-visible:after:h-0.5"
    onPointerDown={event => {
      if (!event.isPrimary || event.button !== 0) return;
      event.preventDefault();
      event.currentTarget.setPointerCapture(event.pointerId);
      drag.current = { y: event.clientY, height, total: event.currentTarget.closest("main")!.clientHeight };
    }}
    onPointerMove={event => {
      const start = drag.current;
      if (!start || !event.currentTarget.hasPointerCapture(event.pointerId)) return;
      resize(start.height + (start.y - event.clientY) * 100 / start.total);
    }}
    onLostPointerCapture={() => { drag.current = undefined; }}
    onKeyDown={event => {
      if (event.key !== "ArrowUp" && event.key !== "ArrowDown") return;
      event.preventDefault();
      resize(height + (event.key === "ArrowUp" ? 5 : -5));
    }} />;
}
