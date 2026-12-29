import { useEffect, useRef, useState } from "react";
import {
  StarIcon,
  Trash2Icon,
  GitCompareArrowsIcon,
  CheckIcon,
  GitCommitHorizontalIcon,
  HistoryIcon,
  FilePenLineIcon,
  RotateCwIcon,
  ExternalLinkIcon,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import { Disclosure } from "@/components/ui/collapsible";
import { Input } from "@/components/ui/input";
import { Result } from "@/components/request/result";
import { Link } from "@/components/navigation/link";
import { endpoint, useRequest, type Repository } from "@/lib/api";
import type { IcebergRun, IcebergQueryInput } from "@/lib/contracts";
import { formatBytes } from "@/lib/format";
import { repoHref } from "@/lib/repository-route";
import { useRequestLifetime } from "@/lib/request-lifetime";
import { QueryResults } from "./files/previews/data/results";
import { CopyButton } from "@/features/packages/copy-button";
import { savedComparison, comparisonHref } from "./table-diff-server";
import { ColumnLineage } from "./table-lineage";
import { resultData, type Input as Source } from "./table-query";

function sources(run: IcebergRun): IcebergQueryInput[] {
  if (!run.inputs) return [];
  try {
    const inputs: unknown = JSON.parse(run.inputs);
    if (
      Array.isArray(inputs) &&
      inputs.every((i) => i?.uuid && Number.isSafeInteger(i.scan?.read_bytes))
    )
      return inputs;
  } catch {
    // Keep the receipt visible if its stored scan profile cannot be decoded.
  }
  return [];
}

export function QueryHistory({
  csrf,
  repo,
  commit,
  submitted,
  revision,
  inputs: current,
  onOpen,
  full,
  recovery,
}: {
  csrf: string;
  revision: number;
  recovery?: string;
  inputs: Source[];
  onOpen: (sql: string) => void;
  full: boolean;
  repo: Repository;
  commit: string;
  submitted?: string;
}) {
  const [open, setOpen] = useState(!!recovery);
  const [search, setSearch] = useState(recovery ?? "");
  const [favorites, setFavorites] = useState(false);
  const [confirm, setConfirm] = useState<string>();
  const [updating, setUpdating] = useState(false);
  const [failure, setFailure] = useState("");
  const [pinned, setPinned] = useState(false);
  const [pages, setPages] = useState<string[]>([]);
  const [selected, setSelected] = useState<string>();
  const [view, setView] = useState<"table" | "chart">("table");
  const [data, setData] = useState<Awaited<ReturnType<typeof resultData>>>();
  const [error, setError] = useState<string>();
  const pending = useRef<AbortController | null>(null);
  function clearResult() {
    pending.current?.abort();
    pending.current = null;
    setSelected(undefined);
    setData(undefined);
    setView("table");
    setError(undefined);
  }
  const [cancelling, setCancelling] = useState<string>();
  const [cancelError, setCancelError] = useState<string>();
  const capture = useRequestLifetime({
    scope: repo.id,
    reset() {
      clearResult();
      setCancelling(undefined);
      setCancelError(undefined);
    },
  });
  useEffect(() => () => pending.current?.abort(), []);
  async function showResult(run: IcebergRun, cursors: string[]) {
    clearResult();
    setSelected(run.id);
    setPages(cursors);
    const abort = new AbortController();
    pending.current = abort;
    const lifetime = capture(() => !abort.signal.aborted);
    try {
      const value = await resultData(
        repo,
        run,
        lifetime,
        abort.signal,
        cursors.at(-1),
      );
      if (lifetime.current()) setData(value);
    } catch (reason) {
      if (lifetime.current())
        setError(
          reason instanceof Error
            ? reason.message
            : "Unable to retrieve result.",
        );
    }
  }
  useEffect(() => {
    if (submitted) {
      setOpen(true);
      setSearch("");
      setPinned(false);
      setFavorites(false);
      setCancelError(undefined);
      clearResult();
    }
  }, [submitted]);
  const history = useRequest<IcebergRun[]>(
    open ? endpoint(repo, "tables/queries", { statements: "true" }) : null,
    repo.id,
    undefined,
    { revision },
  );
  async function edit(run: IcebergRun, remove = false) {
    if (updating) return;
    const lifetime = capture();
    setUpdating(true);
    setFailure("");
    try {
      const response = await lifetime.fetch(
        endpoint(repo, "tables/queries", {
          result: run.id,
          favorite: remove ? undefined : String(!run.favorite),
        }),
        {
          method: remove ? "DELETE" : "PUT",
          headers: { "X-Crab-Repository-Id": repo.id, "X-CSRF-Token": csrf },
        },
      );
      if (!response.ok)
        throw new Error(
          (await response.json().catch(() => null))?.error?.message ??
            "Unable to update history. Refresh and try again.",
        );
      lifetime.check();
      if (remove && selected === run.id) clearResult();
      setConfirm(undefined);
      history.retry();
    } catch (e) {
      if (lifetime.current())
        setFailure(
          e instanceof Error ? e.message : "Could not update history.",
        );
    } finally {
      if (lifetime.current()) setUpdating(false);
    }
  }
  async function cancelRun(id: string) {
    const lifetime = capture();
    setCancelling(id);
    setCancelError(undefined);
    try {
      const response = await lifetime.fetch(
        endpoint(repo, "tables/queries/" + encodeURIComponent(id)),
        {
          method: "DELETE",
          headers: {
            "X-Crab-Repository-Id": repo.id,
            "X-CSRF-Token": csrf,
          },
          signal: AbortSignal.timeout(15000),
        },
      );
      if (!response.ok) throw new Error();
      // Completion can win the race. Show the committed state from history.
      history.retry();
    } catch {
      if (lifetime.current())
        setCancelError(
          "Could not confirm cancellation. Refresh history to check the run.",
        );
    } finally {
      if (lifetime.current()) setCancelling(undefined);
    }
  }
  return (
    <Disclosure
      className="min-w-0 border-b px-4 py-3 text-xs max-sm:px-2"
      expanded={open}
      onOpenChange={(next) => {
        setOpen(next);
        if (!next) clearResult();
      }}
      summaryClassName="font-medium"
      summary={
        <>
          <HistoryIcon className="size-4 text-info" /> Query history
          <span className="max-sm:hidden"> · This repository</span>
        </>
      }
    >
      {open && (
        <>
          <p className="my-2 text-muted-foreground">
            Private to you · 24 recent runs. SQL result links survive rollover
            for up to 24 hours. History expires after 7 days. Keep up to 6
            favorite entries longer. Background results expire after 24 hours,
            including favorites. Reopen creates a new tab without running SQL.
          </p>
          <div className="mb-3 flex flex-wrap items-center gap-2">
            <Input
              type="search"
              className="mr-auto max-w-md flex-[1_1_16rem]"
              aria-label="Search query history"
              placeholder="Search SQL, table or snapshot"
              value={search}
              onChange={(e) => setSearch(e.target.value)}
            />
            <Button
              size="sm"
              variant={favorites ? "default" : "outline"}
              aria-pressed={favorites}
              onClick={() => setFavorites(!favorites)}
            >
              <StarIcon />
              Favorites
            </Button>
            <Button
              size="sm"
              variant={pinned ? "default" : "outline"}
              aria-pressed={pinned}
              onClick={() => setPinned(!pinned)}
            >
              {pinned ? (
                <CheckIcon data-icon="inline-start" />
              ) : (
                <GitCommitHorizontalIcon data-icon="inline-start" />
              )}
              This commit
            </Button>
            <Button
              size="sm"
              variant="outline"
              disabled={history.loading}
              onClick={() => {
                clearResult();
                setCancelError(undefined);
                history.retry();
              }}
            >
              <RotateCwIcon data-icon="inline-start" /> Refresh history
            </Button>
          </div>
          {failure && (
            <p role="alert" className="mb-2 text-destructive">
              {failure}
            </p>
          )}
          {cancelError && <p role="alert">{cancelError}</p>}
          <Result state={history}>
            {(history) => {
              if (!history.length)
                return <p>No runs retained for this account.</p>;
              const term = search.trim().toLowerCase();
              const entries = history
                .filter(
                  (run) =>
                    (!pinned || run.commit === commit) &&
                    (!favorites || run.favorite),
                )
                .map((run) => ({
                  run,
                  inputs: sources(run),
                  job: savedComparison(run),
                }))
                .filter(
                  ({ run, inputs, job }) =>
                    !term ||
                    [
                      run.id,
                      run.commit,
                      run.statement?.sql,
                      job?.table,
                      job?.namespace,
                      job?.from.commit,
                      ...(run.statement?.inputs.flatMap((source) => [
                        [...source.namespace, source.table].join("."),
                        source.snapshot,
                      ]) ?? []),
                      run.state.replaceAll("_", " "),
                      ...inputs.map((input) => input.snapshot),
                    ].some((value) => value?.toLowerCase().includes(term)),
                );
              if (!entries.length)
                return (
                  <p role="status">
                    No matching runs. Clear the search or change the commit
                    filter.
                  </p>
                );
              const runs = entries.map(({ run }) => run);
              const scans = entries.flatMap((item) => item.inputs);
              const bytes = scans.reduce(
                (sum, input) => sum + input.scan.read_bytes,
                0,
              );
              const failures = runs.filter(
                (r) =>
                  r.state === "failed" ||
                  r.state === "interrupted" ||
                  r.state === "result_too_large",
              ).length;
              return (
                <>
                  <div className="grid grid-cols-2 gap-x-4 gap-y-2 rounded-md bg-muted p-3 font-medium tabular-nums sm:flex sm:flex-wrap">
                    <span>
                      {runs.length} {runs.length === 1 ? "run" : "runs"}
                    </span>
                    <span>{failures} unsuccessful</span>
                    <span>{formatBytes(bytes)} scanned</span>
                    <span>
                      {formatBytes(
                        runs.reduce(
                          (sum, r) =>
                            sum +
                            (r.background && r.state === "completed"
                              ? r.result_bytes
                              : 0),
                          0,
                        ),
                      )}{" "}
                      retained
                    </span>
                  </div>
                  {full && (
                    <p role="status" className="mt-2">
                      Close a query tab to reopen a statement.
                    </p>
                  )}
                  <ol className="mt-2 max-h-[60dvh] divide-y overflow-auto">
                    {entries.map(({ run, inputs, job }) => (
                      <li key={run.id} className="space-y-2 py-3">
                        <div className="flex flex-wrap items-center gap-3">
                          <time>
                            {new Date(run.started_ms).toLocaleString()}
                          </time>
                          <code title={run.id}>{run.id.slice(-8)}</code>
                          {run.commit && (
                            <Link
                              className="font-mono underline"
                              title={run.commit}
                              href={repoHref(repo, {
                                view: "commit",
                                rev: run.commit,
                              })}
                            >
                              {run.commit.slice(0, 10)}
                            </Link>
                          )}
                          <strong
                            className="rounded bg-muted px-2 py-0.5 capitalize data-[state=completed]:text-success-foreground data-[state=failed]:text-destructive"
                            data-state={run.state}
                          >
                            {run.state.replaceAll("_", " ")}
                          </strong>
                          {run.background && <span>Background</span>}
                          {run.finished_ms !== null && (
                            <span>{run.finished_ms - run.started_ms} ms</span>
                          )}
                          {run.background &&
                            ["queued", "running"].includes(run.state) && (
                              <Button
                                variant="outline"
                                size="xs"
                                className="ml-auto"
                                disabled={!!cancelling}
                                onClick={() => void cancelRun(run.id)}
                              >
                                {cancelling === run.id
                                  ? "Cancelling…"
                                  : "Cancel run"}
                              </Button>
                            )}
                          {!["queued", "running"].includes(run.state) && (
                            <div className="ml-auto flex items-center gap-1">
                              <Button
                                variant="ghost"
                                size="icon-sm"
                                disabled={updating}
                                aria-label={
                                  run.favorite
                                    ? "Remove favorite"
                                    : "Add favorite"
                                }
                                title={
                                  run.favorite
                                    ? "Remove favorite"
                                    : "Add favorite"
                                }
                                aria-pressed={!!run.favorite}
                                onClick={() => void edit(run)}
                              >
                                <StarIcon
                                  className={
                                    run.favorite
                                      ? "fill-current text-amber-500"
                                      : ""
                                  }
                                />
                              </Button>
                              <Button
                                variant="ghost"
                                size="icon-sm"
                                aria-label="Delete run"
                                title="Delete run"
                                disabled={updating}
                                onClick={() => setConfirm(run.id)}
                              >
                                <Trash2Icon />
                              </Button>
                            </div>
                          )}
                          {!job &&
                            run.background &&
                            run.state === "completed" && (
                              <Button
                                variant="outline"
                                size="xs"
                                className="ml-auto"
                                onClick={() =>
                                  selected === run.id
                                    ? clearResult()
                                    : void showResult(run, ["first"])
                                }
                              >
                                {selected === run.id
                                  ? "Close result"
                                  : "View result"}
                              </Button>
                            )}
                        </div>
                        {confirm === run.id && (
                          <div className="flex flex-wrap items-center gap-2 rounded-md border bg-muted/40 p-3">
                            <span className="mr-auto">
                              Delete this run, saved statement and retained
                              result?
                            </span>
                            <Button
                              size="sm"
                              variant="outline"
                              disabled={updating}
                              onClick={() => setConfirm(undefined)}
                            >
                              Cancel
                            </Button>
                            <Button
                              size="sm"
                              variant="destructive"
                              disabled={updating}
                              onClick={() => void edit(run, true)}
                            >
                              Delete permanently
                            </Button>
                          </div>
                        )}
                        {job ? (
                          <Link
                            className="flex flex-wrap items-center gap-2 rounded-md border bg-muted/40 p-3 font-medium hover:underline"
                            href={comparisonHref(repo, job)}
                          >
                            <GitCompareArrowsIcon className="size-4" />
                            {run.state === "result_expired"
                              ? "Open versions for"
                              : "Compare"}{" "}
                            {job.namespace}.{job.table}{" "}
                            <code>
                              {job.from.commit.slice(0, 7)} →{" "}
                              {job.to.commit.slice(0, 7)}
                            </code>
                          </Link>
                        ) : run.statement ? (
                          <Statement
                            run={run}
                            statement={run.statement}
                            repo={repo}
                            current={current}
                            commit={commit}
                            full={full}
                            onOpen={(sql) => {
                              setOpen(false);
                              clearResult();
                              onOpen(sql);
                            }}
                          />
                        ) : (
                          <p className="text-muted-foreground">
                            Statement not retained
                          </p>
                        )}
                        {run.state === "result_too_large" && (
                          <p>
                            Reduce the number or size of returned rows and try
                            again.
                          </p>
                        )}
                        {inputs.map(
                          ({ uuid, alias, schema, snapshot, scan }) => (
                            <div
                              className="font-mono wrap-anywhere text-muted-foreground"
                              key={alias}
                            >
                              <span title={uuid}>{alias}</span> · schema{" "}
                              {schema} · snapshot {snapshot ?? "none"} ·{" "}
                              {formatBytes(scan.read_bytes)} read
                            </div>
                          ),
                        )}
                        {selected === run.id &&
                          run.state === "completed" &&
                          (error ? (
                            <p role="alert">{error}</p>
                          ) : (
                            <>
                              {data && (data.next || pages.length > 1) && (
                                <div className="flex flex-wrap items-center gap-2">
                                  <Button
                                    variant="outline"
                                    size="xs"
                                    disabled={pages.length < 2}
                                    onClick={() =>
                                      void showResult(run, pages.slice(0, -1))
                                    }
                                  >
                                    Previous page
                                  </Button>
                                  <span>Page {pages.length}</span>
                                  <Button
                                    variant="outline"
                                    size="xs"
                                    disabled={!data.next}
                                    onClick={() =>
                                      data.next &&
                                      void showResult(run, [
                                        ...pages,
                                        data.next,
                                      ])
                                    }
                                  >
                                    Next page
                                  </Button>
                                  {run.result_bytes > 4 * 1024 * 1024 ? (
                                    <a
                                      className="text-info underline"
                                      href={endpoint(repo, "tables/queries", {
                                        result: run.id,
                                      })}
                                      download={`query-${run.id}.arrow`}
                                    >
                                      Download Arrow (
                                      {formatBytes(run.result_bytes)})
                                    </a>
                                  ) : (
                                    <Button
                                      variant="outline"
                                      size="xs"
                                      onClick={() => void showResult(run, [])}
                                    >
                                      Load all rows (
                                      {formatBytes(run.result_bytes)})
                                    </Button>
                                  )}
                                  <span className="text-muted-foreground">
                                    Charts, filters and table actions use this
                                    page.
                                  </span>
                                </div>
                              )}
                              {data?.lineage && (
                                <ColumnLineage
                                  repo={repo}
                                  commit={run.commit}
                                  columns={data.data.columns}
                                  lineage={data.lineage}
                                  sources={run.statement?.inputs}
                                  bound={inputs}
                                />
                              )}
                              <QueryResults
                                tableTools
                                data={data?.data}
                                shortName={run.id}
                                view={view}
                                setView={setView}
                                stats={
                                  <span role="status">
                                    {data
                                      ? `${data.data.rows.length} ${data.data.rows.length === 1 ? "row" : "rows"}`
                                      : "Loading result…"}
                                  </span>
                                }
                              />
                            </>
                          ))}
                      </li>
                    ))}
                  </ol>
                </>
              );
            }}
          </Result>
        </>
      )}
    </Disclosure>
  );
}

function Statement({
  repo,
  run,
  statement,
  commit,
  current,
  full,
  onOpen,
}: {
  repo: Repository;
  run: IcebergRun;
  statement: NonNullable<IcebergRun["statement"]>;
  commit: string;
  current: Source[];
  full: boolean;
  onOpen: (sql: string) => void;
}) {
  const [first, second] = statement.inputs;
  const same =
    commit === run.commit &&
    current.length === statement.inputs.length &&
    current.every((source, i) => {
      const original = statement.inputs[i];
      return (
        source.alias === original.alias &&
        source.namespace.join(".") === original.namespace.join(".") &&
        source.table === original.table &&
        source.snapshot === original.snapshot
      );
    });
  const pinned =
    !same &&
    run.commit &&
    first?.alias === "data" &&
    (!second || (second.alias === "other" && second.snapshot === null))
      ? repoHref(repo, {
          view: "tables",
          rev: run.commit,
          namespace: first.namespace.join("."),
          table: first.table,
          snapshot: first.snapshot ?? undefined,
          other: second
            ? [...second.namespace, second.table].join(".")
            : undefined,
          panel: "sql",
          recover: run.id,
        })
      : undefined;
  return (
    <div className="space-y-2">
      <pre className="max-h-32 overflow-auto rounded-md border bg-muted/40 p-2.5 whitespace-pre-wrap wrap-anywhere">
        {statement.sql}
      </pre>
      <div className="flex flex-wrap items-center gap-2">
        <span className="mr-auto font-mono wrap-anywhere">
          {statement.inputs
            .map(
              (i) =>
                [...i.namespace, i.table].join(".") +
                (i.snapshot ? " @ " + i.snapshot : ""),
            )
            .join(" + ")}
        </span>
        <CopyButton
          label="Copy statement"
          size="icon-sm"
          value={statement.sql}
        />
        {pinned ? (
          <a
            href={pinned}
            target="_blank"
            rel="noopener"
            className="inline-flex items-center gap-1 font-medium text-info hover:underline"
          >
            <ExternalLinkIcon className="size-3.5" />
            Open original revision
          </a>
        ) : same ? (
          <Button
            disabled={full}
            size="sm"
            variant="outline"
            onClick={() => onOpen(statement.sql)}
          >
            <FilePenLineIcon data-icon="inline-start" />
            Reopen
          </Button>
        ) : (
          <span className="text-muted-foreground">
            Copy SQL to adapt these bindings.
          </span>
        )}
      </div>
    </div>
  );
}
