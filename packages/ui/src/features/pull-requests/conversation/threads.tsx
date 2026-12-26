import { Link } from "@/components/navigation/link";
import { useEffect, useMemo, useRef, useState } from "react";
import { Failure } from "@/components/discussion/failure";
import { useContributionFocus } from "@/components/discussion/permalink";
import { Result } from "@/components/request/result";
import { Button } from "@/components/ui/button";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { usePullComparison } from "@/features/repository/diff";
import { endpoint, useLocation, type Repository } from "@/lib/api";
import { repoHref } from "@/lib/repository-route";
import type { PullRequest, PullReviewThread } from "../model";
import { usePagedRequest } from "../pagination";
import { ReviewThreadSnippet } from "../reviews/snippet";
import type { SuggestionBatch } from "../reviews/suggestion";
import { ReviewThreadCard } from "../reviews/thread-card";

export function PullConversationThreads({
  active,
  repo,
  pull,
  csrf,
  revision,
  suggestions,
  onChanged,
}: {
  active: boolean;
  repo: Repository;
  pull: PullRequest;
  csrf: string;
  revision: string;
  suggestions: SuggestionBatch;
  onChanged: () => void;
}) {
  const [filter, setFilter] = useState<"all" | "unresolved">("all");
  const currentPath = (before?: number) =>
    endpoint(repo, `pulls/${pull.number}/threads`, {
      outdated: "false",
      resolved: filter === "unresolved" ? "false" : undefined,
      before: before?.toString(),
    });
  const outdatedPath = (before?: number) =>
    endpoint(repo, `pulls/${pull.number}/threads`, {
      outdated: "true",
      resolved: filter === "unresolved" ? "false" : undefined,
      before: before?.toString(),
    });
  const current = usePagedRequest<PullReviewThread>(currentPath);
  const outdated = usePagedRequest<PullReviewThread>(outdatedPath);
  const observedRevision = useRef(revision);
  useEffect(() => {
    if (!active) return;
    if (observedRevision.current !== revision) {
      observedRevision.current = revision;
      current.retry();
      outdated.retry();
    }
  }, [active, current, outdated, revision]);

  const location = useLocation();
  const focus = /#review-thread-([1-9]\d*)$/.exec(location);
  const focusNumber = focus ? Number(focus[1]) : undefined;

  const items = useMemo(() => {
    const combined = new Map<number, PullReviewThread>();
    for (const thread of current.items) combined.set(thread.number, thread);
    for (const thread of outdated.items) {
      if (!combined.has(thread.number)) combined.set(thread.number, thread);
    }
    return [...combined.values()].sort((a, b) => a.created_at - b.created_at);
  }, [current.items, outdated.items]);

  const savedComparison = pull.merge
    ? `pulls/${pull.number}/merged-comparison`
    : undefined;
  const comparisonRepo = pull.merge ? repo : (pull.head_repository ?? repo);
  const needsMergeBase =
    active && items.length > 0 && !pull.merge && pull.branches_available;
  const comparison = usePullComparison(
    comparisonRepo,
    needsMergeBase ? pull.base_oid : "",
    needsMergeBase ? pull.head_oid : "",
    pull.head_repository ? repo.id : undefined,
  );
  const snippetReady =
    Boolean(pull.merge) ||
    (pull.branches_available && Boolean(comparison.data?.base));
  const comparisonPaths = useMemo(
    () =>
      comparison.data
        ? new Set(comparison.data.changes.map((c) => c.path_hex))
        : undefined,
    [comparison.data],
  );

  const focusReady =
    active &&
    focusNumber !== undefined &&
    items.some((item) => item.number === focusNumber);
  useContributionFocus(
    focusNumber !== undefined ? `review-thread-${focusNumber}` : undefined,
    focusReady,
  );

  // Never mount #review-thread-N IDs while Files changed is active.
  if (!active) return null;
  const unresolved = items.filter((item) => !item.resolved);
  const position = unresolved.findIndex((item) => item.number === focusNumber);
  const threadHref = (step: number) => {
    const start = position < 0 && step < 0 ? 0 : position;
    const thread =
      unresolved[(start + step + unresolved.length) % unresolved.length];
    return (
      repoHref(repo, { view: "pulls", pull: String(pull.number) }) +
      "#review-thread-" +
      thread.number
    );
  };
  const unresolvedCount =
    pull.merge_requirements.unresolved_conversations ?? unresolved.length;
  const hasAny =
    items.length > 0 ||
    filter === "unresolved" ||
    Boolean(current.error || outdated.error);
  if (!hasAny) return null;

  function refreshAll() {
    current.retry();
    outdated.retry();
    onChanged();
  }

  return (
    <section
      className="pull-conversation-threads"
      aria-label="Review conversations"
    >
      <div className="pull-conversation-threads-header">
        <div className="flex flex-wrap items-center gap-2">
          <h3>Review comments</h3>
          <span className="pull-tab-count" aria-hidden="true">
            {items.length}
          </span>
        </div>
        <ToggleGroup
          type="single"
          role="group"
          variant="outline"
          size="sm"
          spacing={0}
          aria-label="Filter review comments"
          value={filter}
          onValueChange={(value) => {
            if (value === filter || (value !== "all" && value !== "unresolved"))
              return;
            setFilter(value);
            current.retry();
            outdated.retry();
          }}
        >
          <ToggleGroupItem
            value="all"
            role="button"
            aria-pressed={filter === "all"}
            aria-checked={undefined}
          >
            All
          </ToggleGroupItem>
          <ToggleGroupItem
            value="unresolved"
            role="button"
            aria-pressed={filter === "unresolved"}
            aria-checked={undefined}
          >
            Unresolved ({unresolvedCount})
          </ToggleGroupItem>
        </ToggleGroup>
      </div>
      {unresolved.length > 0 && (
        <div className="flex flex-wrap items-center gap-2 text-sm text-muted-foreground">
          <span>
            {position >= 0 ? position + 1 + " of " : ""}
            {unresolved.length} unresolved here
          </span>
          {unresolved.length > 1 && (
            <Button size="sm" variant="outline" asChild>
              <Link href={threadHref(-1)}>Previous unresolved</Link>
            </Button>
          )}
          <Button size="sm" variant="outline" asChild>
            <Link href={threadHref(1)}>
              {unresolved.length === 1
                ? "Jump to unresolved"
                : "Next unresolved"}
            </Link>
          </Button>
        </div>
      )}
      {current.error && <Failure message={current.error} />}
      {outdated.error && <Failure message={outdated.error} />}
      <Result state={current} timingLabel="Review conversations">
        {() =>
          items.length ? (
            <div className="pull-conversation-threads-list">
              {items.map((thread) => (
                <ReviewThreadCard
                  key={thread.number}
                  repo={repo}
                  pull={pull}
                  thread={thread}
                  csrf={csrf}
                  linked={thread.number === focusNumber}
                  suggestions={suggestions}
                  refresh={refreshAll}
                  diffHref={
                    !thread.outdated && !thread.vanished
                      ? `${repoHref(repo, {
                          view: "pulls",
                          pull: String(pull.number),
                          pull_tab: "files",
                        })}#review-diff-${thread.number}`
                      : undefined
                  }
                  snippet={
                    thread.path_hex &&
                    snippetReady &&
                    (thread.outdated ||
                      !comparisonPaths ||
                      comparisonPaths.has(thread.path_hex)) ? (
                      <ReviewThreadSnippet
                        repo={comparisonRepo}
                        baseOid={comparison.data?.base ?? thread.base_oid}
                        headOid={thread.head_oid}
                        path={thread.path}
                        pathHex={thread.path_hex}
                        side={thread.side}
                        startLine={thread.start_line}
                        endLine={thread.end_line}
                        fileAction={
                          savedComparison
                            ? `${savedComparison}/file`
                            : undefined
                        }
                      />
                    ) : undefined
                  }
                />
              ))}
            </div>
          ) : (
            <p className="muted">
              {filter === "unresolved"
                ? "All review conversations have been resolved."
                : "No inline review comments yet."}
            </p>
          )
        }
      </Result>
      {(current.next !== null || outdated.next !== null) && (
        <div className="flex flex-wrap gap-2">
          {current.next !== null && (
            <Button variant="outline" size="sm" onClick={current.loadMore}>
              Load more review comments
            </Button>
          )}
          {outdated.next !== null && (
            <Button variant="outline" size="sm" onClick={outdated.loadMore}>
              Load more outdated comments
            </Button>
          )}
        </div>
      )}
    </section>
  );
}
