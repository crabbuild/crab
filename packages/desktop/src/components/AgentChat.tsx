import {
  ArrowDown, Bot, ChartPie, Check, ChevronsDownUp, ChevronRight, CircleAlert, CircleX, Copy,
  FileText, Info, Link2, ListChecks, Loader2, MessagesSquare, ShieldCheck, ShieldQuestion, ShieldX,
  SquareTerminal, TriangleAlert, X, type LucideIcon,
} from "lucide-react";
import { memo, useEffect, useLayoutEffect, useRef, useState } from "react";
import { Streamdown } from "streamdown";
import { ToolCallCard, PlanView, PlatformContext, I18nProvider, type Platform } from "@hafbit/acp-components-react";
import "@hafbit/acp-components-react/styles.css";
import type { ContentBlock } from "@agentclientprotocol/sdk";
import type { AcpChat } from "../../services/acp-chat";
import { AgentTurn } from "./AgentTurn";
import type { ChatTurn } from "@/lib/terminal-helpers";
import type { OpenRun } from "./TerminalRuns";
import { AgentComposer } from "./AgentComposer";
import type { AgentComposerStore } from "../lib/agent-composer";
import { Button } from "./ui/button";
import { Popover, PopoverContent, PopoverTrigger } from "./ui/popover";
import { ControlTooltip } from "./ui/tooltip";
import "./AgentChat.css";

// A reply is untrusted text. Keep file references readable without loading
// remote images or letting provider output navigate the desktop webview.
const markdown = {
  img: ({ alt }: { alt?: string }) => <span>{alt}</span>,
  a: ({ children }: { children?: React.ReactNode }) => <code>{children}</code>,
};

const Answer = memo(function Answer({ text }: { text: string }) {
  const [copy, setCopy] = useState<"Copied" | "Copy failed">();
  useEffect(() => {
    if (!copy) return;
    const timer = setTimeout(() => setCopy(undefined), 1800);
    return () => clearTimeout(timer);
  }, [copy]);
  return <div className="group/answer relative grid grid-cols-[minmax(0,1fr)_auto] items-start gap-1">
    <Streamdown className="prose-review !text-[13px] select-text [overflow-wrap:anywhere] [&_li]:my-1 [&_p]:my-1"
      mode="static" skipHtml rehypePlugins={[]} components={markdown}>
      {text}
    </Streamdown>
    <Button variant="ghost" size="icon-xs" aria-label="Copy response" title={copy ?? "Copy response"}
      className="text-muted-foreground opacity-50 transition-opacity group-hover/answer:opacity-100 hover:text-foreground focus-visible:opacity-100" onClick={() => void navigator.clipboard.writeText(text)
        .then(() => setCopy("Copied"), () => setCopy("Copy failed"))}>
      {copy === "Copied" ? <Check /> : <Copy />}
    </Button>
    {copy && <span role="status" className="col-span-2 text-right text-xs text-muted-foreground">{copy}</span>}
  </div>;
});

// The ACP components only need locale storage. Keep filesystem, navigation
// and process access in the desktop service, outside the WebView.
const locale = {
  async getItem(key: string) { return localStorage.getItem(key); },
  async setItem(key: string, value: string) { localStorage.setItem(key, value); },
  async removeItem(key: string) { localStorage.removeItem(key); },
};
const platform: Platform = { platform: "desktop", os: undefined, storage: () => locale };

function Disclosure({ icon: Icon, label, detail, children, open }: {
  icon: LucideIcon; label: string; detail?: string; children: React.ReactNode; open?: boolean;
}) {
  return <details open={open} className="acp-disclosure overflow-hidden rounded-md border bg-card text-xs">
    <summary className="flex list-none items-center">
      <Icon size={14} aria-hidden className="shrink-0 text-muted-foreground" />
      <span className="min-w-0 flex-1 truncate font-medium" title={label}>{label}</span>
      {detail && <span className="text-muted-foreground">{detail}</span>}
      <ChevronRight size={14} aria-hidden className="shrink-0 text-muted-foreground motion-safe:transition-transform" />
    </summary>
    <div className="max-h-64 space-y-1 overflow-auto px-3 py-2 select-text">{children}</div>
  </details>;
}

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

function Content({ block }: { block: ContentBlock }) {
  switch (block.type) {
    case "text": return <Answer text={block.text} />;
    case "image": return <img loading="lazy" className="max-h-72 max-w-full rounded" alt="Agent attachment"
      src={"data:" + block.mimeType + ";base64," + block.data} />;
    case "audio": return <audio className="max-w-full" controls preload="none" aria-label="Agent audio"
      src={"data:" + block.mimeType + ";base64," + block.data} />;
    case "resource_link": return <p className="flex items-center gap-2 select-text text-xs">
      <Link2 size={14} aria-hidden className="shrink-0 text-muted-foreground" />{block.name}
      <code className="truncate text-muted-foreground" title={block.uri}>{block.uri}</code>
    </p>;
    case "resource": return <Disclosure icon={FileText} label={block.resource.uri}>
      {"text" in block.resource && <pre className="whitespace-pre-wrap">{block.resource.text}</pre>}
    </Disclosure>;
  }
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

function Messages({ chat, notes, running }: { chat: AcpChat; notes: ChatTurn["notes"]; running: boolean }) {
  const [expanded, setExpanded] = useState<string[]>([]);
  const rows = notes ? [...chat.messages, ...notes].sort((a, b) => a.at - b.at) : chat.messages;
  return <>{rows.map((item, i) => {
    if (!("sessionUpdate" in item)) return <div key={i} className="ml-auto w-fit max-w-[88%] rounded-xl rounded-br-sm bg-muted px-3 py-2 select-text">
      <p className="text-xs text-muted-foreground">{item.kind === "steer" ? "Steering" : "Sent to inbox"}</p><p>{item.text}</p>
    </div>;
    switch (item.sessionUpdate) {
      case "tool_call": {
        const id = item.toolCallId;
        const open = expanded.includes(id);
        return <div className="acp-activity" key={"tool-" + id}>
          <ToolCallCard sessionId={chat.session ?? null} toolCall={item} expanded={open}
            onExpandedChange={value => setExpanded(ids => value ? [...ids, id] : ids.filter(key => key !== id))} />
          {open && item.content?.map((part, index) => part.type === "terminal" ?
            <code key={index} className="flex items-center gap-2 py-1 text-xs"><SquareTerminal size={14} />{part.terminalId}</code> :
            part.type === "content" && part.content.type !== "text" && <Content key={index} block={part.content} />)}
        </div>;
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
            {last && <div role="status" className="flex items-center gap-2 text-xs text-muted-foreground">
              {running ? <><Loader2 size={13} className="motion-safe:animate-spin" />{run.question && !run.question.answeredAt ? run.question.text : "Working…"}</> :
                chat.error ? null : run.exitCode ? <><CircleX size={14} />Exited with code {run.exitCode}. See terminal output.</> :
                !chat.messages.some(item => item.sessionUpdate === "agent_message_chunk") && "No reply recorded. See terminal output."}
            </div>}
          </AgentTurn>;
        })}
      </div>
    </div>
    <div className="relative mx-auto flex max-h-[70%] w-full max-w-3xl flex-col px-3">
      {permission && <div role="group" aria-label="Tool permission" className="mb-2 max-h-52 shrink-0 overflow-auto rounded-lg border bg-card p-3">
        <p className="mb-1 flex items-center gap-2 text-xs font-medium"><ShieldQuestion size={14} className="text-warning" />Permission required</p>
        <p className="mb-2 break-words">{permission.title}</p>
        <div className="flex flex-wrap gap-2">
          {permission.options.map(option => {
            const Icon = option.kind.startsWith("allow") ? ShieldCheck : ShieldX;
            return <Button key={option.optionId} size="xs" variant="outline" className="h-auto min-h-7 whitespace-normal"
              onClick={() => void answer(option.optionId)}><Icon />{option.name}</Button>;
          })}
          <Button size="xs" variant="ghost" onClick={() => void answer()}><X />Cancel</Button>
        </div>
      </div>}
      {composer && <AgentComposer store={composer.forChat(run)} inline={run} session={turns.at(-1)} />}
      {behind && <Button size="icon-xs" title="Latest message" className="absolute -top-8 left-1/2 -translate-x-1/2 rounded-full shadow motion-safe:hover:-translate-y-0.5"
        onClick={() => { if (scroll.current) scroll.current.scrollTop = scroll.current.scrollHeight; }}><ArrowDown /></Button>}
    </div>
  </section></I18nProvider></PlatformContext.Provider>;
}
