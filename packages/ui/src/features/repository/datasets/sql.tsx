import { SavedResult } from "./exports";
import { Reproduce } from "./reproduce";
import { Disclosure } from "@/components/ui/collapsible";
import { Checkbox } from "@/components/ui/checkbox";
import { Label } from "@/components/ui/label";
import {
  ResultPanel,
  useResultControls,
  useSqlResultView,
  resultChartParams,
} from "../files/previews/data/results";
import { readChartParams, sharedChart } from "../files/previews/data/sql-chart";
import { usePlaygroundQuery } from "@/features/home/playground-query";
import { lazy, Suspense, useCallback, useMemo, useState } from "react";
import { useMutation } from "@/components/discussion/mutations";
import { Result } from "@/components/request/result";
import { Button } from "@/components/ui/button";
import { Textarea } from "@/components/ui/textarea";
import { Spinner } from "@/components/ui/spinner";
import {
  displayHex,
  endpoint,
  request,
  useRequest,
  type Repository,
} from "@/lib/api";
import type { FilePreview } from "@/lib/contracts";
import { formatBytes, formatCount } from "@/lib/format";
import { storedContent } from "../files/content";
import { MAX_PREVIEW_BYTES } from "../files/previews/model";
import { SqlStatus, useSqlDraft } from "../files/previews/data/sql-draft";
import { queryFormat } from "../files/previews/data/query";
import type { Index } from "./indexed-rows";
import { IndexPreparing, preparationPoll } from "./preparation";
import { ViewTools, type StudioView } from "./views";

const DataWorkbench = lazy(() =>
  import("../files/previews/data/workbench").then((module) => ({
    default: module.DataWorkbench,
  })),
);
type Conversion = { url: string; size: number; rows: number };

export function DatasetWorkbench({
  repo,
  rev,
  files,
  converted,
  name,
  historyId,
  view,
  initialSql,
  initialChart,
  expected,
}: { repo: Repository; rev: string } & {
  files: string[];
  converted?: Conversion;
  name: string;
  historyId: string;
  view?: StudioView;
  expected?: string | null;
  initialChart?: URLSearchParams;
  initialSql?: string;
}) {
  const guide = usePlaygroundQuery(repo.id, view, initialSql);
  const urls = useMemo(
    () =>
      files.map((path_hex) =>
        endpoint(repo, "file-preview", { rev, path_hex }),
      ),
    [files, repo, rev],
  );
  const load = useCallback(
    async (
      ...[address, ...requestOptions]: Parameters<typeof request<FilePreview>>
    ) => {
      const start = performance.now();
      const entries = [];
      // Keep per-split metadata fan-out bounded before the engine opens ranges.
      for (let offset = 0; offset < urls.length; offset += 8) {
        entries.push(
          ...(await Promise.all(
            urls
              .slice(offset, offset + 8)
              .map((url) => request<FilePreview>(url, ...requestOptions)),
          )),
        );
      }
      return {
        data: entries.map(({ data }, index) => {
          const path = files[index];
          const file = displayHex(path);
          if (data.commit !== rev || !/^100(644|755)$/.test(data.mode))
            throw new Error(`${file} must be a regular file at this commit.`);
          const stored = storedContent(data.classification);
          const size = stored ? data.stored_size : data.size;
          if (!Number.isSafeInteger(size) || size === undefined || size < 0)
            throw new Error(`The stored size of ${file} is unavailable.`);
          return {
            size,
            url: endpoint(repo, stored?.route ?? "blob", {
              rev,
              path_hex: path,
            }),
          };
        }),
        timing: {
          url: address,
          roundtrip: performance.now() - start,
          server: null,
        },
      };
    },
    [files, repo, rev, urls],
  );
  const format = converted ? "parquet" : queryFormat(displayHex(files[0]));
  const raw = useRequest(format && !converted ? urls[0] : null, repo.id, load);
  const state = converted
    ? { loading: false, data: [converted], retry: raw.retry }
    : raw;
  const source = useMemo(() => {
    if (!state.data) return;
    return {
      url: state.data[0].url,
      size: state.data.reduce((total, file) => total + file.size, 0),
      shardUrls:
        state.data.length > 1 ? state.data.map((file) => file.url) : undefined,
    };
  }, [state.data]);
  if (!format) return <p className="notice">Choose a supported data file.</p>;
  return (
    <Result state={state} timingLabel="Dataset files">
      {() =>
        source &&
        (["sqlite", "arrow"].includes(format) &&
        source.size > MAX_PREVIEW_BYTES ? (
          <div className="notice" role="status">
            <p>
              Interactive {format === "sqlite" ? "SQLite" : "Arrow"} previews
              are limited to {formatBytes(MAX_PREVIEW_BYTES)}. This file is{" "}
              {formatBytes(source.size)}.
            </p>
            <a className="underline" href={source.url}>
              Download file
            </a>
          </div>
        ) : (
          <div className="overflow-clip rounded-lg border">
            {guide?.prompt}
            <Suspense
              fallback={
                <div className="notice" role="status">
                  <Spinner /> Loading workbench…
                </div>
              }
            >
              <DataWorkbench
                {...source}
                format={format}
                name={name}
                historyId={historyId}
                initialSql={initialSql}
                initialChart={initialChart}
                onQueryResult={guide?.onResult}
                completedQuery={
                  view
                    ? (sql, data) => (
                        <Reproduce
                          view={view}
                          engine="browser"
                          scan="source"
                          sql={sql}
                          data={data}
                          expected={expected}
                        />
                      )
                    : undefined
                }
                queryTools={
                  view
                    ? (sql, chart) => (
                        <ViewTools
                          view={view}
                          chart={chart}
                          params={{ panel: "sql", engine: "browser", sql }}
                        />
                      )
                    : undefined
                }
              />
            </Suspense>
          </div>
        ))
      }
    </Result>
  );
}

type SplitProps = {
  view: StudioView;
  files: string[];
  sharded?: boolean;
  lance?: boolean;
  params: URLSearchParams;
  csrf: string;
  historyId: string;
  viewer: boolean;
};

export function SplitSql(props: SplitProps) {
  const { view, viewer, files, sharded, lance, csrf } = props;
  const { repo, rev, config, split } = view;
  const native =
    files.length > 0 &&
    files.every((path) => queryFormat(displayHex(path)) === "parquet");
  const state = useRequest<Index>(
    viewer && !sharded && !lance
      ? endpoint(repo, "datasets/index", { rev, config, split })
      : null,
    repo.id,
    undefined,
    {
      interval: (result) =>
        !native && result.state === "pending" ? preparationPoll(result) : null,
    },
  );
  // The file workbench can open a single unindexed source (including
  // SQLite). It cannot apply card options or combine mixed shards.
  if (!viewer) {
    if (files.length === 1 && queryFormat(displayHex(files[0])))
      return <SqlEngines {...props} />;
    return (
      <div className="space-y-2 rounded-lg border p-4 text-sm" role="status">
        <p className="font-medium">
          This split can’t be queried as a single dataset.
        </p>
        <p className="text-muted-foreground">
          Check the dataset card and use one supported format and compression
          across all files. Choose Browse files to inspect individual sources.
        </p>
        <Disclosure
          summary={<>Source files ({files.length.toLocaleString()})</>}
        >
          <ul className="mt-2 max-h-48 overflow-auto font-mono text-xs">
            {files.map((file, index) => (
              <li className="break-all" key={index}>
                {displayHex(file)}
              </li>
            ))}
          </ul>
        </Disclosure>
      </div>
    );
  }
  if (native || sharded || lance)
    return <SqlEngines {...props} data={state.data} />;
  // Only the prepared file combines every shard with the card's dialect,
  // compression and declared types. Never query the first raw file alone.
  return (
    <Result state={state} timingLabel="Split preparation">
      {(index) => {
        if (index.state === "pending")
          return (
            <IndexPreparing
              {...view}
              csrf={csrf}
              job={index.job}
              onRetry={state.retry}
            />
          );
        if (
          index.commit !== rev ||
          !index.converted_parquet ||
          !index.converted_bytes
        )
          return (
            <p role="alert">
              The prepared Parquet file is unavailable for this revision.
              Refresh the split.
            </p>
          );
        const url = endpoint(repo, "datasets/parquet", { rev, config, split });
        return (
          <SqlEngines
            {...props}
            converted={{ url, size: index.converted_bytes, rows: index.rows }}
          />
        );
      }}
    </Result>
  );
}

function SqlEngines({
  view,
  viewer,
  files,
  sharded,
  lance,
  params,
  csrf,
  historyId,
  data,
  converted,
}: SplitProps & { data?: Index; converted?: Conversion }) {
  const { repo, rev, config, split } = view;
  const canServer =
    lance ||
    sharded ||
    (data?.state === "ready" && data.commit === rev && data.columnar);
  const initialServer = lance || sharded || params.get("engine") === "server";
  const [server, setServer] = useState(initialServer);
  const initialChart =
    params.has("chart") && server === initialServer ? params : undefined;
  const expected = params.get("verify");
  const initialSql =
    params.get("sql") ?? (initialChart || expected !== null ? "" : undefined);
  return (
    <section className="min-w-0 space-y-2" aria-label="SQL workbench">
      <div className="flex flex-wrap items-center gap-2 text-xs">
        {!sharded && !lance && (
          <Button
            size="sm"
            variant={server ? "outline" : "secondary"}
            aria-pressed={!server}
            onClick={() => setServer(false)}
          >
            Browser SQL
          </Button>
        )}
        {converted && (
          <>
            <span>
              {converted.rows.toLocaleString()} rows across{" "}
              {files.length.toLocaleString()}{" "}
              {files.length === 1 ? "file" : "files"}
            </span>
            <a className="underline" href={converted.url}>
              Download Parquet ({formatBytes(converted.size)})
            </a>
          </>
        )}
        {canServer && (
          <Button
            size="sm"
            variant={server ? "secondary" : "outline"}
            aria-pressed={server}
            onClick={() => setServer(true)}
          >
            Server SQL
          </Button>
        )}
        <span className="text-muted-foreground">
          {lance ? (
            "Lance · projected server scan"
          ) : server ? (
            sharded ? (
              "Interactive or full split scan"
            ) : (
              "Full split summaries"
            )
          ) : (
            <>
              <span className="max-sm:sr-only">
                {viewer ? "Full source" : "Source file only · no card settings"}{" "}
                · up to 1,000 result rows
              </span>
              <span className="sm:hidden" aria-hidden="true">
                {!viewer && "Source file only · "}1,000 row cap
              </span>
            </>
          )}
        </span>
      </div>
      {expected !== null && (
        <p className="text-xs">
          Pinned analysis · Review and run the SQL to compare the result with
          the shared fingerprint.
        </p>
      )}
      {initialSql && (!initialChart || server) && (
        <p className="text-xs">
          Review the shared SQL draft before running it.
        </p>
      )}
      {server ? (
        canServer ? (
          <ServerSql
            {...view}
            csrf={csrf}
            sharded={sharded}
            lance={lance}
            expanded
            initialSql={initialSql}
            initialChart={initialChart}
            expected={expected}
            initialFull={!!sharded && params.get("scan") === "full"}
          />
        ) : (
          <p role="status">
            Server SQL requires a prepared columnar or sharded split.
          </p>
        )
      ) : (
        <DatasetWorkbench
          repo={repo}
          rev={rev}
          files={files}
          converted={converted}
          name={config + " / " + split}
          historyId={historyId}
          view={view}
          expected={expected}
          initialChart={initialChart}
          initialSql={initialSql}
        />
      )}
    </section>
  );
}

export function ServerSql({
  expected,
  account,
  initialSql,
  expanded,
  initialFull,
  initialChart,
  repo,
  rev,
  config,
  split,
  sharded,
  lance,
  csrf,
}: StudioView & {
  sharded?: boolean;
  lance?: boolean;
  csrf: string;
  initialSql?: string;
  expanded?: boolean;
  expected?: string | null;
  initialFull?: boolean;
  initialChart?: URLSearchParams;
}) {
  const scope = JSON.stringify([repo.id, rev, config, split, account]);
  const draft = useSqlDraft(
    `crab:sql-draft:server:${scope}`,
    initialSql,
    "SELECT count(*) AS rows FROM data",
  );
  const { sql } = draft;
  const [full, setFull] = useState(initialFull ?? false);
  const mutation = useMutation(csrf, repo);
  const background = sharded && repo.can_admin && !repo.archived;
  const key = `crab:sql-job:${scope}`;
  type Job = { id: string; query: string };
  const [recent, setRecent] = useState(false);
  const history = useRequest<Job[]>(
    recent && background
      ? endpoint(repo, "datasets/queries", { rev, config, split })
      : null,
    repo.id,
  );
  const [job, setJob] = useState<Job | null>(() => {
    if (!background || initialSql !== undefined) return null;
    try {
      const saved = JSON.parse(
        sessionStorage.getItem(key) ?? "null",
      ) as Job | null;
      return typeof saved?.id === "string" && typeof saved.query === "string"
        ? saved
        : null;
    } catch {
      return null;
    }
  });
  const remember = (next: Job | null) => {
    setRecent(false);
    setJob(next);
    try {
      if (next) sessionStorage.setItem(key, JSON.stringify(next));
      else sessionStorage.removeItem(key);
    } catch {
      /* Status remains available while this view is open. */
    }
  };
  const [request, setRequest] = useState<{ query: string; scan?: string }>();
  const state = useRequest<{
    commit: string;
    source_rows: number;
    state?: "running" | "failed" | "cancelled" | "complete";
    error?: string;
    checkpoints?: number;
    result_rows?: number | null;
    expires?: number | null;
    completed_lanes?: number;
    total_lanes?: number;
    rows: Record<string, string | boolean | number | null>[] | null;
  }>(
    job
      ? endpoint(repo, `datasets/queries/${encodeURIComponent(job.id)}`)
      : request
        ? endpoint(repo, "datasets/sql", { rev, config, split, ...request })
        : null,
    repo.id,
    undefined,
    { interval: (result) => (result.state === "running" ? 5000 : null) },
  );
  const data = state.data?.commit === rev ? state.data : undefined;
  const table = useMemo(() => {
    if (!data?.rows) return;
    const columns = [...new Set(data.rows.flatMap((row) => Object.keys(row)))];
    return {
      columns,
      rows: data.rows.map((row) => columns.map((name) => row[name] ?? null)),
      totalRows: data.rows.length,
    };
  }, [data]);
  const executed = job?.query ?? request?.query;
  const incoming = useMemo(
    () => initialChart && readChartParams(initialChart),
    [initialChart],
  );
  const restoring = !!initialChart && executed === initialSql?.trim();
  const shared = useMemo(
    () =>
      restoring && incoming && table ? sharedChart(incoming, table) : undefined,
    [table, restoring, incoming],
  );
  const [preferred, setPreferred] = useSqlResultView();
  const [useSharedView, setUseSharedView] = useState(true);
  const view =
    restoring && useSharedView ? (shared ? "chart" : "table") : preferred;
  const controls = useResultControls(table, view === "chart", shared);
  const chart =
    executed && table
      ? resultChartParams(controls, executed)
      : sql === initialSql
        ? incoming
        : undefined;
  const resultScan = job ? "full" : request?.scan;
  const chartScan = table ? resultScan : initialFull ? "full" : undefined;
  // A background job always covers the full split, independent of the
  // checkbox that configures the next foreground run.
  const preview = (data?.result_rows ?? 0) > (table?.rows.length ?? 0);
  const resultFull = resultScan === "full";
  const scopeChanged = sharded && full !== resultFull;
  const scanLabel = job
    ? "Background · Full split"
    : !sharded
      ? "Split summary"
      : resultFull
        ? "Full split"
        : "Interactive";
  const progress =
    job && data?.total_lanes ? (
      <span>
        {data.completed_lanes} of {data.total_lanes} partitions complete ·{" "}
        {data.checkpoints} checkpoints
      </span>
    ) : null;
  const scanStatus = (
    <span
      role="status"
      className="inline-flex flex-wrap items-center gap-1.5 font-sans text-xs"
    >
      <strong className="rounded bg-muted px-1.5 py-0.5 font-medium text-foreground">
        {scanLabel}
      </strong>
      {progress}
      {scopeChanged && (
        <>
          <span className="font-medium text-warning-foreground">
            Next server run · {full ? "Full split" : "Interactive"}
          </span>
          <Button
            variant="outline"
            size="xs"
            onClick={() => setFull(resultFull)}
          >
            Restore scan
          </Button>
        </>
      )}
    </span>
  );
  const running = data?.state === "running";
  return (
    <Disclosure
      expanded={expanded}
      className={`min-w-0 px-3 py-2 text-sm ${expanded ? "rounded-lg border" : "border-b"}`}
      summaryClassName="font-medium"
      summary={lance ? "Server SQL · Lance" : "Server SQL · Whole-split counts"}
    >
      <p className="mt-2 text-xs text-muted-foreground">
        {lance
          ? "Select columns from data, filter, aggregate and sort. Use LIMIT to keep results small. Each query can read up to 16 MiB."
          : sharded
            ? "Count all rows or group by the indexed field. Select columns from data, filter, aggregate and sort. Use WHERE on the indexed field and LIMIT to keep scans small."
            : "Count all rows or use COUNT, MIN, MAX or SUM on one integer column with values from 0 to 511. You can filter that column with WHERE. For other queries, open the browser SQL workbench."}
      </p>
      <form
        className="my-2 flex flex-wrap items-center gap-2 max-sm:sticky max-sm:top-0 max-sm:z-10 max-sm:bg-background max-sm:py-1"
        onSubmit={async (event) => {
          event.preventDefault();
          const form = new FormData(
            event.currentTarget,
            (event.nativeEvent as SubmitEvent).submitter,
          );
          const query = String(form.get("query") ?? "").trim();
          if (!query) return;
          setUseSharedView(true);
          if (form.has("background")) {
            const result = await mutation.run<{ id: string }>(
              endpoint(repo, "datasets/queries"),
              "POST",
              {
                request_id: crypto.randomUUID(),
                rev,
                config,
                split,
                query,
              },
            );
            if (result) {
              setRequest(undefined);
              remember({ id: result.id, query });
            }
            return;
          }
          mutation.reset();
          remember(null);
          const scan = form.has("full") ? "full" : undefined;
          if (query === request?.query && scan === request.scan) state.retry();
          else setRequest({ query, scan });
        }}
      >
        <Textarea
          aria-keyshortcuts="Control+Enter Meta+Enter"
          rows={2}
          onKeyDown={(e) => {
            if (
              e.key === "Enter" &&
              (e.ctrlKey || e.metaKey) &&
              !e.nativeEvent.isComposing
            ) {
              e.preventDefault();
              if (!running && !mutation.pending)
                e.currentTarget.form?.requestSubmit();
            }
          }}
          name="query"
          aria-label="Server SQL"
          required
          maxLength={2048}
          className="min-h-16 max-h-48 resize-y font-mono! text-sm!"
          value={sql}
          onChange={(event) => draft.edit(event.target.value)}
        />
        {sharded && (
          <Label className="flex items-center gap-2 text-xs">
            <Checkbox
              name="full"
              checked={full}
              onCheckedChange={(checked) => setFull(checked === true)}
            />
            Scan entire split (may read all matching files and take up to 5
            minutes)
          </Label>
        )}
        <Button size="sm" type="submit" disabled={running || mutation.pending}>
          Run on server
        </Button>
        {background && (
          <Button
            size="sm"
            variant="outline"
            name="background"
            type="submit"
            disabled={running || mutation.pending}
          >
            Run in background
          </Button>
        )}
        {background && (
          <Button
            type="button"
            size="sm"
            variant="outline"
            disabled={running || mutation.pending}
            aria-expanded={recent}
            onClick={() => setRecent(!recent)}
          >
            Recent results
          </Button>
        )}
      </form>
      <div className="my-2">
        <ViewTools
          view={{ repo, rev, config, split, account }}
          chart={chart ? { ...chart, scan: chartScan } : undefined}
          params={{
            panel: "sql",
            engine: "server",
            sql,
            scan: full ? "full" : undefined,
          }}
        />
      </div>
      {background && (
        <p className="mt-2 text-xs text-muted-foreground">
          Background queries scan the full split and resume after interruption.
          Use COUNT or integer SUM, MIN or MAX with optional filters. To group,
          select one text or integer key and include it in GROUP BY. Results are
          limited to 100,000 rows and 16 MiB including encryption. For ordered
          rows, select text or integer columns including all ORDER BY keys.
          Optionally use LIMIT 1–100,000. Add a unique final key to break ties.
        </p>
      )}
      {recent && background && (
        <div className="my-2 grid min-w-0 gap-1 rounded-md border p-2">
          <p className="text-xs text-muted-foreground">
            Your completed queries for this split and commit. The repository
            keeps the latest nine jobs. Stored files expire after 24 hours.
            Opening a result keeps your draft.
          </p>
          <Result state={history}>
            {(items) =>
              items.length ? (
                items.map((item) => (
                  <Button
                    key={item.id}
                    size="sm"
                    variant="ghost"
                    className="min-w-0 justify-start"
                    disabled={running || mutation.pending}
                    onClick={() => {
                      setRequest(undefined);
                      remember(item);
                    }}
                  >
                    <span className="truncate font-mono">{item.query}</span>
                    <span className="text-muted-foreground">
                      {item.id.slice(-8)}
                    </span>
                  </Button>
                ))
              ) : (
                <p role="status">No saved results for this split.</p>
              )
            }
          </Result>
        </div>
      )}
      {mutation.error && <p role="alert">{mutation.error}</p>}
      <SqlStatus
        draft={draft}
        executed={table ? executed : undefined}
        idle={!job && !request && !mutation.pending}
      />
      {(request || job) && (
        <Result state={state} timingLabel="Server SQL">
          {() =>
            running && job ? (
              <div
                role="status"
                className="mt-2 flex flex-wrap items-center gap-2"
              >
                Query running · {progress}
                <Button
                  size="sm"
                  variant="outline"
                  disabled={mutation.pending}
                  onClick={async () => {
                    await mutation.run(
                      endpoint(
                        repo,
                        `datasets/queries/${encodeURIComponent(job.id)}`,
                      ),
                      "DELETE",
                      {},
                    );
                    state.retry();
                  }}
                >
                  Cancel query
                </Button>
              </div>
            ) : data?.error ? (
              <p role="alert">{data.error}</p>
            ) : data?.state === "cancelled" ? (
              <p role="status">Query cancelled.</p>
            ) : table && data ? (
              <div className="mt-2 min-w-0 overflow-clip rounded-md border">
                {job && data.expires && (
                  <p className="px-2 pt-2 text-xs text-muted-foreground">
                    Private result ·{" "}
                    {formatCount(data.result_rows ?? table.rows.length, "row")}{" "}
                    · Expires {new Date(data.expires).toLocaleString()} or when
                    replaced in history
                  </p>
                )}
                {preview && (
                  <p role="status" className="px-2 pt-2 text-xs">
                    Preview of {formatCount(table.rows.length, "row")}. Charts
                    and local downloads use the preview. Use Saved downloads for
                    all rows.
                  </p>
                )}
                {job && data.state === "complete" && (
                  <SavedResult
                    key={job.id}
                    repo={repo}
                    id={job.id}
                    empty={!table.rows.length}
                  />
                )}
                {executed && !preview && (
                  <Reproduce
                    view={{ account, repo, rev, config, split }}
                    engine="server"
                    scan={
                      resultFull ? "full" : sharded ? "interactive" : "summary"
                    }
                    sql={executed}
                    data={table}
                    expected={expected}
                  />
                )}
                {restoring && !shared && (
                  <p role="status" className="data-query-notice">
                    The shared chart settings do not match this result. Showing
                    the table.
                  </p>
                )}
                {table.rows.length ? (
                  <ResultPanel
                    controls={controls}
                    server
                    data={table}
                    shortName={split}
                    stale={executed !== sql.trim()}
                    view={view}
                    setView={(next) => {
                      setUseSharedView(false);
                      setPreferred(next);
                    }}
                    stats={
                      <span className="data-query-stats flex-wrap">
                        <span>
                          {formatCount(data.source_rows, "source row")} · Crab
                          Server
                        </span>
                        {scanStatus}
                      </span>
                    }
                  />
                ) : (
                  <div className="flex flex-wrap items-center gap-2 p-3">
                    <span role="status">The query returned no rows.</span>
                    {scanStatus}
                  </div>
                )}
              </div>
            ) : (
              <p role="alert">The index changed. Refresh the split.</p>
            )
          }
        </Result>
      )}
    </Disclosure>
  );
}
