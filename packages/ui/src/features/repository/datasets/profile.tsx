import { QualityReport } from "./quality";
import { formatCount } from "@/lib/format";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Skeleton } from "@/components/ui/skeleton";
import { endpoint, useRequest, type Repository } from "@/lib/api";
import {
  ChevronRightIcon,
  FilterIcon,
  GraphIcon,
  SearchIcon,
} from "@primer/octicons-react";
import { lazy, Suspense, useState } from "react";
import {
  IndexPreparing,
  preparationPoll,
  type PendingPreparation,
} from "./preparation";
import type { FilterKind } from "./model";

const Histogram = lazy(() =>
  import("./charts").then(({ ProfileHistogram }) => ({
    default: ProfileHistogram,
  })),
);
const TYPES = {
  boolean: "Boolean",
  number: "Number",
  text: "Text",
  array: "Array",
  object: "Object",
} as const;

type Kind = keyof typeof TYPES;
export type Column = {
  name: string;
  absent: number;
  nulls: number;
  types: Record<Kind, number>;
  numeric: {
    min: string;
    max: string;
    bins: { lower: number; upper: number; count: number }[];
  } | null;
  categories: { value: string | boolean; count: number }[];
};
export type Ready = {
  class_names?: Record<string, string[]>;
  lance?: import("./model").DatasetSplit["lance"];
  state: "ready";
  commit: string;
  config: string;
  split: string;
  rows: number;
  truncated: boolean;
  columnar?: boolean;
  sharded?: boolean;
  columns: Column[];
};
type Profile = PendingPreparation | Ready;

export function columnTypes(column: Column) {
  return (Object.keys(TYPES) as Kind[]).filter(
    (kind) => column.types[kind] > 0,
  );
}

function filterKind(column: Column): FilterKind | undefined {
  if (!column.name || /[\x00-\x1f\x7f-\x9f]/.test(column.name)) return;
  const kind = columnTypes(column).find(
    (type) => type !== "array" && type !== "object",
  );
  return kind ?? (column.nulls > 0 ? "null" : undefined);
}

function ValueCount({
  label,
  value,
}: {
  label: string;
  value: number | string;
}) {
  return (
    <div className="min-w-0">
      <dt className="text-xs text-muted-foreground">{label}</dt>
      <dd className="mt-0.5 break-all font-mono text-sm tabular-nums">
        {value.toLocaleString()}
      </dd>
    </div>
  );
}

function CategoryCounts({ column, rows }: { column: Column; rows: number }) {
  const categoryRows = column.types.text + column.types.boolean;
  const shown = column.categories.reduce((sum, item) => sum + item.count, 0);
  if (!categoryRows) return null;
  return (
    <section aria-label="Top values" className="space-y-2">
      <h4 className="text-sm font-semibold">Top values</h4>
      <p className="text-xs text-muted-foreground">
        {shown.toLocaleString()} of {categoryRows.toLocaleString()} text or
        boolean values shown
      </p>
      {column.categories.length ? (
        <ul className="divide-y rounded-md border">
          {column.categories.map(({ value, count }) => (
            <li
              key={JSON.stringify(value)}
              className="grid grid-cols-[minmax(0,1fr)_minmax(3rem,1fr)_auto] items-center gap-3 px-3 py-2 text-xs"
            >
              <code className="break-all">
                {typeof value === "string"
                  ? JSON.stringify(value)
                  : String(value)}
              </code>
              <span
                aria-hidden="true"
                className="h-2 overflow-hidden rounded-sm bg-muted"
              >
                <span
                  className="block h-full bg-[var(--info)]"
                  style={{ width: `${(count / rows) * 100}%` }}
                />
              </span>
              <span className="font-mono tabular-nums">
                {count.toLocaleString()}
              </span>
            </li>
          ))}
        </ul>
      ) : (
        <p className="text-sm text-muted-foreground">
          No short values to display.
        </p>
      )}
    </section>
  );
}

function ColumnDetails({
  column,
  rows,
  filterHref,
}: {
  column: Column;
  rows: number;
  filterHref: (name: string, kind: FilterKind) => string;
}) {
  const kinds = columnTypes(column);
  const filter = filterKind(column);
  const missing = column.absent + column.nulls;
  const missingPercent = new Intl.NumberFormat(undefined, {
    style: "percent",
    maximumFractionDigits: 1,
  }).format(missing / rows);
  return (
    <section className="min-w-0 space-y-4 p-4" aria-label="Column profile">
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div className="min-w-0">
          <h3 className="m-0 break-all font-mono text-base font-semibold">
            {column.name || "Unnamed column"}
          </h3>
          <p className="mt-1 mb-0 text-xs text-muted-foreground">
            {kinds.map((kind) => TYPES[kind]).join(" · ") || "Null only"}
          </p>
        </div>
        {filter && (
          <Button size="sm" variant="outline" asChild>
            <Link href={filterHref(column.name, filter)}>
              <FilterIcon /> Filter rows
            </Link>
          </Button>
        )}
      </div>
      <dl className="grid grid-cols-2 gap-3 rounded-md border bg-muted/30 p-3 sm:grid-cols-4">
        <ValueCount label="Present values" value={rows - missing} />
        <ValueCount
          label="Missing values"
          value={`${missing.toLocaleString()} (${missingPercent})`}
        />
        <ValueCount label="Null" value={column.nulls} />
        <ValueCount label="Absent" value={column.absent} />
      </dl>
      {column.numeric && (
        <section className="space-y-2" aria-label="Numeric distribution">
          <h4 className="flex items-center gap-2 text-sm font-semibold">
            <GraphIcon /> Numeric distribution
          </h4>
          <dl className="grid grid-cols-[repeat(auto-fit,minmax(min(100%,9rem),1fr))] gap-3">
            <ValueCount label="Minimum" value={column.numeric.min} />
            <ValueCount label="Maximum" value={column.numeric.max} />
            <ValueCount label="Numeric values" value={column.types.number} />
          </dl>
          {column.numeric.bins.length > 0 && (
            <div className="min-w-0 rounded-md border">
              <Suspense
                fallback={
                  <Skeleton
                    className="h-48"
                    role="status"
                    aria-label="Loading distribution"
                  />
                }
              >
                <Histogram
                  name={column.name || "Unnamed column"}
                  distribution={column.numeric}
                  count={column.types.number}
                />
              </Suspense>
            </div>
          )}
        </section>
      )}
      <CategoryCounts column={column} rows={rows} />
    </section>
  );
}

function ProfileView({
  definition,
  files,
  repo,
  data,
  selected,
  columnHref,
  filterHref,
}: {
  data: Ready;
  repo: Repository;
  definition: import("./model").DatasetManifest["definition"];
  files: string[];
  selected: string | null;
  columnHref: (index: number) => string;
  filterHref: (name: string, kind: FilterKind) => string;
}) {
  const [query, setQuery] = useState("");
  const active = data.columns[Number(selected ?? "0")] ?? data.columns[0];
  const term = query.trim().toLocaleLowerCase();
  return (
    <section className="min-w-0 rounded-lg border" aria-label="Split profile">
      <header className="border-b px-4 py-3">
        <h2 className="font-semibold">Split profile</h2>
        <p className="mt-1 mb-0 text-sm tabular-nums text-muted-foreground">
          {formatCount(data.rows, "row")} across the split ·{" "}
          {formatCount(data.columns.length, "column")} profiled
        </p>
        {data.sharded && (
          <p className="text-xs text-muted-foreground">
            The row count covers every shard. Column statistics are available
            for the fields selected in the shard schema.
          </p>
        )}
        {data.columnar && (
          <p className="text-xs text-muted-foreground">
            Counts and ranges cover all files. Histograms are available for
            small integer domains. Top values are available for small
            categories.
          </p>
        )}
        {data.truncated && (
          <p className="mt-1 text-xs text-muted-foreground">
            Some columns exceeded the profile limits.
          </p>
        )}
      </header>
      <QualityReport
        definition={definition}
        files={files}
        data={data}
        key={JSON.stringify([repo.id, data.commit, data.config, data.split])}
        repo={repo}
        columnHref={columnHref}
      />
      {active ? (
        <div className="grid min-w-0 md:grid-cols-[minmax(14rem,19rem)_minmax(0,1fr)]">
          <nav
            aria-label="Profile columns"
            className="min-w-0 border-b md:border-r md:border-b-0"
          >
            <div className="relative border-b px-3 py-2.5">
              <SearchIcon className="pointer-events-none absolute top-4.5 left-5 text-muted-foreground" />
              <Input
                type="search"
                aria-label="Find a column"
                placeholder="Find a column"
                className="pl-8"
                value={query}
                onChange={(event) => setQuery(event.target.value)}
              />
            </div>
            <ul className="max-h-44 divide-y overflow-auto md:max-h-[32rem]">
              {data.columns.map((column, index) => {
                const name = column.name || "Unnamed column";
                if (!name.toLocaleLowerCase().includes(term)) return null;
                const kinds = columnTypes(column);
                const type =
                  kinds.length === 0
                    ? "Null only"
                    : kinds.length === 1
                      ? TYPES[kinds[0]]
                      : "Mixed";
                return (
                  <li key={column.name}>
                    <Link
                      href={columnHref(index)}
                      aria-current={active === column ? "page" : undefined}
                      className="flex min-w-0 items-center gap-2 px-3 py-2 text-sm hover:bg-muted focus-visible:outline-inset aria-[current=page]:bg-accent"
                    >
                      <span
                        className="min-w-0 flex-1 truncate font-mono text-foreground"
                        title={name}
                      >
                        {name}
                      </span>
                      <span className="shrink-0 text-xs text-muted-foreground">
                        {type}
                      </span>
                      <ChevronRightIcon className="shrink-0 text-muted-foreground" />
                    </Link>
                  </li>
                );
              })}
              {!data.columns.some(({ name }) =>
                (name || "Unnamed column").toLocaleLowerCase().includes(term),
              ) && (
                <li className="px-3 py-3 text-sm text-muted-foreground">
                  No matching columns.
                </li>
              )}
            </ul>
          </nav>
          <ColumnDetails
            column={active}
            rows={data.rows}
            filterHref={filterHref}
          />
        </div>
      ) : (
        <p className="px-4 py-6 text-sm text-muted-foreground">
          {data.rows === 0
            ? "This split has no rows to profile."
            : "This split has no columns available to profile."}
        </p>
      )}
    </section>
  );
}

export function SplitProfile({
  definition,
  files,
  repo,
  rev,
  config,
  split,
  selected,
  csrf,
  columnHref,
  filterHref,
}: {
  repo: Repository;
  rev: string;
  config: string;
  split: string;
  definition: import("./model").DatasetManifest["definition"];
  files: string[];
  selected: string | null;
  csrf: string;
  columnHref: (index: number) => string;
  filterHref: (name: string, kind: FilterKind) => string;
}) {
  const state = useRequest<Profile>(
    endpoint(repo, "datasets/profile", { rev, config, split }),
    repo.id,
    undefined,
    {
      interval: (result) =>
        result.state === "pending" ? preparationPoll(result) : null,
    },
  );
  return (
    <Result state={state} timingLabel="Split profile">
      {(data) =>
        data.state === "pending" ? (
          <IndexPreparing
            onRetry={state.retry}
            repo={repo}
            rev={rev}
            config={config}
            split={split}
            csrf={csrf}
            job={data.job}
            profile
          />
        ) : data.commit === rev &&
          data.config === config &&
          data.split === split ? (
          <ProfileView
            definition={definition}
            files={files}
            repo={repo}
            data={data}
            selected={selected}
            columnHref={columnHref}
            filterHref={filterHref}
          />
        ) : (
          <p className="notice error" role="alert">
            The profile response changed revisions. Select the split again.
          </p>
        )
      }
    </Result>
  );
}
