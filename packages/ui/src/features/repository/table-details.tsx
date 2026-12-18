import {
  Columns3Icon,
  HistoryIcon,
  Rows3Icon,
  SearchIcon,
  SquareTerminalIcon,
  Table2Icon,
} from "lucide-react";
import { lazy, Suspense, useMemo, useState, type ReactNode } from "react";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  InputGroup,
  InputGroupInput,
  InputGroupAddon,
} from "@/components/ui/input-group";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { CopyButton } from "@/features/packages/copy-button";
import { endpoint, navigate, useRequest } from "@/lib/api";
import type {
  IcebergBrowserView,
  IcebergTableView,
  IcebergSnapshot,
} from "@/lib/contracts";
import { formatBytes } from "@/lib/format";
import { repoHref } from "@/lib/repository-route";
import { TableRows, topLevelColumns, type TableSource } from "./table-rows";

const ServerSQL = lazy(() => import("./table-workbench"));
const panels = [
  ["overview", "Overview", Columns3Icon],
  ["preview", "Preview", Rows3Icon],
  ["sql", "SQL", SquareTerminalIcon],
  ["history", "History", HistoryIcon],
] as const;

type Props = TableSource & {
  url: URL;
  detail: IcebergTableView;
  actions: ReactNode;
  canCompute: boolean;
  reference: string;
};

export function TableDetails(props: Props) {
  const {
    url,
    detail,
    actions,
    canCompute,
    reference,
    repo,
    commit,
    namespace,
    table,
    snapshot,
  } = props;
  const other = url.searchParams.get("other") ?? undefined;
  const requested = url.searchParams.get("panel");
  const panel =
    panels.find(([key]) => key === requested)?.[0] ??
    (other ? "sql" : "overview");
  const schema = useMemo(() => topLevelColumns(detail.schema), [detail.schema]);
  const snapshotLink = (id?: string) =>
    repoHref(repo, {
      view: "tables",
      rev: commit,
      namespace,
      table,
      snapshot: id,
    });
  const context = detail.snapshots.concat(detail.snapshot_context);
  const current = context.find((item) => item.id === detail.current_snapshot);
  const selected =
    snapshot === undefined
      ? current
      : context.find((item) => item.id === snapshot);
  function selectPanel(value: string) {
    const next = new URL(url);
    next.searchParams.set("panel", value);
    navigate(next.pathname + next.search);
  }
  return (
    <article className="min-w-0 space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div className="flex min-w-0 flex-wrap items-center gap-2">
          <h2 className="flex min-w-0 items-center gap-2 break-all text-xl font-semibold tracking-tight">
            <Table2Icon className="size-5 shrink-0 text-info" />
            {detail.name}
          </h2>
          <CopyButton
            value={detail.name}
            label="Copy table name"
            variant="ghost"
            size="icon-xs"
          />
          <Badge variant="info">Iceberg v{detail.format_version}</Badge>
        </div>
        {actions}
      </div>
      {snapshot !== undefined && (
        <div className="flex flex-wrap items-center justify-between gap-2 rounded-md border border-info/30 bg-info/5 px-3 py-2 text-sm">
          <span>
            Viewing snapshot <code className="break-all">{snapshot}</code>
          </span>
          <Link className="underline" href={snapshotLink()}>
            Back to current table
          </Link>
        </div>
      )}
      <Tabs
        value={panel}
        onValueChange={selectPanel}
        activationMode="manual"
        className="min-w-0 gap-3"
      >
        <div className="overflow-x-auto border-b pb-0.5">
          <TabsList variant="line" aria-label="Table views">
            {panels.map(([key, label, Icon]) => (
              <TabsTrigger
                key={key}
                value={key}
                className="sm:px-3 after:bg-info"
              >
                <Icon className="hidden sm:block" />
                {label}
                {key === "history" && (
                  <span className="text-xs tabular-nums text-muted-foreground">
                    {detail.snapshot_count}
                  </span>
                )}
              </TabsTrigger>
            ))}
          </TabsList>
        </div>
        <TabsContent value="overview" className="min-w-0">
          <div className="grid items-start gap-6 lg:grid-cols-[minmax(0,1fr)_20rem]">
            <Columns
              detail={detail}
              schema={schema}
              historical={snapshot !== undefined}
            />
            <aside
              aria-label="Table details"
              className="min-w-0 space-y-4 rounded-lg border bg-muted/50 p-4"
            >
              <h3 className="font-semibold">Table details</h3>
              <dl className="space-y-3 text-sm">
                <div className="flex justify-between gap-2">
                  <dt className="text-muted-foreground">Schema ID</dt>
                  <dd className="font-mono">{detail.schema_id}</dd>
                </div>
                <div>
                  <dt className="text-muted-foreground">
                    {snapshot === undefined
                      ? "Current snapshot"
                      : "Selected snapshot"}
                  </dt>
                  <dd className="mt-1 flex items-center justify-between gap-2 break-all font-mono">
                    {selected ? (
                      <>
                        {selected.id}
                        <CopyButton
                          value={selected.id}
                          label="Copy snapshot ID"
                          size="icon-xs"
                          variant="ghost"
                        />
                      </>
                    ) : (
                      "None"
                    )}
                  </dd>
                  {selected && (
                    <dd className="mt-1 break-words text-xs text-muted-foreground">
                      {selected.operation} ·{" "}
                      {new Date(selected.timestamp_ms).toLocaleString()}
                    </dd>
                  )}
                </div>
                <div>
                  <dt className="flex items-center justify-between gap-2 text-muted-foreground">
                    Storage location
                    <CopyButton
                      value={detail.location}
                      label="Copy storage location"
                      size="icon-xs"
                      variant="ghost"
                    />
                  </dt>
                  <dd className="break-all font-mono text-xs">
                    {detail.location}
                  </dd>
                </div>
              </dl>
              {snapshot === undefined && selected && (
                <SnapshotStats snapshot={selected} />
              )}
            </aside>
          </div>
          {snapshot !== undefined && selected && (
            <div className="mt-5">
              <SnapshotStats snapshot={selected} current={current} />
            </div>
          )}
        </TabsContent>
        <Workspace value="preview" active={panel === "preview"}>
          <TableRows {...props} />
        </Workspace>
        <Workspace value="sql" active={panel === "sql"}>
          {canCompute ? (
            <Suspense fallback={<p role="status">Loading SQL workbench…</p>}>
              <ServerSQL
                {...props}
                schema={schema}
                reference={reference}
                other={other}
              />
            </Suspense>
          ) : (
            <p className="rounded-md border p-4 text-muted-foreground">
              Server SQL requires a signed-in account with compute access.
              Contact a repository administrator or open Preview to query
              locally.
            </p>
          )}
        </Workspace>
        <TabsContent value="history" className="min-w-0">
          <History {...props} snapshotLink={snapshotLink} />
        </TabsContent>
      </Tabs>
    </article>
  );
}

// Keep editors and loaded rows alive across panel changes, without starting
// a SQL bundle or a secondary input lookup until the panel is first opened.
function Workspace({
  value,
  active,
  children,
}: {
  value: string;
  active: boolean;
  children: ReactNode;
}) {
  const [visited, setVisited] = useState(active);
  if (active && !visited) setVisited(true);
  return (
    <TabsContent
      value={value}
      forceMount={visited || undefined}
      hidden={!active}
      className="min-w-0"
    >
      {children}
    </TabsContent>
  );
}

function Columns({
  detail,
  schema,
  historical,
}: {
  detail: IcebergTableView;
  schema: ReturnType<typeof topLevelColumns>;
  historical: boolean;
}) {
  const [query, setQuery] = useState("");
  const [page, setPage] = useState(0);
  const term = query.trim().toLowerCase();
  const matches = schema.filter((column) =>
    [column.name, column.type, column.doc].some((text) =>
      text?.toLowerCase().includes(term),
    ),
  );
  const size = 50;
  const start = page * size;
  const json = useMemo(
    () => JSON.stringify(detail.schema, null, 2),
    [detail.schema],
  );
  return (
    <section className="min-w-0 space-y-3">
      <header className="flex flex-wrap items-center justify-between gap-2">
        <h3 className="font-semibold">
          {historical ? "Snapshot schema" : "Current schema"}{" "}
          {detail.schema != null && (
            <span className="ml-1 text-xs font-normal text-muted-foreground">
              {schema.length} {schema.length === 1 ? "column" : "columns"}
            </span>
          )}
        </h3>
        {schema.length > 0 && (
          <InputGroup className="sm:max-w-64">
            <InputGroupAddon>
              <SearchIcon />
            </InputGroupAddon>
            <InputGroupInput
              aria-label="Search columns"
              type="search"
              placeholder="Search columns and types"
              value={query}
              onChange={(e) => {
                setQuery(e.currentTarget.value);
                setPage(0);
              }}
            />
          </InputGroup>
        )}
      </header>
      {detail.schema == null ? (
        <p className="text-muted-foreground">
          Schema exceeds the preview limit. Use Connect to inspect it in an
          Iceberg engine.
        </p>
      ) : (
        <>
          {matches.length ? (
            <div
              key={page}
              data-tab-scroll="schema"
              className="max-h-[60vh] overflow-auto rounded-lg border max-sm:[&_tr>*]:px-1.5"
            >
              <table className="w-full text-left text-sm">
                <thead className="sticky top-0 z-10 bg-muted text-xs text-muted-foreground">
                  <tr>
                    {["Field ID", "Column", "Type", "Required"].map((label) => (
                      <th
                        key={label}
                        scope="col"
                        className="whitespace-nowrap px-3 py-2 font-medium"
                      >
                        {label}
                      </th>
                    ))}
                  </tr>
                </thead>
                <tbody className="divide-y">
                  {matches.slice(start, start + size).map((column) => (
                    <tr key={column.name} className="hover:bg-muted">
                      <td className="px-3 py-2 sm:w-16 text-xs tabular-nums text-muted-foreground">
                        {column.id ?? "—"}
                      </td>
                      <th
                        scope="row"
                        className="min-w-28 px-3 py-2 font-normal sm:min-w-36"
                      >
                        <div className="flex items-center gap-2">
                          <code className="font-medium max-sm:break-all sm:whitespace-nowrap">
                            {column.name}
                          </code>
                          <CopyButton
                            size="icon-xs"
                            variant="ghost"
                            label={"Copy column " + column.name}
                            value={column.name}
                          />
                        </div>
                        {column.doc && (
                          <p className="break-words text-xs text-muted-foreground">
                            {column.doc}
                          </p>
                        )}
                      </th>
                      <td className="px-3 py-2 font-mono text-xs">
                        {column.type}
                      </td>
                      <td className="sm:w-24 px-3 py-2">
                        {column.required ? "Yes" : "No"}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          ) : (
            <p
              role="status"
              className="rounded-md border p-4 text-muted-foreground"
            >
              {schema.length ? "No matching columns." : "No columns defined."}
            </p>
          )}
          {matches.length > size && (
            <div className="flex items-center justify-end gap-2">
              <span className="mr-auto text-xs text-muted-foreground">
                {start + 1}–{Math.min(start + size, matches.length)} of{" "}
                {matches.length}
              </span>
              <Button
                size="sm"
                variant="outline"
                disabled={!page}
                onClick={() => setPage(page - 1)}
              >
                Previous
              </Button>
              <Button
                size="sm"
                variant="outline"
                disabled={start + size >= matches.length}
                onClick={() => setPage(page + 1)}
              >
                Next
              </Button>
            </div>
          )}
          <details>
            <summary className="cursor-pointer text-sm text-muted-foreground">
              Schema JSON
            </summary>
            <div className="relative mt-2">
              <CopyButton
                className="absolute top-2 right-2"
                label="Copy schema JSON"
                size="icon-sm"
                value={json}
              />
              <pre className="max-h-80 overflow-auto rounded-md border p-3 text-xs">
                {json}
              </pre>
            </div>
          </details>
        </>
      )}
    </section>
  );
}

function History({
  repo,
  namespace,
  table,
  detail,
  commit,
  snapshot,
  snapshotLink,
}: Props & { snapshotLink: (id: string) => string }) {
  const [offset, setOffset] = useState(0);
  const state = useRequest<IcebergBrowserView>(
    offset
      ? endpoint(repo, "tables", {
          rev: commit,
          namespace,
          table,
          snapshot_offset: String(offset),
        })
      : null,
    repo.id,
  );
  const size = detail.snapshots.length;
  if (!size)
    return (
      <p className="rounded-lg border p-6 text-muted-foreground">
        No snapshots have been committed.
      </p>
    );
  function rows(items: IcebergSnapshot[]) {
    return (
      <div className="max-h-[65vh] overflow-auto rounded-lg border">
        <table className="w-full whitespace-nowrap text-left text-sm">
          <thead className="sticky top-0 bg-muted text-xs text-muted-foreground">
            <tr>
              {[
                "Snapshot ID",
                "Operation",
                "Committed",
                "Physical records",
                "Data files",
                "File size",
              ].map((label) => (
                <th key={label} scope="col" className="px-4 py-2 font-medium">
                  {label}
                </th>
              ))}
            </tr>
          </thead>
          <tbody className="divide-y">
            {items.map((item) => {
              const bytes = item.totals["total-files-size"];
              return (
                <tr className="tabular-nums hover:bg-muted" key={item.id}>
                  <th scope="row" className="px-4 py-3 text-left font-normal">
                    <Link
                      href={snapshotLink(item.id)}
                      aria-label={"View snapshot " + item.id}
                      aria-current={snapshot === item.id ? "page" : undefined}
                      className="mr-2 font-mono text-info underline-offset-4 hover:underline"
                    >
                      {item.id}
                    </Link>
                    {detail.current_snapshot === item.id && (
                      <Badge variant="success">Current</Badge>
                    )}
                    {snapshot === item.id && (
                      <Badge variant="info">Selected</Badge>
                    )}
                  </th>
                  <td className="px-4">{item.operation}</td>
                  <td className="px-4">
                    {new Date(item.timestamp_ms).toLocaleString()}
                  </td>
                  {["total-records", "total-data-files"].map((key) => (
                    <td className="px-4" key={key}>
                      {item.totals[key]
                        ? BigInt(item.totals[key]).toLocaleString()
                        : "—"}
                    </td>
                  ))}
                  <td className="px-4" title={bytes}>
                    {bytes ? formatBytes(Number(bytes)) : "—"}
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>
    );
  }
  return (
    <section className="min-w-0 space-y-3">
      <div className="flex flex-wrap items-center gap-2">
        <h3 className="mr-auto font-semibold">Snapshots</h3>
        {detail.snapshot_count > size && (
          <>
            <span className="text-xs text-muted-foreground">
              {offset + 1}–{Math.min(offset + size, detail.snapshot_count)} of{" "}
              {detail.snapshot_count}
            </span>
            <Button
              variant="outline"
              size="sm"
              disabled={!offset}
              onClick={() => setOffset(offset - size)}
            >
              Newer
            </Button>
            <Button
              variant="outline"
              size="sm"
              disabled={offset + size >= detail.snapshot_count}
              onClick={() => setOffset(offset + size)}
            >
              Older
            </Button>
          </>
        )}
      </div>
      {offset === 0 ? (
        rows(detail.snapshots)
      ) : (
        <Result state={state}>
          {(page) =>
            page.commit === commit &&
            page.table?.name === detail.name &&
            page.table.snapshots.length ? (
              rows(page.table.snapshots)
            ) : (
              <p role="alert">
                History does not match this table revision. Reopen the table.
              </p>
            )
          }
        </Result>
      )}
      <p className="text-xs text-muted-foreground">
        Open a snapshot to inspect its recorded schema and compare
        writer-reported totals with the current snapshot.
      </p>
    </section>
  );
}

const snapshotMetrics = [
  ["total-data-files", "Data files"],
  ["total-delete-files", "Delete files"],
  ["total-records", "Physical records"],
  ["total-position-deletes", "Position deletes"],
  ["total-equality-deletes", "Equality deletes"],
  ["total-files-size", "File bytes"],
] as const;

function SnapshotStats({
  snapshot,
  current,
}: {
  snapshot: IcebergSnapshot;
  current?: IcebergSnapshot;
}) {
  const [rate, setRate] = useState("");
  const compare = current && current.id !== snapshot.id ? current : undefined;
  const metrics = snapshotMetrics.filter(
    ([key]) =>
      snapshot.totals[key] !== undefined || compare?.totals[key] !== undefined,
  );
  if (!metrics.length)
    return (
      <p className="text-xs text-muted-foreground">
        No totals reported for this snapshot.
      </p>
    );
  const bytes = snapshot.totals["total-files-size"];
  const price = Number(rate);
  const estimate =
    bytes && rate && price >= 0
      ? (Number(bytes) / 1024 ** 3) * price
      : undefined;
  return (
    <section aria-label="Snapshot statistics" className="space-y-2">
      <h3 className="text-sm font-semibold">
        {compare ? "Compare with current snapshot" : "Snapshot statistics"}
      </h3>
      <div
        data-tab-scroll="stats"
        className="overflow-x-auto rounded-md border"
      >
        <table className="w-full text-right text-sm tabular-nums">
          <thead className="bg-muted/40">
            <tr>
              <th className="p-2 text-left">Metric</th>
              <th className="p-2">{compare ? "Selected" : "Reported total"}</th>
              {compare && (
                <>
                  <th className="p-2">Current</th>
                  <th className="p-2">Change to current</th>
                </>
              )}
            </tr>
          </thead>
          <tbody>
            {metrics.map(([key, label]) => {
              const a = snapshot.totals[key];
              const b = compare?.totals[key];
              const delta = a && b ? BigInt(b) - BigInt(a) : undefined;
              return (
                <tr className="border-t" key={key}>
                  <th scope="row" className="p-2 text-left font-normal">
                    {label}
                  </th>
                  <td className="p-2">
                    {a ? BigInt(a).toLocaleString() : "—"}
                  </td>
                  {compare && (
                    <>
                      <td className="p-2">
                        {b ? BigInt(b).toLocaleString() : "—"}
                      </td>
                      <td className="p-2">
                        {delta !== undefined && delta > 0n ? "+" : ""}
                        {delta?.toLocaleString() ?? "—"}
                      </td>
                    </>
                  )}
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>
      {bytes && (
        <details>
          <summary className="cursor-pointer text-xs text-muted-foreground">
            Estimate storage cost
          </summary>

          <div className="flex flex-wrap items-center gap-2 text-sm">
            <label>
              Storage rate (USD per GiB per month){" "}
              <input
                className="w-24 rounded-md border bg-background px-2 py-1"
                type="number"
                min="0"
                step="any"
                value={rate}
                onChange={(event) => setRate(event.currentTarget.value)}
              />
            </label>
            {estimate !== undefined && Number.isFinite(estimate) && (
              <output>
                {estimate.toLocaleString("en-US", {
                  style: "currency",
                  currency: "USD",
                  maximumFractionDigits: 4,
                })}{" "}
                per month
              </output>
            )}
          </div>
        </details>
      )}
      <p className="text-xs text-muted-foreground">
        Writer-reported totals. Estimates cover files in this snapshot only.
        Shared files, retained history and request charges affect the bill.
      </p>
    </section>
  );
}
