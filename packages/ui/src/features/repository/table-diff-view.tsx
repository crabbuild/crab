import {
  DownloadIcon,
  HistoryIcon,
  ArrowRightIcon,
  CheckCircle2Icon,
  ChevronDownIcon,
  KeyRoundIcon,
  MinusIcon,
  PlusIcon,
  GitCompareArrowsIcon,
  ServerIcon,
  LaptopIcon,
  SquareIcon,
  ChevronLeftIcon,
  ChevronRightIcon,
  RotateCcwIcon,
} from "lucide-react";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Disclosure } from "@/components/ui/collapsible";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import {
  Popover,
  PopoverTrigger,
  PopoverContent,
} from "@/components/ui/popover";
import { Progress } from "@/components/ui/progress";
import { Spinner } from "@/components/ui/spinner";
import { Link } from "@/components/navigation/link";
import type { IcebergRun } from "@/lib/contracts";
import { endpoint, useRequest } from "@/lib/api";
import { formatBytes } from "@/lib/format";
import {
  savedComparison,
  comparisonHref,
  stages,
  serverComparison,
  type Progress as ComparisonProgress,
  type RowResult,
} from "./table-diff-server";
import { useRequestLifetime } from "@/lib/request-lifetime";
import { cn } from "@/lib/utils";
import { displayCell } from "./files/previews/model";
import { supportsIcebergType } from "./files/previews/data/iceberg";
import type { QuerySession } from "./files/previews/data/query";
import type { TableSource } from "./table-rows";
import type { Version } from "./table-compare";
import {
  shared,
  compatible,
  compareRows,
  pageSize,
  type Pair,
  type Counts,
  type Change,
} from "./table-diff";

const changes = ["Added", "Removed", "Modified"] as const;
const colors = {
  Added: "success",
  Removed: "destructive",
  Modified: "info",
} as const;
const icons = { Added: PlusIcon, Removed: MinusIcon, Modified: ArrowRightIcon };
const savedStates = {
  completed: { label: "Open result", tone: "success" },
  queued: { label: "Track progress", tone: "info" },
  running: { label: "Track progress", tone: "info" },
  interrupted: { label: "Retry comparison", tone: "warning" },
  cancelled: { label: "Reuse key", tone: "secondary" },
  failed: { label: "Reuse key", tone: "destructive" },
  result_expired: { label: "Reuse key", tone: "secondary" },
  result_too_large: { label: "Reuse key", tone: "warning" },
} as const;
const grid =
  "grid min-w-0 sm:grid-cols-[minmax(8rem,1fr)_minmax(0,2fr)_minmax(0,2fr)]";

function Comparing({ progress }: { progress: ComparisonProgress }) {
  const [elapsed, setElapsed] = useState(0);
  useEffect(() => {
    const start = performance.now();
    const timer = window.setInterval(
      () => setElapsed(Math.floor((performance.now() - start) / 1000)),
      1000,
    );
    return () => window.clearInterval(timer);
  }, []);
  const steps = Object.keys(stages);
  const step = steps.indexOf(progress.stage) + 1;
  return (
    <div className="space-y-3 rounded-lg border border-info/25 bg-info/[0.035] p-4">
      <div className="flex items-center gap-2">
        <Spinner
          aria-hidden="true"
          className="size-4 shrink-0 text-info motion-reduce:animate-none"
        />
        <strong role="status" className="font-medium">
          {progress.reconnecting ? "Reconnecting…" : stages[progress.stage]}
        </strong>
        <span className="ml-auto text-xs tabular-nums text-muted-foreground">
          {elapsed}s
        </span>
      </div>
      <Progress
        aria-label="Server comparison"
        value={step}
        max={steps.length}
        getValueLabel={() => stages[progress.stage]}
        className="h-1.5 bg-muted-foreground/15 *:data-[slot=progress-indicator]:bg-info motion-reduce:*:transition-none"
      />
      <div className="flex flex-wrap items-center justify-between gap-2 text-xs text-muted-foreground">
        <span>
          Stage {step} of {steps.length}
        </span>
        <span className="tabular-nums">
          {progress.groups
            ? progress.groups.toLocaleString() +
              " groups · " +
              formatBytes(progress.bytes) +
              " processed"
            : "Running on server"}
        </span>
      </div>
    </div>
  );
}

function Results({
  counts,
  children,
}: {
  counts: Counts;
  children: (filter: Change | undefined, page: number) => ReactNode;
}) {
  const [filter, setFilter] = useState<Change>();
  const [page, setPage] = useState(0);
  const start = useRef<HTMLDivElement>(null);
  function goToPage(index: number) {
    setPage(index);
    start.current?.focus({ preventScroll: true });
    start.current?.scrollIntoView({ block: "start" });
  }
  const total = counts.Added + counts.Removed + counts.Modified;
  const count = filter ? counts[filter] : total;
  const pages = Math.ceil(count / pageSize);
  const pagination = pages > 1 && (
    <div className="flex flex-wrap items-center justify-between gap-2 px-3 py-2 text-xs tabular-nums">
      <span className="text-muted-foreground">
        {(page * pageSize + 1).toLocaleString()}–
        {Math.min(count, (page + 1) * pageSize).toLocaleString()} of{" "}
        {count.toLocaleString()}
      </span>
      <div className="ml-auto flex items-center gap-2">
        <Button
          size="icon-sm"
          variant="outline"
          aria-label="Previous page"
          disabled={!page}
          onClick={() => goToPage(page - 1)}
        >
          <ChevronLeftIcon />
        </Button>
        <form
          key={String(filter) + page}
          onSubmit={(e) => {
            e.preventDefault();
            const n = Number(new FormData(e.currentTarget).get("page"));
            if (Number.isInteger(n) && n >= 1 && n <= pages) goToPage(n - 1);
          }}
          className="flex items-center gap-1.5"
        >
          <Label className="flex items-center gap-1.5">
            Page{" "}
            <Input
              name="page"
              aria-label="Go to page"
              type="text"
              inputMode="numeric"
              pattern="[0-9]+"
              defaultValue={page + 1}
              onFocus={(e) => e.currentTarget.select()}
              onBlur={(e) => {
                e.currentTarget.value = String(page + 1);
              }}
              className="w-14 px-1 text-center"
            />
          </Label>{" "}
          of {pages.toLocaleString()}
        </form>
        <Button
          size="icon-sm"
          variant="outline"
          aria-label="Next page"
          disabled={page + 1 >= pages}
          onClick={() => goToPage(page + 1)}
        >
          <ChevronRightIcon />
        </Button>
      </div>
    </div>
  );
  return (
    <div
      ref={start}
      tabIndex={-1}
      className="min-w-0 scroll-mt-32 space-y-3 outline-none"
    >
      <div className="grid grid-cols-2 items-center gap-2 sm:flex sm:flex-wrap">
        {[undefined, ...changes].map((change) => {
          const Icon = change && icons[change];
          const active = filter === change;
          return (
            <Button
              key={change ?? "all"}
              size="sm"
              variant="outline"
              aria-pressed={active}
              disabled={!!change && !counts[change]}
              className={cn(
                "gap-1.5 tabular-nums max-sm:h-9 max-sm:px-1 max-sm:gap-1",
                active && "border-info/50 bg-info/5 text-info-foreground",
              )}
              onClick={() => {
                setFilter(change);
                setPage(0);
              }}
            >
              {Icon && (
                <Icon
                  className={cn(
                    "size-3.5",
                    change === "Added"
                      ? "text-success-foreground"
                      : change === "Removed"
                        ? "text-destructive-muted-foreground"
                        : "text-info-foreground",
                  )}
                />
              )}
              {change ?? "All changes"}{" "}
              <span className="font-semibold">
                {(change ? counts[change] : total).toLocaleString()}
              </span>
            </Button>
          );
        })}
        <span
          role="status"
          className="col-span-2 ml-auto text-xs text-muted-foreground"
        >
          {counts.Unchanged.toLocaleString()} unchanged
        </span>
      </div>
      {total === 0 ? (
        <div className="flex items-center justify-center gap-2 rounded-lg border py-8">
          <CheckCircle2Icon className="size-4 text-success-foreground" />
          No changes found
        </div>
      ) : (
        <div className="divide-y overflow-hidden rounded-lg border">
          {pagination}
          <div
            className={cn(
              grid,
              "bg-muted/60 text-xs font-medium text-muted-foreground max-sm:hidden",
            )}
          >
            <span className="px-4 py-2.5">Change</span>
            <span className="px-4 py-2.5">Before</span>
            <span className="px-4 py-2.5">After</span>
          </div>
          {children(filter, page)}
          {pagination}
        </div>
      )}
    </div>
  );
}

function Entry({
  change,
  label,
  before,
  after,
}: {
  change: Change;
  label: ReactNode;
  before?: ReactNode;
  after?: ReactNode;
}) {
  const Icon = icons[change];
  return (
    <div className={cn(grid, "wrap-anywhere")}>
      <div className="flex flex-wrap items-center gap-2 px-3 py-2.5 sm:flex-col sm:items-start sm:px-4 sm:py-3">
        <Badge variant={colors[change]}>
          <Icon />
          {change}
        </Badge>
        {label}
      </div>
      {[before, after].map((value, i) => (
        <div
          key={i}
          className={cn(
            "min-w-0 px-4 py-3 sm:border-l",
            value
              ? i
                ? "bg-success/[0.06]"
                : "bg-destructive/[0.05]"
              : "text-muted-foreground max-sm:hidden",
          )}
        >
          {value && (
            <div
              className={cn(
                "mb-1 text-xs font-medium sm:hidden",
                i
                  ? "text-success-foreground"
                  : "text-destructive-muted-foreground",
              )}
            >
              {i ? "+ After" : "− Before"}
            </div>
          )}
          {value ?? "—"}
        </div>
      ))}
    </div>
  );
}

function definition(field: Pair["before"]) {
  if (!field) return;
  return (
    <div className="space-y-1">
      <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
        <code className="font-semibold whitespace-pre-wrap">{field.name}</code>
        <span className="rounded bg-background/80 px-1.5 py-0.5 font-mono text-xs whitespace-pre-wrap">
          {field.definition}
        </span>
        <span className="text-xs text-muted-foreground">
          {field.required ? "Required" : "Optional"}
          {field.identifier && " · Identifier"}
          {field.position && " · Shared field " + field.position}
        </span>
      </div>
      {field.doc && (
        <div className="text-xs leading-5 whitespace-pre-wrap text-muted-foreground">
          {field.doc}
        </div>
      )}
      {field.defaults && (
        <div className="text-xs">Defaults · {field.defaults}</div>
      )}
    </div>
  );
}

export function SchemaDiff({
  fields,
  counts,
}: {
  fields: Pair[];
  counts: Counts;
}) {
  return (
    <Results counts={counts}>
      {(filter, page) =>
        fields
          .filter((f) => f.change && (!filter || filter === f.change))
          .slice(page * pageSize, (page + 1) * pageSize)
          .map((field) => (
            <Entry
              key={field.id}
              change={field.change!}
              label={
                <span className="text-xs text-muted-foreground">
                  Field #{field.id}
                </span>
              }
              before={definition(field.before)}
              after={definition(field.after)}
            />
          ))
      }
    </Results>
  );
}

function cell(value: unknown) {
  return value == null ? (
    <span className="italic text-muted-foreground">NULL</span>
  ) : typeof value === "string" &&
    (!value ||
      value.trim() !== value ||
      value === "NULL" ||
      value.includes('"')) ? (
    JSON.stringify(value)
  ) : (
    displayCell(value)
  );
}

function RowPage({
  result,
  filter,
  index,
}: {
  result: RowResult;
  filter?: Change;
  index: number;
}) {
  const [rows, setRows] = useState<Awaited<ReturnType<RowResult["page"]>>>();
  const [error, setError] = useState<string>();
  const [retry, setRetry] = useState(0);
  useEffect(() => {
    const abort = new AbortController();
    // Let a same-turn cleanup supersede this page before starting a read.
    queueMicrotask(() => {
      if (abort.signal.aborted) return;
      void result.page(filter, index, abort.signal).then(
        (value) => {
          if (abort.signal.aborted) return;
          if (!value.length)
            setError(
              "Could not read this page of changes. Try the comparison again.",
            );
          else setRows(value);
        },
        (reason) => {
          if (!abort.signal.aborted)
            setError(reason instanceof Error ? reason.message : String(reason));
        },
      );
    });
    return () => {
      abort.abort();
    };
  }, [result, filter, index, retry]);
  if (error)
    return (
      <p role="alert" className="p-4 text-destructive wrap-anywhere">
        {error}{" "}
        <Button
          variant="outline"
          size="sm"
          onClick={() => {
            setError(undefined);
            setRetry(retry + 1);
          }}
        >
          Retry page
        </Button>
      </p>
    );
  if (!rows)
    return (
      <p role="status" className="p-4">
        Loading changes…
      </p>
    );
  return rows.map(({ change, key, columns }, idx) => {
    function values(side: "before" | "after") {
      if (change === (side === "before" ? "Added" : "Removed")) return;
      const values = columns.map((c) => (
        <div key={c.field.id} className="flex flex-wrap items-baseline gap-x-2">
          <span className="font-mono text-xs text-muted-foreground">
            {c.field[side]?.name}
          </span>
          <code className="font-medium whitespace-pre-wrap">
            {cell(c[side])}
          </code>
        </div>
      ));
      const compact = change !== "Modified" && values.length > 4;
      return (
        <div className="space-y-1.5">
          {compact ? (
            <>
              {values.slice(0, 3)}
              <Disclosure
                className="space-y-1.5"
                summaryClassName="py-0.5 text-xs font-medium text-info-foreground hover:underline"
                summary={<>{values.length - 3} more fields</>}
              >
                {values.slice(3)}
              </Disclosure>
            </>
          ) : (
            values
          )}
        </div>
      );
    }
    return (
      <Entry
        key={idx}
        change={change}
        label={
          <div className="text-xs">
            {key.map((k) => (
              <div key={k.name}>
                <span className="text-muted-foreground">{k.name} </span>
                <code className="font-semibold whitespace-pre-wrap">
                  {cell(k.value)}
                </code>
              </div>
            ))}
          </div>
        }
        before={values("before")}
        after={values("after")}
      />
    );
  });
}

export function RowDiff({
  recovery,
  canCompute,
  source,
  from,
  to,
  fields,
}: {
  recovery?: string;
  canCompute: boolean;
  source: TableSource;
  from: Version;
  to: Version;
  fields: Pair[];
}) {
  const { repo, namespace, table } = source;
  const [background, setBackground] = useState(!!recovery);
  const [showRuns, setShowRuns] = useState(!!recovery);
  const saved = useRequest<IcebergRun[]>(
    showRuns && canCompute ? endpoint(repo, "tables/queries") : null,
    repo.id,
  );
  const choices = fields.filter(shared).filter(compatible);
  const [ids, setIds] = useState(() => {
    const identifiers = choices.filter(
      (c) => c.before.identifier && c.after.identifier,
    );
    const first =
      choices.find((c) => c.before.required && c.after.required) ?? choices[0];
    return identifiers.length
      ? identifiers.map((c) => c.id)
      : first
        ? [first.id]
        : [];
  });
  // The server emits key values in request order, which can differ from
  // schema order when reopening a comparison from another client.
  const fieldsById = new Map(choices.map((field) => [field.id, field]));
  const resolveKeys = (order: number[]) =>
    order
      .map((id) => fieldsById.get(id))
      .filter((field) => field !== undefined);
  const keys = resolveKeys(ids);
  const [busy, setBusy] = useState(false);
  const [downloading, setDownloading] = useState(false);
  const [error, setError] = useState<string>();
  const [result, setResult] = useState<RowResult>();
  const [server, setServer] = useState(canCompute);
  const [progress, setProgress] = useState<ComparisonProgress>();
  const [cancelled, setCancelled] = useState<string>();
  const session = useRef<QuerySession | undefined>(undefined);
  const controller = useRef<AbortController | null>(null);
  const capture = useRequestLifetime({ reset: resetRun });
  useEffect(() => {
    // Full page navigation can bypass React cleanup. Preserve live views
    // in the back-forward cache, otherwise free the replica's comparison slot.
    const leave = (event: PageTransitionEvent) => {
      if (!event.persisted) controller.current?.abort();
    };
    window.addEventListener("pagehide", leave);
    return () => {
      window.removeEventListener("pagehide", leave);
      controller.current?.abort();
    };
  }, []);
  function cancel(requested = false) {
    controller.current?.abort(requested ? "cancel" : undefined);
    controller.current = null;
    session.current = undefined;
    setBusy(false);
    setProgress(undefined);
  }
  function resetRun() {
    cancel();
    setDownloading(false);
    setResult(undefined);
    setError(undefined);
    setCancelled(undefined);
  }
  async function run(job?: ReturnType<typeof savedComparison>) {
    if (busy) return;
    const match = job ? resolveKeys(job.keys) : keys;
    if (!match.length || (job && match.length !== job.keys.length)) {
      setError("The original key is unavailable.");
      return;
    }
    if (job) {
      setIds(job.keys);
      setBackground(true);
      setShowRuns(false);
      if (
        job.state === "cancelled" ||
        job.state === "failed" ||
        job.state === "result_expired" ||
        job.state === "result_too_large"
      )
        return;
    }
    const abort = controller.current ?? new AbortController();
    controller.current = abort;
    const signal = abort.signal;
    const lifetime = capture(() => !signal.aborted);
    setBusy(true);
    setCancelled(undefined);
    setError(undefined);
    setResult(undefined);
    async function load(version: Version, side: string) {
      const url = endpoint(repo, "tables/rows", {
        rev: version.commit,
        namespace,
        table,
        snapshot: version.snapshot,
      });
      const response = await lifetime.fetch(url, {
        signal,
        headers: { "X-Crab-Repository-Id": repo.id },
      });
      if (!response.ok) {
        const payload = await lifetime.read(() =>
          response.json().catch(() => null),
        );
        throw new Error(
          side +
            " · " +
            (payload?.error?.message ??
              "Could not load snapshot (" + response.status + ")."),
        );
      }
      return new Uint8Array(await lifetime.read(() => response.arrayBuffer()));
    }
    try {
      if (server) {
        setProgress({ stage: "queued", groups: 0, bytes: 0 });
        const view = capture();
        const compared = await serverComparison(
          source,
          from,
          to,
          fields,
          match,
          lifetime,
          signal,
          setProgress,
          (confirmed) => {
            if (view.current() && !controller.current)
              setCancelled((old) =>
                old === "Cancelling comparison…"
                  ? confirmed
                    ? "Comparison cancelled."
                    : "Stopped waiting. The server did not confirm cancellation."
                  : old,
              );
          },
          !!job || background,
          job?.state === "interrupted" ? undefined : job,
        );
        if (lifetime.current()) setResult(compared);
        return;
      }
      if (!session.current) {
        const comparisonBase = await load(from, "From");
        const bytes = await load(to, "To");
        const { createDuckDbQuerySession } =
          await import("./files/previews/data/duckdb");
        lifetime.check();
        session.current = await createDuckDbQuerySession(
          {
            format: "iceberg",
            comparisonBase,
            bytes,
            size: bytes.byteLength,
            name: table,
            url: "",
          },
          () => {},
          signal,
        );
      }
      const compared = await compareRows(session.current, fields, keys);
      if (lifetime.current()) setResult(compared);
    } catch (reason) {
      if (lifetime.current())
        setError(
          reason instanceof Error ? reason.message : "Could not compare rows.",
        );
    } finally {
      if (lifetime.current()) {
        setBusy(false);
        setProgress(undefined);
      }
    }
  }
  const unsupported =
    fields.some(
      (f) =>
        (f.before && !supportsIcebergType(f.before.type)) ||
        (f.after && !supportsIcebergType(f.after.type)),
    ) && !server;
  if (!choices.length)
    return (
      <p role="alert">
        Row comparison needs a shared key column with compatible types.
      </p>
    );
  return (
    <div className="space-y-3">
      <div className="flex flex-wrap items-center gap-2">
        {canCompute && (
          <div className="flex items-center rounded-lg border bg-muted/40 p-0.5">
            {[true, false].map((value) => (
              <Button
                key={String(value)}
                disabled={busy}
                size="sm"
                variant={value === server ? "outline" : "ghost"}
                aria-pressed={value === server}
                onClick={() => {
                  if (value !== server) {
                    resetRun();
                    setServer(value);
                  }
                }}
              >
                {value ? (
                  <>
                    <ServerIcon />
                    Server
                  </>
                ) : (
                  <>
                    <LaptopIcon />
                    Browser
                  </>
                )}
              </Button>
            ))}
          </div>
        )}
        <div className="flex min-w-0 items-center gap-2">
          <span className="shrink-0 text-xs font-medium text-muted-foreground">
            Match by
          </span>
          <Popover>
            <PopoverTrigger asChild>
              <Button
                disabled={busy}
                variant="outline"
                size="sm"
                className="min-w-0 max-w-full"
              >
                <KeyRoundIcon />
                <span className="truncate">
                  {keys.map((k) => k.after.name).join(" + ") || "Choose key"}
                </span>
                <ChevronDownIcon />
              </Button>
            </PopoverTrigger>
            <PopoverContent align="start" className="max-w-[90vw] gap-2">
              <p className="text-sm font-semibold">Row key</p>
              <p className="mb-2 text-xs text-muted-foreground">
                Select columns that uniquely identify each row in both versions.
              </p>
              <div className="max-h-[40dvh] overflow-y-auto">
                {choices.map((field) => (
                  <Label
                    key={field.id}
                    className="flex items-center gap-3 rounded-md px-2 py-2 text-sm wrap-anywhere hover:bg-muted"
                  >
                    <Checkbox
                      checked={ids.includes(field.id)}
                      onCheckedChange={(checked) => {
                        setIds(
                          checked
                            ? [...ids, field.id]
                            : ids.filter((id) => id !== field.id),
                        );
                        if (server) resetRun();
                        else {
                          setError(undefined);
                          setResult(undefined);
                          setCancelled(undefined);
                        }
                      }}
                    />
                    <span>
                      {field.before.name !== field.after.name &&
                        field.before.name + " → "}
                      {field.after.name}
                    </span>
                  </Label>
                ))}
              </div>
            </PopoverContent>
          </Popover>
        </div>
        {busy ? (
          <Button
            variant="outline"
            size="sm"
            className="ml-auto"
            onClick={() => {
              cancel(true);
              setCancelled(
                server ? "Cancelling comparison…" : "Comparison cancelled.",
              );
            }}
          >
            <SquareIcon />
            Cancel
          </Button>
        ) : (
          !result && (
            <Button
              size="sm"
              className="ml-auto"
              disabled={!keys.length || unsupported}
              onClick={() => void run()}
            >
              <GitCompareArrowsIcon />
              Compare rows
            </Button>
          )
        )}
        {result && "bytes" in result ? (
          <Button
            variant="outline"
            size="sm"
            className="ml-auto"
            onClick={resetRun}
          >
            <RotateCcwIcon />
            New comparison
          </Button>
        ) : (
          result && (
            <span className="ml-auto text-xs text-muted-foreground">
              Shared columns only for matched rows
            </span>
          )
        )}
      </div>
      {server && !busy && !result && (
        <div className="flex flex-wrap items-center gap-3">
          <Label className="flex items-center gap-2 text-sm font-medium">
            <Checkbox
              checked={background}
              onCheckedChange={(v) => setBackground(v === true)}
            />
            Run in background
          </Label>
          <Button
            className="ml-auto"
            variant="outline"
            size="sm"
            aria-expanded={showRuns}
            onClick={() => setShowRuns(!showRuns)}
          >
            <HistoryIcon />
            Saved comparisons
          </Button>
        </div>
      )}
      {server && showRuns && !busy && !result && (
        <div className="rounded-lg border px-4 py-2">
          <div className="flex items-center justify-between">
            <strong>Private comparisons</strong>
            <Button size="sm" variant="ghost" onClick={saved.retry}>
              Refresh
            </Button>
          </div>
          {saved.loading ? (
            "Loading comparisons…"
          ) : saved.error ? (
            <p role="alert">Could not load history.</p>
          ) : !saved.data?.some((r) => r.comparison) ? (
            <p className="py-2 text-muted-foreground">
              Background comparisons will appear here.
            </p>
          ) : (
            saved.data.map((r) => {
              const j = savedComparison(r);
              if (!j) return null;
              const here =
                j.namespace === namespace &&
                j.table === table &&
                from.commit === j.from.commit &&
                to.commit === j.to.commit &&
                from.snapshot === j.from.snapshot &&
                to.snapshot === j.to.snapshot;
              const { label, tone } = savedStates[r.state];
              const matched = here ? resolveKeys(j.keys) : [];
              const available = matched.length === j.keys.length;
              return (
                <div
                  key={j.run}
                  className={cn(
                    "flex flex-wrap items-center gap-2 border-t py-3 text-xs",
                    j.run === recovery && "font-semibold",
                  )}
                >
                  <div className="min-w-0 flex-1 basis-full space-y-1 sm:basis-48">
                    <div className="flex flex-wrap items-center gap-2">
                      <span className="wrap-anywhere font-medium">
                        {j.namespace}.{j.table}
                      </span>
                      <Badge className="capitalize" variant={tone}>
                        {r.state.replaceAll("_", " ")}
                      </Badge>
                    </div>
                    <div className="flex flex-wrap gap-x-3 gap-y-1 text-muted-foreground">
                      <span className="font-mono wrap-anywhere">
                        {j.from.commit.slice(0, 7)}
                        {j.from.snapshot && " @ " + j.from.snapshot} →{" "}
                        {j.to.commit.slice(0, 7)}
                        {j.to.snapshot && " @ " + j.to.snapshot}
                      </span>
                      <span>
                        {new Date(r.started_ms).toLocaleString(undefined, {
                          dateStyle: "medium",
                          timeStyle: "short",
                        })}
                      </span>
                    </div>
                    {here && (
                      <div className="wrap-anywhere text-muted-foreground">
                        {available
                          ? "Key · " +
                            matched.map((field) => field.after.name).join(" + ")
                          : "The original key is unavailable."}
                      </div>
                    )}
                    {here && available && r.state === "interrupted" && (
                      <p className="text-muted-foreground">
                        Retry starts a new scan with the same versions and key.
                      </p>
                    )}
                  </div>
                  {here ? (
                    <Button
                      size="sm"
                      variant="outline"
                      disabled={!available}
                      onClick={() => void run(j)}
                    >
                      {label}
                    </Button>
                  ) : (
                    <Link
                      className="text-info underline"
                      href={comparisonHref(repo, j)}
                    >
                      Open versions
                    </Link>
                  )}
                </div>
              );
            })
          )}
        </div>
      )}
      {busy && server && background && (
        <p role="status" className="text-xs text-muted-foreground">
          You can leave this page. Return to Saved comparisons to check
          progress.
        </p>
      )}
      {busy &&
        (progress ? (
          <Comparing progress={progress} />
        ) : (
          <p role="status">Comparing rows locally…</p>
        ))}
      {cancelled && (
        <p role="status" className="rounded-md border bg-muted/40 p-3 text-sm">
          {cancelled} Your selected versions and key are unchanged.
        </p>
      )}
      {result && "bytes" in result && (
        <div className="flex flex-wrap items-center gap-x-2 gap-y-1 text-xs text-muted-foreground">
          <CheckCircle2Icon className="size-4 text-success-foreground" />
          <span>
            {result.elapsed === undefined
              ? "Reopened saved comparison"
              : `Compared on server in ${(result.elapsed / 1000).toFixed(1)}s`}
          </span>
          <span>· {formatBytes(result.bytes)} processed</span>
          <span>
            {result.retained
              ? "Saved in private history"
              : "Results available for 5 minutes"}
          </span>
          <Button
            variant="outline"
            size="sm"
            className="sm:ml-auto"
            disabled={downloading}
            onClick={async () => {
              const active = controller.current;
              setDownloading(true);
              setError(undefined);
              try {
                await result.download();
              } catch (reason) {
                if (active === controller.current)
                  setError(
                    reason instanceof Error
                      ? reason.message
                      : "Download failed.",
                  );
              } finally {
                if (active === controller.current) setDownloading(false);
              }
            }}
          >
            {downloading ? (
              <Spinner
                aria-hidden="true"
                className="motion-reduce:animate-none"
              />
            ) : (
              <DownloadIcon />
            )}
            {downloading ? "Downloading…" : "Download changes"}
          </Button>
        </div>
      )}
      {error && (
        <p
          role="alert"
          className="rounded-md border border-destructive-border bg-destructive-muted p-3 text-destructive-muted-foreground wrap-anywhere"
        >
          {error}
        </p>
      )}
      {!result &&
        !busy &&
        (server ? (
          <div className="space-y-1 rounded-lg border bg-muted/30 p-4 text-sm">
            <strong>Compare full snapshots on the server</strong>
            <p className="m-0 text-muted-foreground">
              Use a unique key with no nulls. Only changed rows are sent to this
              browser, 25 at a time.
            </p>
            <p className="m-0 text-xs leading-5 text-muted-foreground">
              {background
                ? "Up to 4 GiB per version · 12 minutes · Saved in your private history"
                : "Up to 1 GiB of reads per version · 45 seconds"}{" "}
              · 250,000 changes or 16 MiB of results
            </p>
          </div>
        ) : unsupported ? (
          <p role="alert">
            Local row comparisons support boolean, int, long, float, double and
            string columns. Use server compute or the catalog connection for
            other types.
          </p>
        ) : (
          <div className="space-y-1 rounded-lg border bg-muted/30 p-4 text-sm">
            <strong>Compare complete snapshots in this browser</strong>
            <p className="m-0 text-muted-foreground">
              {session.current
                ? "Both snapshots are loaded. Change the key to compare again."
                : "Downloads both snapshots, including deleted rows still in the files. Deleted rows are excluded from the comparison."}
            </p>
            <p className="m-0 text-xs leading-5 text-muted-foreground">
              Per version · Up to 100,000 rows, 64 files, 16 MiB stored and 32
              MiB expanded. No sampling.
            </p>
          </div>
        ))}
      {result && (
        <Results counts={result.counts}>
          {(filter, index) => (
            <RowPage
              key={String(filter) + index}
              result={result}
              filter={filter}
              index={index}
            />
          )}
        </Results>
      )}
    </div>
  );
}
