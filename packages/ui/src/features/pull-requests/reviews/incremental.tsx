import {
  useContext,
  useEffect,
  useLayoutEffect,
  useState,
  type ReactNode,
} from "react";
import {
  ArrowRight,
  Files,
  MessageSquareText,
  GitCompareArrows,
  History,
  ListFilter,
  MessagesSquare,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import { Badge } from "@/components/ui/badge";
import { RelativeTime } from "@/components/discussion/time";
import type { Review } from "@/components/discussion/conversation/model";
import {
  ChangeComparison,
  usePullComparison,
} from "@/features/repository/diff";
import type { CodeThemes } from "@/lib/code-theme";
import {
  endpoint,
  useRequest,
  type Change,
  type Changes,
  type Repository,
} from "@/lib/api";
import { Link } from "@/components/navigation/link";
import { repoHref } from "@/lib/repository-route";
import { short } from "@/lib/format";
import { RequestIdentity } from "@/lib/request-lifetime";
import type { Page, PullRequest, PullReviewThread } from "../model";
import { CommitRange, type Range } from "./commit-range";

const scopes = [
  ["all", "All changes", Files],
  ["review", "Since my last review", MessageSquareText],
  ["visit", "Since last visit", History],
  ["range", "Compare revisions", GitCompareArrows],
] as const;
type Scope = (typeof scopes)[number][0];

// Keep two distinct heads so refreshing the same revision does not erase the comparison.
function usePreviousHead(repo: Repository, pull: PullRequest) {
  const account = useContext(RequestIdentity);
  const head = pull.head_oid;
  const key =
    account &&
    JSON.stringify([
      "crab-review-visit",
      account,
      repo.id,
      pull.number,
      pull.head_repository?.id,
    ]);
  const [previous, setPrevious] = useState<string>();
  useEffect(() => {
    setPrevious(undefined);
    if (!key) return;
    try {
      const [latest, prior] = localStorage.getItem(key)?.split(" ") ?? [];
      const candidate = latest === head ? prior : latest;
      const valid =
        candidate && /^[a-f0-9]{40}$/.test(candidate) && candidate !== head
          ? candidate
          : undefined;
      setPrevious(valid);
      localStorage.setItem(key, valid ? head + " " + valid : head);
    } catch {
      // Storage is optional. Submitted reviews still come from Crab.
    }
  }, [key, head]);
  return previous;
}

export function IncrementalReview({
  repo,
  pull,
  theme,
  codeThemes,
  base,
  files,
  threads,
  incomplete,
  isViewed,
  onInspect,
  focus,
  children,
}: {
  repo: Repository;
  pull: PullRequest;
  theme: "light" | "dark";
  codeThemes: CodeThemes;
  base: string;
  files: Change[];
  threads: PullReviewThread[];
  incomplete: boolean;
  isViewed?: (file: Change) => boolean;
  focus?: number;
  onInspect: (readOnly: boolean) => void;
  children: (updated?: Change[], resume?: boolean) => ReactNode;
}) {
  const [scope, setScope] = useState<Scope>("all");
  const [custom, setCustom] = useState<Range>();
  const [before, setBefore] = useState<number>();
  const [resume, setResume] = useState(false);
  const previous = usePreviousHead(repo, pull);
  const source = pull.head_repository ?? repo;
  const head = pull.head_oid;
  const reviews = useRequest<Page<Review> & { head_oid: string | null }>(
    scope === "review"
      ? endpoint(repo, "pulls/" + pull.number + "/reviews", {
          limit: "50",
          before: before?.toString(),
        })
      : null,
    repo.id,
  );
  // The review endpoint grants can_edit only to the exact issuer and subject.
  const mine = reviews.data?.items.find((review) => review.can_edit);
  const from =
    scope === "review"
      ? mine?.commit_oid
      : scope === "visit"
        ? previous
        : scope === "range"
          ? custom?.from
          : undefined;
  const to = scope === "range" ? custom?.to : head;
  const stale =
    scope === "review" && reviews.data && reviews.data.head_oid !== head;
  const compare = !!from && !!to && from !== to && !stale;
  // A checkpoint may no longer be an ancestor. Never present a merge-base diff
  // as the actual delta between two revisions after a history rewrite.
  const ancestry = usePullComparison(
    source,
    compare && scope !== "range" ? from : "",
    to ?? "",
  );
  const rewritten =
    ancestry.code === "no_merge_base" ||
    (!!ancestry.data && ancestry.data.base !== from);
  const direct = useRequest<Changes>(
    compare && (scope === "range" || rewritten)
      ? endpoint(source, "changes", { base: from, rev: to })
      : null,
    source.id,
  );
  const delta = scope === "range" || rewritten ? direct : ancestry;
  const exact =
    delta.data?.base === from && delta.data?.commit === to
      ? delta.data
      : undefined;
  const paths = new Set(exact?.changes.map((file) => file.path_hex));
  const updated = exact ? files.filter((file) => paths.has(file.path_hex)) : [];
  const remaining = updated.filter((file) => !isViewed?.(file));
  const affected = exact
    ? threads.filter((thread) => paths.has(thread.path_hex) && !thread.resolved)
    : [];
  const inspecting = compare && !resume;
  useLayoutEffect(() => {
    onInspect(inspecting || !!stale);
    return () => onInspect(false);
  }, [inspecting, stale, onInspect]);
  function select(next: Scope) {
    setScope(next);
    setBefore(undefined);
    setResume(false);
    setCustom(undefined);
  }
  useEffect(() => {
    if (focus !== undefined) select("all");
  }, [focus]);
  const controls = (
    <div
      role="group"
      aria-label="Review range"
      className="grid w-full grid-cols-2 gap-0.5 rounded-lg bg-muted p-0.5 sm:flex sm:w-fit"
    >
      {scopes.map(([value, label, Icon]) => (
        <Button
          key={value}
          size="sm"
          variant="ghost"
          className="px-1 aria-pressed:bg-background aria-pressed:shadow-xs sm:px-2.5"
          aria-pressed={value === scope}
          onClick={() => {
            if (scope !== value) select(value);
          }}
        >
          <Icon className="hidden sm:block" aria-hidden="true" />
          {label}
        </Button>
      ))}
    </div>
  );
  return (
    <>
      <section
        aria-label="Incremental review"
        className="grid min-w-0 gap-2 border-b px-(--page-gutter) py-2 text-sm"
      >
        <div className="flex flex-wrap items-center justify-between gap-2">
          {controls}
          {scope === "all" && previous && (
            <Button variant="ghost" size="sm" onClick={() => select("visit")}>
              <History aria-hidden="true" />
              New since last visit · {short(previous)} → {short(head)}
            </Button>
          )}
        </div>
        {scope === "range" && (
          <CommitRange
            repo={repo}
            pull={pull}
            base={base}
            previous={previous}
            onCompare={(value) => {
              setCustom(value);
              setResume(false);
            }}
          />
        )}
        {scope === "review" && !mine && !stale && (
          <div className="flex flex-wrap items-center gap-2" role="status">
            {reviews.loading ? (
              "Finding your latest review…"
            ) : reviews.error ? (
              <>
                {reviews.error}
                <Button size="sm" variant="outline" onClick={reviews.retry}>
                  Retry reviews
                </Button>
              </>
            ) : reviews.data?.next ? (
              <>
                No review by you on this page.
                <Button
                  size="sm"
                  variant="outline"
                  onClick={() => setBefore(reviews.data?.next ?? undefined)}
                >
                  Check older reviews
                </Button>
              </>
            ) : (
              "You haven’t submitted a review yet. Showing all changes."
            )}
          </div>
        )}
        {stale && (
          <p role="alert">
            The PR head changed. Reload this page before comparing.{" "}
            <Button
              size="sm"
              variant="outline"
              onClick={() => window.location.reload()}
            >
              Reload PR
            </Button>
          </p>
        )}
        {scope === "visit" && !previous && (
          <p role="status">
            No earlier revision recorded for this PR in this browser. Showing
            all changes.
          </p>
        )}
        {from && from === to && !stale && (
          <p role="status">
            You reviewed the current head, <code>{short(head)}</code>. No new
            commits. Showing all changes.
          </p>
        )}
        {compare && (
          <div className="grid min-w-0 gap-2 rounded-lg border bg-muted/30 px-3 py-2.5">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex flex-wrap items-center gap-2">
                <GitCompareArrows
                  className="size-4 text-muted-foreground"
                  aria-hidden="true"
                />
                <code>{short(from)}</code>
                <ArrowRight className="size-3.5" aria-label="to" />
                <code>{short(to)}</code>
                {scope === "review" && mine && (
                  <span className="text-muted-foreground">
                    Reviewed <RelativeTime value={mine.created_at} />
                  </span>
                )}
                {exact && (
                  <>
                    <Badge variant="info">
                      {paths.size} {paths.size === 1 ? "file" : "files"} changed
                    </Badge>
                    {to === head && (
                      <span className="text-muted-foreground">
                        {files.length - updated.length} unchanged in this PR
                      </span>
                    )}
                  </>
                )}
              </div>
              {exact && to === head && updated.length > 0 && (
                <Button
                  variant={resume ? "outline" : "default"}
                  size="sm"
                  onClick={() => setResume(!resume)}
                >
                  {resume ? (
                    <>
                      <GitCompareArrows />
                      Show revision diff
                    </>
                  ) : (
                    <>
                      <ListFilter />
                      {isViewed && remaining.length
                        ? "Resume review (" + remaining.length + ")"
                        : "Review updated files"}
                    </>
                  )}
                </Button>
              )}
            </div>
            {rewritten && (
              <p role="status" className="font-medium">
                History changed. The earlier head is no longer an ancestor. This
                comparison can include changes from the base branch.
              </p>
            )}
            {exact && paths.size > 0 && (
              <p className="text-muted-foreground">
                {resume && isViewed && !remaining.length && (
                  <strong className="text-foreground">
                    All updated files viewed.{" "}
                  </strong>
                )}
                {resume
                  ? "Showing updated files in the current PR. Reviews apply to the entire PR."
                  : "Switch to the current PR to comment or mark files viewed."}
              </p>
            )}
            {exact && to === head && affected.length > 0 && (
              <div className="flex max-h-28 flex-wrap items-center gap-2 overflow-auto">
                <MessagesSquare className="size-4" aria-hidden="true" />
                {affected.length} open{" "}
                {affected.length === 1 ? "thread" : "threads"} on changed files
                {incomplete ? " (loaded only)" : ""}
                {affected.map((thread) => (
                  <Link
                    key={thread.number}
                    className="min-w-0 break-all text-primary underline underline-offset-2"
                    aria-label={`View discussion #${thread.number} on ${thread.path}`}
                    href={repoHref(repo, {
                      view: "pulls",
                      pull: String(pull.number),
                      pull_tab: "files",
                      thread: String(thread.number),
                    })}
                  >
                    {thread.path} · L{thread.start_line}
                    {thread.outdated || thread.vanished ? " · Outdated" : ""}
                  </Link>
                ))}
              </div>
            )}
          </div>
        )}
      </section>
      {stale ? null : inspecting ? (
        delta.error || (!delta.loading && !exact) ? (
          <div
            role="alert"
            className="pull-files-notice grid justify-items-start gap-2"
          >
            <strong>Could not compare these revisions</strong>
            <p>
              {delta.error ??
                "The returned commits do not match the selection."}{" "}
              An earlier commit may be unavailable after a force-push.
            </p>
            <div className="flex gap-2">
              <Button variant="outline" size="sm" onClick={delta.retry}>
                Try again
              </Button>
              <Button variant="outline" size="sm" onClick={() => select("all")}>
                Show current PR
              </Button>
            </div>
          </div>
        ) : (
          <ChangeComparison
            state={delta}
            repo={source}
            theme={theme}
            codeThemes={codeThemes}
            fullScreen
            reviewControls={
              <Button variant="outline" size="sm" onClick={() => select("all")}>
                Back to current PR
              </Button>
            }
          />
        )
      ) : resume && exact ? (
        children(updated, !!isViewed && remaining.length > 0)
      ) : (
        children()
      )}
    </>
  );
}
