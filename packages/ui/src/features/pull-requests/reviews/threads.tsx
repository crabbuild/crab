import { IncrementalReview } from "./incremental";
import { Author } from "@/components/discussion/author";
import { useConversationLock } from "@/components/discussion/conversation/lock";
import { DiscussionMarkdown } from "@/components/discussion/markdown";
import { RelativeTime } from "@/components/discussion/time";
import { Link } from "@/components/navigation/link";
import { repoHref } from "@/lib/repository-route";
import { Failure } from "@/components/discussion/failure";
import { useSubmission } from "@/components/discussion/hooks";
import { useMutation } from "@/components/discussion/mutations";
import { useContributionFocus } from "@/components/discussion/permalink";
import { Button } from "@/components/ui/button";
import {
  ChevronUpIcon,
  ChevronDownIcon,
  MessagesSquareIcon,
  XIcon,
} from "lucide-react";
import {
  ChangeComparison,
  usePullComparison,
} from "@/features/repository/diff";
import {
  type DiffReviewFileSummary,
  type DiffReviewState,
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
  pendingComments,
  onProgress,
  onInspect,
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
  pendingComments?: ReactNode;
  onInspect: (readOnly: boolean) => void;
  onProgress: (value: string | undefined) => void;
  onFilesCount?: (count: number) => void;
  showDescriptionPanel?: boolean;
  onCloseDescriptionPanel?: () => void;
}) {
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
  const navigation = useRequest<ReviewNavigation>(
    endpoint(repo, `pulls/${pull.number}/threads/navigation`, {
      around: focusNumber?.toString(),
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
  // Repeating a jump after collapsing the same file leaves the URL unchanged.
  const [jump, setJump] = useState(0);
  const linkedPath = /#changed-file-([0-9a-f]+)$/.exec(location)?.[1];
  const directTarget = useMemo(
    () =>
      (focus?.[1] === "diff" || focus?.[1] === "thread") &&
      selected &&
      !isOutdatedThread(selected)
        ? { pathHex: selected.path_hex, thread: selected.number }
        : linkedPath
          ? { pathHex: linkedPath }
          : undefined,
    [focus?.[1], selected, jump, linkedPath],
  );
  const focusConversation =
    selected &&
    (isOutdatedThread(selected) ||
      (!preview && !comparison.loading && focus?.[1] === "thread"));
  useContributionFocus(
    focusNumber && focusConversation
      ? `review-thread-${focusNumber}`
      : undefined,
    selected !== undefined,
  );
  const viewed = useViewedFiles(repo, pull.number, csrf, preview?.changes);
  const progress =
    viewed.isViewed && viewed.totalCount && !comparisonChanged
      ? `${viewed.viewedCount} of ${viewed.totalCount} files viewed${summary ? ` · ${summary.open} open ${summary.open === 1 ? "thread" : "threads"}` : ""}`
      : undefined;
  useEffect(() => {
    onProgress(progress);
    return () => onProgress(undefined);
  }, [progress, onProgress]);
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
    if (focus?.[1] === "diff" && focusNumber === target)
      setJump((value) => value + 1);
    else navigate(`${location.split("#")[0]}#review-diff-${target}`);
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
  const review: DiffReviewState = {
    // Both read pins must belong to the repository used for compute.
    tableAccess: comparisonRepo === repo ? { repo, csrf } : undefined,
    preferenceScope: `${repo.id}-${pull.number}`,
    threads: currentItems,
    target: directTarget,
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
      if (!node?.getClientRects().length) {
        // Collapsed files and Markdown previews need the same reveal path
        // as a permalink, including when whitespace is hidden.
        navigateToThread(thread.number);
        return;
      }
      node.focus({ preventScroll: true });
      node.scrollIntoView({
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
      const full = currentItems.find((item) => item.number === thread.number);
      if (!full) return null;
      return (
        <ReviewThreadCard
          inline
          repo={repo}
          pull={pull}
          thread={full}
          csrf={csrf}
          linked={full.number === focusNumber}
          refresh={refreshThreads}
          suggestions={suggestions}
          allowBatch
        />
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
  const displayedComparison = useMemo(() => {
    if (!unresolvedOnly || !comparison.data || threads.loading || threads.error)
      return comparison;
    const openPaths = new Set(
      currentItems
        .filter((item) => !item.resolved && !isOutdatedThread(item))
        .map((item) => item.path_hex),
    );
    return {
      ...comparison,
      data: {
        ...comparison.data,
        changes: comparison.data.changes.filter(
          (file) =>
            openPaths.has(file.path_hex) ||
            file.path_hex === directTarget?.pathHex,
        ),
      },
    };
  }, [
    comparison,
    currentItems,
    directTarget?.pathHex,
    threads.error,
    threads.loading,
    unresolvedOnly,
  ]);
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
  const threadCounts =
    summary &&
    [
      summary.open && unresolvedOnly ? `${summary.open} open` : null,
      summary.resolved ? `${summary.resolved} resolved` : null,
      summary.outdated ? `${summary.outdated} outdated` : null,
      !summary.open && !summary.resolved && !summary.outdated
        ? "No threads"
        : null,
    ]
      .filter(Boolean)
      .join(" · ");
  const reviewControls = (
    <div className="pull-review-bar" aria-label="Pull request review bar">
      {viewed.status && (
        <div className="pull-review-bar-progress">{viewed.status}</div>
      )}
      <nav
        className="pull-review-bar-threads"
        aria-label="Review conversation navigation"
      >
        <div
          role="status"
          className="review-thread-count text-xs text-muted-foreground"
        >
          <MessagesSquareIcon size={15} aria-hidden="true" />
          {summary
            ? threadCounts
            : navigation.error
              ? "Conversation counts unavailable."
              : comparisonChanged
                ? "The comparison changed. Refresh to continue."
                : "Loading conversation counts…"}
        </div>
        <div className="flex flex-wrap items-center gap-1.5">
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
                aria-label={`Unresolved only (${summary.open})`}
                title="Show only unresolved conversations"
                href={repoHref(repo, {
                  view: "pulls",
                  pull: String(pull.number),
                  pull_tab: "files",
                  threads: "unresolved",
                })}
              >
                {summary.open} open
              </Link>
            </Button>
          ) : null}
          {threads.next !== null && (
            <Button variant="outline" size="sm" onClick={threads.loadMore}>
              Load more threads
            </Button>
          )}
          <Button
            variant="outline"
            size="icon-sm"
            aria-label="Previous unresolved"
            title="Previous unresolved conversation"
            disabled={summary?.previous == null}
            onClick={() =>
              summary?.previous != null && navigateToThread(summary.previous)
            }
          >
            <ChevronUpIcon aria-hidden="true" />
          </Button>
          <Button
            variant="outline"
            size="icon-sm"
            aria-label="Next unresolved"
            title="Next unresolved conversation"
            disabled={summary?.next == null}
            onClick={() =>
              summary?.next != null && navigateToThread(summary.next)
            }
          >
            <ChevronDownIcon aria-hidden="true" />
          </Button>
          {suggestions.enabled && suggestions.selected.length > 0 && (
            <Button
              size="sm"
              variant="outline"
              disabled={suggestions.pending}
              onClick={() => suggestions.review()}
            >
              {suggestions.pending
                ? "Committing…"
                : `Commit suggestions (${suggestions.selected.length})`}
            </Button>
          )}
        </div>
      </nav>
    </div>
  );
  function renderChanges(updated?: Change[], resume?: boolean) {
    return (
      <ChangeComparison
        key={updated ? "updated" : "full"}
        state={
          updated && preview
            ? { ...comparison, data: { ...preview, changes: updated } }
            : displayedComparison
        }
        repo={comparisonRepo}
        theme={theme}
        codeThemes={codeThemes}
        fullScreen
        reviewControls={reviewControls}
        review={resume ? { ...review, initialUnviewed: true } : review}
        fileAction={savedComparison && `${savedComparison}/file`}
        sidePanel={descriptionDrawer}
      />
    );
  }
  return (
    <section className="pull-review-threads" aria-label="Inline review threads">
      {unresolvedOnly && (
        <div className="pull-files-notice">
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
        </div>
      )}
      <div className="pull-files-notice">
        <SuggestionCommit
          suggestions={suggestions}
          branch={branch(pull.head_ref)}
          onSaved={refreshThreads}
        />
        {pendingComments}
      </div>
      {preview &&
      pull.state === "open" &&
      !unresolvedOnly &&
      !pull.merge &&
      !submittingReview ? (
        <IncrementalReview
          key={JSON.stringify([
            repo.id,
            pull.number,
            preview.base,
            preview.commit,
          ])}
          repo={repo}
          pull={pull}
          base={preview.base}
          files={preview.changes}
          theme={theme}
          codeThemes={codeThemes}
          threads={[...currentItems, ...outdatedItems]}
          incomplete={incompleteFiles}
          isViewed={viewed.isViewed}
          onInspect={onInspect}
          focus={focusNumber}
        >
          {renderChanges}
        </IncrementalReview>
      ) : (
        renderChanges()
      )}
      {linkedPath &&
        preview &&
        !preview.changes.some((file) => file.path_hex === linkedPath) && (
          <p role="status" className="pull-files-notice">
            This file is no longer in the PR diff.
          </p>
        )}
      {linkedThread.error && (
        <div className="pull-files-notice">
          <Failure
            message={`Could not open the linked thread. ${linkedThread.error}`}
          />
        </div>
      )}
      {unresolvedOnly && outdatedItems.length > 0 && (
        <div className="pull-files-notice">
          <div
            className="inline-review-list"
            aria-label="Outdated unresolved conversations"
          >
            {outdatedItems.map((thread) => (
              <ReviewThreadCard
                key={thread.number}
                repo={repo}
                pull={pull}
                thread={thread}
                csrf={csrf}
                linked={thread.number === focusNumber}
                refresh={refreshThreads}
              />
            ))}
            {outdatedThreads.next !== null && (
              <Button
                className="justify-self-start"
                variant="outline"
                size="sm"
                onClick={outdatedThreads.loadMore}
              >
                Load more outdated conversations
              </Button>
            )}
          </div>
        </div>
      )}
    </section>
  );
}
