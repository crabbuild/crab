import { useState } from "react";
import { Input } from "@/components/ui/input";
import { inboxHref } from "../notifications/filters";
import { Link } from "@/components/navigation/link";
import { Button } from "@/components/ui/button";
import { useRequest } from "@/lib/api";
import { useReviewQueue } from "./review-queue";
import { WorkResults, type Kind, type WorkPage } from "./results";

type State = "open" | "closed" | "all";
type Relation = "authored" | "assigned" | "review_requested";
type Filter = { kind: Kind; relation: Relation; state: State };

function query(filter: Filter, after?: string) {
  return new URLSearchParams(after ? { ...filter, after } : filter).toString();
}

function href(filter: Filter, after?: string) {
  return `/-/work?${query(filter, after)}`;
}

export const reviewInboxHref = href({
  kind: "pull",
  relation: "review_requested",
  state: "open",
});

const relations: [Relation, string][] = [
  ["authored", "Created by me"],
  ["assigned", "Assigned to me"],
  ["review_requested", "Review requests"],
];

const states: [State, string][] = [
  ["open", "Open"],
  ["closed", "Closed"],
  ["all", "All states"],
];

const queues = [
  ["", "All open"],
  ["is:ready", "Ready"],
  ["is:blocked", "Blocked"],
  ["is:blocking", "Blocking others"],
  ["has:sub-issue", "With sub-issues"],
] as const;

export function PersonalWork({ url }: { url: URL }) {
  const kind = url.searchParams.get("kind") === "issue" ? "issue" : "pull";
  const relationValue = url.searchParams.get("relation");
  const relation =
    relationValue === "assigned" ||
    (kind === "pull" && relationValue === "review_requested")
      ? relationValue
      : "authored";
  const stateValue = url.searchParams.get("state");
  const state =
    relation !== "review_requested" &&
    (stateValue === "closed" || stateValue === "all")
      ? stateValue
      : "open";
  const filter = { kind, relation, state } satisfies Filter;
  const after = url.searchParams.get("after") ?? undefined;
  const issues = kind === "issue" && state === "open";
  const queueFilter = issues
    ? queues.find(([q]) => q === url.searchParams.get("queue"))?.[0]
    : undefined;
  function issueHref(term?: string, cursor?: string) {
    const path = href(filter, cursor);
    return term ? path + "&queue=" + encodeURIComponent(term) : path;
  }
  // Use one cursor for the selected queue across all repositories. Filtering
  // a personal-work page locally would miss matches on later pages.
  const actor = relation === "assigned" ? "assignee:@me" : "author:@me";
  const searchParams = new URLSearchParams({
    kind,
    q: `is:open ${actor} ${queueFilter ?? ""}`,
    sort: "updated",
  });
  if (after) searchParams.set("after", after);
  const result = useRequest<WorkPage>(
    queueFilter
      ? `/api/discussion-search?${searchParams}`
      : `/api/personal-work?${query(filter, after)}`,
  );
  const review = relation === "review_requested";
  const [search, setSearch] = useState("");
  const [oldest, setOldest] = useState(false);
  const page = result.data;
  const term = search.trim().toLowerCase();
  const matches =
    review && page
      ? page.items.filter(({ repository, number, title, author }) =>
          [
            repository.owner + "/" + repository.name,
            "#" + number,
            title,
            author?.name,
            author?.profile?.handle,
          ].some((value) => value?.toLowerCase().includes(term)),
        )
      : [];
  const { visible, controls, actions, queue } = useReviewQueue(
    matches,
    oldest,
    review ? page?.items : undefined,
  );
  const repositories = new Set(
    (review ? visible : (page?.items ?? [])).map((item) => item.repository.id),
  ).size;
  return (
    <section
      className="mx-auto grid w-full min-w-0 max-w-5xl gap-5 p-4 md:p-6"
      aria-labelledby="work-heading"
    >
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h1 id="work-heading" className="m-0 text-2xl font-semibold">
          My work
        </h1>
        <Button asChild variant="outline">
          <Link href="/-/discussion-search">Search issues and PRs</Link>
        </Button>
      </div>
      <nav className="flex flex-wrap gap-2" aria-label="Work type">
        {(["pull", "issue"] as const).map((value) => (
          <Button
            asChild
            key={value}
            variant={value === kind ? "secondary" : "ghost"}
          >
            <Link
              aria-current={value === kind ? "page" : undefined}
              href={href({
                ...filter,
                kind: value,
                relation:
                  value === "issue" && relation === "review_requested"
                    ? "authored"
                    : relation,
              })}
            >
              {value === "pull" ? "Pull requests" : "Issues"}
            </Link>
          </Button>
        ))}
      </nav>
      <div className="flex flex-wrap items-center justify-between gap-3 border-b pb-3">
        <nav className="flex flex-wrap gap-1" aria-label="Your involvement">
          {relations
            .filter(
              ([value]) => kind === "pull" || value !== "review_requested",
            )
            .map(([value, name]) => (
              <Button
                asChild
                key={value}
                size="sm"
                variant={value === relation ? "secondary" : "ghost"}
              >
                <Link
                  aria-current={value === relation ? "page" : undefined}
                  href={href({
                    ...filter,
                    relation: value,
                    state: value === "review_requested" ? "open" : state,
                  })}
                >
                  {name}
                </Link>
              </Button>
            ))}
        </nav>
        {relation !== "review_requested" && (
          <nav className="flex flex-wrap gap-1" aria-label="Work state">
            {states.map(([value, name]) => (
              <Button
                asChild
                key={value}
                size="sm"
                variant={value === state ? "secondary" : "ghost"}
              >
                <Link
                  aria-current={value === state ? "page" : undefined}
                  href={href({ ...filter, state: value })}
                >
                  {name}
                </Link>
              </Button>
            ))}
          </nav>
        )}
      </div>
      {issues && (
        <section className="grid gap-2" aria-label="My issues">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <h2 className="mr-auto text-lg font-semibold">My issues</h2>
            <Button size="sm" variant="ghost" asChild>
              <Link
                href={inboxHref({
                  view: "unread",
                  reason: "issue_unblocked",
                  kind: "issue",
                })}
              >
                Unblocked notifications
              </Link>
            </Button>
            <Button
              size="sm"
              variant="outline"
              onClick={result.retry}
              disabled={result.loading}
            >
              Refresh
            </Button>
          </div>
          <nav className="flex flex-wrap gap-1" aria-label="Issue queue">
            {queues.map(([term, label]) => {
              const active = term === (queueFilter ?? "");
              return (
                <Button
                  key={term}
                  size="sm"
                  variant={active ? "secondary" : "ghost"}
                  asChild
                >
                  <Link
                    aria-current={active ? "page" : undefined}
                    href={issueHref(term)}
                  >
                    {label}
                  </Link>
                </Button>
              );
            })}
          </nav>
          {page && (
            <p role="status" className="m-0 text-sm text-muted-foreground">
              {page.items.length} on this page · {repositories}{" "}
              {repositories === 1 ? "repository" : "repositories"}
              {queueFilter && " · Recently updated · Member repositories"}
            </p>
          )}
        </section>
      )}
      {review && (
        <section className="grid min-w-0 gap-3" aria-label="Review inbox">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <h2 className="text-lg font-semibold">Review inbox</h2>
            <div className="flex flex-wrap gap-2">
              <Button asChild variant="outline" size="sm">
                <Link
                  href={inboxHref({
                    view: "unread",
                    reason: "review_requested",
                    kind: "pull",
                  })}
                >
                  Unread review requests
                </Link>
              </Button>
              <Button
                variant="outline"
                size="sm"
                disabled={result.loading}
                onClick={result.retry}
              >
                Refresh
              </Button>
            </div>
          </div>
          {page && page.items.length > 0 && (
            <>
              <div className="flex flex-wrap items-center gap-2">
                <Input
                  className="min-w-0 flex-1 basis-64"
                  type="search"
                  value={search}
                  onChange={(event) => setSearch(event.target.value)}
                  aria-label="Filter requests on this page"
                  placeholder="Filter by repository, title, author or #"
                />
                <Button variant="outline" onClick={() => setOldest(!oldest)}>
                  {oldest ? "↑ Least recently updated" : "↓ Recently updated"}
                </Button>
              </div>
              {controls}
              <p className="text-sm text-muted-foreground" role="status">
                {visible.length} of {page.items.length} outstanding on this page
                · {repositories}{" "}
                {repositories === 1 ? "repository" : "repositories"}
              </p>
            </>
          )}
        </section>
      )}
      <WorkResults
        reviewActions={review ? actions : undefined}
        sort={review || queueFilter ? "updated" : "created"}
        result={
          review && page
            ? { ...result, data: { ...page, items: visible } }
            : result
        }
        after={after}
        href={(cursor) => issueHref(queueFilter, cursor)}
        emptyMessage={
          review
            ? page?.items.length
              ? !matches.length
                ? "No requests match this filter."
                : "No " + queue.toLowerCase() + " requests on this page."
              : "No outstanding review requests."
            : kind === "pull"
              ? "No matching pull requests."
              : "No matching issues."
        }
      />
    </section>
  );
}
