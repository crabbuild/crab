import { useBrowserPreference } from "@/lib/browser-preference";
import { formatCount } from "@/lib/format";
import { useMediaQuery } from "@/lib/media-query";
import { Badge } from "@/components/ui/badge";
import { Spinner } from "@/components/ui/spinner";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import {
  Collapsible,
  CollapsibleContent,
  CollapsibleTrigger,
  Disclosure,
} from "@/components/ui/collapsible";
import {
  type ReactNode,
  lazy,
  Suspense,
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
} from "react";
import {
  ChevronDownIcon,
  ColumnsIcon,
  DownloadIcon,
  EyeIcon,
  GraphIcon,
  HistoryIcon,
  PlayIcon,
  StopIcon,
  TableIcon,
} from "@primer/octicons-react";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { DataExplorer, type TableRows, useTableRows } from "./explorer";
import { QueryPlan } from "./plan";
import {
  InputGroup,
  InputGroupAddon,
  InputGroupInput,
} from "@/components/ui/input-group";
import type { TableData } from "../model";
import type { ChartSelection, DatasetRow } from "../../../datasets/chart-data";
import {
  defaultDataQuery,
  MAX_QUERY_ROWS,
  serializeQueryResult,
  sqlIdentifier,
  type QueryResult,
  type QueryRelation,
  type QuerySession,
  type QuerySource,
} from "./query";
import { SqlEditor, type SqlEditorHandle } from "./editor";

const DataCharts = lazy(() => import("../../../datasets/charts"));

type Props = QuerySource & {
  historyId?: string;
  initialSql?: string;
  onQueryResult?: (sql: string, data: TableData) => void;
  queryTools?: (sql: string) => React.ReactNode;
};

type RunMode = "query" | "explain";
type EnginePhase = "starting" | "ready" | "running" | "cancelling" | "failed";
type WorkbenchError = { summary: string; message: string };
type RunRecord = {
  id: string;
  mode: RunMode;
  query: string;
  status: "success" | "error" | "cancelled";
  at: number;
  elapsedMs?: number;
  rows?: number;
};

const HISTORY_LIMIT = 15;

function formatBytes(bytes: number) {
  if (bytes < 1024) return `${bytes.toLocaleString()} bytes`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  if (bytes < 1024 * 1024 * 1024)
    return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
  return `${(bytes / 1024 / 1024 / 1024).toFixed(2)} GB`;
}

function readHistory(key: string) {
  try {
    const stored: unknown = JSON.parse(localStorage.getItem(key) ?? "[]");
    if (!Array.isArray(stored)) return [];
    return stored
      .filter((item): item is RunRecord => {
        if (!item || typeof item !== "object") return false;
        const record = item as Record<string, unknown>;
        return (
          typeof record.id === "string" &&
          typeof record.query === "string" &&
          typeof record.at === "number" &&
          (record.mode === "query" || record.mode === "explain") &&
          ["success", "error", "cancelled"].includes(String(record.status))
        );
      })
      .slice(0, HISTORY_LIMIT);
  } catch {
    return [];
  }
}

function downloadResult(data: TableData, format: "csv" | "json", name: string) {
  const blob = new Blob([serializeQueryResult(data, format)], {
    type: format === "csv" ? "text/csv;charset=utf-8" : "application/json",
  });
  const href = URL.createObjectURL(blob);
  const anchor = document.createElement("a");
  anchor.href = href;
  anchor.download = `${name}.${format}`;
  anchor.hidden = true;
  document.body.append(anchor);
  anchor.click();
  anchor.remove();
  window.setTimeout(() => URL.revokeObjectURL(href), 0);
}

function ResultDownloads({
  data,
  state,
  name,
}: {
  data: TableData;
  state: TableRows;
  name: string;
}) {
  const base = `${name.replace(/\.[^.]+$/, "")}-query`;
  const { searching } = state;
  return (
    <div className="data-result-downloads">
      {(["csv", "json"] as const).map((format) => {
        const label = format.toUpperCase();
        const downloadAll = () =>
          downloadResult({ ...data, rows: state.ordered }, format, base);
        const button = (
          <Button
            key={format}
            variant="outline"
            aria-label={`Download query result as ${label}`}
            onClick={searching ? undefined : downloadAll}
          >
            {!searching && format === "csv" && (
              <DownloadIcon data-icon="inline-start" />
            )}
            {label}
            {searching && <ChevronDownIcon data-icon="inline-end" />}
          </Button>
        );
        if (!searching) return button;
        return (
          <DropdownMenu key={format}>
            <DropdownMenuTrigger asChild>{button}</DropdownMenuTrigger>
            <DropdownMenuContent side="top" align="end" className="w-auto">
              <DropdownMenuItem
                disabled={!state.filtered.length}
                onSelect={() =>
                  downloadResult(
                    { ...data, rows: state.filtered },
                    format,
                    `${base}-filtered`,
                  )
                }
              >
                Filtered rows · {state.filtered.length.toLocaleString()}
              </DropdownMenuItem>
              <DropdownMenuItem onSelect={downloadAll}>
                All loaded rows · {state.ordered.length.toLocaleString()}
              </DropdownMenuItem>
            </DropdownMenuContent>
          </DropdownMenu>
        );
      })}
    </div>
  );
}

function ResultChart({
  data,
  rows: source,
  selection,
  onChange,
}: {
  data: TableData;
  rows: TableData["rows"];
  selection: ChartSelection;
  onChange: (selection: ChartSelection) => void;
}) {
  const { columns, rows } = useMemo(() => {
    const counts = new Map<string, number>();
    const names = data.columns.map((raw) => {
      const seen = (counts.get(raw) ?? 0) + 1;
      counts.set(raw, seen);
      return seen === 1 ? raw : `${raw} (${seen})`;
    });
    const mapped: DatasetRow[] = source.map((cells, row_idx) => {
      const record: Record<string, unknown> = {};
      for (let index = 0; index < names.length; index++) {
        record[names[index]] = cells[index];
      }
      return { row_idx, row: record };
    });
    return { columns: names, rows: mapped };
  }, [data, source]);

  if (!rows.length)
    return (
      <div className="data-chart-empty" role="status">
        Run a query that returns rows to create a chart.
      </div>
    );

  return (
    <div className="data-chart">
      <Suspense
        fallback={
          <div className="data-chart-empty" role="status">
            <Spinner /> Loading charts…
          </div>
        }
      >
        <DataCharts
          rows={rows}
          columns={columns}
          selection={selection}
          onChange={onChange}
          defaultKind="bar"
          ariaLabel="Query result chart"
        />
      </Suspense>
    </div>
  );
}

export function Schema({
  relations,
  onInsert,
  onSelect,
  selected,
}: {
  relations: QueryRelation[];
  onInsert: (name: string) => void;
  onSelect: (name: string) => void;
  selected?: string;
}) {
  const mobile = useMediaQuery("(max-width: 640px)");
  const desktopSchema = useBrowserPreference("crab-sql-schema-desktop", [
    "expanded",
    "collapsed",
  ]);
  const mobileSchema = useBrowserPreference("crab-sql-schema-mobile", [
    "collapsed",
    "expanded",
  ]);
  const [visibility, setVisibility] = mobile ? mobileSchema : desktopSchema;
  const [query, setQuery] = useState("");
  const term = query.trim().toLocaleLowerCase();
  const visible = relations.flatMap((relation) => {
    const fields = relation.name.toLocaleLowerCase().includes(term)
      ? relation.fields
      : relation.fields.filter((field) =>
          field.name.toLocaleLowerCase().includes(term),
        );
    return fields.length || !term ? [{ ...relation, fields }] : [];
  });
  const fieldCount = relations.reduce(
    (total, relation) => total + relation.fields.length,
    0,
  );
  const heading = (
    <>
      <strong>Schema</strong>
      <span>
        {formatCount(
          relations.length,
          relations.length === 1 ? relations[0].type : "relation",
        )}{" "}
        · {formatCount(fieldCount, "column")}
      </span>
    </>
  );
  const body = (
    <div className="data-schema-body">
      {(fieldCount > 8 || relations.length > 1) && (
        <div className="data-schema-search">
          <InputGroup>
            <InputGroupInput
              aria-label="Filter columns"
              type="search"
              value={query}
              placeholder="Filter columns"
              onChange={(event) => setQuery(event.target.value)}
            />
            <InputGroupAddon>
              <ColumnsIcon aria-hidden="true" />
            </InputGroupAddon>
          </InputGroup>
        </div>
      )}
      <ol className="data-schema-relations">
        {visible.map((relation) => {
          const Icon = relation.type === "view" ? EyeIcon : TableIcon;
          const label = (
            <>
              <Icon aria-hidden="true" size={16} />
              <code className="truncate">{relation.name}</code>
            </>
          );
          return (
            <li className="data-schema-relation" key={relation.name}>
              <div>
                {relations.length === 1 ? (
                  <span className="flex min-w-0 items-center gap-1.5 font-semibold text-foreground">
                    {label}
                  </span>
                ) : (
                  <Button
                    variant={relation.name === selected ? "secondary" : "ghost"}
                    size="xs"
                    aria-current={
                      relation.name === selected ? "true" : undefined
                    }
                    title={`Use ${relation.name} for query presets`}
                    onClick={() => onSelect(relation.name)}
                  >
                    {label}
                  </Button>
                )}
                <small>
                  {relation.type}
                  {relations.length > 1 &&
                    ` · ${relation.fields.length.toLocaleString()}`}
                </small>
              </div>
              <ol>
                {relation.fields.map((field) => (
                  <li key={field.name}>
                    <Button
                      variant="ghost"
                      size="xs"
                      className="h-auto"
                      title={`Insert ${field.name} into the query`}
                      onClick={() => onInsert(field.name)}
                    >
                      <ColumnsIcon
                        aria-hidden="true"
                        className="text-muted-foreground"
                      />
                      <span>{field.name}</span>
                      <code title={field.type}>{field.type.toLowerCase()}</code>
                      <small>{field.nullable ? "nullable" : "required"}</small>
                    </Button>
                  </li>
                ))}
              </ol>
            </li>
          );
        })}
      </ol>
      {query && !visible.length && (
        <p className="data-schema-empty">No columns match “{query}”.</p>
      )}
    </div>
  );
  return (
    <aside className="data-schema" aria-label="Dataset schema">
      <Disclosure
        className="contents"
        expanded={visibility === "expanded"}
        onOpenChange={(open) => setVisibility(open ? "expanded" : "collapsed")}
        summary={heading}
        summaryClassName="data-schema-heading rounded-none hover:bg-accent focus-visible:ring-inset"
      >
        {body}
      </Disclosure>
    </aside>
  );
}

function queryError(reason: unknown, summary: string): WorkbenchError {
  return {
    summary,
    message:
      reason instanceof Error
        ? reason.message
        : "The local query engine returned an unknown error.",
  };
}

export function useSqlResultView() {
  const mobile = useMediaQuery("(max-width: 640px)");
  const desktopView = useBrowserPreference("crab-sql-view-desktop", [
    "table",
    "chart",
  ]);
  const mobileView = useBrowserPreference("crab-sql-view-mobile", [
    "table",
    "chart",
  ]);
  return mobile ? mobileView : desktopView;
}

export function DataWorkbench({
  initialSql,
  queryTools,
  onQueryResult,
  bytes,
  format,
  historyId,
  name,
  shardUrls,
  size,
  url,
}: Props) {
  const historyKey = `crab:data-workbench:${historyId ?? url}`;
  const [generation, setGeneration] = useState(0);
  const [session, setSession] = useState<QuerySession>();
  const [queryDraft, setQueryDraft] = useState<string | undefined>(initialSql);
  const query = queryDraft ?? session?.defaultQuery ?? defaultDataQuery();
  const [result, setResult] = useState<QueryResult & { mode: RunMode }>();
  const [error, setError] = useState<WorkbenchError>();
  const [notice, setNotice] = useState<string>();
  const [phase, setPhase] = useState<EnginePhase>("starting");
  const [operation, setOperation] = useState<RunMode>("query");
  const [engineProgress, setEngineProgress] = useState<number>();
  const [view, setView] = useSqlResultView();
  const [relationName, setRelationName] = useState<string>();
  const [history, setHistory] = useState<RunRecord[]>(() =>
    readHistory(historyKey),
  );
  const request = useRef(0);
  const restarting = useRef(false);
  const activeRun = useRef<
    { mode: RunMode; query: string; at: number } | undefined
  >(undefined);
  const editor = useRef<SqlEditorHandle>(null);
  const helpId = useId();

  useEffect(() => {
    try {
      localStorage.setItem(historyKey, JSON.stringify(history));
    } catch {
      // Querying remains available when storage is disabled or full.
    }
  }, [history, historyKey]);

  useEffect(() => {
    let active = true;
    let opened: QuerySession | undefined;
    const controller = new AbortController();
    const id = ++request.current;
    setSession(undefined);
    setResult(undefined);
    setError(undefined);
    if (!restarting.current) setNotice(undefined);
    setRelationName(undefined);
    setEngineProgress(undefined);
    setPhase("starting");
    const engine =
      format === "sqlite"
        ? import("./sqlite").then((module) => module.createSqliteQuerySession)
        : import("./duckdb").then((module) => module.createDuckDbQuerySession);
    engine
      .then((openSession) => {
        if (!active) return;
        return openSession(
          { bytes, format, name, shardUrls, size, url },
          (loaded, total) => {
            if (active && id === request.current && total > 0)
              setEngineProgress(
                Math.min(100, Math.round((loaded / total) * 100)),
              );
          },
          controller.signal,
        );
      })
      .then(async (value) => {
        if (!value) return;
        opened = value;
        if (!active) return value.close();
        const initial = initialSql
          ? undefined
          : await value.query(value.defaultQuery);
        if (active && id === request.current) {
          setSession(value);
          setRelationName(value.relations[0]?.name);
          if (initial) setResult({ ...initial, mode: "query" });
          setPhase("ready");
          if (restarting.current) {
            restarting.current = false;
            setNotice(
              "Query stopped. The local engine restarted and is ready.",
            );
          }
        }
      })
      .catch(async (reason: unknown) => {
        await opened?.close();
        if (active && id === request.current) {
          restarting.current = false;
          setSession(undefined);
          setError(queryError(reason, "Workbench could not start"));
          setPhase("failed");
        }
      });
    return () => {
      active = false;
      request.current += 1;
      controller.abort();
    };
  }, [bytes, format, generation, name, shardUrls, size, url]);

  const recordRun = (record: Omit<RunRecord, "id">) => {
    setHistory((current) =>
      [{ ...record, id: crypto.randomUUID() }, ...current].slice(
        0,
        HISTORY_LIMIT,
      ),
    );
  };

  const execute = async (mode: RunMode) => {
    if (!session || phase === "running" || phase === "cancelling") return;
    const sql = query;
    const at = Date.now();
    const id = ++request.current;
    activeRun.current = { mode, query: sql, at };
    setOperation(mode);
    setPhase("running");
    setError(undefined);
    setNotice(undefined);
    try {
      const value =
        mode === "explain"
          ? await session.explain(sql)
          : await session.query(sql);
      if (id === request.current) {
        // Keep presentation attached to the completed result, so a failed or
        // cancelled operation cannot relabel the previous query as a plan.
        setResult({ ...value, mode });
        if (mode === "query") onQueryResult?.(sql, value.data);
        setPhase("ready");
        recordRun({
          mode,
          query: sql,
          status: "success",
          at,
          elapsedMs: value.elapsedMs,
          rows: value.data.rows.length,
        });
        activeRun.current = undefined;
      }
    } catch (reason) {
      if (id === request.current) {
        setError(queryError(reason, "Query did not run"));
        setPhase("ready");
        recordRun({ mode, query: sql, status: "error", at });
        activeRun.current = undefined;
      }
    }
  };

  const cancel = async () => {
    if (!session || phase !== "running") return;
    const run = activeRun.current;
    request.current += 1;
    setPhase("cancelling");
    setError(undefined);
    try {
      const cancelled = await session.cancel();
      if (cancelled) {
        setPhase("ready");
        setNotice("Query stopped. The current data session is still ready.");
      } else {
        await session.close();
        setSession(undefined);
        setNotice("Query stopped. Restarting the local engine…");
        restarting.current = true;
        setGeneration((value) => value + 1);
      }
    } catch (reason) {
      await session.close();
      setSession(undefined);
      setError(queryError(reason, "Query stopped; engine restart required"));
      restarting.current = true;
      setGeneration((value) => value + 1);
    }
    if (run)
      recordRun({
        mode: run.mode,
        query: run.query,
        status: "cancelled",
        at: run.at,
      });
    activeRun.current = undefined;
  };

  const insertColumn = (field: string) => {
    editor.current?.insertIdentifier(field);
  };

  const sourceMode =
    format === "parquet"
      ? "Column-pruned range reads"
      : format === "sqlite"
        ? "Isolated in-browser copy"
        : format === "arrow" || format === "iceberg"
          ? "In-memory columnar scan"
          : session?.sourceEncoding
            ? "In-memory text scan"
            : "Streaming source scan";
  const engine = format === "sqlite" ? "SQLite" : "DuckDB";
  const busy = phase === "running" || phase === "cancelling";
  const selectedRelation =
    session?.relations.find((relation) => relation.name === relationName) ??
    session?.relations[0];
  const actions = (
    <div className="data-query-primary-actions">
      {busy ? (
        <Button
          variant="destructive"
          disabled={phase === "cancelling"}
          onClick={() => void cancel()}
        >
          <StopIcon data-icon="inline-start" />
          {phase === "cancelling" ? "Stopping…" : "Stop query"}
        </Button>
      ) : (
        <>
          <Button
            variant="outline"
            disabled={!session}
            onClick={() => void execute("explain")}
          >
            Explain
          </Button>
          <Button
            variant="default"
            disabled={!session}
            onClick={() => void execute("query")}
          >
            <PlayIcon data-icon="inline-start" />
            Run query
          </Button>
        </>
      )}
    </div>
  );
  const shortName = name.split("/").pop() ?? name;
  return (
    <section className="data-workbench" aria-label={`${name} query workbench`}>
      <div className="data-workbench-editor">
        <div className="data-query-heading">
          <div className="flex min-w-0 flex-wrap items-center gap-2">
            <strong>SQL query</strong>
            {onQueryResult ? actions : queryTools?.(query)}
          </div>
          <div className="data-workbench-badges">
            <Badge variant="info">{engine}</Badge>
            <span>{format.toUpperCase()}</span>
            {session?.sourceEncoding && (
              <span>{session.sourceEncoding.toUpperCase()}</span>
            )}
            <span>{formatBytes(size)}</span>
            <span>{sourceMode}</span>
            <span>Local only</span>
          </div>
        </div>
        {onQueryResult && queryTools && (
          <details className="mb-2 space-y-2">
            <summary className="cursor-pointer text-xs">
              Save or share this query
            </summary>
            {queryTools(query)}
          </details>
        )}
        <SqlEditor
          ref={editor}
          defaultRelation={selectedRelation?.name}
          describedBy={helpId}
          format={format}
          relations={session?.relations ?? []}
          value={query}
          onChange={setQueryDraft}
          onRun={(explain) => void execute(explain ? "explain" : "query")}
        />
        <div className="data-query-actions">
          <div className="data-query-presets" aria-label="Query examples">
            <Button
              variant="ghost"
              size="xs"
              onClick={() =>
                setQueryDraft(
                  selectedRelation
                    ? defaultDataQuery(selectedRelation.name)
                    : defaultDataQuery(),
                )
              }
            >
              Sample rows
            </Button>
            <Button
              variant="ghost"
              size="xs"
              onClick={() =>
                setQueryDraft(
                  `SELECT count(*) AS rows\nFROM ${sqlIdentifier(selectedRelation?.name ?? "data")}`,
                )
              }
            >
              Count rows
            </Button>
            <Button
              variant="ghost"
              size="xs"
              disabled={!selectedRelation?.fields.length}
              onClick={() => {
                if (session && selectedRelation)
                  setQueryDraft(
                    session.profileQuery(
                      selectedRelation.fields,
                      selectedRelation.name,
                    ),
                  );
              }}
            >
              Profile columns
            </Button>
          </div>
          {!onQueryResult && actions}
        </div>
        <Collapsible className="data-query-history">
          <div className="data-query-history-heading">
            <CollapsibleTrigger asChild>
              <Button variant="ghost" size="xs">
                <HistoryIcon data-icon="inline-start" /> Recent runs
                <Badge variant="secondary">{history.length}</Badge>
              </Button>
            </CollapsibleTrigger>
            <span id={helpId}>
              Read-only · Ctrl+Space completes · ⌘/Ctrl+Enter runs
            </span>
          </div>
          <CollapsibleContent>
            {history.length ? (
              <div className="data-query-history-content">
                <ol>
                  {history.map((item) => (
                    <li key={item.id} className={item.status}>
                      <Button
                        variant="ghost"
                        size="xs"
                        className="h-auto"
                        onClick={() => setQueryDraft(item.query)}
                      >
                        <code>
                          {item.query.split("\n", 1)[0] || "Empty query"}
                        </code>
                        <small>
                          {item.mode === "explain" ? "Explain" : "Query"} ·{" "}
                          {item.status}
                          {item.rows !== undefined &&
                            ` · ${formatCount(item.rows, "row")}`}
                          {item.elapsedMs !== undefined &&
                            ` · ${item.elapsedMs.toFixed(0)} ms`}
                          {` · ${new Intl.DateTimeFormat(undefined, {
                            hour: "numeric",
                            minute: "2-digit",
                          }).format(item.at)}`}
                        </small>
                      </Button>
                    </li>
                  ))}
                </ol>
                <Button
                  variant="ghost"
                  size="xs"
                  onClick={() => setHistory([])}
                >
                  Clear history
                </Button>
              </div>
            ) : (
              <p>Successful, failed, and stopped queries appear here.</p>
            )}
          </CollapsibleContent>
        </Collapsible>
      </div>
      {error && (
        <div className="data-query-error" role="alert">
          <div>
            <strong>{error.summary}</strong>
            <span>{error.message}</span>
          </div>
          {!session && (
            <Button
              variant="outline"
              onClick={() => setGeneration((value) => value + 1)}
            >
              Retry engine
            </Button>
          )}
        </div>
      )}
      {notice && (
        <div className="data-query-notice" role="status">
          {notice}
        </div>
      )}
      <div className="data-workbench-body">
        <Schema
          relations={session?.relations ?? []}
          selected={selectedRelation?.name}
          onInsert={insertColumn}
          onSelect={setRelationName}
        />
        <QueryResults
          data={result?.data}
          explain={result?.mode === "explain" ? engine : undefined}
          shortName={shortName}
          view={view}
          setView={setView}
          stats={
            <span className="data-query-stats" aria-live="polite">
              {phase === "starting" ? (
                <>
                  <Spinner /> Loading engine
                  {engineProgress !== undefined && ` · ${engineProgress}%`}
                </>
              ) : phase === "running" ? (
                <>
                  <Spinner />
                  {operation === "explain"
                    ? "Building query plan…"
                    : "Running locally…"}
                </>
              ) : phase === "cancelling" ? (
                "Stopping query…"
              ) : result ? (
                <>
                  {result.mode === "query" && (
                    <>{formatCount(result.data.rows.length, "row")} · </>
                  )}
                  {result.elapsedMs.toFixed(0)} ms
                  {result.mode === "query" &&
                    session?.sourceRows !== undefined && (
                      <> · {formatCount(session.sourceRows, "source row")}</>
                    )}
                  {result.truncated && (
                    <> · {MAX_QUERY_ROWS.toLocaleString()} row cap</>
                  )}
                </>
              ) : session ? (
                "Ready to run"
              ) : (
                "Engine unavailable"
              )}
            </span>
          }
        />
      </div>
      <footer className="data-workbench-footnote">
        Results and run history stay in this browser. Queries return at most{" "}
        {MAX_QUERY_ROWS.toLocaleString()} rows.{" "}
        {format === "parquet"
          ? "Large Parquet files can skip untouched columns and row groups."
          : format === "sqlite" || format === "arrow"
            ? `${format === "sqlite" ? "SQLite" : "Arrow"} files load into isolated browser memory and are limited to the interactive preview budget.`
            : "CSV and JSON scan source bytes; project only needed columns and use Parquet for repeated large-data analysis."}
      </footer>
    </section>
  );
}

export function QueryResults({
  data,
  explain,
  shortName,
  view,
  setView,
  stats,
}: {
  data?: TableData;
  explain?: "SQLite" | "DuckDB";
  shortName: string;
  view: "chart" | "table";
  setView: (view: "chart" | "table") => void;
  stats: ReactNode;
}) {
  const state = useTableRows(data);
  const [selection, setSelection] = useState<ChartSelection>({});
  useEffect(() => setSelection({}), [data]);
  return (
    <div className="data-results">
      <div className="data-results-toolbar">
        {!data ? (
          <strong>Results</strong>
        ) : explain ? (
          <strong>Query plan</strong>
        ) : (
          <ToggleGroup
            role="group"
            type="single"
            variant="outline"
            spacing={0}
            aria-label="Result view"
            value={view}
            onValueChange={(value) => {
              if (value === "chart" || value === "table") setView(value);
            }}
          >
            <ToggleGroupItem
              value="table"
              role="button"
              aria-pressed={view === "table"}
              aria-checked={undefined}
            >
              <TableIcon /> Table
            </ToggleGroupItem>
            <ToggleGroupItem
              value="chart"
              role="button"
              aria-pressed={view === "chart"}
              aria-checked={undefined}
            >
              <GraphIcon /> Chart
            </ToggleGroupItem>
          </ToggleGroup>
        )}
        <div className="data-results-actions">
          {stats}
          {data && (
            <ResultDownloads data={data} state={state} name={shortName} />
          )}
        </div>
      </div>
      {data &&
        (explain ? (
          <QueryPlan data={data} engine={explain} state={state} />
        ) : (
          <DataExplorer data={data} name="Query results" state={state}>
            {view === "chart" ? (
              <ResultChart
                data={data}
                rows={state.filtered}
                selection={selection}
                onChange={setSelection}
              />
            ) : null}
          </DataExplorer>
        ))}
    </div>
  );
}
