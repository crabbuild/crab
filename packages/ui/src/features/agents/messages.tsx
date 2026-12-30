import {
  Fragment,
  useImperativeHandle,
  useLayoutEffect,
  useRef,
  useState,
  type ReactNode,
  type Ref,
} from "react";
import { unified } from "unified";
import remarkParse from "remark-parse";
import type { RootContent } from "mdast";
import type { AgentCitation, AgentEvent } from "@/lib/contracts";
import { Link } from "@/components/navigation/link";
import {
  ArrowDown,
  FileText,
  Search,
  CheckCircle2,
  LoaderCircle,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import { CommandResult, commandFailed } from "./commands";

const parser = unified().use(remarkParse);

// Only server-created citations become links. Raw HTML, image sources,
// embedded diagrams and arbitrary URLs from the provider stay inert.
function markdown(node: RootContent): ReactNode {
  const children =
    "children" in node
      ? node.children.map((n, i) => <Fragment key={i}>{markdown(n)}</Fragment>)
      : null;
  switch (node.type) {
    case "text":
    case "html":
      return node.value;
    case "code":
      return (
        <pre className="my-2 overflow-auto rounded-md bg-muted p-3 text-xs">
          <code>{node.value}</code>
        </pre>
      );
    case "inlineCode":
      return <code className="rounded bg-muted px-1">{node.value}</code>;
    case "strong":
    case "heading":
      return (
        <strong className={node.type === "heading" ? "block mt-3" : undefined}>
          {children}
        </strong>
      );
    case "emphasis":
      return <em>{children}</em>;
    case "paragraph":
      return <p className="my-2">{children}</p>;
    case "list":
      return node.ordered ? (
        <ol className="list-decimal pl-5">{children}</ol>
      ) : (
        <ul className="list-disc pl-5">{children}</ul>
      );
    case "listItem":
      return <li>{children}</li>;
    case "break":
      return <br />;
    case "image":
    case "imageReference":
      return node.alt;
    default:
      return children;
  }
}

const labels: Record<string, string> = {
  ask_user: "Asking for clarification",
  read_file: "Reading file",
  search_code: "Searching source",
  read_issue: "Reading issue",
  read_workspace: "Reading workspace file",
  list_files: "Listing workspace files",
  edit_files: "Editing private files",
  import_files: "Importing selected command outputs",
  propose_changes: "Preparing changes for review",
};
const editRefusals = new Map([
  [
    "stale_listing",
    "The file list no longer matches this directory and revision. The agent must start again.",
  ],
  ["listing_limit", "The file list stopped at a path that was too long."],
  [
    "range_outside_file",
    "The requested line or byte offset does not start a valid excerpt.",
  ],
  [
    "unsupported_file",
    "Crab withheld this file. Workspace reads and edits require an eligible text file within the size limits.",
  ],
  [
    "review_limit",
    "Edit skipped. The changes exceed the workspace or review size limit.",
  ],
  ["ambiguous_text", "Edit skipped. The selected text appears more than once."],
  [
    "conflicting_edits",
    "Batch skipped. Edits in one file must target separate passages. A whole-file change must be the only edit to that file.",
  ],
  ["text_not_found", "Edit skipped. The selected text was not found."],
  [
    "workspace_read_required",
    "Edit skipped. The agent must read this workspace revision first.",
  ],
  ["stale_file", "Edit skipped. The file version has changed."],
  [
    "passage_required",
    "Edit skipped. Change an exact passage inside a workspace excerpt.",
  ],
  ["unchanged_files", "Edit skipped. The files already match the workspace."],
  [
    "stale_or_empty_proposal",
    "Proposal skipped. The revision changed or there are no changes to publish.",
  ],
  [
    "invalid_replacement",
    "Edit skipped. The agent supplied an invalid replacement.",
  ],
]);
const failures = {
  budget: "This conversation reached a spending, token or tool limit.",
  context_limit: "This conversation reached its context limit.",
  source_unavailable: "The selected source is no longer available.",
  reservation_unconfirmed:
    "Crab could not confirm the budget hold. This step stopped before contacting the model. Ask an operator to check the hold.",
  settlement_unconfirmed:
    "Crab saved the model response but could not confirm the budget update.",
  unconfirmed_charge:
    "Provider usage could not be confirmed. The full request may count toward your budget. No automatic retry was made.",
  worker: "The agent stopped unexpectedly.",
  queue_timeout:
    "The turn waited too long for a worker. It stopped in the queue.",
  payload_unavailable:
    "Crab could not save or verify the private history. Check storage before resuming.",
  command_unknown:
    "The sandbox was retired without a confirmed result. Resume to let the agent try again in a fresh workspace.",
  access_changed: "Authorization changed during this turn.",
};

function Citation({ url, label }: AgentCitation) {
  if (!url.startsWith("/") || url.startsWith("//") || url.includes("\\"))
    return null;
  return (
    <Link
      href={url}
      className="inline-flex min-w-0 max-w-full items-center gap-1 rounded-md border px-2 py-1 text-xs hover:underline"
    >
      <FileText className="shrink-0" size={14} />
      <bdi className="min-w-0 [overflow-wrap:anywhere]">{label}</bdi>
    </Link>
  );
}

function SavedText({ text }: { text: string }) {
  return (
    <>
      {text.length > 0 && (
        <pre
          tabIndex={0}
          dir="ltr"
          className="max-h-64 overflow-auto rounded border bg-background p-2"
        >
          <code>{text}</code>
        </pre>
      )}
      <details>
        <summary className="cursor-pointer">Show escaped text</summary>
        <pre tabIndex={0} dir="ltr" className="mt-1 overflow-x-auto">
          {JSON.stringify(text)}
        </pre>
      </details>
    </>
  );
}

function Message({
  event,
  latest,
  revision,
  developHref,
}: {
  event: AgentEvent;
  latest: boolean;
  revision: number;
  developHref?: (seq: number) => string;
}) {
  switch (event.type) {
    case "waiting":
      return (
        <p className="font-medium [overflow-wrap:anywhere]">{event.question}</p>
      );
    case "answered":
    case "user":
      return (
        <div className="ml-auto max-w-[90%] rounded-xl bg-muted px-4 py-3 whitespace-pre-wrap [overflow-wrap:anywhere]">
          <span className="sr-only">
            {event.type === "answered" ? "You chose " : "You asked "}
          </span>
          {event.text}
        </div>
      );
    case "file_context":
      return (
        <section
          aria-label="Attached file"
          className="min-w-0 space-y-2 rounded-lg border p-3 text-xs"
        >
          <Citation {...event.source} />
          <details className="space-y-2">
            <summary className="cursor-pointer font-medium">
              Saved attachment · {event.truncated ? "Excerpt" : "Full file"}
              {event.text === "" && " · Blank line"}
            </summary>
            <SavedText text={event.text} />
          </details>
        </section>
      );
    case "answer_context":
      return (
        <details className="min-w-0 rounded-lg border p-3 text-sm">
          <summary className="cursor-pointer font-medium">
            Answer copied from Ask
          </summary>
          <p className="mt-2 whitespace-pre-wrap [overflow-wrap:anywhere]">
            {event.text}
          </p>
        </details>
      );
    case "assistant":
      return (
        <article
          aria-label="Crab Agent answer"
          className="min-w-0 leading-6 [overflow-wrap:anywhere]"
        >
          {parser.parse(event.text).children.map((node, i) => (
            <Fragment key={i}>{markdown(node)}</Fragment>
          ))}
          {developHref && (
            <Link
              href={developHref(event.seq)}
              className="mt-2 inline-block rounded-md border px-3 py-1 text-xs font-medium hover:bg-muted"
            >
              Develop from this answer
            </Link>
          )}
        </article>
      );
    case "file_list":
      return (
        <details className="min-w-0 rounded-md bg-muted/50 text-xs">
          <summary className="cursor-pointer px-3 py-2 [overflow-wrap:anywhere]">
            <bdi>{event.directory || "Repository root"}</bdi> · Revision{" "}
            {event.revision}
            {" · "}
            {event.files.length === 1
              ? "1 path"
              : `${event.files.length} paths`}
            {event.truncated && " · More available"}
          </summary>
          {event.files.length ? (
            <ul className="max-h-52 overflow-auto px-3 pb-2 font-mono leading-5">
              {event.files.map((path) => (
                <li
                  className="whitespace-pre-wrap [overflow-wrap:anywhere]"
                  key={path}
                >
                  <bdi>{path}</bdi>
                </li>
              ))}
            </ul>
          ) : (
            <p className="px-3 pb-2 text-muted-foreground">
              No eligible paths on this page.
            </p>
          )}
        </details>
      );
    case "workspace_read": {
      const label = (
        <>
          <bdi>{event.path}</bdi> · Revision {event.revision}
        </>
      );
      if (event.text === null)
        return (
          <p className="text-muted-foreground [overflow-wrap:anywhere]">
            {label} · File absent
          </p>
        );
      const size = new TextEncoder().encode(event.text).length;
      return (
        <details className="min-w-0 rounded-md bg-muted/50 text-xs">
          <summary className="cursor-pointer px-3 py-2 [overflow-wrap:anywhere]">
            {label} ·{" "}
            {event.offset !== null
              ? `Excerpt · Bytes ${event.offset + 1}–${event.offset + size}`
              : size === 0
                ? "Empty file"
                : "Full file"}
            {event.next !== null && " · More available"}
          </summary>
          <div className="space-y-2 px-3 pb-3">
            <p className="text-muted-foreground [overflow-wrap:anywhere]">
              Workspace version <code>{event.version}</code>
            </p>
            <SavedText text={event.text} />
          </div>
        </details>
      );
    }
    case "workspace":
      return (
        <div className="text-xs text-muted-foreground [overflow-wrap:anywhere]">
          <p>
            Saved workspace revision {event.revision}
            {event.imported.length > 0 && (
              <> · Imported {event.imported.join(", ")}</>
            )}
          </p>
          {event.edited.length > 0 && (
            <ul className="my-1 font-mono text-foreground">
              {event.edited.map((path) => (
                <li key={path}>
                  <bdi>{path}</bdi>
                </li>
              ))}
            </ul>
          )}
          <p>
            {event.file_count === 0
              ? "No changes left"
              : event.file_count === 1
                ? "1 file differs from the base"
                : `${event.file_count} files differ from the base`}
          </p>
        </div>
      );
    case "command_call":
      return (
        <div className="min-w-0 space-y-1">
          <p className="text-xs font-medium text-muted-foreground">
            Offline command · Revision {event.revision}
          </p>
          <pre
            dir="ltr"
            className="overflow-auto rounded-md border p-3 text-xs"
          >
            <code>{event.command}</code>
          </pre>
        </div>
      );
    case "command_result":
      return <CommandResult event={event} revision={revision} />;
    case "tool_call":
      return (
        <div className="flex items-center gap-2 text-xs text-muted-foreground">
          <Search size={14} />
          {labels[event.tool] ?? event.tool}
        </div>
      );
    case "tool_result":
      return (
        <div className="flex flex-wrap gap-2">
          {event.sources.map((source, i) => (
            <Citation key={i} {...source} />
          ))}
          {event.truncated && (
            <span className="text-xs text-muted-foreground">
              Partial results
            </span>
          )}
          {event.omitted && (
            <span className="text-xs text-muted-foreground">
              {editRefusals.get(event.omitted) ??
                `Omitted · ${event.omitted.replaceAll("_", " ")}`}
            </span>
          )}
        </div>
      );
    case "resumed":
      return (
        <p className="text-xs text-muted-foreground">Resumed from checkpoint</p>
      );
    case "completed":
      return (
        <p className="flex gap-1 items-center text-xs text-muted-foreground">
          <CheckCircle2 size={14} />
          Turn complete
        </p>
      );
    case "interrupted":
      return (
        <p
          role={latest ? "alert" : undefined}
          className={
            latest ? "text-destructive" : "text-xs text-muted-foreground"
          }
        >
          {failures[event.reason]}
        </p>
      );
    case "reserved":
      return null;
  }
}

function activity(event: AgentEvent) {
  return (
    event.type === "command_call" ||
    event.type === "command_result" ||
    event.type === "tool_call" ||
    event.type === "workspace_read" ||
    event.type === "workspace" ||
    event.type === "file_list" ||
    event.type === "tool_result"
  );
}

export function Transcript({
  ref,
  events,
  active,
  phase,
  status,
  developHref,
}: {
  ref: Ref<(seq: number) => void>;
  events: AgentEvent[];
  active: boolean;
  phase?: string;
  status: string;
  developHref?: (seq: number) => string;
}) {
  const viewport = useRef<HTMLDivElement>(null);
  const following = useRef(true);
  const [away, setAway] = useState(false);
  const position = useRef(0);
  useImperativeHandle(
    ref,
    () => (seq) => {
      const result = viewport.current?.querySelector<HTMLElement>(
        `[data-command-result="${seq}"]`,
      );
      if (!result) return;
      // Expanding a collapsed activity group also fires the resize observer.
      // Keep the requested result in view instead of jumping back to the end.
      following.current = false;
      setAway(true);
      const group = result.closest("details");
      if (group) group.open = true;
      result.focus({ preventScroll: true });
      result.scrollIntoView({ block: "center" });
    },
    [],
  );
  useLayoutEffect(() => {
    const el = viewport.current;
    if (!el || !el.firstElementChild) return;
    // Review arrives independently. Its column and the growing composer
    // can reflow a completed transcript without a new event.
    const observer = new ResizeObserver(() => {
      if (following.current) {
        el.scrollTop = el.scrollHeight;
        position.current = el.scrollTop;
      }
    });
    observer.observe(el);
    observer.observe(el.firstElementChild);
    return () => observer.disconnect();
  }, []);

  const revision =
    events
      .slice()
      .reverse()
      .find((e) => e.type === "workspace")?.revision ?? 0;
  const items: ReactNode[] = [];
  const render = (event: AgentEvent) => (
    <Message
      key={event.seq}
      event={event}
      latest={event === events.at(-1)}
      revision={revision}
      developHref={developHref}
    />
  );
  // Metering records between tools don't split an activity group. Keep
  // command receipts beside their calls even while a turn is streaming.
  const visible = events.filter((e) => e.type !== "reserved");
  for (let i = 0; i < visible.length; ) {
    const event = visible[i++];
    if (!activity(event)) {
      items.push(render(event));
      continue;
    }
    const group: AgentEvent[] = [event];
    while (i < visible.length && activity(visible[i])) group.push(visible[i++]);
    const count = group.filter(
      (e) => e.type === "tool_call" || e.type === "command_call",
    ).length;
    const failures = group.filter(
      (e) => e.type === "command_result" && commandFailed(e),
    ).length;
    items.push(
      <details
        open
        key={event.seq}
        className="min-w-0 rounded-lg border bg-muted/25 text-xs"
      >
        <summary className="cursor-pointer px-3 py-2 font-medium">
          Tool activity
          {count > 0 && ` · ${count} ${count === 1 ? "call" : "calls"}`}
          {failures > 0 && (
            <span className="text-destructive">
              {" "}
              · {failures} failed or unconfirmed
            </span>
          )}
        </summary>
        <div className="grid min-w-0 gap-3 border-t bg-background p-3">
          {group.map(render)}
        </div>
      </details>,
    );
  }
  const last = events.at(-1);
  const progress =
    last?.type === "reserved"
      ? "Waiting for the model…"
      : last?.type === "command_call"
        ? "Running an offline command…"
        : last?.type === "tool_call"
          ? labels[last.tool]
          : "Crab Agent is working…";
  return (
    <div className="relative flex min-h-0 flex-1 flex-col">
      <div
        ref={viewport}
        role="region"
        aria-label="Conversation history"
        tabIndex={0}
        onScroll={(e) => {
          const el = e.currentTarget;
          // Programmatic scroll events can arrive after the next resize.
          // Only moving up away from the tail should turn off following.
          if (el.scrollHeight - el.scrollTop - el.clientHeight < 32)
            following.current = true;
          else if (el.scrollTop < position.current) following.current = false;
          setAway(!following.current);
          position.current = el.scrollTop;
        }}
        className="min-h-0 flex-1 overflow-y-auto overscroll-contain border-t px-1 py-3 text-sm"
      >
        <div className="grid min-w-0 gap-3">
          {items}
          <p
            role="status"
            className="flex items-center gap-2 text-xs text-muted-foreground"
          >
            {active && (
              <LoaderCircle size={14} className="motion-safe:animate-spin" />
            )}
            {active ? (phase ?? progress) : status}
          </p>
        </div>
      </div>
      {away && (
        <Button
          variant="outline"
          size="sm"
          className="absolute bottom-2 left-1/2 -translate-x-1/2 rounded-full shadow-sm"
          onClick={() => {
            const el = viewport.current;
            if (!el) return;
            following.current = true;
            el.scrollTop = el.scrollHeight;
            position.current = el.scrollTop;
            setAway(false);
            el.focus({ preventScroll: true });
          }}
        >
          <ArrowDown /> Latest message
        </Button>
      )}
    </div>
  );
}
