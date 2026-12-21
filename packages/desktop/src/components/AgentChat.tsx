import { ArrowDown, Bot, Check, ChevronRight, Copy, Loader2, MessageSquarePlus, Terminal } from "lucide-react";
import { memo, useEffect, useLayoutEffect, useRef, useState } from "react";
import { Streamdown } from "streamdown";
import type { AgentMessage } from "../../services/terminal-agent-output";
import { providers } from "../../services/terminal-providers";
import type { ChatTurn } from "@/lib/terminal-helpers";
import type { OpenRun } from "./TerminalRuns";
import { Button } from "./ui/button";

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
  return <div className="group/answer relative">
    <Streamdown className="prose-review !text-[13px] select-text [overflow-wrap:anywhere] [&_li]:my-1 [&_p]:my-2"
      mode="static" skipHtml rehypePlugins={[]} components={markdown}>
      {text}
    </Streamdown>
    <Button variant="ghost" size="icon-xs" aria-label="Copy response" title={copy ?? "Copy response"}
      className="mt-0.5 text-muted-foreground opacity-60 hover:opacity-100 focus-visible:opacity-100" onClick={() => void navigator.clipboard.writeText(text)
        .then(() => setCopy("Copied"), () => setCopy("Copy failed"))}>
      {copy === "Copied" ? <Check /> : <Copy />}
    </Button>
    {copy && <span role="status" className="text-xs text-muted-foreground">{copy}</span>}
  </div>;
});

function Messages({ messages }: { messages: (AgentMessage | NonNullable<ChatTurn["notes"]>[number])[] }) {
  const rows = [];
  for (let i = 0; i < messages.length; i++) {
    const { kind, text } = messages[i];
    if (kind === "inbox" || kind === "steer") {
      rows.push(<div key={i} className="ml-auto w-fit max-w-[88%] rounded-xl rounded-br-sm bg-muted px-3 py-2 select-text">
        <p className="text-xs text-muted-foreground">{kind === "steer" ? "Steering" : "Sent to inbox"}</p><p>{text}</p>
      </div>);
    } else if (kind === "tool") {
      const start = i;
      while (messages[i + 1]?.kind === "tool") i++;
      const tools = messages.slice(start, i + 1);
      rows.push(<details key={start} className="group/tools text-xs text-muted-foreground">
        <summary className="flex cursor-pointer items-center gap-1.5 hover:text-foreground">
          <ChevronRight size={13} className="group-open/tools:rotate-90" />
          <Terminal size={13} />{tools.length} {tools.length === 1 ? "tool call" : "tool calls"}
        </summary>
        <ol className="mt-2 space-y-1 rounded-md bg-muted p-2 font-mono select-text [overflow-wrap:anywhere]">
          {tools.map((tool, index) => <li key={index}>{tool.text}</li>)}
        </ol>
      </details>);
    } else if (kind === "error") {
      rows.push(<p key={i} className="text-destructive">{text}</p>);
    } else {
      rows.push(<Answer key={i} text={text} />);
    }
  }
  return rows;
}

export function AgentChat({ run, turns, owner, onReply }: {
  run: OpenRun; turns: ChatTurn[]; owner: string; onReply?: () => void;
}) {
  const { tabId, agent, model, effort } = run;
  const running = run.state === "running";
  const [live, setLive] = useState<AgentMessage[]>([]);
  const [behind, setBehind] = useState(false);
  const scroll = useRef<HTMLDivElement>(null);
  const follow = useRef(true);

  useEffect(() => {
    if (!running) return;
    // Read structured updates only for a visible conversation. Coalesce PTY
    // bursts, never poll idle sessions or parse display escape sequences.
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
        if (!closed && result?.messages) setLive(result.messages);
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

  return <section aria-label="Agent conversation" className="relative flex min-h-0 min-w-0 flex-1 flex-col bg-background text-[13px]">
    <div ref={scroll} tabIndex={0} className="min-h-0 flex-1 overflow-auto overscroll-contain focus-visible:outline-none"
      onScroll={event => {
        const el = event.currentTarget;
        follow.current = el.scrollHeight - el.clientHeight - el.scrollTop < 32;
        setBehind(!follow.current);
      }}>
      <div className="mx-auto max-w-3xl space-y-6 px-4 py-4 leading-5 [overflow-wrap:anywhere]">
        {turns.map(({ prompt, messages, notes }, index) => {
          const last = index === turns.length - 1;
          const items = last && running ? live : messages;
          return <article key={index} className="space-y-2">
            <p aria-label="You" className="ml-auto w-fit max-w-[88%] select-text rounded-xl rounded-br-sm bg-muted px-3 py-2">{prompt}</p>
            <div className="flex items-center gap-2 text-xs">
              <Bot size={15} /><strong className="font-medium">{providers[agent].name}</strong>
              <span className="truncate text-muted-foreground">{[model, effort].filter(Boolean).join(" · ")}</span>
            </div>
            <Messages messages={notes ? [...items, ...notes].sort((a, b) => a.at - b.at) : items} />
            {last && <div role="status" className="flex items-center gap-2 text-xs text-muted-foreground">
              {running ? <><Loader2 size={13} className="motion-safe:animate-spin" />{run.question && !run.question.answeredAt ? run.question.text : "Working…"}</> :
                run.exitCode ? "Exited with code " + run.exitCode + ". See terminal output." :
                !items.some(item => item.kind === "assistant") && "No reply recorded. See terminal output."}
            </div>}
          </article>;
        })}
      </div>
    </div>
    <div className="mx-auto flex w-full max-w-3xl items-center gap-2 px-4 pb-2 pt-1">
      {onReply && <Button className="min-w-0 flex-1 justify-start rounded-lg text-muted-foreground" onClick={onReply}>
        <MessageSquarePlus />{running ? "Message agent…" : run.session ? "Ask a follow-up…" : "Continue in worktree…"}
      </Button>}
      {behind && <Button size="icon-xs" title="Latest message" className="ml-auto"
        onClick={() => { if (scroll.current) scroll.current.scrollTop = scroll.current.scrollHeight; }}><ArrowDown /></Button>}
    </div>
  </section>;
}
