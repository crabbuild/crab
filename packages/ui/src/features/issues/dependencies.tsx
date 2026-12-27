import { DependencyImpact } from "./impact-map";
import {
  ArrowDown,
  ArrowRight,
  ArrowLeft,
  Network,
  CircleMinusIcon,
  SettingsIcon,
  XIcon,
} from "lucide-react";
import {
  Dialog,
  DialogContent,
  DialogTitle,
  DialogTrigger,
  DialogDescription,
} from "@/components/ui/dialog";
import { useCallback, useEffect, useRef, useState } from "react";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { Button } from "@/components/ui/button";
import {
  Popover,
  PopoverContent,
  PopoverHeader,
  PopoverTitle,
  PopoverTrigger,
} from "@/components/ui/popover";
import { Separator } from "@/components/ui/separator";
import { useMutation } from "@/components/discussion/mutations";
import { endpoint, useRequest, type Repository } from "@/lib/api";
import { repoHref } from "@/lib/repository-route";
import { WorkPicker } from "@/features/projects/item";
import { workHref, type Work } from "@/features/projects/model";

const directions = {
  blocked_by: { title: "Blocked by", add: "Add blocker" },
  blocking: { title: "Blocking", add: "Add blocked issue" },
} as const;
type Direction = keyof typeof directions;
type Page = {
  items: { work: Work; version: number }[];
  next: number | null;
  can_manage: boolean;
};
type Edge = { active: boolean; version: number };
type Props = {
  repo: Repository;
  csrf: string;
  issue: number;
  blocked?: boolean;
  title: string;
  state: "open" | "closed";
  onChanged: () => void;
};

export function IssueDependencies(props: Props) {
  const [open, setOpen] = useState(false);
  const [pendingCount, setPendingCount] = useState(0);
  useEffect(() => {
    setOpen(false);
  }, [props.issue]);
  const handlePendingChange = useCallback((delta: number) => {
    setPendingCount((count) => Math.max(0, count + delta));
  }, []);
  return (
    <section className="metadata-section issue-dependencies">
      <header>
        <Popover
          open={open}
          onOpenChange={(next) => {
            if (!next && pendingCount > 0) return;
            setOpen(next);
          }}
        >
          <PopoverTrigger asChild>
            <Button
              variant="ghost"
              size="lg"
              className="w-full justify-between"
              aria-label="Issue dependencies"
            >
              <span className="inline-flex items-center gap-2">
                <CircleMinusIcon
                  className="text-muted-foreground"
                  aria-hidden="true"
                />
                Issue dependencies
              </span>
              <SettingsIcon data-icon="inline-end" />
            </Button>
          </PopoverTrigger>
          {open && (
            <PopoverContent
              align="end"
              aria-label="Issue dependencies"
              className="issue-dependencies block max-h-[var(--radix-popover-content-available-height)] w-80 max-w-[calc(100vw-2rem)] overflow-y-auto p-0"
              onEscapeKeyDown={(event) => {
                if (pendingCount > 0) event.preventDefault();
              }}
              onInteractOutside={(event) => {
                if (pendingCount > 0) event.preventDefault();
              }}
            >
              <PopoverHeader className="flex-row items-center justify-between border-b p-3">
                <PopoverTitle>Issue dependencies</PopoverTitle>
                <Button
                  size="icon-xs"
                  variant="ghost"
                  aria-label="Close issue dependencies"
                  disabled={pendingCount > 0}
                  onClick={() => setOpen(false)}
                >
                  <XIcon />
                </Button>
              </PopoverHeader>
              <div className="grid gap-4 p-3">
                <DependencyList
                  {...props}
                  direction="blocked_by"
                  onNavigate={() => setOpen(false)}
                  onPendingChange={handlePendingChange}
                />
                <Separator />
                <DependencyList
                  {...props}
                  direction="blocking"
                  onNavigate={() => setOpen(false)}
                  onPendingChange={handlePendingChange}
                />
              </div>
            </PopoverContent>
          )}
        </Popover>
      </header>
      {props.blocked && <p className="muted">Blocked by open issues</p>}
      <Dialog>
        <DialogTrigger asChild>
          <Button size="sm" variant="ghost" className="mt-1">
            <Network /> View dependency map
          </Button>
        </DialogTrigger>
        <DialogContent className="max-h-[90dvh] overflow-y-auto sm:max-w-4xl">
          <DialogTitle>Dependency map</DialogTitle>
          <DialogDescription>
            Select an issue to trace its dependencies. Only open issues can
            block other open issues.
          </DialogDescription>
          <DependencyMap
            repo={props.repo}
            root={{
              subject: { kind: "issue", number: props.issue },
              title: props.title,
              state: props.state,
            }}
          />
        </DialogContent>
      </Dialog>
    </section>
  );
}

function DependencyMap({ repo, root }: { repo: Repository; root: Work }) {
  const [path, setPath] = useState<Work[]>([root]);
  const current = path[path.length - 1];
  const center = useRef<HTMLDivElement>(null);
  function visit(work: Work) {
    const index = path.findIndex(
      (item) => item.subject.number === work.subject.number,
    );
    setPath(index < 0 ? [...path, work] : path.slice(0, index + 1));
    center.current?.focus();
  }
  const arrow = (
    <span className="mx-auto text-muted-foreground" aria-hidden="true">
      <ArrowDown className="md:hidden" />
      <ArrowRight className="hidden md:block" />
    </span>
  );
  return (
    <>
      {" "}
      <div className="grid min-w-0 items-center gap-3 md:grid-cols-[minmax(0,1fr)_auto_minmax(0,1fr)_auto_minmax(0,1fr)]">
        <Neighbors
          key={`before-${current.subject.number}`}
          repo={repo}
          issue={current.subject.number}
          direction="blocked_by"
          visit={visit}
        />
        {arrow}
        <div className="rounded-lg border border-info bg-info/5 p-3 [overflow-wrap:anywhere]">
          <div
            ref={center}
            tabIndex={-1}
            aria-live="polite"
            className="grid gap-1"
          >
            <span className="text-xs capitalize">{current.state}</span>
            <Link
              className="font-semibold hover:underline"
              href={workHref(repo, current.subject)}
            >
              #{current.subject.number} {current.title}
            </Link>
          </div>
          {path.length > 1 && (
            <Button
              className="mt-2"
              size="xs"
              variant="outline"
              onClick={() => visit(path[path.length - 2])}
            >
              <ArrowLeft /> Back to #{path[path.length - 2].subject.number}
            </Button>
          )}
        </div>
        {arrow}
        <Neighbors
          key={`after-${current.subject.number}`}
          repo={repo}
          issue={current.subject.number}
          direction="blocking"
          visit={visit}
        />
      </div>
      <DependencyImpact
        key={current.subject.number}
        repo={repo}
        issue={current.subject.number}
        visit={visit}
      />
    </>
  );
}

function useDependencies(repo: Repository, path: string) {
  const [after, setAfter] = useState<number>();
  const resource = useRequest<Page>(
    endpoint(repo, path, { after: after?.toString() }),
    repo.id,
  );
  const next = resource.data?.next;
  const pager = (after !== undefined || next != null) && (
    <div className="flex flex-wrap gap-2">
      {after !== undefined && (
        <Button size="sm" variant="outline" onClick={() => setAfter(undefined)}>
          First page
        </Button>
      )}
      {next != null && (
        <Button size="sm" variant="outline" onClick={() => setAfter(next)}>
          More issues
        </Button>
      )}
    </div>
  );
  return { resource, pager };
}

// Each step reads two bounded adjacency lists, regardless of how many
// overlapping paths the dependency graph contains.
function Neighbors({
  repo,
  issue,
  direction,
  visit,
}: {
  repo: Repository;
  issue: number;
  direction: Direction;
  visit: (work: Work) => void;
}) {
  const { resource, pager } = useDependencies(
    repo,
    `issues/${issue}/dependencies/${direction}`,
  );
  const label = directions[direction].title;
  return (
    <section className="grid min-w-0 gap-2" aria-label={label}>
      <h3 className="text-sm font-semibold">{label}</h3>
      <Result state={resource} timingLabel={label}>
        {(page) => (
          <>
            {!page.items.length && (
              <p className="text-muted-foreground">No issues.</p>
            )}
            <div className="grid max-h-[45dvh] gap-2 overflow-y-auto p-1">
              {page.items.map(({ work }) => (
                <Button
                  key={work.subject.number}
                  variant="outline"
                  className="h-auto flex-col items-start gap-1 py-2 text-left whitespace-normal"
                  onClick={() => visit(work)}
                >
                  <span className="text-xs text-muted-foreground capitalize">
                    {work.state} · #{work.subject.number}
                  </span>
                  <span className="w-full [overflow-wrap:anywhere]">
                    {work.title}
                  </span>
                </Button>
              ))}
            </div>
            {pager}
          </>
        )}
      </Result>
    </section>
  );
}

function DependencyList({
  repo,
  csrf,
  issue,
  onChanged,
  direction,
  onNavigate,
  onPendingChange,
}: Props & {
  direction: Direction;
  onNavigate: () => void;
  onPendingChange: (delta: number) => void;
}) {
  const labels = directions[direction];
  const path = `issues/${issue}/dependencies/${direction}`;
  const { resource, pager } = useDependencies(repo, path);
  const [adding, setAdding] = useState(false);
  const [picked, setPicked] = useState<Work>();
  const mutation = useMutation(csrf, repo);
  const reportedPending = useRef(false);
  useEffect(() => {
    if (mutation.pending === reportedPending.current) return;
    reportedPending.current = mutation.pending;
    onPendingChange(mutation.pending ? 1 : -1);
  }, [mutation.pending, onPendingChange]);
  useEffect(
    () => () => {
      if (reportedPending.current) {
        reportedPending.current = false;
        onPendingChange(-1);
      }
    },
    [onPendingChange],
  );
  const selection = useRequest<Edge>(
    adding && picked
      ? endpoint(repo, `${path}/${picked.subject.number}`)
      : null,
    repo.id,
  );
  const canManage = Boolean(resource.data?.can_manage) && !repo.archived;
  const failure = mutation.error && (
    <div className="grid gap-2">
      <p role="alert" className="text-sm text-destructive">
        {mutation.error}
      </p>
      {mutation.conflict && (
        <Button
          type="button"
          variant="outline"
          size="sm"
          onClick={() => {
            resource.retry();
            selection.retry();
            mutation.reset();
          }}
        >
          Reload dependencies
        </Button>
      )}
    </div>
  );

  async function save(number: number, version: number, active: boolean) {
    if (!canManage || mutation.conflict) return;
    const saved = await mutation.run<Edge>(
      endpoint(repo, `${path}/${number}`),
      "PUT",
      { version, active },
    );
    if (saved) {
      setAdding(false);
      setPicked(undefined);
      resource.retry();
      onChanged();
    }
  }

  return (
    <section aria-label={labels.title} className="grid gap-2">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <strong className="text-sm font-medium">{labels.title}</strong>
        {canManage && (
          <Button
            variant="outline"
            size="xs"
            disabled={mutation.pending}
            onClick={() => {
              setAdding((current) => !current);
              setPicked(undefined);
              mutation.reset();
            }}
          >
            {adding ? "Cancel" : labels.add}
          </Button>
        )}
      </div>
      <Result state={resource} timingLabel={labels.title}>
        {(page) => (
          <>
            {page.items.length ? (
              <ul>
                {page.items.map(({ work, version }) => (
                  <li key={work.subject.number}>
                    <Link
                      href={repoHref(repo, {
                        view: "issues",
                        issue: String(work.subject.number),
                      })}
                      onClick={onNavigate}
                    >
                      #{work.subject.number} {work.title}
                    </Link>
                    <span className="muted">
                      {work.state === "closed" ? "Closed" : "Open"}
                    </span>
                    {canManage && (
                      <Button
                        type="button"
                        size="sm"
                        variant="ghost"
                        disabled={mutation.pending || mutation.conflict}
                        aria-label={`Remove dependency #${work.subject.number}`}
                        onClick={() =>
                          void save(work.subject.number, version, false)
                        }
                      >
                        Remove
                      </Button>
                    )}
                  </li>
                ))}
              </ul>
            ) : (
              <p className="muted">No issues.</p>
            )}
            {pager}
          </>
        )}
      </Result>
      {!adding && failure}
      {adding && (
        <div className="grid gap-2.5 rounded-md border bg-muted/20 p-2.5">
          <p className="text-xs text-muted-foreground">
            {direction === "blocked_by"
              ? "Choose an issue that must be completed before this one."
              : "Choose an issue that depends on this one."}
          </p>
          <WorkPicker
            repo={repo}
            kind="issue"
            excludeIssue={issue}
            disabled={mutation.pending}
            onSelect={(work) => {
              setPicked(work);
              mutation.reset();
            }}
          />
          {picked && (
            <Result state={selection}>
              {(edge) => (
                <div className="grid gap-2">
                  <p className="text-sm font-medium">
                    #{picked.subject.number} {picked.title}
                  </p>
                  {edge.active ? (
                    <p className="text-xs text-muted-foreground">
                      This issue is already linked here.
                    </p>
                  ) : (
                    <Button
                      size="sm"
                      disabled={
                        !canManage || mutation.pending || mutation.conflict
                      }
                      onClick={() =>
                        void save(picked.subject.number, edge.version, true)
                      }
                    >
                      {mutation.pending ? "Adding…" : "Add dependency"}
                    </Button>
                  )}
                </div>
              )}
            </Result>
          )}
          {failure}
        </div>
      )}
    </section>
  );
}
