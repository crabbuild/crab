import { GridCell, type useGrid } from "../files/previews/data/grid-controls";
import { EditRow, type EditTarget } from "./edit";
import { DatasetValue } from "./media";
import { useRef, useState } from "react";
import {
  ArrowDownIcon,
  ArrowUpIcon,
  EyeIcon,
  XIcon,
} from "@primer/octicons-react";
import { Button } from "@/components/ui/button";
import { Link } from "@/components/navigation/link";
import { displayCell } from "../files/previews/model";
import type { DatasetRow } from "./chart-data";
import { columnTypes, type Column, type Ready } from "./profile";
import { CopyLink, pinned, type StudioView } from "./views";

import type { Condition, Sort } from "./filters";

function Distribution({
  column,
  profile,
  filter,
}: {
  column: Column;
  profile: Ready;
  filter: (conditions: Condition[]) => void;
}) {
  const name = column.name;
  const bins = column.numeric?.bins ?? [];
  const bucket = (op: string, n: number) => ({
    column: name,
    op,
    value: String(n),
  });
  const items = bins.length
    ? bins.map(({ lower, upper, count }, i) => {
        const inclusive =
          !profile.sharded && !profile.columnar && i === bins.length - 1;
        return {
          label: `${lower} ≤ ${name} ${inclusive ? "≤" : "<"} ${upper}`,
          count,
          conditions: [
            bucket("ge", lower),
            bucket(inclusive ? "le" : "lt", upper),
          ],
        };
      })
    : column.categories.map(({ value, count }) => ({
        label: `${name} = ${String(value)}`,
        count,
        conditions: [{ column: name, op: "eq", value: JSON.stringify(value) }],
      }));
  const max = Math.max(1, ...items.map((item) => item.count));
  return (
    <div className="space-y-1 text-xs font-normal">
      <div>
        {columnTypes(column).join(" | ") || "null"} ·{" "}
        {column.nulls.toLocaleString()} null
      </div>
      {items.length > 0 ? (
        <div
          className="flex h-9 items-end gap-px"
          role="group"
          aria-label={`${name} distribution across full split`}
        >
          {items.map(({ label, count, conditions }) => (
            <button
              type="button"
              key={label}
              disabled={!count}
              className="flex h-full min-w-4 flex-1 items-end rounded-sm hover:bg-background focus-visible:outline focus-visible:outline-ring pointer-coarse:min-w-6"
              title={`${label} · ${count.toLocaleString()} rows`}
              aria-label={`Filter ${label}, ${count.toLocaleString()} rows`}
              onClick={() => filter(conditions)}
            >
              <span
                className="block w-full rounded-t-sm bg-[var(--info)]"
                style={{
                  height: count ? Math.max(5, (100 * count) / max) + "%" : 0,
                }}
              />
            </button>
          ))}
        </div>
      ) : (
        column.numeric && (
          <span>
            {column.numeric.min} – {column.numeric.max}
          </span>
        )
      )}
    </div>
  );
}

export function RowsTable({
  grid,
  edit,
  declared,
  rows,
  columns,
  view,
  profile,
  filter,
  sort,
  onSort,
  initial,
  projection,
  sqlSort,
}: {
  grid: ReturnType<typeof useGrid>;
  edit?: EditTarget;
  declared?: { name: string; type?: string }[];
  rows: DatasetRow[];
  columns: string[];
  view: StudioView;
  profile?: Ready;
  filter: (conditions: Condition[]) => void;
  sort?: Sort;
  onSort?: (sort?: Sort) => void;
  initial?: number;
  projection?: string;
  sqlSort?: (column: string, descending: boolean) => string;
}) {
  const [selected, setSelected] = useState(initial);
  const position = rows.findIndex((r) => r.row_idx === selected);
  const current = rows[position];
  const trigger = useRef<HTMLButtonElement | null>(null);
  const inspector = useRef<HTMLElement>(null);
  const close = () => {
    setSelected(undefined);
    trigger.current?.focus();
  };
  const onKey = (event: React.KeyboardEvent) => {
    if (
      !current ||
      (event.target instanceof Element &&
        event.target.closest("input,textarea,select,video,audio,[role=slider]"))
    )
      return;
    if (event.key === "Escape") close();
    const target =
      event.key === "ArrowDown"
        ? rows[position + 1]
        : event.key === "ArrowUp"
          ? rows[position - 1]
          : undefined;
    if (target) {
      event.preventDefault();
      setSelected(target.row_idx);
    }
  };
  return (
    <div className="flex min-w-0 flex-col lg:flex-row" onKeyDown={onKey}>
      <div
        className="data-grid-scroll min-w-0 flex-1"
        role="region"
        aria-label="Dataset table"
        tabIndex={0}
      >
        <table {...grid.table}>
          <caption className="sr-only">Dataset rows</caption>
          <thead className="[&_th]:align-top">
            <tr>
              <th
                style={grid.style(-1)}
                className="data-row-number"
                scope="col"
              >
                Row
              </th>
              {grid.indices.map((i) => {
                const column = columns[i];
                const summary = profile?.columns.find((c) => c.name === column);
                const order = sort?.column === column ? sort : undefined;
                return (
                  <th
                    key={column}
                    style={grid.style(i)}
                    scope="col"
                    aria-label={column}
                    aria-sort={
                      order
                        ? order.descending
                          ? "descending"
                          : "ascending"
                        : undefined
                    }
                  >
                    {!onSort ? (
                      column
                    ) : sqlSort ? (
                      <div className="flex items-center gap-2 [&>a]:shrink-0">
                        <span className="truncate" title={column}>
                          {column}
                        </span>
                        {[false, true].map((desc) => (
                          <Link
                            key={String(desc)}
                            aria-label={`Sort ${column} ${desc ? "descending" : "ascending"} in SQL`}
                            title="Open sorted full split query"
                            href={sqlSort(column, desc)}
                          >
                            {desc ? <ArrowDownIcon /> : <ArrowUpIcon />}
                          </Link>
                        ))}
                      </div>
                    ) : (
                      <Button
                        className="max-w-full px-0"
                        size="xs"
                        variant="ghost"
                        aria-label={`Sort ${column} ${order ? (order.descending ? "off" : "descending") : "ascending"}`}
                        onClick={() =>
                          onSort(
                            order?.descending
                              ? undefined
                              : { column, descending: !!order },
                          )
                        }
                      >
                        <span className="truncate" title={column}>
                          {column}
                        </span>
                        {order?.descending ? (
                          <ArrowDownIcon />
                        ) : (
                          <ArrowUpIcon className={order ? "" : "opacity-50"} />
                        )}
                      </Button>
                    )}
                    {summary && profile ? (
                      <Distribution
                        column={summary}
                        profile={profile}
                        filter={filter}
                      />
                    ) : (
                      <div className="text-xs font-normal">
                        {declared?.find((c) => c.name === column)?.type}
                      </div>
                    )}
                    {grid.handle(i)}
                  </th>
                );
              })}
            </tr>
          </thead>
          <tbody>
            {rows.map(({ row_idx, row }) => (
              <tr
                key={row_idx}
                className={row_idx === selected ? "bg-accent" : ""}
              >
                <th className="data-row-number" scope="row">
                  <Button
                    size="xs"
                    variant="ghost"
                    aria-label={`Inspect row ${(row_idx + 1).toLocaleString()}`}
                    onClick={(e) => {
                      trigger.current = e.currentTarget;
                      setSelected(row_idx);
                      requestAnimationFrame(() => inspector.current?.focus());
                    }}
                  >
                    {(row_idx + 1).toLocaleString()} <EyeIcon />
                  </Button>
                </th>
                {grid.indices.map((i, pos) => {
                  const column = columns[i];
                  return (
                    <GridCell
                      key={column}
                      style={grid.style(i)}
                      first={pos === 0 && row_idx === rows[0].row_idx}
                      value={row[column]}
                      text={
                        !Object.hasOwn(row, column)
                          ? "—"
                          : row[column] === null
                            ? "NULL"
                            : displayCell(row[column])
                      }
                    />
                  );
                })}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      {current && (
        <aside
          role="dialog"
          ref={inspector}
          tabIndex={-1}
          aria-label={`Row ${(current.row_idx + 1).toLocaleString()}`}
          className="min-w-0 space-y-3 overflow-auto p-3 max-lg:order-first max-lg:max-h-[45dvh] max-lg:border-b lg:max-h-[68vh] lg:w-80 lg:border-l"
        >
          <div className="flex items-center justify-between">
            <strong>Row {(current.row_idx + 1).toLocaleString()}</strong>
            <Button
              size="icon-sm"
              variant="ghost"
              onClick={close}
              aria-label="Close row"
            >
              <XIcon />
            </Button>
          </div>
          <div className="flex flex-wrap items-center gap-1">
            <Button
              size="sm"
              variant="outline"
              disabled={!position}
              onClick={() => setSelected(rows[position - 1].row_idx)}
            >
              Previous row
            </Button>
            <Button
              size="sm"
              variant="outline"
              disabled={position === rows.length - 1}
              onClick={() => setSelected(rows[position + 1].row_idx)}
            >
              Next row
            </Button>
            <CopyLink
              key={current.row_idx}
              href={pinned(view, {
                row: String(current.row_idx + 1),
                columns: projection,
              })}
              label="Copy row link"
            />
          </div>
          {edit && (
            <EditRow
              key={current.row_idx}
              target={edit}
              view={view}
              current={current}
            />
          )}
          <dl className="divide-y text-sm">
            {Object.entries(current.row).map(([field, value]) => (
              <div className="break-words py-1.5" key={field}>
                <dt className="text-xs text-muted-foreground">{field}</dt>
                <dd className="whitespace-pre-wrap">
                  <DatasetValue
                    key={current.row_idx}
                    field={field}
                    view={view}
                    value={value}
                  />
                </dd>
              </div>
            ))}
          </dl>
          <pre
            className="overflow-auto rounded-md border bg-muted/40 p-3 text-xs"
            tabIndex={0}
            aria-label="Row JSON"
          >
            {JSON.stringify(current.row, null, 2)}
          </pre>
        </aside>
      )}
    </div>
  );
}
