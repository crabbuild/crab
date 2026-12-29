import { exactJson } from "@/lib/exact-json";
import { FieldSelect } from "@/components/ui/field-select";
import { Disclosure } from "@/components/ui/collapsible";
import { Badge } from "@/components/ui/badge";
import { GridCell, type useGrid } from "../files/previews/data/grid-controls";
import type { CellEdit } from "./cell";
import { Similar } from "./similar";
import { EditRow, type EditTarget } from "./edit";
import { DatasetValue, richCell } from "./media";
import { classNameFor } from "./model";
import { useContext, useRef, useState } from "react";
import { RowActions } from "./lance-rows";
import {
  ArrowDownIcon,
  ArrowUpIcon,
  EyeIcon,
  XIcon,
} from "@primer/octicons-react";
import { Button } from "@/components/ui/button";
import { cn } from "@/lib/utils";
import { formatCount } from "@/lib/format";
import { Link } from "@/components/navigation/link";
import { displayCell } from "../files/previews/model";
import type { DatasetRow } from "./chart-data";
import { columnTypes, type Column, type Ready } from "./profile";
import { CopyLink, pinned, type StudioView } from "./views";

import type { Condition, Sort } from "./filters";

const colors = [
  "bg-blue-500/15",
  "bg-emerald-500/15",
  "bg-violet-500/15",
  "bg-amber-500/15",
  "bg-pink-500/15",
];

function ClassBadge({ name, id }: { name: string; id: number }) {
  return (
    <Badge
      variant="secondary"
      className={cn(
        "max-w-full gap-1.5 rounded-md",
        id < 0 ? "bg-muted" : colors[id % colors.length],
      )}
    >
      <span className="truncate">{name}</span>
      <span className="font-mono">{id}</span>
    </Badge>
  );
}

function ClassDistribution({
  column,
  rows,
  classes,
  filter,
}: {
  column: string;
  rows: DatasetRow[];
  classes: Record<string, string[]>;
  filter: (conditions: Condition[]) => void;
}) {
  const counts = new Map<number, number>();
  for (const { row } of rows) {
    const value = row[column];
    if (
      typeof value === "number" &&
      classNameFor(classes, column, value) !== undefined
    )
      counts.set(value, (counts.get(value) ?? 0) + 1);
  }
  if (!counts.size) return null;
  return (
    <Disclosure
      summary="Page distribution"
      summaryLabel={"Class distribution for " + column + " on this page"}
      summaryClassName="text-xs"
    >
      <div className="space-y-1 py-1">
        {[...counts]
          .sort(([a], [b]) => a - b)
          .map(([id, count]) => {
            const name = classNameFor(classes, column, id);
            return (
              <Button
                key={id}
                variant="ghost"
                size="sm"
                className="relative flex w-full justify-between overflow-hidden px-1 text-xs"
                aria-label={`Filter ${column} by ${name} · ID ${id} · ${formatCount(count, "row")} on this page`}
                onClick={() =>
                  filter([{ column, op: "eq", value: String(id) }])
                }
              >
                <span
                  className="absolute inset-y-0 left-0 bg-info/10"
                  style={{ width: (count * 100) / rows.length + "%" }}
                />
                <span className="relative truncate">{name}</span>
                <span className="relative tabular-nums">{count}</span>
              </Button>
            );
          })}
      </div>
    </Disclosure>
  );
}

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
            <Button
              variant="ghost"
              key={label}
              disabled={!count}
              className="h-full min-w-4 flex-1 items-end rounded-sm border-0 p-0 hover:bg-background pointer-coarse:min-w-6"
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
            </Button>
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

function VectorPreview({ values }: { values: number[] }) {
  // Each bucket shows its strongest signed component. Scale within the row
  // so a large embedding still fits the same cell as a short one.
  const bins = Array<number>(Math.min(24, values.length)).fill(0);
  let peak = 0;
  for (let i = 0; i < values.length; i++) {
    const j = Math.floor((i * bins.length) / values.length);
    if (Math.abs(values[i]) > Math.abs(bins[j])) bins[j] = values[i];
    peak = Math.max(peak, Math.abs(values[i]));
  }
  const bars = bins
    .map((n, i) => `M${i * 4 + 2} 11v${(-n * 10) / (peak || 1)}`)
    .join(" ");
  return (
    <span className="inline-flex max-w-full items-center gap-2 align-middle">
      <svg
        aria-hidden="true"
        className="h-6 w-24 min-w-8 text-info"
        viewBox="0 0 96 22"
        preserveAspectRatio="none"
      >
        <path d="M0 11H96" stroke="currentColor" opacity=".25" />
        <path
          d={bars}
          stroke="currentColor"
          strokeWidth="2.5"
          strokeLinecap="round"
        />
      </svg>
      <span className="shrink-0 font-mono text-xs text-muted-foreground">
        {values.length}d
      </span>
    </span>
  );
}

export function RowsTable({
  grid,
  searchCsrf,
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
  searchCsrf?: string;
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
  const editLance = useContext(RowActions);
  const [selected, setSelected] = useState(initial);
  const [staged, setStaged] = useState<CellEdit[]>([]);
  const [similarRow, setSimilarRow] = useState<number>();
  const position = rows.findIndex((r) => r.row_idx === selected);
  const current = rows[position];
  const trigger = useRef<HTMLButtonElement | null>(null);
  const inspector = useRef<HTMLElement>(null);
  function inspect(button: HTMLButtonElement, row: number, similar = false) {
    trigger.current = button;
    setSelected(row);
    setSimilarRow(similar ? row : undefined);
    requestAnimationFrame(() => inspector.current?.focus());
  }
  const close = () => {
    setSelected(undefined);
    trigger.current?.focus();
  };
  const onKey = (event: React.KeyboardEvent) => {
    // Portaled select options bubble through React. Keep their arrows and
    // Escape local to the menu so they never move or dismiss the inspected row.
    if (
      !current ||
      !(event.target instanceof Element) ||
      !event.currentTarget.contains(event.target) ||
      event.target.closest("input,textarea,button,video,audio,[role=slider]")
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
                const names =
                  profile?.class_names &&
                  Object.hasOwn(profile.class_names, column)
                    ? profile.class_names[column]
                    : undefined;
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
                    {names ? (
                      <div className="space-y-1 text-xs font-normal">
                        <div>
                          ClassLabel · {formatCount(names.length, "label")}
                        </div>
                        <FieldSelect
                          className="w-full text-xs"
                          label={"Filter " + column + " by class"}
                          value=""
                          onValueChange={(value) =>
                            filter([{ column, op: "eq", value }])
                          }
                          options={[
                            {
                              value: "",
                              label: "Select a class",
                              disabled: true,
                            },
                            ...names.map((label, id) => ({
                              value: String(id),
                              label,
                            })),
                            { value: "-1", label: "Unlabeled (−1)" },
                          ]}
                        />
                        {profile?.class_names && (
                          <ClassDistribution
                            column={column}
                            classes={profile.class_names}
                            filter={filter}
                            rows={rows}
                          />
                        )}
                      </div>
                    ) : summary && profile ? (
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
                className={
                  row_idx === selected
                    ? "[&>td]:!bg-info/10 [&>th]:!bg-info/10 [&>th]:text-info"
                    : ""
                }
              >
                <th className="data-row-number" scope="row">
                  <Button
                    size="xs"
                    variant="ghost"
                    aria-label={`Inspect row ${(row_idx + 1).toLocaleString()}`}
                    onClick={(e) => inspect(e.currentTarget, row_idx)}
                  >
                    {(row_idx + 1).toLocaleString()} <EyeIcon />
                  </Button>
                </th>
                {grid.indices.map((i, pos) => {
                  const column = columns[i];
                  const value = row[column];
                  const vector =
                    Array.isArray(value) &&
                    value.length > 8 &&
                    value.every(Number.isFinite);
                  const raw =
                    value !== null && typeof value === "object"
                      ? exactJson(value)
                      : value;
                  const name = classNameFor(
                    profile?.class_names,
                    column,
                    value,
                  );
                  return (
                    <GridCell
                      key={column}
                      style={grid.style(i)}
                      first={pos === 0 && row_idx === rows[0].row_idx}
                      value={raw}
                      text={
                        name
                          ? name + " · " + value
                          : !Object.hasOwn(row, column)
                            ? "—"
                            : row[column] === null
                              ? "NULL"
                              : vector
                                ? `Vector · ${value.length} values`
                                : displayCell(raw)
                      }
                    >
                      {name && typeof value === "number" ? (
                        <ClassBadge name={name} id={value} />
                      ) : vector && searchCsrf !== undefined ? (
                        <button
                          type="button"
                          aria-label={`Find similar to row ${row_idx + 1}`}
                          title="Find similar rows"
                          onClick={(e) =>
                            inspect(e.currentTarget, row_idx, true)
                          }
                          className="max-w-full cursor-pointer rounded px-1 align-middle hover:bg-info/10 focus-visible:ring-2"
                        >
                          <VectorPreview values={value} />
                        </button>
                      ) : vector ? (
                        <VectorPreview values={value} />
                      ) : (
                        richCell(view, value)
                      )}
                    </GridCell>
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
          {editLance && (
            <div className="flex gap-2">
              <Button
                size="sm"
                variant="outline"
                onClick={() =>
                  editLance({ op: "update", row_idx: current.row_idx })
                }
              >
                Edit row
              </Button>
              <Button
                size="sm"
                variant="outline"
                onClick={() =>
                  editLance({ op: "delete", row_idx: current.row_idx })
                }
              >
                Delete row
              </Button>
            </div>
          )}
          {edit && (
            <EditRow
              staged={staged}
              setStaged={setStaged}
              classes={profile?.class_names}
              target={edit}
              view={view}
              current={current}
            />
          )}
          {searchCsrf !== undefined && (
            <Similar
              initialOpen={similarRow === current.row_idx}
              key={JSON.stringify([
                similarRow,
                view.repo.id,
                view.rev,
                view.config,
                view.split,
                current.row_idx,
              ])}
              view={view}
              csrf={searchCsrf}
              current={current}
            />
          )}
          <dl className="divide-y text-sm">
            {Object.entries(current.row).map(([field, value]) => {
              const name = classNameFor(profile?.class_names, field, value);
              return (
                <div className="break-words py-1.5" key={field}>
                  <dt className="text-xs text-muted-foreground">{field}</dt>
                  <dd className="whitespace-pre-wrap">
                    {name && typeof value === "number" ? (
                      <ClassBadge name={name} id={value} />
                    ) : (
                      <DatasetValue
                        key={current.row_idx}
                        field={field}
                        view={view}
                        value={value}
                      />
                    )}
                  </dd>
                </div>
              );
            })}
          </dl>
          <pre
            className="overflow-auto rounded-md border bg-muted/40 p-3 text-xs"
            tabIndex={0}
            aria-label="Row JSON"
          >
            {exactJson(current.row, 2)}
          </pre>
        </aside>
      )}
    </div>
  );
}
