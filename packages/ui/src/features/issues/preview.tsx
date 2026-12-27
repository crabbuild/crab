import {
  useEffect,
  useId,
  useRef,
  useState,
  type MouseEventHandler,
} from "react";
import { ArrowUpRight, ChevronDown, ChevronUp, Link2, X } from "lucide-react";
import { SubIssues } from "@/features/projects/discussion";
import { CommandError, useProjectCommands } from "@/features/projects/commands";
import { DiscussionMarkdown } from "@/components/discussion/markdown";
import { DiscussionFields } from "@/components/discussion/metadata";
import { PaneResizer } from "@/components/layout/pane-resizer";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogClose,
  DialogContent,
  DialogOverlay,
  DialogTitle,
} from "@/components/ui/dialog";
import { endpoint, useRequest, type Repository } from "@/lib/api";
import { repoHref } from "@/lib/repository-route";
import type { Issue, IssueListItem, IssueTransfer } from "./model";
import { Failure } from "@/components/discussion/failure";
import { useMutation } from "@/components/discussion/mutations";
import { IssueStateControls } from "./state";
import { IssueSummary } from "./summary";

import { createPreviewCache } from "./preview-cache";

const defaultWidth = 600;

export function IssuePreview({
  repo,
  csrf,
  items,
  initial,
  trigger,
  selecting,
  onOpen,
  onClose,
}: {
  repo: Repository;
  csrf: string;
  items: IssueListItem[];
  initial: number;
  trigger: HTMLElement;
  selecting: boolean;
  onOpen: MouseEventHandler<HTMLAnchorElement>;
  onClose: (changed: boolean) => void;
}) {
  const [cache] = useState(createPreviewCache);
  const [index, setIndex] = useState(initial);
  const [width, setWidth] = useState(defaultWidth);
  const [changed, setChanged] = useState(false);
  const commands = useProjectCommands();
  const mutation = useMutation(csrf, repo);
  useEffect(() => cache.clear, [cache, commands.generation]);
  const busy = commands.pending || mutation.pending;
  const initialGeneration = useRef(commands.generation);
  const hierarchyChanged = commands.generation !== initialGeneration.current;
  const id = useId();
  const title = useRef<HTMLHeadingElement>(null);
  const item = items[index];
  const href = repoHref(repo, { view: "issues", issue: String(item.number) });
  function move(next: number) {
    if (busy || !items[next]) return;
    mutation.reset();
    title.current?.focus({ preventScroll: true });
    setIndex(next);
  }
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !busy) onClose(changed || hierarchyChanged);
      }}
    >
      <DialogContent
        aria-describedby={undefined}
        showCloseButton={false}
        overlay={
          <DialogOverlay className="bg-black/20 supports-backdrop-filter:backdrop-blur-none" />
        }
        className="top-0 right-0 left-auto flex h-dvh max-w-full translate-x-0 translate-y-0 gap-0 rounded-none p-0 shadow-xl sm:max-w-full max-md:min-w-full md:max-w-[85vw] data-[state=open]:zoom-in-100 data-[state=open]:slide-in-from-right"
        style={{ width }}
        onOpenAutoFocus={(event) => {
          event.preventDefault();
          title.current?.focus();
        }}
        onCloseAutoFocus={(event) => {
          event.preventDefault();
          trigger.focus({ preventScroll: true });
        }}
        onKeyDown={(event) => {
          if (
            event.defaultPrevented ||
            event.nativeEvent.isComposing ||
            event.altKey ||
            event.metaKey ||
            event.ctrlKey ||
            event.shiftKey ||
            !(event.target instanceof HTMLElement) ||
            event.target.closest('[role="dialog"]') !== event.currentTarget ||
            event.target.closest(
              'input,textarea,select,[contenteditable],[role="menu"],[role="listbox"]',
            )
          )
            return;
          if (event.key !== "j" && event.key !== "k") return;
          event.preventDefault();
          move(index + (event.key === "j" ? 1 : -1));
        }}
      >
        <PaneResizer
          className="hidden md:flex"
          side="right"
          controls={id}
          label="Resize issue preview"
          value={width}
          min={420}
          max={960}
          defaultValue={defaultWidth}
          unit="pixels"
          step={32}
          valueText={`${width} pixels wide`}
          onChange={setWidth}
        />
        <div id={id} className="flex min-w-0 flex-1 flex-col">
          <div className="flex items-center gap-1 border-b p-2">
            <Button
              size="icon-sm"
              variant="ghost"
              aria-label="Previous issue"
              aria-keyshortcuts="K"
              title="Previous issue (K)"
              disabled={busy || !index}
              onClick={() => move(index - 1)}
            >
              <ChevronUp />
            </Button>
            <span className="text-xs text-muted-foreground tabular-nums">
              {index + 1} of {items.length}
            </span>
            <Button
              size="icon-sm"
              variant="ghost"
              aria-label="Next issue"
              aria-keyshortcuts="J"
              title="Next issue (J)"
              disabled={busy || index === items.length - 1}
              onClick={() => move(index + 1)}
            >
              <ChevronDown />
            </Button>
            <DialogTitle
              ref={title}
              tabIndex={-1}
              className="ml-1 text-sm text-muted-foreground outline-none"
              aria-live="polite"
            >
              <span className="sr-only">Preview issue </span>#{item.number}
            </DialogTitle>
            <Button asChild variant="outline" size="sm" className="ml-auto">
              <Link onClick={onOpen} href={href} aria-label="Open full issue">
                <span className="hidden sm:inline">Open issue</span>
                <ArrowUpRight />
              </Link>
            </Button>
            <DialogClose asChild>
              <Button
                variant="ghost"
                size="icon-sm"
                disabled={busy}
                aria-label="Close preview"
              >
                <X />
              </Button>
            </DialogClose>
          </div>
          <PreviewBody
            key={item.number}
            cache={cache}
            repo={repo}
            csrf={csrf}
            item={item}
            href={href}
            selecting={selecting}
            onOpen={onOpen}
            hierarchyChanged={hierarchyChanged || changed}
            mutation={mutation}
            onSaved={() => setChanged(true)}
          />
        </div>
      </DialogContent>
    </Dialog>
  );
}

// Read only the selected issue. Projects, timeline and watch settings stay on
// the full page, and picker catalogs load only when editing a field.
function PreviewBody({
  cache,
  repo,
  csrf,
  item,
  href,
  selecting,
  onOpen,
  hierarchyChanged,
  mutation,
  onSaved,
}: {
  repo: Repository;
  csrf: string;
  cache: ReturnType<typeof createPreviewCache>;
  item: IssueListItem;
  href: string;
  selecting: boolean;
  onOpen: MouseEventHandler<HTMLAnchorElement>;
  hierarchyChanged: boolean;
  mutation: ReturnType<typeof useMutation>;
  onSaved: () => void;
}) {
  const path = `issues/${item.number}`;
  const state = useRequest<Issue | IssueTransfer>(
    endpoint(repo, path),
    repo.id,
    cache.load,
  );
  // A new authorized read supersedes both pending and confirmed local state.
  const [edit, setEdit] = useState<{ base: Issue; value: Issue }>();
  const displayed =
    edit && edit.base === state.data ? { ...state, data: edit.value } : state;
  const [feedback, setFeedback] = useState("");
  const editable = !repo.archived && !repo.public_read_only && !selecting;
  const [showHierarchy, setShowHierarchy] = useState(false);
  const hierarchy = hierarchyChanged ? null : item.hierarchy;
  return (
    <div className="min-h-0 flex-1 overflow-y-auto overscroll-contain p-4 [overflow-wrap:anywhere] sm:p-6">
      <Result state={displayed} timingLabel="Issue preview">
        {(issue) =>
          "transfer" in issue ? (
            <p role="status">
              This issue has moved.{" "}
              <Link onClick={onOpen} href={href}>
                Open issue
              </Link>
            </p>
          ) : (
            <div className="grid min-w-0 grid-cols-1 gap-4">
              <div className="flex items-start gap-2">
                <h2 className="min-w-0 flex-1 text-xl font-semibold">
                  <Link
                    onClick={onOpen}
                    className="text-foreground hover:underline"
                    href={href}
                  >
                    {issue.title}
                  </Link>
                </h2>
                <Button
                  variant="ghost"
                  size="icon-sm"
                  aria-label="Copy issue link"
                  title="Copy issue link"
                  onClick={async () => {
                    try {
                      await navigator.clipboard.writeText(
                        new URL(href, location.origin).href,
                      );
                      setFeedback("Issue link copied");
                    } catch {
                      setFeedback(
                        "Could not copy. Allow clipboard access and try again.",
                      );
                    }
                  }}
                >
                  <Link2 />
                </Button>
              </div>
              {feedback && (
                <p role="status" className="text-xs">
                  {feedback}
                </p>
              )}
              <IssueSummary current={issue} />
              {editable && issue.can_close && (
                <IssueStateControls
                  issue={issue}
                  disabled={mutation.pending || state.loading}
                  pending={mutation.pending}
                  refreshing={state.loading}
                  conflict={mutation.conflict}
                  withComment={false}
                  onChange={async ({ version, state: next, reason }) => {
                    if (!state.data || "transfer" in state.data) return;
                    const base = state.data;
                    cache.clear();
                    setEdit({
                      base,
                      value: {
                        ...issue,
                        state: next,
                        state_reason:
                          next === "open"
                            ? "reopened"
                            : (reason ?? "completed"),
                      },
                    });
                    const saved = await mutation.run<Issue>(
                      endpoint(repo, path),
                      "PATCH",
                      { version, state: next, state_reason: reason },
                    );
                    // PATCH returns the complete issue at the commit receipt.
                    // Restore the last confirmed view on conflict or transport failure.
                    setEdit({ base, value: saved ?? issue });
                    if (saved) onSaved();
                  }}
                  onRefresh={() => {
                    mutation.reset();
                    cache.clear();
                    state.retry();
                  }}
                />
              )}
              <Failure message={mutation.error} />
              <div className="discussion-metadata discussion-detail-metadata rounded-lg border p-3">
                <DiscussionFields
                  repo={repo}
                  csrf={csrf}
                  path={path}
                  version={issue.version}
                  assignees={issue.assignees}
                  labels={issue.labels}
                  canAssign={editable && !mutation.pending && issue.can_assign}
                  canLabel={editable && !mutation.pending && issue.can_label}
                  onSaved={() => {
                    cache.clear();
                    onSaved();
                    state.retry();
                  }}
                />
              </div>
              <div className="flex flex-wrap gap-x-4 gap-y-1 text-xs text-muted-foreground">
                {hierarchy?.parent && (
                  <Link
                    href={repoHref(repo, {
                      view: "issues",
                      issue: String(hierarchy.parent),
                    })}
                  >
                    Parent #{hierarchy.parent}
                  </Link>
                )}
                {hierarchy && hierarchy.progress.total > 0 && (
                  <Link
                    href={repoHref(repo, {
                      view: "issues",
                      q: `is:issue descendant-of:${item.number}`,
                    })}
                  >
                    {hierarchy.progress.closed}/{hierarchy.progress.total}{" "}
                    sub-issues closed · View subtree
                  </Link>
                )}
                <Link onClick={onOpen} href={href}>
                  {item.comment_count}{" "}
                  {item.comment_count === 1 ? "comment" : "comments"}
                </Link>
              </div>
              {!repo.public_read_only && (
                <div className="[&_.project-sub-issues]:my-2">
                  <Button
                    variant="outline"
                    size="sm"
                    aria-expanded={showHierarchy}
                    onClick={() => setShowHierarchy(!showHierarchy)}
                  >
                    {showHierarchy ? "Hide hierarchy" : "Browse hierarchy"}
                  </Button>
                  {showHierarchy && (
                    <SubIssues
                      repo={repo}
                      issue={issue}
                      refresh={0}
                      readOnly={selecting}
                    />
                  )}
                  <CommandError />
                </div>
              )}
              <DiscussionMarkdown>{issue.body}</DiscussionMarkdown>
            </div>
          )
        }
      </Result>
    </div>
  );
}
