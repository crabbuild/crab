import { useEffect, useRef, useState } from "react";
import { FitAddon, Terminal } from "@aurigax-ai/ghostty-web";
import { rpc } from "../ipc";
import { StoreProvider, type OpenRepo } from "../state";
import { SettingsProvider } from "../settings";
import { DiffView } from "../views/DiffView";
import { getStoredSchemeId, resolveTheme } from "../lib/terminal-themes";
import type { Pane } from "../lib/detach";
import { Router } from "./EditorPane";
import { ProgressDrawer } from "./ProgressDrawer";
import { Button } from "./ui/button";

function TerminalPane({ view }: { view: Extract<Pane, { kind: "terminal" }> }) {
  const node = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const { id, ssh, snapshot } = view;
    const api = window.crab;
    const terminal = new Terminal({
      theme: resolveTheme(getStoredSchemeId(), document.documentElement.classList.contains("dark") ? "dark" : "light"),
      scrollback: 1500, cursorBlink: true,
    });
    const fit = new FitAddon();
    terminal.loadAddon(fit);
    const host = node.current!;
    terminal.open(host);
    const resize = new ResizeObserver(() => fit.fit());
    resize.observe(host);
    fit.fit();
    // One PTY, one size owner. Closing or resizing a mirror must never
    // detach, kill or resize the original local or remote session.
    let alive = true;
    const write = (data: string) => { if (alive) terminal.write(data); };
    const end = () => write("\r\n[Session ended]");
    const data = ssh ? api.ssh.onTerminalData(e => write(e.data)) : api.onTermData(e => write(e.data));
    const exit = ssh ? api.ssh.onTerminalClosed(end) : api.onTermExit(end);
    void api.paneReady().then(replay => {
      if (!alive) return;
      write(snapshot + replay);
      terminal.onData(text => {
        const send = ssh ? api.ssh.terminalWrite(id, text) : api.termWrite(id, text);
        void send.catch(error => write("\r\n" + String(error)));
      });
      terminal.focus();
    }).catch(error => write(String(error)));
    return () => { alive = false; data(); exit(); resize.disconnect(); terminal.dispose(); };
  }, [view]);
  return <div className="h-screen overflow-hidden" ref={node} />;
}

function WorktreeChanges({ repo }: { repo: OpenRepo }) {
  const [entries, setEntries] = useState<Array<{ path: string; code: string }>>();
  const [path, setPath] = useState("");
  const [error, setError] = useState("");
  const [generation, setGeneration] = useState(0);
  useEffect(() => {
    let current = true;
    setError("");
    void rpc.gitStatus(repo.repo_id).then(result => {
      if (!current) return;
      setEntries(result.entries);
      setPath(old => result.entries.some(e => e.path === old) ? old : result.entries[0]?.path ?? "");
    }).catch(error => { if (current) setError(String(error)); });
    return () => { current = false; };
  }, [generation, repo.repo_id]);
  return <div className="flex h-full">
    <aside className="w-56 shrink-0 overflow-auto border-r p-2">
      <Button variant="outline" size="compact" onClick={() => setGeneration(n => n + 1)}>Refresh changes</Button>
      {entries?.map(entry => <button key={entry.path} title={entry.path} aria-pressed={entry.path === path}
        className="block w-full truncate rounded px-2 py-1 text-left text-xs hover:bg-accent aria-pressed:bg-muted"
        onClick={() => setPath(entry.path)}>{entry.code} {entry.path}</button>)}
    </aside>
    <div className="min-w-0 flex-1">{error || (path ? <DiffView key={generation} repo={repo} path={path} /> : entries ? "Working tree clean" : "Loading changes…")}</div>
  </div>;
}

export function DetachedPane({ view }: { view: Pane }) {
  if (view.kind === "terminal") return <TerminalPane view={view} />;
  return <StoreProvider><SettingsProvider>
    <div className="flex h-screen flex-col bg-background text-foreground">
      <header className="truncate border-b px-3 py-2 text-xs">{view.title}{view.kind === "file" && " · Read-only"}</header>
      <main className="min-h-0 flex-1">
        {view.kind === "file" && <Router repo={view.repo} tab={view.tab} />}
        {view.kind === "diff" && <DiffView repo={view.repo} path={view.path} />}
        {view.kind === "worktree" && <WorktreeChanges repo={view.repo} />}
        {view.kind === "activity" && <ProgressDrawer open onClose={() => window.nsh?.postMessage("close")} />}
      </main>
    </div>
  </SettingsProvider></StoreProvider>;
}
