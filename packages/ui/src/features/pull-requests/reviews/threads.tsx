import { Author } from "@/components/discussion/author";
import { Disclosure } from "@/components/ui/collapsible";
import { useCommentVisibility } from "@/components/discussion/conversation/comment-visibility";
import { useConversationLock } from "@/components/discussion/conversation/lock";
import { DiscussionMarkdown } from "@/components/discussion/markdown";
import { RelativeTime } from "@/components/discussion/time";
import { Link } from "@/components/navigation/link";
import { repoHref } from "@/lib/repository-route";
import { Failure } from "@/components/discussion/failure";
import { useSubmission } from "@/components/discussion/hooks";
import { useMutation } from "@/components/discussion/mutations";
import { useContributionFocus } from "@/components/discussion/permalink";
import { Result } from "@/components/request/result";
import { Button } from "@/components/ui/button";
import { XIcon } from "lucide-react";
import {
  ChangeComparison,
  usePullComparison,
} from "@/features/repository/diff";
import {
  type DiffReviewFileSummary,
  type DiffReviewState,
  type DiffTarget,
  type InlineDiffThread,
} from "@/features/repository/diff/model";
import {
  endpoint,
  navigate,
  useLocation,
  useRequest,
  type Change,
  type Repository,
} from "@/lib/api";
import type { CodeThemes } from "@/lib/code-theme";
import { useEffect, useMemo, useState, type ReactNode } from "react";

import type { PullRequest, PullReviewThread } from "../model";
import { usePagedRequest } from "../pagination";
import { branch } from "../presentation";
import { InlineReviewComposer, type InlineDraft } from "./composer";
import { ReviewThreadCard } from "./thread-card";
import { useViewedFiles } from "./viewed";
import type { PendingReview } from "./pending";
import { SuggestionCommit, type SuggestionBatch } from "./suggestion";

function isOutdatedThread(thread: InlineDiffThread) {
  return thread.outdated || thread.vanished;
}

function threadInitials(value: string) {
  const parts = value.trim().split(/\s+/).filter(Boolean);
  const last = parts[parts.length - 1];
  return (
    (parts.length > 1
      ? `${parts[0][0]}${last?.[0]}`
      : parts[0]?.slice(0, 2)
    )?.toUpperCase() || "?"
  );
}

type ThreadDraft = InlineDraft & {
  file: Change;
  base: string;
  head: string;
};

function draftKey(
  pathHex: string,
  side: "old" | "new",
  start: number,
  end: number,
) {
  return `${pathHex}:${side}:${start}:${end}`;
}

type ReviewNavigation = {
  base_oid: string;
  head_oid: string;
  summary: {
    open: number;
    resolved: number;
    outdated: number;
    outdated_unresolved: number;
    previous: number | null;
    next: number | null;
  };
};

export function PullReviewThreads({
  repo,
  pull,
  csrf,
  theme,
  codeThemes,
  refresh,
  pendingReview,
  submittingReview,
  suggestions,
  unresolvedOnly,
  reviewAction,
  pendingComments,
  onFilesCount,
  showDescriptionPanel,
  onCloseDescriptionPanel,
}: {
  repo: Repository;
  pull: PullRequest;
  csrf: string;
  theme: "light" | "dark";
  codeThemes: CodeThemes;
  refresh: () => void;
  pendingReview: PendingReview;
  submittingReview: boolean;
  suggestions: SuggestionBatch;
  unresolvedOnly: boolean;
  reviewAction?: ReactNode;
  pendingComments?: ReactNode;
  onFilesCount?: (count: number) => void;
  showDescriptionPanel?: boolean;
  onCloseDescriptionPanel?: () => void;
}) {
  const visibility = useCommentVisibility();
  const canPost = useConversationLock()?.lock?.can_post !== false;
  const path = (before?: number) =>
    endpoint(repo, `pulls/${pull.number}/threads`, {
      outdated: "false",
      resolved: unresolvedOnly ? "false" : undefined,
      before: before?.toString(),
    });
  const outdatedPath = (before?: number) =>
    endpoint(repo, `pulls/${pull.number}/threads`, {
      outdated: "true",
      resolved: unresolvedOnly ? "false" : undefined,
      before: before?.toString(),
    });
  const threads = usePagedRequest<PullReviewThread>(path);
  const outdatedThreads = usePagedRequest<PullReviewThread>(outdatedPath);
  const location = useLocation();
  const focus = /#review-(thread|diff)-([1-9]\d*)$/.exec(location);
  const number = Number(focus?.[2]);
  const focusNumber = Number.isSafeInteger(number) ? number : undefined;
  const currentMatch = threads.items.find(
    (thread) => thread.number === focusNumber,
  );
  const outdatedMatch = outdatedThreads.items.find(
    (thread) => thread.number === focusNumber,
  );
  // A permalink can target a thread beyond both initial pages.
  const linkedThread = useRequest<PullReviewThread>(
    focusNumber !== undefined &&
      !currentMatch &&
      !outdatedMatch &&
      !threads.loading &&
      !outdatedThreads.loading
      ? endpoint(repo, `pulls/${pull.number}/threads/${focusNumber}`)
      : null,
  );
  const linkedOutdated = linkedThread.data
    ? isOutdatedThread(linkedThread.data)
    : false;
  const currentItems =
    linkedThread.data && !linkedOutdated
      ? [linkedThread.data, ...threads.items]
      : threads.items;
  const outdatedItems =
    linkedThread.data && linkedOutdated
      ? [linkedThread.data, ...outdatedThreads.items]
      : outdatedThreads.items;
  const selected = currentMatch ?? outdatedMatch ?? linkedThread.data;
  const [manualJump, setManualJump] = useState<{
    location: string;
    target: DiffTarget;
  }>();
  const jumpTarget =
    manualJump?.location === location ? manualJump.target : undefined;
  const navigation = useRequest<ReviewNavigation>(
    endpoint(repo, `pulls/${pull.number}/threads/navigation`, {
      around: (jumpTarget?.thread ?? focusNumber)?.toString(),
    }),
  );
  function refreshThreads() {
    threads.retry();
    outdatedThreads.retry();
    linkedThread.retry();
    navigation.retry();
    refresh();
  }
  const savedComparison = pull.merge
    ? `pulls/${pull.number}/merged-comparison`
    : undefined;
  const comparisonRepo = pull.merge ? repo : (pull.head_repository ?? repo);
  const comparison = usePullComparison(
    comparisonRepo,
    pull.base_oid,
    pull.head_oid,
    pull.head_repository ? repo.id : undefined,
    savedComparison,
  );
  const preview = comparison.data;
  const previewCount = preview?.changes.length;
  useEffect(() => {
    if (previewCount !== undefined) onFilesCount?.(previewCount);
  }, [onFilesCount, previewCount]);
  const comparisonChanged =
    navigation.data &&
    preview &&
    (navigation.data.base_oid !== preview.base ||
      navigation.data.head_oid !== preview.commit);
  const summary = comparisonChanged ? undefined : navigation.data?.summary;
  const directTarget = useMemo(
    () =>
      focus?.[1] === "diff" &&
      selected &&
      !isOutdatedThread(selected) &&
      selected.base_oid === preview?.base &&
      selected.head_oid === preview?.commit
        ? { pathHex: selected.path_hex, thread: selected.number }
        : undefined,
    [focus?.[1], preview?.base, preview?.commit, selected],
  );
  const focusConversation =
    focus?.[1] === "thread" ||
    (selected &&
      (isOutdatedThread(selected) || (!preview && !comparison.loading)));
  useContributionFocus(
    focusNumber && focusConversation
      ? `review-thread-${focusNumber}`
      : undefined,
    selected !== undefined,
  );
  const viewed = useViewedFiles(repo, pull.number, csrf, preview?.changes);
  const [drafts, setDrafts] = useState<ThreadDraft[]>([]);
  const [activeDraft, setActiveDraft] = useState<string>();
  const mutation = useMutation(csrf, repo);
  const submission = useSubmission();
  const fileSummaries = useMemo(() => {
    const summaries = new Map<string, DiffReviewFileSummary>();
    for (const thread of [...threads.items, ...outdatedThreads.items]) {
      const file = summaries.get(thread.path_hex) ?? {
        total: 0,
        open: 0,
        resolved: 0,
        outdated: 0,
      };
      file.total += 1;
      if (isOutdatedThread(thread)) file.outdated += 1;
      else if (thread.resolved) file.resolved += 1;
      else file.open += 1;
      summaries.set(thread.path_hex, file);
    }
    return summaries;
  }, [outdatedThreads.items, threads.items]);
  const incompleteFiles =
    unresolvedOnly ||
    threads.loading ||
    outdatedThreads.loading ||
    Boolean(threads.error || outdatedThreads.error) ||
    threads.next !== null ||
    outdatedThreads.next !== null;
  const fileSummaryVersion = useMemo(
    () => JSON.stringify([incompleteFiles, [...fileSummaries]]),
    [fileSummaries, incompleteFiles],
  );
  function navigateToThread(target: number) {
    setManualJump(undefined);
    navigate(`${location.split("#")[0]}#review-diff-${target}`);
  }
  function updateDraft(key: string, patch: Partial<ThreadDraft>) {
    setDrafts((current) =>
      current.map((draft) =>
        draft.key === key ? { ...draft, ...patch } : draft,
      ),
    );
  }
  function removeDraft(key: string) {
    setDrafts((current) => current.filter((draft) => draft.key !== key));
    setActiveDraft((active) => (active === key ? undefined : active));
  }
  function jumpToDiff(thread: InlineDiffThread) {
    setManualJump({
      location,
      target: { pathHex: thread.path_hex, thread: thread.number },
    });
  }
  const review: DiffReviewState = {
    preferenceScope: `${repo.id}-${pull.number}`,
    threads: currentItems,
    target: jumpTarget ?? directTarget,
    isViewed: viewed.isViewed,
    viewedVersion: viewed.version,
    markViewed: viewed.setViewed,
    viewedPending: viewed.viewedPending,
    renderFileActions: viewed.renderFileActions,
    onLineSelected(file, range) {
      // Deselecting keeps every open draft: feedback is only discarded by an
      // explicit Cancel or a successful post.
      if (!range || range.endSide || !preview || pull.merge_pending) return;
      if (pull.state !== "open" || repo.archived) return;
      const side = range.side === "deletions" ? "old" : "new";
      const start = Math.min(range.start, range.end);
      const end = Math.max(range.start, range.end);
      const key = draftKey(file.path_hex, side, start, end);
      mutation.reset();
      setDrafts((current) => {
        if (current.some((draft) => draft.key === key)) return current;
        // Drop untouched boxes so browsing lines does not pile up editors.
        const kept = current.filter(
          (draft) => draft.body.trim() || draft.suggestionEnabled,
        );
        return [
          ...kept,
          {
            key,
            path: file.path,
            side,
            start,
            end,
            body: "",
            suggestion: "",
            suggestionEnabled: false,
            file,
            base: preview.base,
            head: preview.commit,
          },
        ];
      });
      setActiveDraft(key);
    },
    onThreadSelected(thread) {
      const node = document.getElementById(`review-thread-${thread.number}`);
      node?.scrollIntoView({
        behavior: window.matchMedia("(prefers-reduced-motion: reduce)").matches
          ? "auto"
          : "smooth",
        block: "center",
      });
    },
    selections: drafts.map(({ file, side, start, end }) => ({
      pathHex: file.path_hex,
      side,
      start,
      end,
    })),
    renderSelection(_file, selection) {
      if (pull.state !== "open" || pull.merge_pending || repo.archived)
        return null;
      const key = draftKey(
        selection.pathHex,
        selection.side,
        selection.start,
        selection.end,
      );
      const draft = drafts.find((item) => item.key === key);
      if (!draft) return null;
      return (
        <InlineReviewComposer
          key={draft.key}
          draft={draft}
          active={activeDraft === draft.key}
          canPost={canPost}
          busy={mutation.pending}
          pendingBusy={pendingReview.pending}
          pendingReady={pendingReview.ready}
          submitting={submittingReview}
          error={mutation.error}
          onChange={(patch) => updateDraft(draft.key, patch)}
          onCancel={() => removeDraft(draft.key)}
          onSubmit={(event) => void submitDraft(draft, event)}
        />
      );
    },
    fileSummary: (pathHex) => fileSummaries.get(pathHex) ?? null,
    fileSummaryPartial: incompleteFiles,
    fileSummaryVersion,
    renderAnnotation(thread) {
      const target = `pulls/${pull.number}/threads/${thread.number}`;
      const minimized = visibility.current(target, thread.minimization)?.reason;
      const preview = minimized
        ? "Comment hidden"
        : thread.body.replace(/\s+/g, " ").trim();
      const authorName = thread.author.profile?.handle ?? thread.author.name;
      return (
        <span className="inline-review-annotation-content">
          <span className="inline-review-annotation-header">
            <span className="inline-review-annotation-meta">
              <span
                className="inline-review-annotation-avatar"
                aria-hidden="true"
              >
                {threadInitials(
                  thread.author.profile?.name ?? thread.author.name,
                )}
              </span>
              <strong>{authorName}</strong>
              <span className="inline-review-annotation-number">
                #{thread.number}
              </span>
              <span
                className={`inline-review-annotation-status${thread.resolved ? " resolved" : ""}`}
              >
                {thread.resolved
                  ? "Resolved"
                  : thread.suggested_text !== null
                    ? "Suggestion"
                    : "Open"}
              </span>
            </span>
            <span className="inline-review-annotation-cue">View thread</span>
          </span>
          <span className="inline-review-annotation-preview">
            {preview || "No comment text"}
          </span>
        </span>
      );
    },
  };
  async function submitDraft(draft: ThreadDraft, event: React.FormEvent) {
    event.preventDefault();
    if (!draft.body.trim()) return;
    const input = {
      body: draft.body,
      suggested_text:
        draft.side === "new" && draft.suggestionEnabled
          ? draft.suggestion
          : null,
      base_oid: draft.base,
      head_oid: draft.head,
      path_hex: draft.file.path_hex,
      side: draft.side,
      start_line: draft.start,
      end_line: draft.end,
    };
    const submitter = (event.nativeEvent as SubmitEvent).submitter;
    if (submitter?.getAttribute("value") === "pending-review") {
      const requestId = submission({
        ...input,
        version: pendingReview.draft?.version,
      });
      if (
        await pendingReview.change(
          {
            action: "save",
            comment: { ...input, request_id: requestId },
          },
          requestId,
        )
      )
        removeDraft(draft.key);
      return;
    }
    if (!canPost) return;
    const created = await mutation.run<PullReviewThread>(path(), "POST", {
      ...input,
      request_id: submission(input),
    });
    if (created) {
      removeDraft(draft.key);
      refreshThreads();
    }
  }
  const descriptionDrawer = showDescriptionPanel ? (
    <aside
      className="pull-description-drawer"
      aria-label="Pull request description"
    >
      <div className="pull-description-drawer-header">
        <strong>Description</strong>
        {onCloseDescriptionPanel && (
          <Button
            type="button"
            variant="ghost"
            size="icon-sm"
            aria-label="Close description panel"
            onClick={onCloseDescriptionPanel}
          >
            <XIcon aria-hidden="true" />
          </Button>
        )}
      </div>
      <div className="pull-description-drawer-body">
        <p className="muted text-xs">
          <strong>
            <Author author={pull.author} />
          </strong>{" "}
          opened <RelativeTime value={pull.created_at} />
        </p>
        <DiscussionMarkdown>
          {pull.body || "_No description provided._"}
        </DiscussionMarkdown>
      </div>
    </aside>
  ) : undefined;
  return (
    <section className="pull-review-threads" aria-label="Inline review threads">
      {unresolvedOnly && (
        <div className="section-heading">
          <h3>Unresolved review conversations</h3>
          <Link
            className="underline underline-offset-4"
            href={repoHref(repo, {
              view: "pulls",
              pull: String(pull.number),
              pull_tab: "files",
            })}
          >
            Show all conversations
          </Link>
        </div>
      )}
      <div className="pull-review-bar" aria-label="Pull request review bar">
        <div className="pull-review-bar-main">
          {viewed.status && (
            <div className="pull-review-bar-progress">{viewed.status}</div>
          )}
          <nav
            className="pull-review-bar-threads"
            aria-label="Review conversation navigation"
          >
            <div role="status" className="text-sm text-muted-foreground">
              {summary
                ? `${summary.open} open · ${summary.resolved} resolved · ${summary.outdated} outdated`
                : navigation.error
                  ? "Conversation counts unavailable."
                  : comparisonChanged
                    ? "The comparison changed. Refresh to continue."
                    : "Loading conversation counts…"}
            </div>
            <div className="flex flex-wrap items-center gap-2">
              {(navigation.error || comparisonChanged) && (
                <Button variant="outline" size="sm" onClick={refreshThreads}>
                  Refresh conversations
                </Button>
              )}
              {unresolvedOnly ? (
                <Button asChild variant="outline" size="sm">
                  <Link
                    href={repoHref(repo, {
                      view: "pulls",
                      pull: String(pull.number),
                      pull_tab: "files",
                    })}
                  >
                    Show all
                  </Link>
                </Button>
              ) : summary && summary.open > 0 ? (
                <Button asChild variant="outline" size="sm">
                  <Link
                    href={repoHref(repo, {
                      view: "pulls",
                      pull: String(pull.number),
                      pull_tab: "files",
                      threads: "unresolved",
                    })}
                  >
                    Unresolved only ({summary.open})
                  </Link>
                </Button>
              ) : null}
              <Button
                variant="outline"
                size="sm"
                disabled={summary?.previous == null}
                onClick={() =>
                  summary?.previous != null &&
                  navigateToThread(summary.previous)
                }
              >
                Previous unresolved
              </Button>
              <Button
                variant="outline"
                size="sm"
                disabled={summary?.next == null}
                onClick={() =>
                  summary?.next != null && navigateToThread(summary.next)
                }
              >
                Next unresolved
              </Button>
            </div>
          </nav>
          {reviewAction && (
            <div className="pull-review-bar-actions">{reviewAction}</div>
          )}
        </div>
      </div>
      {pendingComments}
      <ChangeComparison
        state={comparison}
        repo={comparisonRepo}
        base={preview?.base}
        rev={preview?.commit ?? ""}
        theme={theme}
        codeThemes={codeThemes}
        review={review}
        fileAction={savedComparison && `${savedComparison}/file`}
        sidePanel={descriptionDrawer}
      />
      {linkedThread.error && (
        <Failure
          message={`Could not open the linked thread. ${linkedThread.error}`}
        />
      )}
      <Result state={threads} timingLabel="Review threads">
        {() => (
          <div className="inline-review-list">
            <div className="section-heading">
              <div>
                <h3 id="inline-review-heading">Inline review threads</h3>
                <p className="muted">
                  {incompleteFiles
                    ? "File indicators count conversations loaded below."
                    : "Outdated threads remain visible for context."}
                </p>
              </div>
              <div className="discussion-actions">
                {suggestions.enabled && suggestions.selected.length > 0 && (
                  <Button
                    size="sm"
                    disabled={suggestions.pending}
                    onClick={() => suggestions.review()}
                  >
                    {suggestions.pending
                      ? "Committing…"
                      : `Commit suggestions (${suggestions.selected.length})`}
                  </Button>
                )}
                <Button variant="outline" size="sm" onClick={refreshThreads}>
                  Refresh
                </Button>
              </div>
            </div>
            <SuggestionCommit
              suggestions={suggestions}
              branch={branch(pull.head_ref)}
              onSaved={refreshThreads}
            />
            {currentItems.length ? (
              currentItems.map((thread) => (
                <ReviewThreadCard
                  key={thread.number}
                  repo={repo}
                  pull={pull}
                  thread={thread}
                  csrf={csrf}
                  linked={thread.number === focusNumber}
                  onJumpToDiff={jumpToDiff}
                  refresh={refreshThreads}
                  suggestions={suggestions}
                  allowBatch
                />
              ))
            ) : (
              <p className="muted">
                {unresolvedOnly
                  ? "No unresolved threads on this revision."
                  : "No inline review threads on this revision."}
              </p>
            )}
            {threads.next !== null && (
              <Button variant="outline" size="sm" onClick={threads.loadMore}>
                Load more threads
              </Button>
            )}
          </div>
        )}
      </Result>
      <Disclosure
        className="inline-review-outdated"
        expanded={
          unresolvedOnly ||
          Boolean(outdatedMatch) ||
          linkedOutdated ||
          undefined
        }
        summary={
          <>
            Outdated conversations
            {summary &&
              ` (${unresolvedOnly ? summary.outdated_unresolved : summary.outdated})`}
          </>
        }
      >
        <Result state={outdatedThreads} timingLabel="Outdated review threads">
          {() =>
            outdatedItems.length ? (
              <div className="inline-review-list">
                {outdatedItems.map((thread) => (
                  <ReviewThreadCard
                    key={thread.number}
                    repo={repo}
                    pull={pull}
                    thread={thread}
                    csrf={csrf}
                    linked={thread.number === focusNumber}
                    onJumpToDiff={jumpToDiff}
                    refresh={refreshThreads}
                  />
                ))}
                {outdatedThreads.next !== null && (
                  <Button
                    variant="outline"
                    size="sm"
                    onClick={outdatedThreads.loadMore}
                  >
                    Load more outdated conversations
                  </Button>
                )}
              </div>
            ) : (
              <p className="muted">No outdated conversations.</p>
            )
          }
        </Result>
      </Disclosure>
    </section>
  );
}
