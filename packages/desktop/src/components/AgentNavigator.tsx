import { useEffect, useRef, useState } from "react";
import { ChevronDown, ChevronRight, Eye, FileDiff, GitBranch, PanelLeftClose, SplitSquareHorizontal, Terminal } from "lucide-react";
import type { LeafTab } from "../lib/terminal-split-tree";
import { programLabels } from "../lib/terminal-program-status";
import { runOutcome } from "../lib/terminal-runs";
import { cn } from "../lib/utils";
import type { OpenRun } from "./TerminalRuns";
import { Button } from "./ui/button";
import { Dialog, DialogContent, DialogTitle } from "./ui/dialog";

export function AgentNavigator({ tabs, tasks, active, folded, onFold, onFocus, onClose, onPeek, onVisit, onReview }: {
  tabs: LeafTab[]; tasks: OpenRun[]; active?: string | null; folded: string[];
  onFold: (ids: string[]) => void; onFocus: (id: string) => void; onClose: () => void;
  onPeek: (run: OpenRun) => void; onVisit?: (run: OpenRun) => void; onReview: (run: OpenRun) => void;
}) {
  const [, tick] = useState(0);
  const running = tasks.some(task => task.state === "running");
  useEffect(() => {
    if (!running) return;
    const timer = setInterval(() => tick(n => n + 1), 10000);
    return () => clearInterval(timer);
  }, [running]);

  return <aside aria-label="Agent navigator" className="flex w-60 max-w-[40%] shrink-0 flex-col overflow-auto border-r border-border bg-card text-xs">
    <div className="flex h-8 shrink-0 items-center gap-2 border-b border-border px-2">
      <strong className="pl-1">Tasks</strong><span className="text-muted-foreground">{tasks.length}</span>
      <Button size="icon-xs" variant="ghost" className="ml-auto" title="Hide agent navigator" onClick={onClose}><PanelLeftClose /></Button>
    </div>
    {tabs.map(parent => {
      const children = tasks.filter(t => t.ownerTabId === parent.id);
      if (!children.length) return null;
      const ids = children.map(t => t.runId);
      const collapsed = ids.every(id => folded.includes(id)) && !children.some(t => t.activity === "blocked");
      return <section key={parent.id} className="px-1.5 pt-2">
        <div className="flex items-center">
          <Button size="icon-xs" variant="ghost" aria-expanded={!collapsed} title={collapsed ? "Expand tasks" : "Collapse tasks"}
            disabled={children.some(t => t.activity === "blocked")}
            onClick={() => onFold(collapsed ? folded.filter(id => !ids.includes(id)) : [...new Set([...folded, ...ids])])}>
            {collapsed ? <ChevronRight /> : <ChevronDown />}
          </Button>
          <Button size="xs" variant="ghost" className="min-w-0" aria-current={active === parent.id || undefined} onClick={() => onFocus(parent.id)}>
            <Terminal /><span className="truncate">{parent.presetName || parent.title}</span>
          </Button>
        </div>
        {!collapsed && <ul className="ml-3 border-l border-border pl-1">
          {children.map(task => {
            const state = task.state === "running" ? task.activity ?? "working" : runOutcome(task);
            const minutes = Math.floor((Date.now() - task.startedAt) / 60000);
            return <li key={task.tabId} className={cn("group rounded-md px-1 py-1 hover:bg-muted", active === task.tabId && "bg-accent")}>
              <div className="flex items-center">
                <Button size="xs" variant="ghost" className="min-w-0 flex-1 justify-start px-1" onClick={() => onFocus(task.tabId)}
                  title={task.name} aria-current={active === task.tabId || undefined}>
                  <span className="truncate">{task.name}</span>
                  {!!task.unread && <span className="text-info" aria-label={task.unread + " unread"}>{task.unread}</span>}
                </Button>
                <Button size="icon" variant="ghost" title={"Peek at " + task.name} onClick={() => onPeek(task)}>
                  <Eye className="size-3.5" />
                </Button>
                <Button size="icon" variant="ghost" title={"Review " + task.name} onClick={() => onReview(task)}>
                  <FileDiff className="size-3.5" />
                </Button>
              </div>
              <div className="flex items-center gap-1.5 px-1 text-[11px] text-muted-foreground">
                <span className={cn("truncate", state === "blocked" && "text-warning", state === "working" && "text-info",
                  state === "done" && "text-success", ["error", "messagingFailed", "unreported"].includes(state) && "text-destructive")}>
                  {programLabels[state]}
                </span>
                {task.state === "exited" && !task.seen && <span className="text-info">New</span>}
                {task.state === "running" && <span>{minutes > 0 ? minutes + "m" : "<1m"}</span>}
                <span className="ml-auto truncate">{task.durableId ? "Durable · " : ""}{task.agent === "codex" ? "Codex" : "Claude Code"}</span>
              </div>
              {task.branch && <Button size="xs" variant="ghost" className="max-w-full px-1 text-muted-foreground" title={"Visit " + task.branch}
                disabled={!onVisit} onClick={() => onVisit?.(task)}><GitBranch /><span className="truncate font-mono text-[11px]">{task.branch}</span></Button>}
            </li>;
          })}
        </ul>}
      </section>;
    })}
  </aside>;
}

export function AgentPeek({ run, owner, onClose, onFocus, onPin, onVisit, onReview, onMessage }: {
  onMessage?: () => void;
  run: OpenRun; owner: string; onClose: () => void; onFocus: () => void; onPin: () => void;
  onVisit?: () => void; onReview: () => void;
}) {
  const [output, setOutput] = useState("");
  const view = useRef<HTMLPreElement>(null);
  useEffect(() => {
    let live = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let revision = 0;
    async function refresh() {
      const token = ++revision;
      timer = undefined;
      try {
        const result = await window.crab.termAgentResult(run.tabId, owner);
        if (live && revision === token) setOutput(result?.output.split("\n").slice(-60).join("\n") ?? "Output unavailable");
      } catch (error) {
        if (live && revision === token) setOutput(String(error));
      }
    }
    void refresh();
    const off = window.crab.onTermData(({ id }) => {
      if (id === run.tabId && !timer) timer = setTimeout(refresh, 350);
    });
    return () => { live = false; clearTimeout(timer); off(); };
  }, [run.tabId, owner, run.state]);
  useEffect(() => { if (view.current) view.current.scrollTop = view.current.scrollHeight; }, [output]);
  return <Dialog open onOpenChange={open => { if (!open) onClose(); }}>
    <DialogContent aria-describedby={undefined} className="max-w-2xl p-4">
      <DialogTitle className="truncate pr-7 text-sm">{run.name} · {run.branch ?? "Shared checkout"}</DialogTitle>
      <pre ref={view} className="max-h-[50vh] min-h-28 select-text overflow-auto whitespace-pre-wrap break-all rounded-md bg-muted p-3 text-xs">{output || "Waiting for output…"}</pre>
      <div className="flex flex-wrap gap-2">
        <Button size="xs" variant="default" onClick={onFocus}>Open terminal</Button>
        {onMessage && <Button size="xs" onClick={onMessage}>Message</Button>}
        <Button size="xs" onClick={onPin}><SplitSquareHorizontal />Pin in split</Button>
        <Button size="xs" onClick={onReview}><FileDiff />Changes</Button>
        {run.branch && onVisit && <Button size="xs" onClick={onVisit}><GitBranch />Open worktree</Button>}
      </div>
    </DialogContent>
  </Dialog>;
}
