import {
  ArrowDown, Bot, ChartPie, ChevronsDownUp, CircleAlert, CircleX,
  FolderSearch, Info, ListChecks, Loader2, MessagesSquare, ShieldCheck, ShieldQuestion, ShieldX,
  SquareTerminal, TriangleAlert, X,
} from "lucide-react";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { ToolCallCard, PlanView, PlatformContext, I18nProvider, type Platform } from "@hafbit/acp-components-react";
import "@hafbit/acp-components-react/styles.css";
import type { ToolCall, ToolKind } from "@agentclientprotocol/sdk";
import type { AcpChat } from "../../services/acp-chat";
import { Answer, Content, Disclosure, ToolDetails } from "./AgentContent";
import { AgentTurn } from "./AgentTurn";
import type { ChatTurn } from "@/lib/terminal-helpers";
import type { OpenRun } from "./TerminalRuns";
import { AgentComposer } from "./AgentComposer";
import type { AgentComposerStore } from "../lib/agent-composer";
import { Button } from "./ui/button";
import { Popover, PopoverContent, PopoverTrigger } from "./ui/popover";
import { ControlTooltip } from "./ui/tooltip";
import "./AgentChat.css";

// The ACP components only need locale storage. Keep filesystem, navigation
// and process access in the desktop service, outside the WebView.
const locale = {
  async getItem(key: string) { return localStorage.getItem(key); },
  async setItem(key: string, value: string) { localStorage.setItem(key, value); },
  async removeItem(key: string) { localStorage.removeItem(key); },
};
const platform: Platform = { platform: "desktop", os: undefined, storage: () => locale };

function Notice({ severity, title, description }: { severity: string; title: string; description?: string | null }) {
  const error = severity === "error";
  const Icon = error ? CircleAlert : severity === "warning" ? TriangleAlert : Info;
  return <div role={error ? "alert" : "note"} className="flex items-start gap-2 py-1 text-xs select-text">
    <Icon size={14} aria-hidden className={error ? "text-destructive" : severity === "warning" ? "text-warning" : "text-info"} />
    <div className="min-w-0"><span className="sr-only">{severity} </span>
      <span className="font-medium">{title}</span>{description && <p className="mt-1 text-muted-foreground">{description}</p>}
    </div>
  </div>;
}

function SessionDetails({ chat }: { chat: AcpChat }) {
  const { title, settings, commands, mode, usage, context } = chat;
  if (!title && !settings?.length && !commands?.length && !mode && !usage && !context) return null;
  const percent = context && context.size > 0 ? Math.round(context.used / context.size * 100) : undefined;
  const hint = percent === undefined ? "Session details" : "Session details · " + percent + "% context used";
  return <Popover>
    <ControlTooltip title={hint}>
      <PopoverTrigger asChild>
        <Button size={percent === undefined ? "icon-xs" : "xs"} variant="ghost" aria-label="Session details"
          className="text-muted-foreground data-[state=open]:bg-accent data-[state=open]:text-foreground">
          <ChartPie aria-hidden />{percent !== undefined && <span className="font-mono text-[11px]">{percent}%</span>}
        </Button>
      </PopoverTrigger>
    </ControlTooltip>
    <PopoverContent aria-label="Session details" align="end" collisionPadding={8}
      className="max-h-[min(24rem,var(--radix-popover-content-available-height))] w-[min(22rem,90vw)] overflow-y-auto p-3 text-xs select-text [overflow-wrap:anywhere]">
      <div className="flex items-center gap-2 font-medium"><ChartPie size={14} aria-hidden />{title || "Session details"}</div>
      {context && <div className="my-3 space-y-1.5">
        <div className="flex justify-between gap-2 tabular-nums">
          <span>{context.used.toLocaleString()} / {context.size.toLocaleString()} context tokens</span>
          {context.cost && <span className="text-muted-foreground">{context.cost}</span>}
        </div>
        {percent !== undefined && <div className="h-1 overflow-hidden rounded-full bg-muted">
          <div className="h-full bg-foreground motion-safe:transition-[width]" style={{ width: Math.max(0, Math.min(percent, 100)) + "%" }} />
        </div>}
      </div>}
      <dl className="mt-2 grid grid-cols-[minmax(0,2fr)_minmax(0,3fr)] gap-x-3 gap-y-1.5 [&_dt]:text-muted-foreground">
        {usage && <><dt>Tokens</dt><dd>{usage.inputTokens.toLocaleString()} in · {usage.outputTokens.toLocaleString()} out</dd></>}
        {mode && <><dt>Mode</dt><dd>{mode}</dd></>}
        {settings?.map((item, i) => item.category === "mode" && mode ? null :
          <div key={i} className="contents"><dt>{item.name}</dt><dd>{item.value}</dd></div>)}
      </dl>
      {!!commands?.length && <details className="mt-3 border-t pt-2">
        <summary className="cursor-pointer text-muted-foreground hover:text-foreground">Commands ({commands.length})</summary>
        {commands.map((command, i) => <p key={i} className="mt-2">
          <code>/{command.name}</code> <span className="text-muted-foreground">{command.description}</span>
        </p>)}
      </details>}
    </PopoverContent>
  </Popover>;
}

const groupLabels = new Map<ToolKind, [string, string]>([
  ["read", ["read", "reads"]], ["fetch", ["fetch", "fetches"]],
  ["search", ["search", "searches"]], ["execute", ["command", "commands"]],
]);

function ToolActivity({ tool, session, running, approval, open, onOpen }: {
  tool: ToolCall; session?: string; running: boolean; approval: boolean; open: boolean; onOpen: (open: boolean) => void;
}) {
  const { title, kind, status = "pending", content } = tool;
  const unfinished = !running && (status === "pending" || status === "in_progress");
  const label = approval ? "Approval" : unfinished ? "Unfinished" : { pending: "Queued", in_progress: "Running", completed: "Done", failed: "Failed" }[status];
  const error = status === "failed" && !open && content?.slice().reverse().find(part => part.type === "content" && part.content.type === "text");
  return <div className="acp-activity acp-tool overflow-hidden rounded-md border bg-card" role="group" aria-label={title + " · " + label}>
    <ToolCallCard sessionId={session ?? null} toolCall={{ toolCallId: tool.toolCallId, title, kind: kind ?? "other",
      status: approval ? "pending" : unfinished ? undefined : status }} expanded={open} onExpandedChange={onOpen} />
    <span className={"pointer-events-none absolute right-8 top-0 flex h-[30px] items-center gap-1 text-[11px] " +
      (status === "failed" ? "text-destructive" : unfinished ? "text-warning" : "text-muted-foreground")}>
      {unfinished && <TriangleAlert size={12} aria-hidden />}{label}
    </span>
    {error && error.type === "content" && error.content.type === "text" &&
      <p className="truncate px-3 pb-2 text-xs text-destructive select-text">{error.content.text}</p>}
    {open && <ToolDetails tool={tool} />}
  </div>;
}

function Messages({ chat, notes, running }: { chat: AcpChat; notes: ChatTurn["notes"]; running: boolean }) {
  const [expanded, setExpanded] = useState<string[]>([]);
  const rows = notes ? [...chat.messages, ...notes].sort((a, b) => a.at - b.at) : chat.messages;
  const activity = (tool: ToolCall) => <ToolActivity key={"tool-" + tool.toolCallId} tool={tool} session={chat.session}
    running={running} approval={running && chat.permission?.toolCallId === tool.toolCallId} open={expanded.includes(tool.toolCallId)}
    onOpen={open => setExpanded(ids => open ? [...ids, tool.toolCallId] : ids.filter(id => id !== tool.toolCallId))} />;
  let groupedUntil = 0;
  return <>{rows.map((item, i) => {
    if (i < groupedUntil) return null;
    if (!("sessionUpdate" in item)) return <div key={i} className="ml-auto w-fit max-w-[88%] rounded-xl rounded-br-sm bg-muted px-3 py-2 select-text">
      <p className="text-xs text-muted-foreground">{item.kind === "steer" ? "Steering" : "Sent to inbox"}</p><p>{item.text}</p>
    </div>;
    switch (item.sessionUpdate) {
      case "tool_call": {
        // Never fold a failure, approval, edit or running call into a completed group.
        const group: ToolCall[] = [];
        const counts = new Map<[string, string], number>();
        for (let j = i; j < rows.length; j++) {
          const row = rows[j];
          if (!("sessionUpdate" in row) || row.sessionUpdate !== "tool_call" || row.status !== "completed" ||
            row.toolCallId === chat.permission?.toolCallId || row.content?.some(c => c.type === "diff")) break;
          const labels = row.kind && groupLabels.get(row.kind);
          if (!labels) break;
          group.push(row);
          counts.set(labels, (counts.get(labels) ?? 0) + 1);
        }
        if (group.length < 2) return activity(item);
        groupedUntil = i + group.length;
        const label = Array.from(counts, ([[one, many], n]) => n + " " + (n === 1 ? one : many)).join(" · ");
        return <Disclosure key={"tools-" + item.toolCallId} icon={item.kind === "execute" ? SquareTerminal : FolderSearch} label={label}
          open={group.some(tool => expanded.includes(tool.toolCallId)) || undefined}>{group.map(activity)}</Disclosure>;
      }
      case "plan": return <div className="acp-activity" key={i}><PlanView entries={item.entries} isStreaming={running} /></div>;
      case "plan_update": {
        const plan = item.plan;
        if (plan.type === "items") return <div className="acp-activity" key={"plan-" + plan.planId}><PlanView entries={plan.entries} isStreaming={running} /></div>;
        return <Disclosure key={"plan-" + plan.planId} icon={ListChecks} label="Plan" open>
          {plan.type === "markdown" ? <Answer text={plan.content} /> : <code>{plan.uri}</code>}
        </Disclosure>;
      }
      case "agent_message_chunk": return <Content key={i} block={item.content} />;
      case "notice": return <Notice key={i} severity={item.severity} title={item.title} description={item.description} />;
      case "compaction_update": {
        const state = item.status.replaceAll("_", " ");
        if (!item.summary?.length && !item.error) return <div key={i} className="flex items-center gap-2 text-xs text-muted-foreground">
          <ChevronsDownUp size={14} aria-hidden />Context compaction · {state}
        </div>;
        return <Disclosure key={"compact-" + item.compactionId} icon={ChevronsDownUp} label="Context compaction" detail={state} open={!!item.error}>
          {item.error && <Notice severity="error" title={item.error} />}
          {item.summary?.map((part, index) => <Content key={index} block={part} />)}
        </Disclosure>;
      }
      case "subagent_update": return <div key={"agent-" + item.sessionId} className="flex items-start gap-2 py-1 text-xs">
        <Bot size={14} aria-hidden className="shrink-0 text-muted-foreground" />
        <div><span className="font-medium">{item.title || "Subagent"}</span>
          {item.state && <span className="text-muted-foreground"> · {item.state.state.replaceAll("_", " ")}</span>}
          {item.description && <p className="mt-1 text-muted-foreground">{item.description}</p>}
        </div>
      </div>;
      case "session_message": return <Disclosure key={"message-" + item.messageId} icon={MessagesSquare}
        label={(item.senderSessionId || "Agent") + " → " + (item.recipientSessionId || "Session")}>
        {item.content?.map((part, index) => <Content key={index} block={part} />)}
      </Disclosure>;
    }
  })}
    {chat.error && <Notice severity="error" title={chat.error} />}
  </>;
}

export default function AgentChat({ run, turns, owner, composer }: {
  run: OpenRun; turns: ChatTurn[]; owner: string; composer?: AgentComposerStore | null;
}) {
  const { tabId, agent } = run;
  const running = run.state === "running";
  const [live, setLive] = useState<AcpChat>({ messages: [] });
  const [behind, setBehind] = useState(false);
  const scroll = useRef<HTMLDivElement>(null);
  const follow = useRef(true);

  useEffect(() => {
    if (!running) return;
    // Terminal notifications invalidate the visible ACP snapshot. Coalesce
    // streamed chunks without polling idle sessions or parsing terminal text.
    let closed = false;
    let busy = false;
    let dirty = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const schedule = () => {
      dirty = true;
      if (!busy && !timer) timer = setTimeout(read, 150);
    };
    async function read() {
      timer = undefined;
      dirty = false;
      busy = true;
      try {
        const result = await window.crab.termAgentResult(tabId, owner);
        if (!closed && result?.acp) setLive(result.acp);
      } catch {
        // The exit handler collects the authoritative result and reports failures.
      } finally {
        busy = false;
        if (!closed && dirty) schedule();
      }
    }
    const off = window.crab.onTermData(({ id }) => { if (id === tabId) schedule(); });
    void read();
    return () => { closed = true; clearTimeout(timer); off(); };
  }, [running, tabId, owner]);

  useLayoutEffect(() => {
    const el = scroll.current;
    if (el && follow.current) el.scrollTop = el.scrollHeight;
  }, [live, running, turns]);

  const permission = running && live.permission;
  const answer = (option = "") => permission && window.crab.termWrite(tabId, permission.id + ":" + option);
  return <PlatformContext.Provider value={platform}><I18nProvider>
    <section aria-label="Agent conversation" data-acp-theme={document.documentElement.classList.contains("dark") ? "dark" : "light"} className="agent-chat relative flex min-h-0 min-w-0 flex-1 flex-col bg-background text-[13px]">
    <div ref={scroll} tabIndex={0} className="min-h-0 flex-1 overflow-auto overscroll-contain focus-visible:outline-none"
      onScroll={event => {
        const el = event.currentTarget;
        follow.current = el.scrollHeight - el.clientHeight - el.scrollTop < 32;
        setBehind(!follow.current);
      }}>
      <div className="mx-auto max-w-3xl space-y-6 px-4 py-3 leading-5 [overflow-wrap:anywhere]">
        {turns.map((turn, index) => {
          const { prompt, notes, model, effort } = turn;
          const last = index === turns.length - 1;
          const chat = last && running ? live : turn;
          return <AgentTurn key={index} agent={agent} prompt={prompt} model={model} effort={effort} actions={<SessionDetails chat={chat} />}>
            <Messages chat={chat} notes={notes} running={last && running} />
            {last && <div role="status" className={permission ? "sr-only" : "flex items-center gap-2 text-xs text-muted-foreground"}>
              {permission ? "Waiting for permission" : running ? <><Loader2 size={13} className="motion-safe:animate-spin" />{run.question && !run.question.answeredAt ? run.question.text : "Working…"}</> :
                chat.error ? null : run.exitCode ? <><CircleX size={14} />Exited with code {run.exitCode}. See terminal output.</> :
                !chat.messages.some(item => item.sessionUpdate === "agent_message_chunk") && "No reply recorded. See terminal output."}
            </div>}
          </AgentTurn>;
        })}
      </div>
    </div>
    <div className="relative mx-auto flex max-h-[70%] w-full max-w-3xl flex-col px-3">
      {permission && <div key={permission.id} role="group" aria-label="Tool permission" className="mb-2 max-h-72 overflow-auto rounded-lg border bg-card p-2.5">
        <p className="mb-1 flex items-center gap-2 text-xs font-medium"><ShieldQuestion size={14} className="text-warning" />Permission required</p>
        <div className="mb-2 select-text [overflow-wrap:anywhere]">
          <p className="whitespace-pre-wrap">{permission.title}</p>
          {!!(permission.locations?.length || permission.content?.length) && <ToolDetails tool={permission} />}
        </div>
        <div className="flex flex-wrap gap-2">
          {permission.options.map(option => {
            const Icon = option.kind.startsWith("allow") ? ShieldCheck : ShieldX;
            return <Button key={option.optionId} size="xs" variant="outline" className="h-auto min-h-7 max-w-full whitespace-normal [overflow-wrap:anywhere]"
              onClick={() => void answer(option.optionId)}><Icon />{option.name}{option.kind.endsWith("_always") && <span className="rounded bg-muted px-1 text-[11px] text-muted-foreground">Persistent</span>}</Button>;
          })}
          <Button size="xs" variant="ghost" onClick={() => void answer()}><X />Cancel</Button>
        </div>
      </div>}
      {composer && !permission && <AgentComposer store={composer.forChat(run)} inline={run} session={turns.at(-1)} />}
      {behind && !permission && <Button size="icon-xs" title="Latest message" className="absolute -top-8 left-1/2 -translate-x-1/2 rounded-full shadow motion-safe:hover:-translate-y-0.5"
        onClick={() => { if (scroll.current) scroll.current.scrollTop = scroll.current.scrollHeight; }}><ArrowDown /></Button>}
    </div>
  </section></I18nProvider></PlatformContext.Provider>;
}
