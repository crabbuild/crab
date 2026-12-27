import { useState } from "react";
import {
  ArrowRight,
  ArrowUpToLine,
  ChevronDown,
  Clock3,
  Ellipsis,
  GitMerge,
  GitPullRequest,
  Hammer,
  ListChecks,
  Pause,
  Play,
  RefreshCw,
  X,
} from "lucide-react";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { cn } from "@/lib/utils";
import type { Candidate } from "./candidate-checks";
import {
  checkFailed,
  RequiredChecks,
  waitingForChecks,
} from "./required-checks";
import { branch as branchName } from "./presentation";
import { Link } from "@/components/navigation/link";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { useMutation } from "@/components/discussion/mutations";
import { Result } from "@/components/request/result";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { FieldSelect } from "@/components/ui/field-select";
import { Label } from "@/components/ui/label";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import {
  endpoint,
  navigate,
  useRequest,
  type Refs,
  type Repository,
} from "@/lib/api";
import type {
  MergeQueueItem,
  MergeQueuePage as QueuePage,
  MergeQueueState,
} from "@/lib/contracts";
import { short } from "@/lib/format";
import { repoHref } from "@/lib/repository-route";

const stages = {
  waiting: { label: "Waiting", icon: Clock3, tone: "secondary" },
  preparing: { label: "Preparing", icon: Hammer, tone: "warning" },
  candidate_scheduled: {
    label: "Candidate checks",
    icon: ListChecks,
    tone: "info",
  },
  publishing: { label: "Publishing", icon: GitMerge, tone: "success" },
} as const satisfies Record<
  MergeQueueState,
  { label: string; icon: typeof Clock3; tone: string }
>;

function QueueStages({ items }: { items: MergeQueueItem[] }) {
  return (
    <ol
      aria-label="Queue stages"
      className="grid grid-cols-2 rounded-lg border sm:grid-cols-4"
    >
      {Object.entries(stages).map(
        ([state, { icon: Icon, label, tone }], index) => {
          const count = items.filter((item) => item.state === state).length;
          return (
            <li
              key={state}
              className="relative flex min-w-0 items-center gap-2 p-2.5 sm:justify-center sm:gap-3 sm:py-5"
            >
              <Badge
                variant={count ? tone : "secondary"}
                className="size-8 shrink-0 rounded-full p-0 [&>svg]:size-4!"
              >
                <Icon aria-hidden="true" />
              </Badge>
              <div className="grid min-w-0 gap-0.5 wrap-anywhere">
                <strong className="text-xl leading-6 tabular-nums">
                  {count}
                </strong>
                <span className="text-xs text-muted-foreground md:text-sm">
                  {label}
                </span>
              </div>
              {index > 0 && (
                <ArrowRight
                  aria-hidden="true"
                  className="absolute start-0 hidden size-4 -translate-x-1/2 text-muted-foreground sm:block"
                />
              )}
            </li>
          );
        },
      )}
    </ol>
  );
}

function CandidateDetails({
  repo,
  item,
  watch,
}: {
  repo: Repository;
  item: MergeQueueItem;
  watch: boolean;
}) {
  // Read only the expanded PR. A reorder can invalidate a candidate while the
  // queue still shows the same head, so check both freshness and identity.
  const state = useRequest<{ candidate: Candidate | null }>(
    endpoint(repo, `pulls/${item.pull}/merge-candidate`),
    repo.id,
    undefined,
    { interval: watch ? () => 15_000 : undefined, revision: item.request_id },
  );
  return (
    <div className="mt-3 overflow-hidden rounded-lg border bg-background text-sm">
      <Result state={state} timingLabel="Candidate checks">
        {({ candidate }) => {
          if (!candidate?.current || candidate.head_oid !== item.head_oid)
            return (
              <p role="status" className="p-3 text-muted-foreground">
                No current candidate for this head. Refresh the queue to check
                again.
              </p>
            );
          const checks = candidate.required_checks ?? [];
          const failed = checks.some(checkFailed);
          return (
            <>
              <div className="flex flex-wrap items-center justify-between gap-2 border-b px-3 py-2">
                <span>
                  Base{" "}
                  <code title={candidate.base_oid}>
                    {short(candidate.base_oid)}
                  </code>{" "}
                  + head{" "}
                  <code title={candidate.head_oid}>
                    {short(candidate.head_oid)}
                  </code>
                  {candidate.grouped && " · Includes earlier queue entries"}
                </span>
                <Link
                  className="underline underline-offset-4"
                  href={repoHref(repo, {
                    view: "pulls",
                    pull: String(item.pull),
                    pull_tab: "checks",
                    candidate: "1",
                  })}
                >
                  Candidate checks
                </Link>
              </div>
              {checks.length ? (
                <RequiredChecks
                  repo={repo}
                  pull={item.pull}
                  oid={candidate.commit}
                  checks={checks}
                  candidate
                />
              ) : (
                <p className="p-3 text-muted-foreground">
                  No required checks reported for{" "}
                  <code>{short(candidate.commit)}</code>.
                </p>
              )}
              {candidate.grouped &&
                checks.length > 0 &&
                (failed || !waitingForChecks(checks)) && (
                  <p className="m-0 border-t px-3 py-2 text-xs text-muted-foreground">
                    {failed
                      ? "Crab will recheck this failure against the live base when this PR reaches the front."
                      : "Checks passed. This PR must wait for earlier entries to merge."}
                  </p>
                )}
            </>
          );
        }}
      </Result>
    </div>
  );
}

export function MergeQueue({
  repo,
  refs,
  url,
  csrf,
}: {
  repo: Repository;
  refs: Refs;
  url: URL;
  csrf: string;
}) {
  const branches = refs.refs.filter((ref) =>
    ref.name.startsWith("refs/heads/"),
  );
  const branch =
    url.searchParams.get("branch") ||
    branches.find((ref) => ref.name === refs.head?.name)?.name ||
    branches[0]?.name;
  const before = url.searchParams.get("before") ?? undefined;
  return (
    <section
      className="merge-queue-page grid w-full min-w-0 grid-cols-1 gap-4"
      aria-labelledby="merge-queue-heading"
    >
      <Link className="w-fit text-sm" href={repoHref(repo, { view: "pulls" })}>
        ← Pull requests
      </Link>
      <div className="flex flex-wrap items-center justify-between gap-3">
        <h2 className="m-0 text-2xl font-semibold" id="merge-queue-heading">
          Merge queue
        </h2>
        {branch && (
          <div className="flex min-w-0 max-w-full flex-wrap items-center gap-2">
            <Label htmlFor="merge-queue-branch">Target branch</Label>
            <FieldSelect
              id="merge-queue-branch"
              value={branch}
              onValueChange={(nextValue) =>
                navigate(
                  repoHref(repo, {
                    view: "pulls",
                    action: "queue",
                    branch: nextValue,
                  }),
                )
              }
              options={[
                ...(!branches.some((ref) => ref.name === branch)
                  ? [
                      {
                        value: branch,
                        label: branchName(branch),
                      },
                    ]
                  : []),
                ...branches.map((ref) => ({
                  value: ref.name,
                  label: ref.name.slice("refs/heads/".length),
                })),
              ]}
            />
          </div>
        )}
      </div>
      {branch ? (
        <Entries
          key={JSON.stringify([repo.id, branch, before])}
          focus={url.searchParams.get("focus")}
          repo={repo}
          branch={branch}
          before={before}
          csrf={csrf}
        />
      ) : (
        <p className="notice">This repository has no branches yet.</p>
      )}
    </section>
  );
}

function Entries({
  repo,
  branch,
  before,
  csrf,
  focus,
}: {
  repo: Repository;
  branch: string;
  before?: string;
  csrf: string;
  focus: string | null;
}) {
  const [paused, setPaused] = useState(false);
  const watch = !before && !paused && !repo.archived;
  // Refresh the visible first page, never the tail of a moving cursor.
  const page = useRequest<QueuePage>(
    endpoint(repo, "pulls/queue", { branch, before }),
    repo.id,
    undefined,
    {
      interval: watch
        ? ({ items }) => (items.length ? 15_000 : null)
        : undefined,
    },
  );
  const change = useMutation(csrf, repo);
  const [announcement, setAnnouncement] = useState("");
  const [expanded, setExpanded] = useState<string>();
  const [action, setAction] = useState<{
    item: MergeQueueItem;
    moveId?: string;
    submitted?: boolean;
  }>();
  const move = !!action?.moveId;
  const current = page.data?.items.find(
    (item) => item.request_id === action?.item.request_id,
  );
  // A refresh may already show a successful move. Replay its receipt ID
  // after a lost response, but keep the eligibility check for new writes.
  const recovering = action?.submitted && !change.pending && !change.rejected;
  const allowed =
    recovering || (move ? current?.can_prioritize : current?.can_remove);
  const queueRoute = {
    view: "pulls",
    action: "queue",
    branch,
    focus: focus ?? undefined,
  };
  const firstPage = repoHref(repo, queueRoute);
  function close() {
    change.reset();
    setAction(undefined);
  }
  async function submit() {
    if (!action || !allowed) return;
    const { item, moveId } = action;
    setAnnouncement("");
    if (moveId) {
      setAction({ ...action, submitted: true });
      const result = await change.run<{ request_id: string }>(
        endpoint(repo, `pulls/${item.pull}/merge-queue/priority`),
        "PUT",
        { request_id: moveId, queue_id: item.request_id },
      );
      if (result?.request_id !== moveId) return;
      setAnnouncement(`Saved priority for pull request #${item.pull}.`);
    } else {
      const result = await change.run<{
        request: { stopped: string | null } | null;
      }>(endpoint(repo, `pulls/${item.pull}/auto-merge`), "DELETE", {
        request_id: item.request_id,
      });
      if (!result) return;
      if (result.request?.stopped === "canceled")
        setAnnouncement(
          `Removed pull request #${item.pull} from the merge queue.`,
        );
    }
    close();
    setExpanded(undefined);
    if (before && moveId) navigate(firstPage);
    else page.retry();
  }
  function renderEntry(
    item: MergeQueueItem,
    index: number,
    items: MergeQueueItem[],
  ) {
    const { icon: Icon, tone, label } = stages[item.state];
    const front = !before && index === 0;
    const selected = focus === String(item.pull);
    const open = expanded === item.request_id;
    const candidate =
      item.state === "candidate_scheduled" || item.state === "publishing";
    return (
      <li
        key={item.request_id}
        aria-current={selected ? "true" : undefined}
        className={cn(
          "group/entry relative flex min-w-0 gap-3 px-3 sm:gap-4 sm:px-4",
          selected && "bg-info/5",
        )}
      >
        <div
          className="relative flex w-8 shrink-0 justify-center pt-4"
          aria-hidden="true"
        >
          <div className="absolute inset-y-0 start-1/2 w-0.5 -translate-x-1/2 bg-border group-first/entry:top-8 group-last/entry:bottom-[calc(100%-2rem)]" />
          <span
            className={cn(
              "relative grid size-8 place-items-center rounded-full border-2 bg-background text-sm font-semibold tabular-nums",
              front && "border-info bg-info text-background",
            )}
          >
            {before ? <GitPullRequest className="size-4" /> : index + 1}
          </span>
        </div>
        <div className="min-w-0 flex-1 border-b py-4 group-last/entry:border-0">
          <div className="flex flex-wrap items-center gap-2">
            <div
              className={cn(
                "grid min-w-0 flex-1 gap-1.5",
                candidate && "basis-80",
              )}
            >
              <div className="flex flex-wrap items-center gap-2">
                <Link
                  className="font-semibold wrap-anywhere"
                  href={repoHref(repo, {
                    view: "pulls",
                    pull: String(item.pull),
                  })}
                >
                  <span className="font-normal text-muted-foreground">
                    #{item.pull}
                  </span>{" "}
                  {item.title}
                </Link>
                {selected && <Badge variant="info">Selected PR</Badge>}
              </div>
              <div className="flex flex-wrap items-center gap-x-3 gap-y-1.5 text-xs text-muted-foreground">
                <Badge variant={tone}>
                  <Icon aria-hidden="true" />
                  {label}
                </Badge>
                {front ? (
                  <strong className="text-info-foreground">
                    First in line
                  </strong>
                ) : index > 0 ? (
                  <span>After #{items[index - 1].pull}</span>
                ) : null}
                <span>
                  Head <code title={item.head_oid}>{short(item.head_oid)}</code>
                </span>
              </div>
            </div>
            {candidate && (
              <Button
                size="sm"
                variant="outline"
                aria-expanded={open}
                aria-label={`Inspect checks for #${item.pull}`}
                onClick={() => setExpanded(open ? undefined : item.request_id)}
              >
                Inspect checks{" "}
                <ChevronDown className={open ? "rotate-180" : undefined} />
              </Button>
            )}
            {(item.can_prioritize || item.can_remove) && (
              <DropdownMenu>
                <DropdownMenuTrigger asChild>
                  <Button
                    size="icon-sm"
                    variant="ghost"
                    disabled={change.pending}
                    aria-label={`Queue actions for #${item.pull}`}
                  >
                    <Ellipsis />
                  </Button>
                </DropdownMenuTrigger>
                <DropdownMenuContent align="end" className="w-48">
                  {item.can_prioritize && (
                    <DropdownMenuItem
                      onSelect={() =>
                        setAction({
                          item,
                          moveId: crypto.randomUUID(),
                        })
                      }
                    >
                      <ArrowUpToLine />
                      Move to front
                    </DropdownMenuItem>
                  )}
                  {item.can_remove && (
                    <DropdownMenuItem
                      variant="destructive"
                      onSelect={() => setAction({ item })}
                    >
                      <X />
                      Remove from queue
                    </DropdownMenuItem>
                  )}
                </DropdownMenuContent>
              </DropdownMenu>
            )}
          </div>
          {candidate && open && (
            <CandidateDetails
              key={items
                .slice(0, index + 1)
                .map((i) => i.request_id)
                .join(":")}
              repo={repo}
              item={item}
              watch={watch}
            />
          )}
        </div>
      </li>
    );
  }
  return (
    <div className="grid min-w-0 grid-cols-1 gap-4">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <p className="m-0 min-w-0 text-sm text-muted-foreground">
          Candidates can run checks in parallel. Only the first pull request can
          merge into <code className="wrap-anywhere">{branchName(branch)}</code>
          .
        </p>
        <div className="flex items-center gap-2">
          {!before && !repo.archived && !!page.data?.items.length && (
            <Button
              size="sm"
              variant="ghost"
              onClick={() => setPaused(!paused)}
            >
              {paused ? (
                <>
                  <Play /> Resume updates
                </>
              ) : (
                <>
                  <Pause /> Pause updates
                </>
              )}
            </Button>
          )}
          <Button
            variant="outline"
            size="sm"
            onClick={page.retry}
            disabled={page.loading || change.pending}
          >
            <RefreshCw />
            Refresh queue
          </Button>
        </div>
      </div>
      {announcement && (
        <p role="status" className="text-sm">
          {announcement}
        </p>
      )}
      <Dialog
        open={!!action}
        onOpenChange={(open) => {
          if (!open && !change.pending) close();
        }}
      >
        <DialogContent>
          <DialogHeader>
            <DialogTitle>
              {move
                ? "Move pull request to the front?"
                : "Remove pull request from queue?"}
            </DialogTitle>
            <DialogDescription className="wrap-anywhere">
              <strong className="mb-2 block text-foreground">
                #{action?.item.pull} {action?.item.title}
              </strong>
              {move ? (
                <>
                  Crab will rebuild candidates for{" "}
                  <code>{branchName(branch)}</code> and run their required
                  checks again.
                </>
              ) : (
                <>
                  The pull request will stay open. Crab may need to rebuild
                  later candidates on <code>{branchName(branch)}</code>.
                </>
              )}
            </DialogDescription>
          </DialogHeader>
          {action && !allowed && !change.pending && (
            <p role="alert">
              The queue changed. Close this dialog and review the current order.
            </p>
          )}
          {(recovering || change.error) && (
            <Alert variant="destructive">
              <AlertDescription>
                {recovering
                  ? "Crab couldn’t confirm the move. Retry the same request to check whether it succeeded."
                  : change.error}
              </AlertDescription>
            </Alert>
          )}
          <DialogFooter>
            <Button variant="outline" disabled={change.pending} onClick={close}>
              Cancel
            </Button>
            <Button
              variant={move ? "default" : "destructive"}
              disabled={change.pending || !allowed}
              onClick={() => void submit()}
            >
              {recovering
                ? "Retry move to front"
                : move
                  ? "Confirm move to front"
                  : "Remove from queue"}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
      <Result state={page} timingLabel="Merge queue">
        {({ items, next }) => (
          <>
            {items.length ? (
              <>
                {(before || next) && (
                  <span className="text-xs text-muted-foreground">
                    Counts and order reflect this page only.
                  </span>
                )}
                <QueueStages items={items} />
                <div className="grid min-w-0 grid-cols-1 rounded-lg border">
                  <div className="flex flex-wrap items-center justify-between gap-2 rounded-t-lg border-b bg-muted px-4 py-3">
                    <h3 className="m-0 flex items-center gap-2 text-sm font-semibold">
                      Merge order{" "}
                      <Badge variant="outline">
                        {items.length}
                        {next ? "+" : ""}
                      </Badge>
                    </h3>
                    <span className="text-xs text-muted-foreground">
                      {before
                        ? "Continued from the previous page"
                        : watch
                          ? "Updates every 15 seconds"
                          : paused
                            ? "Updates paused"
                            : "Archived"}
                    </span>
                  </div>
                  <ol
                    aria-label="Queued pull requests"
                    className="m-0 list-none p-0"
                  >
                    {items.map(renderEntry)}
                  </ol>
                </div>
              </>
            ) : (
              <div className="grid justify-items-center gap-2 rounded-lg border px-4 py-10 text-center">
                <GitMerge className="size-7 text-muted-foreground" />
                <strong>
                  {before
                    ? "No more entries."
                    : "No pull requests are queued for this branch."}
                </strong>
                {!before && (
                  <Link
                    className="text-sm underline"
                    href={repoHref(repo, { view: "pulls" })}
                  >
                    Browse pull requests
                  </Link>
                )}
              </div>
            )}
            {(before || next) && (
              <nav
                aria-label="Merge queue pages"
                className="flex flex-wrap gap-2"
              >
                {before && (
                  <Button variant="outline" asChild>
                    <Link href={firstPage}>First page</Link>
                  </Button>
                )}
                {next && (
                  <Button variant="outline" asChild>
                    <Link
                      href={repoHref(repo, {
                        ...queueRoute,
                        before: next,
                      })}
                    >
                      Next page
                    </Link>
                  </Button>
                )}
              </nav>
            )}
          </>
        )}
      </Result>
    </div>
  );
}
