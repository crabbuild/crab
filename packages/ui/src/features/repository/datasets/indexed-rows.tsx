import { Checkbox } from "@/components/ui/checkbox";
import { Label } from "@/components/ui/label";
import { useGrid } from "../files/previews/data/grid-controls";
import { Analysis } from "./analysis";
import { continuation, type Position, type RowPage } from "./selection";
import { Exports } from "./exports";
import type { EditTarget } from "./edit";
import { FilterForm, IntegerFilterForm } from "./filter-form";
import { ServerSql } from "./sql";
import { Result } from "@/components/request/result";
import { Button } from "@/components/ui/button";
import {
  matchesChart,
  readChartSelection,
} from "../files/previews/data/sql-chart";
import { MediaGallery, media } from "./media";
import { RowsTable } from "./grid";
import {
  OPERATORS,
  restored,
  rowRequest,
  sortedSql,
  type Condition,
  type Selection,
  type Sort,
} from "./filters";
import { pinned, ViewTools, type StudioView } from "./views";
import type { Ready } from "./profile";
import { Input } from "@/components/ui/input";
import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover";
import { Skeleton } from "@/components/ui/skeleton";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { endpoint, requestExactIntegers, useRequest } from "@/lib/api";
import { formatCount } from "@/lib/format";
import {
  ChevronLeftIcon,
  ChevronRightIcon,
  ColumnsIcon,
  DownloadIcon,
  FilterIcon,
  GraphIcon,
  SearchIcon,
  TableIcon,
  XIcon,
} from "@primer/octicons-react";
import { lazy, Suspense, useId, useMemo, useState } from "react";
import { chartSettings, type ChartSelection } from "./chart-data";
import { classNameFor, type DatasetSplit, type FilterSeed } from "./model";
import {
  IndexPreparing,
  preparationPoll,
  type PendingPreparation,
} from "./preparation";

const DatasetCharts = lazy(() => import("./charts"));

type Address = StudioView & { edit?: EditTarget; params: URLSearchParams };
export type Index =
  | PendingPreparation
  | {
      state: "ready";
      commit: string;
      rows: number;
      converted_parquet: boolean;
      converted_bytes?: number;
      sharded?: boolean;
      lance?: DatasetSplit["lance"];
      columnar?: boolean;
      equality_field?: number | null;
      columns?: {
        id: number;
        name: string;
        indexed?: boolean;
        type?: string;
      }[];
    };
type Page = PendingPreparation | RowPage;
const PAGE_SIZE = 25;
const MAX_COLUMNS = 40;

const FIRST_PAGE: Position[] = [{ offset: "0" }];
const POLL = {
  interval: (data: Index | Page) =>
    "state" in data && data.state === "pending" ? preparationPoll(data) : null,
};
function RowBrowser({
  profile,
  initialSelection,
  account,
  params,
  repo,
  rev,
  config,
  split,
  index,
  csrf,
  seed,
  edit,
}: Address & {
  profile?: Ready;
  initialSelection: Selection;
  index: Extract<Index, { state: "ready" }>;
  csrf: string;
  seed?: FilterSeed;
}) {
  const studio = { repo, rev, config, split, account };
  const [selection, setSelection] = useState<Selection>(initialSelection);
  const order =
    !index.lance && initialSelection.action !== "search" && params.get("sort");
  const [sort, setSort] = useState<Sort | undefined>(
    order
      ? { column: order, descending: params.get("desc") === "1" }
      : undefined,
  );
  const [adding, setAdding] = useState(false);
  const [initial, setInitial] = useState(() => {
    const row = Number(params.get("row"));
    return Number.isSafeInteger(row) && row > 0 && row <= index.rows
      ? row - 1
      : undefined;
  });
  const [offsets, setOffsets] = useState<Position[]>(() => {
    const offset = params.has("chart") ? Number(params.get("offset")) : 0;
    if (Number.isSafeInteger(offset) && offset > 0 && offset < index.rows)
      return [{ offset: String(offset) }];
    return initial === undefined ? FIRST_PAGE : [{ offset: String(initial) }];
  });
  const [projected, setProjected] = useState(() => {
    const ids = params.get("columns")?.split(",").map(Number);
    if (
      ids?.length &&
      ids.every((id) => index.columns?.some((c) => c.id === id))
    )
      return ids;
    return index.columns?.slice(0, 4).map(({ id }) => id) ?? [];
  });
  const [query, setQuery] = useState(
    selection.action === "search" ? selection.query : "",
  );
  const [searchError, setSearchError] = useState("");
  const [filterOpen, setFilterOpen] = useState(!!seed);
  const [requested, setView] = useState<"table" | "charts" | "gallery">();
  const [incoming] = useState(() => readChartSelection(params));
  const [chart, setChart] = useState<ChartSelection>(incoming ?? {});
  const searchHelp = useId();
  const filterControls = useId();
  const { action, ...predicate } = rowRequest(selection, sort);
  const selectors = { rev, config, split };
  const projection = projected.length ? projected.join(",") : undefined;
  const indexed =
    index.columns?.filter((c) => c.indexed).map((c) => c.name) ?? [];
  const equality = index.columns?.find(({ id }) => id === index.equality_field);
  const state = useRequest<Page>(
    endpoint(repo, `datasets/${action}`, {
      ...selectors,
      ...predicate,
      ...offsets.at(-1),
      ...(projected.length ? { columns: projected.join(",") } : {}),
      length: String(PAGE_SIZE),
    }),
    repo.id,
    requestExactIntegers<Page>,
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
  const grid = useGrid(
    visibleColumns,
    88,
    JSON.stringify(["crab:dataset-grid", account, repo.id, rev, config, split]),
  );
  const assets = useMemo(
    () =>
      page?.rows.some(({ row }) =>
        visibleColumns.some((column) => media(row[column])),
      ),
    [page, visibleColumns],
  );
  const settings = useMemo(
    () =>
      (requested === "charts" || (!requested && incoming)) && page
        ? chartSettings(page.rows, visibleColumns, chart)
        : undefined,
    [requested, incoming, page, visibleColumns, chart],
  );
  const invalid =
    !requested &&
    params.has("chart") &&
    !!page &&
    (!incoming ||
      !settings ||
      !page.rows.length ||
      !matchesChart(incoming, settings));
  const view = requested ?? (incoming && !invalid ? "charts" : "table");
  const activeChart =
    view === "charts" && page?.rows.length ? settings?.current : undefined;
  // Shard cursors expire. A pinned chart can seek to its first source row instead.
  const position = offsets.at(-1)!;
  const offset =
    "offset" in position
      ? position.offset
      : String(page?.rows[0]?.row_idx ?? 0);
  // A shared link has no paging history. Only plain aligned offsets can
  // step back by page size. Filter and shard boundaries depend on the scan.
  const first = offsets[0];
  const start = "offset" in first ? Number(first.offset) : 0;
  const numbered =
    !start || (!index.sharded && action === "rows" && start % PAGE_SIZE === 0);
  const pageLabel = numbered
    ? "Page " + (start / PAGE_SIZE + offsets.length).toLocaleString()
    : sort
      ? "From result " + (Number(offset) + 1).toLocaleString()
      : "From row " +
        ((page?.rows[0]?.row_idx ?? Number(offset)) + 1).toLocaleString();
  const atStart = offsets.length === 1 && start === 0;
  const nextPage = page ? continuation(page) : null;
  const apply = (next: Selection) => {
    if (JSON.stringify(next) === JSON.stringify(selection) && atStart)
      state.retry();
    if (next.action === "search") setSort(undefined);
    setInitial(undefined);
    setAdding(false);
    setSelection(next);
    setOffsets(FIRST_PAGE);
  };

  function filter(conditions: Condition[]) {
    const prior =
      selection.action === "filter" && adding ? selection.conditions : [];
    if (prior.length + conditions.length > 8) {
      setSearchError("Use up to eight conditions.");
      return;
    }
    setQuery("");
    setSearchError("");
    apply({ action: "filter", conditions: [...prior, ...conditions] });
  }
  const onApply = (next: Selection) => {
    if (next.action === "filter") filter(next.conditions);
  };
  const viewParams = {
    criteria:
      selection.action === "filter"
        ? JSON.stringify(selection.conditions)
        : undefined,
    search: selection.action === "search" ? selection.query : undefined,
    sort: sort?.column,
    desc: sort?.descending ? "1" : undefined,
    columns: projection,
    offset: activeChart && offset !== "0" ? offset : undefined,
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
              if (
                value === "table" ||
                value === "charts" ||
                value === "gallery"
              ) {
                if (invalid) setChart({});
                setView(value);
              }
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
            {(assets || view === "gallery") && (
              <ToggleGroupItem
                role="button"
                aria-checked={undefined}
                aria-pressed={view === "gallery"}
                value="gallery"
              >
                Gallery
              </ToggleGroupItem>
            )}
          </ToggleGroup>
          <p className="m-0 text-xs text-muted-foreground tabular-nums sm:text-sm">
            {formatCount(index.rows, "row")} in this split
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
                    <Label
                      key={id}
                      className="flex items-start gap-2 break-all text-sm"
                    >
                      <Checkbox
                        className="mt-0.5"
                        checked={projected.includes(id)}
                        disabled={projected.length === 1 && projected[0] === id}
                        onCheckedChange={(checked) => {
                          setProjected((current) =>
                            checked === true
                              ? [...current, id]
                              : current.filter((column) => column !== id),
                          );
                          setOffsets(FIRST_PAGE);
                        }}
                      />
                      {name}
                    </Label>
                  ))}
                </fieldset>
              </PopoverContent>
            </Popover>
          )}
          {(!index.sharded || equality || indexed.length > 0) && (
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
          {view === "table" && visibleColumns.length > 0 && grid.tools}
          <ViewTools
            view={studio}
            params={viewParams}
            chart={
              activeChart
                ? {
                    chart: activeChart.kind,
                    x: activeChart.x,
                    y: activeChart.y,
                    group: activeChart.group,
                    aggregate: activeChart.aggregate,
                    search: viewParams.search,
                    sort: viewParams.sort,
                    desc: viewParams.desc,
                  }
                : undefined
            }
          />
          {page && (
            <Analysis
              csrf={csrf}
              key={JSON.stringify([selection, sort, projection, offset])}
              view={studio}
              page={page}
              selection={selection}
              sort={sort}
              columns={projection}
            />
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
        <ServerSql
          account={account}
          key={JSON.stringify([repo.id, rev, config, split])}
          csrf={csrf}
          sharded={index.sharded}
          repo={repo}
          rev={rev}
          config={config}
          split={split}
        />
      )}
      {!index.lance && repo.can_admin && !repo.archived && (
        <Exports view={studio} rows={index.rows} csrf={csrf} />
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
        {equality && indexed.length <= 1 ? (
          <IntegerFilterForm column={equality.name} onApply={onApply} />
        ) : (
          (!index.sharded || indexed.length > 0) && (
            <>
              {!index.sharded && (
                <p className="m-0 px-3 pt-2 text-xs text-muted-foreground">
                  Use a JSON pointer for nested fields, such as
                  /metadata/language.
                </p>
              )}
              <FilterForm
                columns={
                  index.sharded
                    ? indexed
                    : Array.from(
                        new Set([
                          ...visibleColumns,
                          ...(profile?.columns.map((c) => c.name) ?? []),
                        ]),
                      )
                }
                seed={seed}
                onApply={onApply}
              />
            </>
          )
        )}
      </div>
      {(selection.action !== "rows" || sort) && (
        <div className="flex flex-wrap items-center gap-2 border-b bg-muted/30 px-3 py-2 text-sm">
          {selection.action === "search" && (
            <span className="break-all">
              Search results for “{selection.query}” · Clear search to sort
            </span>
          )}
          {selection.action === "filter" && (
            <>
              {selection.conditions.map((c, i) => (
                <span
                  key={i}
                  className="min-w-0 break-all rounded border px-2 py-1"
                >
                  {i > 0 && "AND "}
                  {c.column}{" "}
                  {OPERATORS.find(
                    ([operator]) => operator === c.op,
                  )?.[1].toLowerCase()}{" "}
                  {classNameFor(
                    profile?.class_names,
                    c.column,
                    Number(c.value),
                  ) ?? c.value}
                  <Button
                    size="icon-xs"
                    variant="ghost"
                    aria-label={`Remove condition ${i + 1}`}
                    onClick={() => {
                      const conditions = selection.conditions.filter(
                        (_, j) => i !== j,
                      );
                      apply(
                        conditions.length
                          ? { action: "filter", conditions }
                          : { action: "rows" },
                      );
                    }}
                  >
                    <XIcon />
                  </Button>
                </span>
              ))}
              {selection.conditions.length < 8 && (
                <Button
                  size="xs"
                  variant="outline"
                  aria-pressed={adding}
                  onClick={() => {
                    setAdding(!adding);
                    setFilterOpen(true);
                  }}
                >
                  {adding ? "Adding AND condition" : "Add condition"}
                </Button>
              )}
            </>
          )}
          {sort && (
            <span className="min-w-0 wrap-anywhere">
              Sorted by {sort.column} {sort.descending ? "↓" : "↑"}
            </span>
          )}
          <Button
            size="xs"
            variant="ghost"
            onClick={() => {
              setQuery("");
              setSearchError("");
              setSort(undefined);
              apply({ action: "rows" });
            }}
          >
            <XIcon />
            Clear
          </Button>
        </div>
      )}
      {invalid && (
        <p className="m-0 border-b bg-muted p-3 text-sm" role="status">
          Shared chart settings are unavailable for these rows. Showing the
          table.
        </p>
      )}
      {profile && view === "table" && (
        <p className="m-0 border-b px-3 py-2 text-xs text-muted-foreground">
          Column summaries · full split
          {index.sharded ? " · indexed fields only" : ""}
          {index.sharded || index.columnar ? " · sort opens a SQL draft" : ""}
        </p>
      )}
      <Result state={state} timingLabel="Dataset rows">
        {() =>
          page ? (
            <>
              {page.rows.length ? (
                view === "gallery" ? (
                  <MediaGallery
                    key={JSON.stringify([selection, offset, projection, sort])}
                    rows={page.rows}
                    columns={visibleColumns}
                    projection={projection}
                    view={studio}
                  />
                ) : view === "charts" ? (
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
                      pageLabel={pageLabel}
                      settings={settings}
                      selection={chart}
                      onChange={(next) => {
                        setView("charts");
                        setChart(next);
                      }}
                    />
                  </Suspense>
                ) : (
                  <RowsTable
                    grid={grid}
                    searchCsrf={index.sharded ? undefined : csrf}
                    edit={edit}
                    rows={page.rows}
                    columns={visibleColumns}
                    view={studio}
                    profile={profile}
                    initial={initial}
                    projection={projection}
                    sort={sort}
                    filter={filter}
                    declared={index.columns}
                    onSort={
                      selection.action === "search" || index.lance
                        ? undefined
                        : (next) => {
                            setSort(next);
                            apply(selection);
                          }
                    }
                    sqlSort={
                      index.columnar || index.sharded || index.lance
                        ? (name, desc) =>
                            pinned(studio, {
                              panel: "sql",
                              engine:
                                index.sharded || index.lance
                                  ? "server"
                                  : "browser",
                              sql: sortedSql(
                                selection,
                                name,
                                desc,
                                !!index.sharded,
                              ),
                            })
                        : undefined
                    }
                  />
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
                      : atStart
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
          <p role="status" className="m-0 text-muted-foreground">
            {!!page?.rows.length && (
              <>
                {pageLabel} ·{" "}
                {action === "rows" && !index.sharded && numbered
                  ? `${(Number(offset) + 1).toLocaleString()}–${(Number(offset) + page.rows.length).toLocaleString()} of ${index.rows.toLocaleString()}`
                  : `${page.rows.length} shown`}
              </>
            )}
            {columns.length > MAX_COLUMNS &&
              ` · First ${MAX_COLUMNS} columns shown.`}
          </p>
          <nav
            aria-label="Dataset row pages"
            className="flex flex-wrap items-center gap-2 max-sm:w-full"
          >
            {selection.action === "rows" && !sort && (
              <form
                className="flex items-center gap-2 max-sm:w-full"
                onSubmit={(event) => {
                  event.preventDefault();
                  const row = Number(
                    new FormData(event.currentTarget).get("row"),
                  );
                  if (Number.isSafeInteger(row) && row > 0 && row <= index.rows)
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
                  className="h-7 w-32 max-sm:flex-1"
                />
                <Button size="sm" variant="outline" type="submit">
                  Go to row
                </Button>
              </form>
            )}
            <div className="flex gap-2 max-sm:w-full max-sm:[&>button]:flex-1">
              <Button
                variant="outline"
                size="sm"
                className="aria-disabled:opacity-50"
                aria-disabled={atStart}
                onClick={() => {
                  if (offsets.length > 1) setOffsets(offsets.slice(0, -1));
                  else if (numbered && start > PAGE_SIZE)
                    setOffsets([{ offset: String(start - PAGE_SIZE) }]);
                  else if (!atStart) setOffsets(FIRST_PAGE);
                }}
              >
                <ChevronLeftIcon />{" "}
                {offsets.length === 1 && !numbered
                  ? "Back to start"
                  : "Previous page"}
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
            </div>
          </nav>
        </footer>
      )}
    </section>
  );
}

export function useSplitIndex(
  repo: StudioView["repo"],
  rev: string,
  selected?: DatasetSplit,
) {
  const { config, split } = selected ?? {};
  const selectors = { rev, config, split };
  const state = useRequest<Index>(
    selected ? endpoint(repo, "datasets/index", selectors) : null,
    repo.id,
    undefined,
    POLL,
  );
  const ready = state.data?.state === "ready" && state.data.commit === rev;
  const { data: summary } = useRequest<Ready | PendingPreparation>(
    ready && !selected?.lance
      ? endpoint(repo, "datasets/profile", selectors)
      : null,
    repo.id,
  );
  const profile =
    summary?.state === "ready" &&
    summary.commit === rev &&
    summary.config === config &&
    summary.split === split
      ? summary
      : undefined;
  return { state, profile };
}

export function IndexedRows({
  indexState: { state, profile },
  account,
  params,
  repo,
  rev,
  config,
  split,
  csrf,
  seed,
  edit,
}: Address & {
  csrf: string;
  seed?: FilterSeed;
  indexState: ReturnType<typeof useSplitIndex>;
}) {
  let initialSelection: Selection;
  try {
    initialSelection = restored(params);
  } catch {
    return (
      <p className="notice" role="alert">
        Invalid saved filters. Open Rows to reset the selection.
      </p>
    );
  }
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
            profile={profile}
            edit={edit}
            initialSelection={initialSelection}
            account={account}
            params={params}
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
