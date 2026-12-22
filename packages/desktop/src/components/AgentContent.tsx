import type { DisplayTool } from "../../services/acp-chat";
import type { ContentBlock } from "@agentclientprotocol/sdk";
import { Check, ChevronRight, Copy, FileText, Link2, SquareTerminal, type LucideIcon } from "lucide-react";
import { lazy, memo, Suspense, useEffect, useState } from "react";
import { Streamdown } from "streamdown";
import { Button } from "./ui/button";

const AgentToolDiff = lazy(() => import("./AgentToolDiff"));

// A reply is untrusted text. Keep file references readable without loading
// remote images or letting provider output navigate the desktop webview.
const markdown = {
  img: ({ alt }: { alt?: string }) => <span>{alt}</span>,
  a: ({ children }: { children?: React.ReactNode }) => <code>{children}</code>,
};

export const Answer = memo(function Answer({ text, output = false }: { text: string; output?: boolean }) {
  const label = output ? "Copy tool output" : "Copy response";
  const [copy, setCopy] = useState<"Copied" | "Copy failed">();
  useEffect(() => {
    if (!copy) return;
    const timer = setTimeout(() => setCopy(undefined), 1800);
    return () => clearTimeout(timer);
  }, [copy]);
  return <div className="group/answer relative grid min-w-0 grid-cols-[minmax(0,1fr)_auto] items-start gap-1">
    {output ? <pre className="select-text whitespace-pre-wrap font-mono text-xs">{text}</pre> :
      <Streamdown className="prose-review min-w-0 overflow-x-auto py-0.5 !text-[13px] select-text [overflow-wrap:anywhere] [&_li]:my-1"
        mode="static" skipHtml rehypePlugins={[]} components={markdown}>
        {text}
      </Streamdown>}
    <Button variant="ghost" size="icon-xs" aria-label={label} title={copy ?? label}
      className="text-muted-foreground motion-safe:transition-opacity [@media(hover:hover)]:opacity-0 group-hover/answer:opacity-100 focus-visible:opacity-100" onClick={() => void navigator.clipboard.writeText(text)
        .then(() => setCopy("Copied"), () => setCopy("Copy failed"))}>
      {copy === "Copied" ? <Check /> : <Copy />}
    </Button>
    {copy && <span role="status" className="pointer-events-none absolute right-8 top-0 rounded-md border bg-card px-2 py-1 text-xs shadow-sm">{copy}</span>}
  </div>;
});

export function Disclosure({ icon: Icon, label, detail, children, open }: {
  icon: LucideIcon; label: string; detail?: string; children: React.ReactNode; open?: boolean;
}) {
  return <details open={open} className="acp-disclosure overflow-hidden rounded-lg text-xs open:bg-card">
    <summary className="flex list-none items-center">
      <Icon size={14} aria-hidden className="shrink-0 text-muted-foreground" />
      <span className="min-w-0 flex-1 truncate font-medium" title={label}>{label}</span>
      {detail && <span className="text-muted-foreground">{detail}</span>}
      <ChevronRight size={14} aria-hidden className="shrink-0 text-muted-foreground motion-safe:transition-transform" />
    </summary>
    <div className="max-h-64 space-y-1 overflow-auto px-2 py-2 select-text">{children}</div>
  </details>;
}

export function Content({ block }: { block: ContentBlock }) {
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

// The shared card treats every content block as text. Dispatch ACP content in
// wire order and mount the repository diff viewer only for an expanded edit.
export function ToolDetails({ tool }: { tool: DisplayTool }) {
  return <div className="max-h-64 space-y-2 overflow-auto overscroll-contain border-t border-border/60 px-3 py-2.5 text-xs select-text [overflow-wrap:anywhere]">
    {tool.name && tool.name !== tool.title && <code className="text-muted-foreground">{tool.name}</code>}
    {tool.execution && <div className="space-y-1">
      {tool.execution.command && tool.execution.command !== tool.title && <code className="block whitespace-pre-wrap">{tool.execution.command}</code>}
      {tool.execution.cwd && <p className="text-muted-foreground">{tool.execution.cwd}</p>}
      {tool.execution.output && !tool.content?.some(c => c.type === "content" && c.content.type === "text") &&
        <pre className="whitespace-pre-wrap">{tool.execution.output}</pre>}
      {tool.execution.exit != null && <p className={tool.execution.exit ? "text-destructive" : "text-muted-foreground"}>Exit {tool.execution.exit}</p>}
    </div>}
    {tool.locations?.map(({ path, line }, index) => <div key={index} className="flex items-start gap-2">
      <FileText size={14} aria-hidden className="shrink-0 text-muted-foreground" />
      <code>{path}{line != null && ":" + line}</code>
    </div>)}
    {tool.content?.map((part, index) => {
      switch (part.type) {
        case "terminal": return <p key={index} className="flex items-center gap-2 text-muted-foreground">
          <SquareTerminal size={14} aria-hidden className="shrink-0" />Terminal reference · {part.terminalId}
        </p>;
        case "diff": return <Suspense key={index} fallback="Loading diff…"><AgentToolDiff {...part} /></Suspense>;
        case "content": return part.content.type === "text" ? <Answer key={index} text={part.content.text} output /> :
          <Content key={index} block={part.content} />;
      }
    })}
    {!tool.locations?.length && !tool.content?.length && !tool.execution?.output && <p className="text-muted-foreground">No output reported</p>}
  </div>;
}
