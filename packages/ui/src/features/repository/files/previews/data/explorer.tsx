import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from "@/components/ui/dialog";
import { FieldSelect } from "@/components/ui/field-select";
import { CopyButton } from "@/features/packages/copy-button";
import { serializeQueryResult } from "./query";
import { ListFilterPlusIcon } from "lucide-react";
import { SortControls } from "./sort-controls";
import {
  filterRows,
  operators,
  numericOrder,
  type RowFilter,
} from "./row-filters";
import { GridCell, useGrid } from "./grid-controls";
import { formatCount } from "@/lib/format";
import {
  type ReactNode,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import {
  SearchIcon,
  SortAscIcon,
  SortDescIcon,
  XIcon,
} from "@primer/octicons-react";
import { Button } from "@/components/ui/button";
import {
  InputGroup,
  InputGroupAddon,
  InputGroupButton,
  InputGroupInput,
} from "@/components/ui/input-group";
import { displayCell, type TableData } from "../model";

const PAGE_SIZE = 100;

export type Sort = { column: number; direction: "ascending" | "descending" };

function compareCells(
  left: unknown,
  right: unknown,
  direction: Sort["direction"],
) {
  if (left === null || left === undefined)
    return right === null || right === undefined ? 0 : 1;
  if (right === null || right === undefined) return -1;
  let order: number;
  if (typeof left === "bigint" && typeof right === "bigint")
    order = left < right ? -1 : left > right ? 1 : 0;
  else if (typeof left === "number" && typeof right === "number")
    order = left - right;
  else
    order = displayCell(left).localeCompare(displayCell(right), undefined, {
      numeric: true,
      sensitivity: "base",
    });
  return direction === "ascending" ? order : -order;
}

export function matchingRows(rows: TableData["rows"], query: string) {
  return filterRows(rows, { query, column: "all", match: "contains" });
}

export function useTableRows(
  data?: TableData,
  initial?: { search?: string; sort?: Sort },
  layoutKey?: string,
) {
  const grid = useGrid(data?.columns ?? [], 52, layoutKey);
  const [query, setQuery] = useState(initial?.search ?? "");
  const [column, setColumn] = useState("all");
  const [match, setMatch] = useState<RowFilter["match"]>("contains");
  const [filters, setFilters] = useState<RowFilter[]>([]);
  const checkNull = match === "null" || match === "present";
  const [page, setPage] = useState(0);
  const [sorts, setSorts] = useState<Sort[]>(
    initial?.sort ? [initial.sort] : [],
  );
  const sort = sorts[0];
  useEffect(() => {
    setColumn("all");
    setMatch("contains");
    setQuery(initial?.search ?? "");
    setPage(0);
    setSorts(initial?.sort ? [initial.sort] : []);
    setFilters([]);
  }, [data, initial]);
  const ordered = useMemo(() => {
    const rows = data?.rows ?? [];
    if (!sorts.length) return rows;
    // Mixed text columns retain their natural collation. Only use exact
    // arithmetic if every non-null cell in the column is numeric text.
    const numeric = sorts.map(({ column }) =>
      rows.every((row) => {
        const value = row[column];
        return (
          value == null ||
          (typeof value === "string" && numericOrder(value, "0") !== undefined)
        );
      }),
    );
    return [...rows].sort((left, right) => {
      for (const [i, { column, direction }] of sorts.entries()) {
        const a = left[column],
          b = right[column];
        const delta =
          numeric[i] && typeof a === "string" && typeof b === "string"
            ? (numericOrder(a, b) ?? 0) * (direction === "ascending" ? 1 : -1)
            : compareCells(a, b, direction);
        if (delta) return delta;
      }
      return 0;
    });
  }, [data, sorts]);
  // Only the grid paginates. Charts and downloads consume every matching row.
  const kept = useMemo(
    () => filters.reduce(filterRows, ordered),
    [filters, ordered],
  );
  const filtered = useMemo(
    () => filterRows(kept, { column, match, query }),
    [kept, column, match, query],
  );
  const editing = !!(match === "equals" ? query : query.trim()) || checkNull;
  const invalid =
    (match === "above" || match === "below") &&
    editing &&
    numericOrder(query.trim(), "0") === undefined;
  return {
    grid,
    column,
    setColumn,
    match,
    setMatch,
    checkNull,
    filters,
    editing,
    invalid,
    keep() {
      setFilters([
        ...filters,
        { column, match, query: checkNull ? "" : query },
      ]);
      setQuery("");
      setColumn("all");
      setMatch("contains");
      setPage(0);
    },
    remove(index: number) {
      setFilters(filters.filter((_, i) => i !== index));
      setPage(0);
    },
    reset() {
      setQuery("");
      setColumn("all");
      setMatch("contains");
      setPage(0);
      setSorts([]);
      setFilters([]);
    },
    query,
    setQuery(value: string) {
      setQuery(value);
      setPage(0);
    },
    sort,
    sorts,
    updateSort(next: Sort[]) {
      setSorts(next);
      setPage(0);
    },
    page,
    setPage,
    ordered,
    filtered,
    searching: editing || filters.length > 0,
  };
}

export type TableRows = ReturnType<typeof useTableRows>;

export function DataTable({
  data,
  name,
  tableTools,
  layoutKey,
}: {
  layoutKey?: string;
  tableTools?: boolean;
  data: TableData;
  name: string;
}) {
  const state = useTableRows(data, undefined, layoutKey);
  return (
    <DataExplorer
      tableTools={tableTools}
      data={data}
      name={name}
      state={state}
    />
  );
}

export function DataExplorer({
  data,
  name,
  state,
  children,
  server,
  tableTools,
}: {
  tableTools?: boolean;
  server?: boolean;
  data: TableData;
  name: string;
  state: TableRows;
  children?: ReactNode;
}) {
  const {
    query,
    setQuery,
    filtered,
    searching,
    column,
    setColumn,
    match,
    setMatch,
    checkNull,
    setPage,
    sort,
    reset,
  } = state;
  const search = useRef<HTMLInputElement>(null);
  if (!data.columns.length)
    return (
      <div className="file-preview-notice" role="status">
        No tabular records were found in this file.
      </div>
    );
  return (
    <section className="data-explorer" aria-label={`${name} data explorer`}>
      <header
        className="data-explorer-toolbar"
        data-table-tools={tableTools}
        data-searching={searching}
      >
        {tableTools && (
          <>
            <FieldSelect
              label="Filter column"
              className="max-w-48"
              options={[
                { value: "all", label: "All columns" },
                ...data.columns.map((label, index) => ({
                  value: String(index),
                  label,
                })),
              ]}
              value={column}
              onValueChange={(value) => {
                setColumn(value);
                if (value === "all") setMatch("contains");
                setPage(0);
              }}
            />
            {column !== "all" && (
              <FieldSelect
                label="Match values"
                options={operators}
                value={match}
                onValueChange={(value) => {
                  setMatch(value as RowFilter["match"]);
                  setPage(0);
                }}
              />
            )}
          </>
        )}
        {!checkNull && (
          <InputGroup className="data-search">
            <InputGroupInput
              ref={search}
              aria-label="Search rows"
              type="search"
              value={query}
              placeholder={tableTools ? "Filter rows" : "Search loaded rows"}
              onChange={(event) => setQuery(event.target.value)}
            />
            <InputGroupAddon>
              <SearchIcon aria-hidden="true" />
            </InputGroupAddon>
            {query && (
              <InputGroupAddon align="inline-end">
                <InputGroupButton
                  size="icon-xs"
                  aria-label="Clear search"
                  onClick={() => {
                    setQuery("");
                    search.current?.focus();
                  }}
                >
                  <XIcon />
                </InputGroupButton>
              </InputGroupAddon>
            )}
          </InputGroup>
        )}
        {tableTools && state.editing && !state.invalid && (
          <Button
            size="sm"
            variant="outline"
            title="Keep this condition and add another"
            onClick={state.keep}
          >
            <ListFilterPlusIcon />
            Keep filter
          </Button>
        )}
        {tableTools &&
          !!(sort || query || column !== "all" || state.filters.length) && (
            <Button size="sm" variant="ghost" onClick={reset}>
              Reset
            </Button>
          )}
        <div className="grid-summary flex flex-wrap items-center justify-between gap-2">
          <span className="muted text-sm tabular-nums" role="status">
            {searching &&
              `${filtered.length.toLocaleString()} ${tableTools ? "of" : "matching ·"} `}
            {data.rows.length.toLocaleString()} loaded
            {data.totalRows !== data.rows.length
              ? ` · ${data.totalRows.toLocaleString()} total`
              : ""}
            {" · "}
            {formatCount(data.columns.length, "column")}
          </span>
          {tableTools && filtered.length > 0 && (
            <CopyButton
              size="sm"
              label="Copy CSV"
              value={() =>
                serializeQueryResult({ ...data, rows: filtered }, "csv")
              }
            />
          )}
          {tableTools && (
            <SortControls
              columns={data.columns}
              sorts={state.sorts}
              update={state.updateSort}
            />
          )}
          {!children && state.grid.tools}
        </div>
        {tableTools && state.filters.length > 0 && (
          <div
            role="group"
            aria-label="Applied filters"
            className="flex w-full min-w-0 flex-wrap items-center gap-1.5"
          >
            <span className="text-xs text-muted-foreground">Match all</span>
            {state.filters.map((rule, i) => {
              const text = [
                rule.column === "all"
                  ? "Any"
                  : data.columns[Number(rule.column)],
                operators[rule.match].toLowerCase(),
                rule.query,
              ]
                .join(" ")
                .trim();
              return (
                <Button
                  key={i}
                  size="xs"
                  variant="secondary"
                  className="min-w-0 max-w-full"
                  title={text}
                  aria-label={"Remove filter " + text}
                  onClick={() => state.remove(i)}
                >
                  <span className="truncate">{text}</span>
                  <XIcon />
                </Button>
              );
            })}
          </div>
        )}
      </header>
      {state.invalid ? (
        <p role="alert" className="p-3 text-sm text-destructive">
          Enter an integer or decimal without separators.
        </p>
      ) : searching && !filtered.length ? (
        <p className="m-0 px-3 py-6 text-center text-sm text-muted-foreground">
          No loaded rows match this search.
        </p>
      ) : (
        (children ?? (
          <TableGrid
            tableTools={tableTools}
            data={data}
            name={name}
            state={state}
            server={server}
          />
        ))
      )}
    </section>
  );
}

function TableGrid({
  tableTools,
  server,
  data,
  name,
  state,
}: {
  data: TableData;
  name: string;
  state: TableRows;
  tableTools?: boolean;
  server?: boolean;
}) {
  const { grid, sort, sorts, page, setPage, filtered, searching, query } =
    state;
  const [pageSize, setPageSize] = useState(PAGE_SIZE);
  const pages = Math.max(1, Math.ceil(filtered.length / pageSize));
  const current = Math.min(page, pages - 1);
  const scroll = useRef<HTMLDivElement>(null);
  // The grid stays mounted across pages. Reset only its vertical position.
  useLayoutEffect(() => {
    if (scroll.current) scroll.current.scrollTop = 0;
  }, [
    current,
    data,
    query,
    sorts,
    state.column,
    state.match,
    state.filters,
    pageSize,
  ]);
  const start = current * pageSize;
  const rows = filtered.slice(start, start + pageSize);
  const summary =
    pages > 1
      ? `Showing ${(start + 1).toLocaleString()}–${(start + rows.length).toLocaleString()} of ${filtered.length.toLocaleString()}`
      : searching
        ? "All matching rows are shown."
        : "All loaded rows are shown.";
  return (
    <>
      <div ref={scroll} className="data-grid-scroll" tabIndex={0}>
        <table {...grid.table}>
          <caption className="sr-only">{name}</caption>
          <thead>
            <tr>
              <th
                style={grid.style(-1)}
                className="data-row-number"
                scope="col"
              >
                #
              </th>
              {grid.indices.map((columnIndex) => {
                const column = data.columns[columnIndex];
                const rank = sorts.findIndex((s) => s.column === columnIndex);
                const rule = sorts[rank];
                return (
                  <th
                    style={grid.style(columnIndex)}
                    aria-label={column}
                    aria-sort={
                      sort?.column === columnIndex ? sort.direction : "none"
                    }
                    key={`${column}:${columnIndex}`}
                    scope="col"
                  >
                    <Button
                      className="data-sort"
                      variant="ghost"
                      size="xs"
                      onClick={(event) => {
                        const next: Sort = {
                          column: columnIndex,
                          direction:
                            rule?.direction === "ascending"
                              ? "descending"
                              : "ascending",
                        };
                        if (tableTools && event.shiftKey)
                          state.updateSort(
                            rule
                              ? sorts.map((s) => (s === rule ? next : s))
                              : [...sorts, next],
                          );
                        else state.updateSort([next]);
                      }}
                    >
                      <span title={column}>{column}</span>
                      {rule &&
                        (rule.direction === "ascending" ? (
                          <SortAscIcon data-icon="inline-end" />
                        ) : (
                          <SortDescIcon data-icon="inline-end" />
                        ))}
                      {rule && sorts.length > 1 && (
                        <span className="text-xs text-info">{rank + 1}</span>
                      )}
                    </Button>
                    {grid.handle(columnIndex)}
                  </th>
                );
              })}
            </tr>
          </thead>
          <tbody>
            {rows.map((row, rowIndex) => (
              <tr key={start + rowIndex}>
                <th className="data-row-number" scope="row">
                  {tableTools ? (
                    <RowDetails
                      columns={data.columns}
                      row={row}
                      number={start + rowIndex + 1}
                    />
                  ) : (
                    start + rowIndex + 1
                  )}
                </th>
                {grid.indices.map((i, pos) => (
                  <GridCell
                    key={i}
                    first={pos === 0 && rowIndex === 0}
                    style={grid.style(i)}
                    value={row[i]}
                    text={
                      tableTools && row[i] == null
                        ? "NULL"
                        : server &&
                            typeof row[i] === "number" &&
                            Number.isInteger(row[i])
                          ? row[i].toLocaleString()
                          : undefined
                    }
                  />
                ))}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      <footer className="data-explorer-footer">
        <span className="muted">{data.note ?? summary}</span>
        {tableTools && filtered.length > 25 && (
          <FieldSelect
            label="Rows per page"
            value={String(pageSize)}
            options={{ 25: "25 rows", 50: "50 rows", 100: "100 rows" }}
            onValueChange={(v) => {
              setPageSize(Number(v));
              setPage(0);
            }}
          />
        )}
        {pages > 1 && (
          <div className="data-pagination">
            <Button
              variant="outline"
              disabled={current === 0}
              onClick={() => setPage(current - 1)}
            >
              Previous
            </Button>
            <span>
              Page {current + 1} of {pages}
            </span>
            <Button
              variant="outline"
              disabled={current + 1 === pages}
              onClick={() => setPage(current + 1)}
            >
              Next
            </Button>
          </div>
        )}
      </footer>
    </>
  );
}

function RowDetails({
  columns,
  row,
  number,
}: {
  columns: string[];
  row: unknown[];
  number: number;
}) {
  return (
    <Dialog>
      <DialogTrigger asChild>
        <Button
          variant="ghost"
          size="xs"
          className="font-mono text-info"
          aria-label={`Inspect row ${number}`}
        >
          {number}
        </Button>
      </DialogTrigger>
      <DialogContent className="max-h-[90dvh] grid-cols-1 grid-rows-[auto_minmax(0,1fr)] sm:max-w-xl">
        <DialogHeader>
          <DialogTitle className="text-lg font-semibold">
            Row {number}
          </DialogTitle>
          <DialogDescription className="m-0">
            {columns.length} {columns.length === 1 ? "column" : "columns"} in
            the current view
          </DialogDescription>
        </DialogHeader>
        <RowFields columns={columns} row={row} />
      </DialogContent>
    </Dialog>
  );
}

function RowFields({ columns, row }: { columns: string[]; row: unknown[] }) {
  return (
    <dl className="divide-y overflow-auto rounded-md border">
      {columns.map((name, i) => (
        <div key={i} className="px-3 py-2 wrap-anywhere">
          <dt className="text-xs font-medium text-muted-foreground">{name}</dt>
          <dd className="flex items-start justify-between gap-2 font-mono text-sm whitespace-pre-wrap">
            {row[i] == null ? (
              <i className="text-muted-foreground">NULL</i>
            ) : (
              <span>{displayCell(row[i])}</span>
            )}
            {row[i] != null && (
              <CopyButton
                className="-mt-3"
                variant="ghost"
                size="icon-sm"
                label={`Copy ${name}`}
                value={displayCell(row[i])}
              />
            )}
          </dd>
        </div>
      ))}
    </dl>
  );
}
