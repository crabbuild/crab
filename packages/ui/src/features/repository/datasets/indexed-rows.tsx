import { useMutation } from "@/components/discussion/mutations";
import { Result } from "@/components/request/result";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogTitle,
  DialogTrigger,
} from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover";
import {
  Select,
  SelectContent,
  SelectGroup,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { Skeleton } from "@/components/ui/skeleton";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { endpoint, useRequest, type Repository } from "@/lib/api";
import {
  CheckIcon,
  ChevronLeftIcon,
  ChevronRightIcon,
  ColumnsIcon,
  DownloadIcon,
  EyeIcon,
  FilterIcon,
  GraphIcon,
  SearchIcon,
  TableIcon,
  XIcon,
} from "@primer/octicons-react";
import { lazy, Suspense, useId, useMemo, useState } from "react";
import { displayCell } from "../files/previews/model";
import type { ChartSelection, DatasetRow } from "./chart-data";
import type { FilterSeed } from "./model";
import {
  IndexPreparing,
  preparationPoll,
  type PendingPreparation,
} from "./preparation";

const DatasetCharts = lazy(() => import("./charts"));

type Address = {
  repo: Repository;
  rev: string;
  config: string;
  split: string;
};
type Index =
  | PendingPreparation
  | {
      state: "ready";
      commit: string;
      rows: number;
      converted_parquet: boolean;
      sharded?: boolean;
      columnar?: boolean;
      equality_field?: number | null;
      columns?: { id: number; name: string }[];
    };
type Page =
  | PendingPreparation
  | {
      commit: string;
      config: string;
      split: string;
      rows: DatasetRow[];
      next_offset: number | null;
      next_cursor?: string | null;
    };
type Selection =
  | { action: "rows" }
  | { action: "search"; query: string }
  | { action: "filter"; column: string; op: string; value: string };

const PAGE_SIZE = "25";
const MAX_COLUMNS = 40;
type Position = { offset: string } | { cursor: string };
const FIRST_PAGE: Position[] = [{ offset: "0" }];
const POLL = {
  interval: (data: Index | Page) =>
    "state" in data && data.state === "pending" ? preparationPoll(data) : null,
};
const OPERATORS = [
  ["eq", "Equals"],
  ["ne", "Does not equal"],
  ["lt", "Less than"],
  ["le", "At most"],
  ["gt", "Greater than"],
  ["ge", "At least"],
];

function Comparison({
  op,
  setOp,
  scalar = false,
}: {
  op: string;
  setOp: (op: string) => void;
  scalar?: boolean;
}) {
  const id = useId();
  return (
    <div className="grid min-w-28 flex-1 gap-1.5">
      <label htmlFor={id} className="text-xs font-medium">
        Comparison
      </label>
      <Select
        value={op}
        onValueChange={(next) => {
          if (next) setOp(next);
        }}
      >
        <SelectTrigger id={id} className="w-full">
          <SelectValue />
        </SelectTrigger>
        <SelectContent
          position="popper"
          align="start"
          className="border border-border"
        >
          <SelectGroup>
            {OPERATORS.slice(0, scalar ? 2 : undefined).map(
              ([value, label]) => (
                <SelectItem key={value} value={value}>
                  {label}
                </SelectItem>
              ),
            )}
          </SelectGroup>
        </SelectContent>
      </Select>
    </div>
  );
}

function FilterForm({
  columns,
  onApply,
  seed,
}: {
  columns: string[];
  onApply: (selection: Selection) => void;
  seed?: FilterSeed;
}) {
  const list = useId();
  const filterId = useId();
  const [kind, setKind] = useState<string>(seed?.kind ?? "text");
  const [op, setOp] = useState("eq");
  const [boolValue, setBoolValue] = useState("true");
  const [error, setError] = useState("");
  const scalar = kind === "boolean" || kind === "null";
  return (
    <form
      aria-label="Filter dataset rows"
      className="flex flex-wrap items-end gap-2 border-b bg-muted/30 px-3 py-3"
      onSubmit={(event) => {
        event.preventDefault();
        const values = new FormData(event.currentTarget);
        const column = String(values.get("column") ?? "");
        const input =
          kind === "boolean" ? boolValue : String(values.get("value") ?? "");
        const value =
          kind === "text"
            ? JSON.stringify(input)
            : kind === "null"
              ? "null"
              : input.trim();
        if (
          kind === "number" &&
          !/^-?(?:0|[1-9]\d*)(?:\.\d+)?(?:[eE][+-]?\d+)?$/.test(value)
        ) {
          setError("Enter a number, such as 42 or 0.5.");
          return;
        }
        setError("");
        onApply({ action: "filter", column, op, value });
      }}
    >
      <label className="grid min-w-28 flex-1 gap-1.5 text-xs font-medium">
        Column
        <Input
          name="column"
          list={list}
          required
          maxLength={256}
          placeholder="Column name"
          defaultValue={seed?.column}
        />
        <datalist id={list}>
          {columns.map((column) => (
            <option key={column} value={column} />
          ))}
        </datalist>
      </label>
      <div className="grid min-w-28 flex-1 gap-1.5">
        <label htmlFor={`${filterId}-type`} className="text-xs font-medium">
          Type
        </label>
        <Select
          value={kind}
          onValueChange={(type) => {
            if (!type) return;
            setKind(type);
            setError("");
            if (
              (type === "boolean" || type === "null") &&
              !["eq", "ne"].includes(op)
            )
              setOp("eq");
          }}
        >
          <SelectTrigger id={`${filterId}-type`} className="w-full">
            <SelectValue />
          </SelectTrigger>
          <SelectContent
            position="popper"
            align="start"
            className="border border-border"
          >
            <SelectGroup>
              <SelectItem value="text">Text</SelectItem>
              <SelectItem value="number">Number</SelectItem>
              <SelectItem value="boolean">Boolean</SelectItem>
              <SelectItem value="null">Null</SelectItem>
            </SelectGroup>
          </SelectContent>
        </Select>
      </div>
      <Comparison op={op} setOp={setOp} scalar={scalar} />
      {kind !== "null" &&
        (kind === "boolean" ? (
          <div className="grid min-w-28 flex-1 gap-1.5">
            <label htmlFor={`${filterId}-bool`} className="text-xs font-medium">
              Value
            </label>
            <Select
              value={boolValue}
              onValueChange={(next) => {
                if (next) setBoolValue(next);
              }}
            >
              <SelectTrigger id={`${filterId}-bool`} className="w-full">
                <SelectValue />
              </SelectTrigger>
              <SelectContent
                position="popper"
                align="start"
                className="border border-border"
              >
                <SelectGroup>
                  <SelectItem value="true">True</SelectItem>
                  <SelectItem value="false">False</SelectItem>
                </SelectGroup>
              </SelectContent>
            </Select>
          </div>
        ) : (
          <label className="grid min-w-28 flex-1 gap-1.5 text-xs font-medium">
            Value
            <Input
              key={kind}
              name="value"
              maxLength={4094}
              inputMode={kind === "number" ? "decimal" : undefined}
              required={kind === "number"}
              aria-invalid={!!error}
            />
          </label>
        ))}
      <Button type="submit" size="sm" variant="secondary">
        <CheckIcon /> Apply filter
      </Button>
      {error && (
        <p role="alert" className="w-full text-sm text-destructive">
          {error}
        </p>
      )}
    </form>
  );
}

function RowJson({ row }: { row: DatasetRow["row"] }) {
  return (
    <pre
      className="max-h-[65vh] overflow-auto rounded-md border bg-muted/40 p-3 text-xs"
      tabIndex={0}
      aria-label="Row JSON"
    >
      {JSON.stringify(row, null, 2)}
    </pre>
  );
}

function IntegerFilterForm({
  column,
  onApply,
}: {
  column: string;
  onApply: (selection: Selection) => void;
}) {
  const [error, setError] = useState("");
  const errorId = useId();
  const [op, setOp] = useState("eq");
  return (
    <form
      aria-label="Filter dataset rows"
      className="flex flex-wrap items-end gap-2 border-b bg-muted/30 px-3 py-3"
      onSubmit={(event) => {
        event.preventDefault();
        const value = String(
          new FormData(event.currentTarget).get("value") ?? "",
        ).trim();
        if (
          !/^-?\d{1,19}$/.test(value) ||
          BigInt.asIntN(64, BigInt(value)) !== BigInt(value)
        ) {
          setError("Enter a signed 64-bit integer.");
          return;
        }
        setError("");
        onApply({
          action: "filter",
          column,
          op,
          value: JSON.stringify(value),
        });
      }}
    >
      <Comparison op={op} setOp={setOp} />
      <label className="grid min-w-44 gap-1.5 text-xs font-medium">
        {column} {OPERATORS.find(([value]) => value === op)?.[1].toLowerCase()}
        <Input
          name="value"
          inputMode="text"
          maxLength={20}
          required
          aria-invalid={!!error}
          aria-describedby={error ? errorId : undefined}
          onChange={() => setError("")}
        />
      </label>
      <Button type="submit" size="sm" variant="secondary">
        <CheckIcon /> Apply filter
      </Button>
      {error && (
        <p
          id={errorId}
          role="alert"
          className="w-full text-sm text-destructive"
        >
          {error}
        </p>
      )}
    </form>
  );
}

function RowsTable({
  rows,
  columns,
}: {
  rows: DatasetRow[];
  columns: string[];
}) {
  return (
    <div
      className="data-grid-scroll"
      role="region"
      aria-label="Dataset table"
      tabIndex={0}
    >
      <table className="data-grid">
        <caption className="sr-only">Dataset rows</caption>
        <thead>
          <tr>
            <th className="data-row-number" scope="col">
              Row
            </th>
            {columns.map((column) => (
              <th key={column} scope="col" title={column}>
                {column}
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {rows.map(({ row_idx, row }) => (
            <tr key={row_idx}>
              <th className="data-row-number" scope="row">
                <Dialog>
                  <DialogTrigger asChild>
                    <Button
                      size="xs"
                      variant="ghost"
                      aria-label={`Inspect row ${(row_idx + 1).toLocaleString()}`}
                    >
                      {(row_idx + 1).toLocaleString()}
                      <EyeIcon className="text-muted-foreground" />
                    </Button>
                  </DialogTrigger>
                  <DialogContent
                    className="sm:max-w-2xl"
                    aria-describedby={undefined}
                  >
                    <DialogTitle>
                      Row {(row_idx + 1).toLocaleString()}
                    </DialogTitle>
                    <RowJson row={row} />
                  </DialogContent>
                </Dialog>
              </th>
              {columns.map((column) => (
                <td key={column}>
                  {!Object.hasOwn(row, column)
                    ? "—"
                    : row[column] === null
                      ? "NULL"
                      : displayCell(row[column])}
                </td>
              ))}
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

function ServerCounts({
  repo,
  rev,
  config,
  split,
  sharded,
  csrf,
}: Address & { sharded?: boolean; csrf: string }) {
  const mutation = useMutation(csrf, repo);
  const background = sharded && repo.can_admin && !repo.archived;
  const key = JSON.stringify(["dataset-sql", repo.id, rev, config, split]);
  const [job, setJob] = useState<string | null>(() => {
    if (!background) return null;
    try {
      return sessionStorage.getItem(key);
    } catch {
      return null;
    }
  });
  const remember = (id: string | null) => {
    setJob(id);
    try {
      if (id) sessionStorage.setItem(key, id);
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
    rows: Record<string, string | boolean | number | null>[] | null;
  }>(
    job
      ? endpoint(repo, `datasets/queries/${encodeURIComponent(job)}`)
      : request
        ? endpoint(repo, "datasets/sql", { rev, config, split, ...request })
        : null,
    repo.id,
    undefined,
    { interval: (result) => (result.state === "running" ? 5000 : null) },
  );
  const data = state.data?.commit === rev ? state.data : undefined;
  const names = Object.keys(data?.rows?.[0] ?? {});
  const running = data?.state === "running";
  return (
    <details className="border-b px-3 py-2 text-sm">
      <summary className="cursor-pointer font-medium">
        Server SQL · Whole-split counts
      </summary>
      <p className="mt-2 text-xs text-muted-foreground">
        {sharded
          ? "Count all rows or group by the indexed field. Select columns from data, filter, aggregate and sort. Use WHERE on the indexed field and LIMIT to keep scans small."
          : "Count all rows or use COUNT, MIN, MAX or SUM on one integer column with values from 0 to 511. You can filter that column with WHERE. For other queries, open the browser SQL workbench."}
      </p>
      <form
        className="mt-2 flex flex-wrap items-center gap-2"
        onSubmit={async (event) => {
          event.preventDefault();
          const form = new FormData(
            event.currentTarget,
            (event.nativeEvent as SubmitEvent).submitter,
          );
          const query = String(form.get("query") ?? "").trim();
          if (!query) return;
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
              remember(result.id);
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
        <Input
          name="query"
          aria-label="Server SQL"
          required
          maxLength={2048}
          className="font-mono"
          defaultValue="SELECT count(*) AS rows FROM data"
        />
        {sharded && (
          <label className="flex items-center gap-2 py-2 text-xs">
            <input type="checkbox" name="full" />
            Scan entire split (may read all matching files and take up to 5
            minutes)
          </label>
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
      </form>
      {background && (
        <p className="mt-2 text-xs text-muted-foreground">
          Background queries scan the full split and resume after interruption.
          Use COUNT or integer SUM, MIN or MAX with optional filters and no
          grouping.
        </p>
      )}
      {mutation.error && <p role="alert">{mutation.error}</p>}
      {(request || job) && (
        <Result state={state} timingLabel="Server SQL">
          {() =>
            running && job ? (
              <div role="status">
                Query running · {data?.checkpoints} checkpoints
                <Button
                  size="sm"
                  variant="outline"
                  disabled={mutation.pending}
                  onClick={async () => {
                    await mutation.run(
                      endpoint(
                        repo,
                        `datasets/queries/${encodeURIComponent(job)}`,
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
            ) : data?.rows ? (
              <div className="mt-2 max-h-64 overflow-auto">
                <table className="w-full text-right tabular-nums">
                  <caption className="py-1 text-left text-xs text-muted-foreground">
                    {data.source_rows.toLocaleString()} source rows · Crab
                    Server
                  </caption>
                  <thead>
                    <tr>
                      {names.map((name) => (
                        <th className="p-1" key={name}>
                          {name}
                        </th>
                      ))}
                    </tr>
                  </thead>
                  <tbody>
                    {data.rows.map((row, i) => (
                      <tr key={i} className="border-t">
                        {names.map((name) => (
                          <td className="p-1" key={name}>
                            {row[name]?.toLocaleString() ?? "null"}
                          </td>
                        ))}
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            ) : (
              <p role="alert">The index changed. Refresh the split.</p>
            )
          }
        </Result>
      )}
    </details>
  );
}

function RowBrowser({
  repo,
  rev,
  config,
  split,
  index,
  csrf,
  seed,
}: Address & {
  index: Extract<Index, { state: "ready" }>;
  csrf: string;
  seed?: FilterSeed;
}) {
  const [selection, setSelection] = useState<Selection>({ action: "rows" });
  const [offsets, setOffsets] = useState(FIRST_PAGE);
  const [projected, setProjected] = useState(
    () => index.columns?.slice(0, 4).map(({ id }) => id) ?? [],
  );
  const [query, setQuery] = useState("");
  const [searchError, setSearchError] = useState("");
  const [filterOpen, setFilterOpen] = useState(!!seed);
  const [view, setView] = useState<"table" | "charts">("table");
  const [chart, setChart] = useState<ChartSelection>({});
  const searchHelp = useId();
  const filterControls = useId();
  const { action, ...predicate } = selection;
  const selectors = { rev, config, split };
  const equality = index.columns?.find(({ id }) => id === index.equality_field);
  const state = useRequest<Page>(
    endpoint(repo, `datasets/${action}`, {
      ...selectors,
      ...predicate,
      ...offsets.at(-1),
      ...(projected.length ? { columns: projected.join(",") } : {}),
      length: PAGE_SIZE,
    }),
    repo.id,
    undefined,
    POLL,
  );
  const data = state.data;
  const page =
    data &&
    "commit" in data &&
    data.commit === rev &&
    data.config === config &&
    data.split === split
      ? data
      : undefined;
  const columns = useMemo(
    () =>
      index.columns
        ? index.columns
            .filter(({ id }) => projected.includes(id))
            .map(({ name }) => name)
        : [...new Set(page?.rows.flatMap(({ row }) => Object.keys(row)))],
    [index.columns, projected, page],
  );
  const visibleColumns = useMemo(
    () => columns.slice(0, MAX_COLUMNS),
    [columns],
  );
  const nextPage = page?.next_cursor
    ? { cursor: page.next_cursor }
    : page?.next_offset != null && !index.sharded
      ? { offset: String(page.next_offset) }
      : null;
  const apply = (next: Selection) => {
    if (
      JSON.stringify(next) === JSON.stringify(selection) &&
      offsets.length === 1
    )
      state.retry();
    setSelection(next);
    setOffsets(FIRST_PAGE);
  };

  return (
    <section className="min-w-0 rounded-lg border" aria-label="Indexed rows">
      <header className="flex flex-wrap items-center justify-between gap-2 border-b px-3 py-2">
        <div className="flex flex-wrap items-center gap-2.5">
          <ToggleGroup
            type="single"
            role="group"
            aria-label="Dataset result view"
            size="sm"
            variant="outline"
            spacing={0}
            value={view}
            onValueChange={(value) => {
              if (value === "table" || value === "charts") setView(value);
            }}
          >
            <ToggleGroupItem
              role="button"
              aria-checked={undefined}
              aria-pressed={view === "table"}
              value="table"
            >
              <TableIcon /> Table
            </ToggleGroupItem>
            <ToggleGroupItem
              role="button"
              aria-checked={undefined}
              aria-pressed={view === "charts"}
              value="charts"
            >
              <GraphIcon /> Charts
            </ToggleGroupItem>
          </ToggleGroup>
          <p className="text-xs text-muted-foreground tabular-nums sm:text-sm">
            {index.rows.toLocaleString()} {index.rows === 1 ? "row" : "rows"} in
            this split
          </p>
        </div>
        <div className="flex min-w-0 flex-wrap items-center gap-1.5">
          {!index.sharded && (
            <form
              role="search"
              aria-label="Search dataset rows"
              className="flex min-w-0 items-center gap-1.5"
              onSubmit={(event) => {
                event.preventDefault();
                const term = query.trim();
                if (
                  term &&
                  (Array.from(term).length < 3 ||
                    new TextEncoder().encode(term).length > 256)
                ) {
                  setSearchError(
                    "Enter at least 3 characters and at most 256 bytes.",
                  );
                  return;
                }
                setSearchError("");
                apply(
                  term ? { action: "search", query: term } : { action: "rows" },
                );
              }}
            >
              <Input
                type="search"
                placeholder="Search text"
                aria-label="Search rows"
                className="h-7 w-36 text-sm sm:w-48"
                maxLength={256}
                value={query}
                aria-invalid={!!searchError}
                aria-describedby={searchError ? searchHelp : undefined}
                onChange={(event) => {
                  setQuery(event.target.value);
                  setSearchError("");
                }}
              />
              <Button type="submit" size="sm" variant="outline">
                <SearchIcon /> Search
              </Button>
            </form>
          )}
          {index.columns && (
            <Popover>
              <PopoverTrigger asChild>
                <Button size="sm" variant="outline">
                  <ColumnsIcon /> Columns ({projected.length})
                </Button>
              </PopoverTrigger>
              <PopoverContent
                align="start"
                className="max-h-72 overflow-auto p-3"
              >
                <fieldset className="grid gap-2">
                  <legend className="mb-2 text-sm font-medium">
                    Columns to read
                  </legend>
                  {index.columns.map(({ id, name }) => (
                    <label
                      key={id}
                      className="flex items-start gap-2 break-all text-sm"
                    >
                      <input
                        type="checkbox"
                        className="mt-0.5 size-4 accent-primary"
                        checked={projected.includes(id)}
                        disabled={projected.length === 1 && projected[0] === id}
                        onChange={() => {
                          setProjected((current) =>
                            current.includes(id)
                              ? current.filter((column) => column !== id)
                              : [...current, id],
                          );
                          setOffsets(FIRST_PAGE);
                        }}
                      />
                      {name}
                    </label>
                  ))}
                </fieldset>
              </PopoverContent>
            </Popover>
          )}
          {(!index.sharded || equality) && (
            <Button
              size="sm"
              variant={filterOpen ? "secondary" : "outline"}
              aria-expanded={filterOpen}
              aria-controls={filterControls}
              onClick={() => setFilterOpen(!filterOpen)}
            >
              <FilterIcon /> Filter
            </Button>
          )}
          {index.converted_parquet && (
            <Button asChild size="sm" variant="outline">
              <a
                href={endpoint(repo, "datasets/parquet", selectors)}
                download="dataset.parquet"
              >
                <DownloadIcon /> Download Parquet
              </a>
            </Button>
          )}
        </div>
      </header>
      {(index.columnar || index.sharded) && (
        <ServerCounts
          key={JSON.stringify([repo.id, rev, config, split])}
          csrf={csrf}
          sharded={index.sharded}
          repo={repo}
          rev={rev}
          config={config}
          split={split}
        />
      )}
      {searchError && (
        <p
          className="border-b bg-destructive/5 px-3 py-1.5 text-sm text-destructive"
          id={searchHelp}
          role="alert"
        >
          {searchError}
        </p>
      )}
      <div id={filterControls} hidden={!filterOpen}>
        {equality ? (
          <IntegerFilterForm column={equality.name} onApply={apply} />
        ) : (
          !index.sharded && (
            <FilterForm
              columns={visibleColumns}
              seed={seed}
              onApply={(next) => {
                setQuery("");
                setSearchError("");
                apply(next);
              }}
            />
          )
        )}
      </div>
      {selection.action !== "rows" && (
        <div className="flex flex-wrap items-center gap-2 border-b bg-muted/30 px-3 py-2 text-sm">
          <span className="min-w-0 break-all">
            {selection.action === "search"
              ? `Search results for “${selection.query}”`
              : `${selection.column} ${OPERATORS.find(([operator]) => operator === selection.op)?.[1].toLowerCase()} ${selection.value}`}
          </span>
          <Button
            size="xs"
            variant="ghost"
            onClick={() => {
              setQuery("");
              setSearchError("");
              apply({ action: "rows" });
            }}
          >
            <XIcon /> Clear
          </Button>
        </div>
      )}
      <Result state={state} timingLabel="Dataset rows">
        {() =>
          page ? (
            <>
              {page.rows.length ? (
                view === "charts" ? (
                  <Suspense
                    fallback={
                      <Skeleton
                        className="m-3 h-44"
                        role="status"
                        aria-label="Loading charts"
                      />
                    }
                  >
                    <DatasetCharts
                      rows={page.rows}
                      columns={visibleColumns}
                      page={offsets.length}
                      selection={chart}
                      onChange={setChart}
                    />
                  </Suspense>
                ) : (
                  <RowsTable rows={page.rows} columns={visibleColumns} />
                )
              ) : (
                <p
                  className="px-3 py-6 text-sm text-muted-foreground"
                  role="status"
                >
                  {selection.action === "rows"
                    ? "This split has no rows."
                    : nextPage
                      ? "No matches in this range. Continue to the next range."
                      : offsets.length === 1
                        ? "No rows match. Try another search or filter."
                        : "No matches in the remaining rows."}
                </p>
              )}
            </>
          ) : data && "state" in data ? (
            <IndexPreparing
              repo={repo}
              rev={rev}
              config={config}
              split={split}
              csrf={csrf}
              job={data.job}
              onRetry={state.retry}
            />
          ) : (
            <p className="notice error" role="alert">
              The row response changed revisions. Try the request again.
            </p>
          )
        }
      </Result>
      {!!index.rows && (
        <footer className="flex flex-wrap items-center justify-between gap-2 border-t px-3 py-2 text-sm">
          <p role="status" className="text-muted-foreground">
            {page?.rows.length
              ? `Page ${offsets.length} · ${page.rows.length} shown`
              : ""}
            {columns.length > MAX_COLUMNS &&
              ` · First ${MAX_COLUMNS} columns shown.`}
          </p>
          <nav aria-label="Dataset row pages" className="flex flex-wrap gap-2">
            {selection.action === "rows" &&
              (index.columnar || index.sharded) && (
                <form
                  className="flex items-center gap-1"
                  onSubmit={(event) => {
                    event.preventDefault();
                    const row = Number(
                      new FormData(event.currentTarget).get("row"),
                    );
                    if (
                      Number.isSafeInteger(row) &&
                      row > 0 &&
                      row <= index.rows
                    )
                      setOffsets([{ offset: String(row - 1) }]);
                  }}
                >
                  <Input
                    aria-label="Row number"
                    name="row"
                    type="number"
                    min={1}
                    max={index.rows}
                    required
                    placeholder="Row"
                    className="h-8 w-32"
                  />
                  <Button size="sm" variant="outline" type="submit">
                    Go to row
                  </Button>
                </form>
              )}
            <Button
              variant="outline"
              size="sm"
              className="aria-disabled:opacity-50"
              aria-disabled={offsets.length === 1}
              onClick={() => {
                if (offsets.length > 1) setOffsets(offsets.slice(0, -1));
              }}
            >
              <ChevronLeftIcon /> Previous page
            </Button>
            <Button
              variant="outline"
              size="sm"
              className="aria-disabled:opacity-50"
              aria-disabled={nextPage === null}
              onClick={() => {
                if (nextPage !== null) setOffsets([...offsets, nextPage]);
              }}
            >
              Next page <ChevronRightIcon />
            </Button>
          </nav>
        </footer>
      )}
    </section>
  );
}

export function IndexedRows({
  repo,
  rev,
  config,
  split,
  csrf,
  seed,
}: Address & { csrf: string; seed?: FilterSeed }) {
  const state = useRequest<Index>(
    endpoint(repo, "datasets/index", { rev, config, split }),
    repo.id,
    undefined,
    POLL,
  );
  if (state.loading)
    return (
      <Skeleton
        className="h-24 w-full rounded-lg"
        role="status"
        aria-label="Checking dataset index"
      />
    );
  return (
    <Result state={state} timingLabel="Dataset index">
      {(index) =>
        index.state === "pending" ? (
          <IndexPreparing
            repo={repo}
            rev={rev}
            config={config}
            split={split}
            csrf={csrf}
            job={index.job}
            onRetry={state.retry}
          />
        ) : index.commit === rev ? (
          <RowBrowser
            repo={repo}
            rev={rev}
            config={config}
            split={split}
            index={index}
            csrf={csrf}
            seed={seed}
          />
        ) : (
          <p className="notice error" role="alert">
            The index response changed revisions. Select the split again.
          </p>
        )
      }
    </Result>
  );
}
