import { useEffect, useRef, useState, type ReactNode } from "react";
import { AlertCircleIcon, RotateCwIcon, ArrowDown, Search } from "lucide-react";
import { endpoint, type Repository } from "@/lib/api";
import { RequestWidget } from "@/components/request/result";
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Input } from "@/components/ui/input";
import { Button } from "@/components/ui/button";
import { OverlayVisibility } from "@/components/ui/use-overlay-state";
import { Spinner } from "@/components/ui/spinner";
import { ActivityItem } from "./activity";
import { CommentCard } from "./comment";
import { ReviewCard } from "./review";
import { useConversation } from "./history";
import { useCommentVisibility } from "./comment-visibility";
import { entryId, entryKey, type Comment, type Entry } from "./model";
import { useContributionFocus, useDiscussionPermalink } from "../permalink";
import { useMutation } from "../mutations";

const filters = [
  ["all", "All"],
  ["comment", "Comments"],
  ["review", "Reviews"],
  ["decision", "Decisions"],
  ["activity", "Activity"],
] as const;
const dayFormat = new Intl.DateTimeFormat(undefined, { dateStyle: "long" });

function UndoDuplicate({
  repo,
  csrf,
  target,
  event,
  onSaved,
}: {
  repo: Repository;
  csrf: string;
  target: { kind: "issue" | "pull"; number: number };
  event: number;
  onSaved: () => void;
}) {
  const mutation = useMutation(csrf, repo);
  const [undone, setUndone] = useState(false);
  if (undone) return null;
  return (
    <span className="ms-2 inline-flex flex-wrap items-center gap-2">
      <Button
        type="button"
        variant="outline"
        size="sm"
        aria-label="Undo duplicate mark"
        disabled={mutation.pending || mutation.conflict}
        onClick={async () => {
          const result = await mutation.run<{ undone: boolean }>(
            endpoint(repo, `duplicates/${target.kind}/${target.number}/undo`),
            "PUT",
            { event },
          );
          if (result?.undone) {
            setUndone(true);
            onSaved();
          }
        }}
      >
        {mutation.pending ? "Undoing…" : "Undo"}
      </Button>
      {mutation.error && <span role="alert">{mutation.error}</span>}
    </span>
  );
}

export function Conversation({
  repo,
  target,
  href,
  csrf,
  revision,
  liveRevision,
  active,
  children,
  onChanged,
}: {
  repo: Repository;
  target: string;
  href: string;
  csrf: string;
  revision: string;
  liveRevision?: string;
  active: boolean;
  onChanged?: () => void;
  children: (busy: boolean, posted: (comment: Comment) => void) => ReactNode;
}) {
  const focus = useDiscussionPermalink();
  const history = useConversation(repo, target, focus, active);
  const isPull = target.startsWith("pulls/");
  const [filter, setFilter] = useState<(typeof filters)[number][0]>("all");
  const [query, setQuery] = useState("");
  const visibility = useCommentVisibility();
  function resetFilters() {
    setFilter("all");
    setQuery("");
  }
  useEffect(resetFilters, [focus?.id, target]);
  const loaded = history.entries.filter((entry) =>
    history.window.has(entryKey(entry)),
  );
  const term = query.trim().toLowerCase();
  function includesTerm(entry: Entry) {
    if (!term) return true;
    const author =
      entry.kind === "activity" ? entry.value.actor : entry.value.author;
    const values = [author.name, author.profile?.handle];
    if (entry.kind === "activity") {
      values.push(
        entry.value.action.kind.replaceAll("_", " "),
        entry.value.title,
      );
    } else {
      const path = `${target}/${entry.kind}s/${entry.value.number}`;
      if (!visibility.current(path, entry.value.minimization)?.reason)
        values.push(entry.value.body);
      if (entry.kind === "review")
        values.push(
          entry.value.state.replaceAll("_", " "),
          entry.value.commit_oid,
        );
    }
    return values.some((value) => value?.toLowerCase().includes(term));
  }
  function matches(entry: Entry, kind: typeof filter) {
    if (kind === "decision")
      return (
        entry.kind === "review" &&
        (entry.value.state === "approved" ||
          entry.value.state === "changes_requested")
      );
    return kind === "all" || kind === entry.kind;
  }
  const results = loaded.filter(includesTerm);
  const visible = results.filter((entry) => matches(entry, filter));
  const visibleKeys = new Set(visible.map(entryKey));
  const latest = visible.at(-1);
  let previousDay = "";
  const continuation = useRef<HTMLHeadingElement>(null);
  const paging = useRef(false);
  useEffect(() => {
    if (history.loading || !paging.current) return;
    paging.current = false;
    if (document.activeElement === document.body) continuation.current?.focus();
  }, [history.loading]);
  const ready =
    active &&
    !history.loading &&
    history.entries.some(
      (entry) =>
        visibleKeys.has(entryKey(entry)) && entryId(entry) === focus?.id,
    );
  useContributionFocus(focus?.id, ready);
  const observed = useRef({ revision, liveRevision });
  const { refresh, refreshLatest } = history;
  useEffect(() => {
    const previous = observed.current;
    observed.current = { revision, liveRevision };
    if (!active) return;
    if (previous.revision !== revision) refresh();
    else if (previous.liveRevision !== liveRevision) refreshLatest?.();
  }, [revision, liveRevision, active, refresh, refreshLatest]);
  return (
    <RequestWidget timing={history.timing} label="Conversation">
      <section
        className="conversation-history"
        aria-label="Conversation history"
      >
        <div className="section-heading">
          <h3 ref={continuation} tabIndex={-1}>
            Conversation
          </h3>
          <Button
            variant="outline"
            size="sm"
            aria-disabled={history.loading}
            aria-busy={history.loading}
            onClick={() => {
              if (!history.loading) history.refresh();
            }}
          >
            Refresh conversation
          </Button>
        </div>
        {isPull && loaded.length > 0 && (
          <div
            className="flex flex-wrap items-center gap-1"
            role="group"
            aria-label="Filter loaded timeline"
          >
            {filters.map(([value, label]) => (
              <Button
                key={value}
                size="sm"
                variant={filter === value ? "secondary" : "ghost"}
                aria-pressed={filter === value}
                onClick={() => setFilter(value)}
              >
                {label}{" "}
                <span className="pull-tab-count">
                  {results.filter((entry) => matches(entry, value)).length}
                </span>
              </Button>
            ))}
            <div className="ml-auto flex min-w-0 flex-1 basis-64 items-center gap-1">
              <div className="relative min-w-0 flex-1">
                <Search
                  className="absolute top-2 left-2 size-4 text-muted-foreground"
                  aria-hidden="true"
                />
                <Input
                  type="search"
                  className="pl-8"
                  aria-label="Search loaded timeline"
                  placeholder="Text, author or commit"
                  value={query}
                  onChange={(event) => setQuery(event.target.value)}
                  onKeyDown={(event) => {
                    if (event.key === "Escape") setQuery("");
                  }}
                />
              </div>
              <Button
                size="sm"
                variant="outline"
                disabled={!latest}
                title="Jump to latest visible entry"
                onClick={() => {
                  if (!latest) return;
                  const card = document.getElementById(entryId(latest));
                  card?.scrollIntoView({ block: "center" });
                  card?.focus({ preventScroll: true });
                }}
              >
                <ArrowDown aria-hidden="true" />
                Latest
              </Button>
            </div>
            {term && (
              <div className="flex w-full items-center gap-2 text-sm text-muted-foreground">
                <span role="status">
                  {visible.length} of {loaded.length} loaded entries
                </span>
                <Button size="sm" variant="link" onClick={resetFilters}>
                  Clear search and filters
                </Button>
              </div>
            )}
            {(history.older || history.newer) && (
              <span className="ml-2 text-xs text-muted-foreground">
                Loaded entries only
              </span>
            )}
          </div>
        )}
        {history.older && (
          <Button
            variant="outline"
            className="self-start"
            disabled={history.loading}
            onClick={() => {
              paging.current = true;
              history.earlier();
            }}
          >
            Load earlier activity
          </Button>
        )}
        {history.loading && (
          <p
            role="status"
            className="flex items-center gap-2 text-muted-foreground"
          >
            <Spinner aria-hidden="true" />
            Loading conversation…
          </p>
        )}
        {history.error && (
          <Alert variant="destructive">
            <AlertCircleIcon aria-hidden="true" />
            <AlertTitle>Unable to load conversation</AlertTitle>
            <AlertDescription>
              <p className="m-0 text-pretty">{history.error}</p>
              <div className="mt-2 flex flex-wrap gap-2">
                <Button
                  variant="outline"
                  size="sm"
                  className="bg-background/80 hover:bg-background"
                  onClick={history.retry}
                >
                  <RotateCwIcon data-icon="inline-start" aria-hidden="true" />
                  Try again
                </Button>
                <Button
                  variant="outline"
                  size="sm"
                  className="bg-background/80 hover:bg-background"
                  onClick={history.refresh}
                >
                  Reload conversation
                </Button>
              </div>
            </AlertDescription>
          </Alert>
        )}
        {isPull && !history.loading && loaded.length > 0 && !visible.length && (
          <p role="status" className="text-sm text-muted-foreground">
            {term ? (
              "No matching entries in this part of the timeline."
            ) : (
              <>
                No{" "}
                {filters.find(([value]) => value === filter)?.[1].toLowerCase()}{" "}
                in this part of the timeline.
              </>
            )}
          </p>
        )}
        <ol
          className="conversation-events discussion-thread pull-timeline"
          aria-label="Conversation, oldest first"
        >
          {history.entries.map((entry) => {
            const key = entryKey(entry),
              hidden = !visibleKeys.has(key);
            const day =
              isPull && !hidden ? dayFormat.format(entry.value.created_at) : "";
            const heading = day && day !== previousDay && (
              <li className="text-xs font-medium text-muted-foreground">
                <h4 className="relative w-fit bg-background pr-3">{day}</h4>
              </li>
            );
            if (day) previousDay = day;
            if (entry.kind === "activity")
              return (
                <OverlayVisibility key={key} value={active && !hidden}>
                  {heading}
                  <ActivityItem
                    repo={repo}
                    event={entry.value}
                    hidden={hidden}
                    href={`${href}#${entryId(entry)}`}
                  >
                    {entry.value.action.kind === "duplicate_marked" &&
                      entry.value.number === history.undoDuplicateEvent &&
                      (entry.value.target.kind === "issue" ||
                        entry.value.target.kind === "pull") &&
                      !repo.archived && (
                        <UndoDuplicate
                          repo={repo}
                          csrf={csrf}
                          target={entry.value.target}
                          event={entry.value.number}
                          onSaved={history.refresh}
                        />
                      )}
                  </ActivityItem>
                </OverlayVisibility>
              );
            // Keep loaded editors mounted while moving between bounded windows.
            // Their unsaved body/version and pending mutation belong to the card.
            return (
              <OverlayVisibility key={key} value={active && !hidden}>
                {heading}
                <li hidden={hidden}>
                  {entry.kind === "comment" ? (
                    <CommentCard
                      comment={entry.value}
                      repo={repo}
                      target={target}
                      href={href}
                      csrf={csrf}
                      refresh={history.retry}
                      onSaved={(value) =>
                        history.upsert({ kind: "comment", value })
                      }
                    />
                  ) : (
                    <ReviewCard
                      onEdited={(value) =>
                        history.upsert({ kind: "review", value })
                      }
                      onVisibilityChanged={history.retry}
                      onDismissed={() => {
                        history.refresh();
                        onChanged?.();
                      }}
                      review={{
                        ...entry.value,
                        current: history.head
                          ? entry.value.commit_oid === history.head
                          : null,
                      }}
                      repo={repo}
                      target={target}
                      href={href}
                      csrf={csrf}
                    />
                  )}
                </li>
              </OverlayVisibility>
            );
          })}
        </ol>
        {history.newer && (
          <Button
            variant="outline"
            className="self-start"
            disabled={history.loading}
            onClick={() => {
              paging.current = true;
              history.later();
            }}
          >
            Load newer activity
          </Button>
        )}
        {history.initialized &&
          children(history.loading, (comment) => {
            resetFilters();
            history.posted(comment);
          })}
      </section>
    </RequestWidget>
  );
}
