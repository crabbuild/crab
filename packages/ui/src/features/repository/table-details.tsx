import {
  ChartNoAxesColumnIcon,
  CheckIcon,
  Columns3Icon,
  FileJsonIcon,
  GitCompareArrowsIcon,
  HistoryIcon,
  Rows3Icon,
  SearchIcon,
  SquareTerminalIcon,
  Table2Icon,
} from "lucide-react";
import { lazy, Suspense, useMemo, useState, type ReactNode } from "react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Disclosure } from "@/components/ui/collapsible";
import { Input } from "@/components/ui/input";
import {
  InputGroup,
  InputGroupInput,
  InputGroupAddon,
} from "@/components/ui/input-group";
import { Label } from "@/components/ui/label";
import {
  Table,
  TableHeader,
  TableRow,
  TableHead,
  TableBody,
  TableCell,
} from "@/components/ui/table";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { CopyButton } from "@/features/packages/copy-button";
import { endpoint, navigate, useRequest, type Refs } from "@/lib/api";
import type {
  IcebergBrowserView,
  IcebergTableView,
  IcebergSnapshot,
} from "@/lib/contracts";
import { formatBytes } from "@/lib/format";
import { repoHref } from "@/lib/repository-route";
import { TableControls } from "./table-controls";
import { FileAnalysis } from "./table-optimization";
import { StorageTrends } from "./table-storage";
import { TableRows, topLevelColumns, type TableSource } from "./table-rows";

const ServerSQL = lazy(() => import("./table-workbench"));
const ColumnProfile = lazy(() => import("./table-profile"));
const Compare = lazy(() => import("./table-compare"));
const panels = [
  ["overview", "Overview", Columns3Icon],
  ["preview", "Preview", Rows3Icon],
  ["sql", "SQL", SquareTerminalIcon],
  ["profile", "Profile", ChartNoAxesColumnIcon],
  ["compare", "Compare", GitCompareArrowsIcon],
  ["history", "History", HistoryIcon],
] as const;

type Props = TableSource & {
  refs: Refs;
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
  const available = panels.filter(([key]) => canCompute || key !== "profile");
  const requested = url.searchParams.get("panel");
  const panel =
    available.find(([key]) => key === requested)?.[0] ??
    (other ? "sql" : "overview");
  const schema = useMemo(() => topLevelColumns(detail.schema), [detail.schema]);
  const [projection, setProjection] = useState<string[]>();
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
      <div className="flex items-start justify-between gap-2">
        <div className="flex min-w-0 flex-wrap items-center gap-1.5">
          <div className="flex min-w-0 items-start gap-1.5">
            <h2 className="flex min-w-0 items-start gap-2 text-lg leading-8 font-semibold tracking-tight wrap-anywhere sm:text-xl/8">
              <Table2Icon className="mt-1.5 hidden size-5 shrink-0 text-info sm:block" />
              <span>{detail.name}</span>
            </h2>
            <CopyButton
              className="mt-1"
              value={detail.name}
              label="Copy table name"
              variant="ghost"
              size="icon-xs"
            />
          </div>
          <Badge variant="info">
            <span className="max-sm:sr-only">Iceberg </span>v
            {detail.format_version}
          </Badge>
        </div>
        <div className="flex shrink-0 items-center gap-1">
          {(canCompute || detail.sql_restricted) && (
            <TableControls
              {...props}
              id={detail.uuid}
              initialAlerts={detail.alerts}
              cols={schema.map((c) => c.name)}
            />
          )}
          {actions}
        </div>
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
        className="min-w-0 gap-4"
      >
        <div className="overflow-x-auto border-b pb-0.5">
          <TabsList
            variant="line"
            aria-label="Table views"
            className={
              canCompute
                ? "flex max-sm:grid max-sm:w-full max-sm:grid-cols-3 max-sm:group-data-[orientation=horizontal]/tabs:h-auto sm:group-data-[orientation=horizontal]/tabs:h-10"
                : "flex group-data-[orientation=horizontal]/tabs:h-10 max-sm:w-full"
            }
          >
            {available.map(([key, label, Icon]) => (
              <TabsTrigger
                key={key}
                value={key}
                className="px-1 after:bg-info max-sm:min-h-9 max-sm:flex-auto max-sm:text-xs sm:px-3"
              >
                <Icon className="hidden sm:block" />
                {label}
                {key === "history" && (
                  <span className="rounded-full bg-secondary px-1.5 text-xs tabular-nums text-muted-foreground max-sm:sr-only">
                    {detail.snapshot_count}
                  </span>
                )}
              </TabsTrigger>
            ))}
          </TabsList>
        </div>
        <Workspace value="overview" active={panel === "overview"}>
          <div className="grid items-start gap-5 lg:grid-cols-[minmax(0,1fr)_21rem]">
            <Columns
              detail={detail}
              schema={schema}
              historical={snapshot !== undefined}
              onQuery={
                canCompute
                  ? (fields) => {
                      setProjection([...fields]);
                      selectPanel("sql");
                    }
                  : undefined
              }
            />
            <aside
              aria-label="Table details"
              className="flex min-w-0 flex-col gap-4 rounded-lg border bg-card p-4"
            >
              <h3 className="m-0 font-semibold">Table details</h3>
              <dl className="space-y-4 text-sm">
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
                  <dd className="flex items-center justify-between gap-2 break-all font-mono text-[length:var(--text-caption)]">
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
                    <dd className="wrap-anywhere text-xs text-muted-foreground">
                      {selected.operation} ·{" "}
                      {new Date(selected.timestamp_ms).toLocaleString()}
                    </dd>
                  )}
                </div>
                <div>
                  <dt className="text-muted-foreground">Storage location</dt>
                  <dd className="mt-1 flex items-start justify-between gap-2">
                    <code className="break-all">{detail.location}</code>
                    <CopyButton
                      value={detail.location}
                      label="Copy storage location"
                      size="icon-xs"
                      variant="ghost"
                    />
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
        </Workspace>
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
                recovery={url.searchParams.get("recover") ?? undefined}
                shared={url.searchParams.get("shared") ?? undefined}
                projection={projection}
              />
            </Suspense>
          ) : (
            <p className="rounded-md border p-4 text-muted-foreground">
              {detail.sql_restricted
                ? "This table limits new server SQL runs to administrators."
                : "Server SQL requires a signed-in account with compute access."}{" "}
              Contact a repository administrator or open Preview to query
              locally.
            </p>
          )}
        </Workspace>
        {canCompute && (
          <Workspace value="profile" active={panel === "profile"}>
            <Suspense fallback={<p role="status">Loading profiler…</p>}>
              <ColumnProfile {...props} schema={schema} />
            </Suspense>
          </Workspace>
        )}
        <TabsContent value="compare" className="min-w-0">
          <Suspense fallback={<p role="status">Loading comparison…</p>}>
            <Compare {...props} />
          </Suspense>
        </TabsContent>
        <TabsContent value="history" className="min-w-0">
          <History {...props} snapshotLink={snapshotLink} />
        </TabsContent>
      </Tabs>
    </article>
  );
}

// Preserve schema filters, editors and rows across panel changes. Mounting SQL
// early would load its bundle and look up secondary inputs before first use.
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

// Keep each panel’s outer div as its only scroll container for sticky
// headers and tab restoration. The shared Table wrapper uses display: contents.
function Columns({
  detail,
  schema,
  historical,
  onQuery,
}: {
  detail: IcebergTableView;
  schema: ReturnType<typeof topLevelColumns>;
  historical: boolean;
  onQuery?: (fields: string[]) => void;
}) {
  const [fields, setFields] = useState<string[]>();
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
        <h3 className="m-0 font-semibold">
          {historical ? "Snapshot schema" : "Current schema"}{" "}
          {detail.schema != null && (
            <span
              role="status"
              className="ml-1 rounded-full bg-secondary px-2 py-0.5 text-xs font-medium tabular-nums text-muted-foreground"
            >
              {term && `${matches.length} of `}
              {schema.length} {schema.length === 1 ? "column" : "columns"}
            </span>
          )}
        </h3>
        {onQuery && schema.length > 0 && !fields && (
          <Button size="sm" variant="outline" onClick={() => setFields([])}>
            <SquareTerminalIcon data-icon="inline-start" />
            Query columns
          </Button>
        )}
        {schema.length > 0 && (
          <InputGroup className="sm:ml-auto sm:max-w-64">
            <InputGroupAddon>
              <SearchIcon />
            </InputGroupAddon>
            <InputGroupInput
              aria-label="Search columns"
              type="search"
              placeholder="Name, type or description"
              value={query}
              onChange={(e) => {
                setQuery(e.currentTarget.value);
                setPage(0);
              }}
            />
          </InputGroup>
        )}
      </header>
      {onQuery && fields && (
        <div className="flex flex-wrap items-center gap-2 rounded-md bg-muted px-3 py-2 text-xs">
          <span role="status" className="mr-auto font-medium">
            {fields.length
              ? `${fields.length} selected`
              : "Select columns below"}
          </span>
          <Button
            size="sm"
            variant="ghost"
            onClick={() => setFields(undefined)}
          >
            Cancel
          </Button>
          <Button
            size="sm"
            disabled={!fields.length}
            onClick={() => onQuery(fields)}
          >
            <SquareTerminalIcon data-icon="inline-start" />
            Open in SQL
          </Button>
        </div>
      )}
      {detail.schema == null ? (
        <p className="text-muted-foreground">
          Schema exceeds the preview limit. Use Connect to inspect it in an
          Iceberg engine.
        </p>
      ) : (
        <>
          {matches.length ? (
            <div
              key={`${page}:${term}`}
              data-tab-scroll="schema"
              className="max-h-[60vh] scroll-pt-10 overflow-auto rounded-lg border *:data-[slot=table-container]:contents max-sm:[&_tr>*]:px-1.5"
            >
              <Table aria-label="Table schema" className="text-left">
                <TableHeader className="sticky top-0 z-10 bg-muted text-xs [&_th]:text-muted-foreground">
                  <TableRow className="[&_th]:px-3">
                    <TableHead scope="col">
                      <span className="max-sm:sr-only">Field </span>ID
                    </TableHead>
                    <TableHead scope="col">Column</TableHead>
                    <TableHead scope="col">Type</TableHead>
                    <TableHead scope="col" className="text-center">
                      <span className="max-sm:sr-only">Required</span>
                      <span aria-hidden="true" className="sm:hidden">
                        Req.
                      </span>
                    </TableHead>
                  </TableRow>
                </TableHeader>
                <TableBody className="[&_tr>*]:align-top">
                  {matches.slice(start, start + size).map((column) => (
                    <TableRow
                      key={column.name}
                      className="group hover:bg-muted focus-within:bg-muted"
                    >
                      <TableCell className="w-px px-3 py-2 text-xs leading-6 tabular-nums text-muted-foreground">
                        {column.id ?? "—"}
                      </TableCell>
                      <TableHead
                        scope="row"
                        className="min-w-24 px-3 py-2 font-normal whitespace-normal wrap-anywhere sm:min-w-36"
                      >
                        <div className="flex items-center gap-1">
                          {fields && (
                            <Checkbox
                              className="mr-2"
                              aria-label={`Select ${column.name}`}
                              checked={fields.includes(column.name)}
                              onCheckedChange={(checked) =>
                                setFields(
                                  checked
                                    ? [...fields, column.name]
                                    : fields.filter(
                                        (name) => name !== column.name,
                                      ),
                                )
                              }
                            />
                          )}
                          <code className="font-medium sm:text-[length:var(--text-caption)] sm:whitespace-nowrap">
                            {column.name}
                          </code>
                          <CopyButton
                            className="text-muted-foreground pointer-fine:opacity-0 group-hover:opacity-100 focus-visible:opacity-100"
                            size="icon-xs"
                            variant="ghost"
                            label={"Copy column " + column.name}
                            value={column.name}
                          />
                        </div>
                        {column.doc && (
                          <p className="m-0 text-xs text-muted-foreground group-has-[[role=checkbox]]:pl-7">
                            {column.doc}
                          </p>
                        )}
                      </TableHead>
                      <TableCell className="px-3 py-2 font-mono text-xs leading-6">
                        <span className="sm:rounded sm:bg-secondary sm:px-1.5 sm:py-0.5">
                          {column.type}
                        </span>
                      </TableCell>
                      <TableCell className="w-px px-3 py-2 text-center leading-6">
                        <span className="sr-only">
                          {column.required ? "Yes" : "No"}
                        </span>
                        {column.required ? (
                          <CheckIcon
                            aria-hidden="true"
                            className="inline size-4"
                          />
                        ) : (
                          <span
                            aria-hidden="true"
                            className="text-muted-foreground"
                          >
                            —
                          </span>
                        )}
                      </TableCell>
                    </TableRow>
                  ))}
                </TableBody>
              </Table>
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
          <Disclosure
            summaryClassName="w-fit text-sm text-muted-foreground hover:text-foreground"
            summary={
              <>
                <FileJsonIcon className="size-4" /> Schema JSON
              </>
            }
          >
            <div className="mt-2 overflow-hidden rounded-md border">
              <div className="flex justify-end border-b bg-muted p-1">
                <CopyButton label="Copy schema JSON" size="xs" value={json} />
              </div>
              <pre className="max-h-80 overflow-auto p-3 text-xs">{json}</pre>
            </div>
          </Disclosure>
        </>
      )}
    </section>
  );
}

const historyMetrics = [
  ["total-records", "Physical records"],
  ["total-data-files", "Data files"],
  ["total-files-size", "File size"],
] as const;

function History({
  repo,
  namespace,
  table,
  detail,
  commit,
  snapshot,
  canCompute,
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
  const page = offset
    ? state.data?.commit === commit && state.data.table?.name === detail.name
      ? state.data.table.snapshots
      : []
    : detail.snapshots;
  function rows(items: IcebergSnapshot[]) {
    return (
      <div className="max-h-[65vh] overflow-auto rounded-lg border *:data-[slot=table-container]:contents">
        <Table
          aria-label="Snapshots"
          className="text-left max-lg:block lg:whitespace-nowrap"
        >
          <TableHeader className="sticky top-0 z-10 bg-muted text-xs [&_th]:text-muted-foreground max-lg:sr-only">
            <TableRow>
              {[
                "Snapshot ID",
                "Operation",
                "Committed",
                ...historyMetrics.map(([, label]) => label),
              ].map((label) => (
                <TableHead
                  key={label}
                  scope="col"
                  className="px-3 nth-[n+4]:text-right"
                >
                  {label}
                </TableHead>
              ))}
            </TableRow>
          </TableHeader>
          <TableBody className="max-lg:block max-lg:[&_tr>*]:h-auto max-lg:[&_tr>*]:p-0 max-lg:[&_tr>*]:whitespace-normal">
            {items.map((item) => (
              <TableRow
                className="tabular-nums hover:bg-muted focus-within:bg-muted max-lg:grid max-lg:grid-cols-3 max-lg:items-start max-lg:gap-2 max-lg:p-3 max-sm:gap-y-1"
                key={item.id}
              >
                <TableHead
                  scope="row"
                  className="col-span-full text-left font-normal lg:px-3 lg:py-3"
                >
                  <div className="flex flex-wrap items-center gap-2">
                    <Link
                      href={snapshotLink(item.id)}
                      aria-label={"View snapshot " + item.id}
                      aria-current={snapshot === item.id ? "page" : undefined}
                      className="font-mono text-info underline-offset-4 hover:underline"
                    >
                      {item.id}
                    </Link>
                    {detail.current_snapshot === item.id && (
                      <Badge variant="success">Current</Badge>
                    )}
                    {snapshot === item.id && (
                      <Badge variant="info">Selected</Badge>
                    )}
                    {item.id !== detail.current_snapshot && (
                      <Link
                        className="inline-flex items-center gap-1 text-xs text-muted-foreground hover:text-foreground hover:underline"
                        aria-label={`Compare snapshot ${item.id} with current`}
                        href={repoHref(repo, {
                          view: "tables",
                          rev: commit,
                          namespace,
                          table,
                          panel: "compare",
                          from_commit: commit,
                          from_snapshot: item.id,
                          to_commit: commit,
                        })}
                      >
                        <GitCompareArrowsIcon className="size-3.5" /> Compare
                      </Link>
                    )}
                  </div>
                </TableHead>
                <TableCell className="wrap-anywhere max-lg:text-xs lg:px-3">
                  {item.operation}
                </TableCell>
                <TableCell className="col-span-2 max-lg:text-right max-lg:text-xs max-lg:text-muted-foreground lg:px-3">
                  {new Date(item.timestamp_ms).toLocaleString()}
                </TableCell>
                {historyMetrics.map(([key, label]) => {
                  const value = item.totals[key];
                  return (
                    <TableCell
                      className="wrap-anywhere max-lg:text-xs max-sm:col-span-full max-sm:flex max-sm:justify-between lg:px-3 lg:text-right"
                      key={key}
                      title={value}
                    >
                      <span
                        aria-hidden="true"
                        className="block text-muted-foreground lg:hidden"
                      >
                        {label}
                      </span>
                      {!value
                        ? "—"
                        : key === "total-files-size"
                          ? formatBytes(Number(value))
                          : BigInt(value).toLocaleString()}
                    </TableCell>
                  );
                })}
              </TableRow>
            ))}
          </TableBody>
        </Table>
      </div>
    );
  }
  return (
    <section className="min-w-0 space-y-3">
      <div className="flex flex-wrap items-center gap-2">
        <h3 className="my-0 mr-auto font-semibold">Snapshots</h3>
        {canCompute && (
          <FileAnalysis
            repo={repo}
            commit={commit}
            namespace={namespace}
            table={table}
            snapshot={snapshot}
            current={detail.current_snapshot}
          />
        )}
        <StorageTrends
          key={offset}
          snapshots={page}
          snapshotLink={snapshotLink}
        />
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
          {() =>
            page.length ? (
              rows(page)
            ) : (
              <p role="alert">
                History does not match this table revision. Reopen the table.
              </p>
            )
          }
        </Result>
      )}
      <p className="text-xs text-muted-foreground">
        Open a snapshot to inspect its schema and compare reported totals with
        the current snapshot.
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
    <section
      aria-label="Snapshot statistics"
      className="flex min-w-0 flex-col gap-2"
    >
      <h3 className="m-0 border-t pt-4 font-semibold">
        {compare ? "Compare with current snapshot" : "Snapshot statistics"}
      </h3>
      <div
        data-tab-scroll="stats"
        className="overflow-x-auto rounded-md border *:data-[slot=table-container]:contents"
      >
        <Table
          aria-label="Snapshot statistics"
          className="bg-background text-right tabular-nums max-sm:text-xs max-sm:[&_tr>*]:px-1.5"
        >
          <TableHeader className="bg-muted text-xs [&_th]:text-muted-foreground">
            <TableRow>
              <TableHead
                scope="col"
                className="sticky left-0 bg-muted p-2 text-left"
              >
                Metric
              </TableHead>
              <TableHead scope="col" className="text-right">
                {compare ? "Selected" : "Reported total"}
              </TableHead>
              {compare && (
                <>
                  <TableHead scope="col" className="text-right">
                    Current
                  </TableHead>
                  <TableHead scope="col" className="text-right">
                    Change<span className="max-sm:sr-only"> to current</span>
                  </TableHead>
                </>
              )}
            </TableRow>
          </TableHeader>
          <TableBody>
            {metrics.map(([key, label]) => {
              const a = snapshot.totals[key];
              const b = compare?.totals[key];
              const delta = a && b ? BigInt(b) - BigInt(a) : undefined;
              return (
                <TableRow key={key}>
                  <TableHead
                    scope="row"
                    className="sticky left-0 bg-background font-normal whitespace-normal"
                  >
                    {label}
                  </TableHead>
                  <TableCell>{a ? BigInt(a).toLocaleString() : "—"}</TableCell>
                  {compare && (
                    <>
                      <TableCell>
                        {b ? BigInt(b).toLocaleString() : "—"}
                      </TableCell>
                      <TableCell>
                        {delta !== undefined && delta > 0n ? "+" : ""}
                        {delta?.toLocaleString() ?? "—"}
                      </TableCell>
                    </>
                  )}
                </TableRow>
              );
            })}
          </TableBody>
        </Table>
      </div>
      {bytes && (
        <Disclosure
          summaryClassName="py-1 text-sm text-muted-foreground hover:text-foreground"
          summary="Estimate storage cost"
        >
          <div className="mt-2 flex flex-wrap items-center gap-2 text-sm wrap-anywhere">
            <Label className="flex flex-wrap items-center gap-2">
              Storage rate (USD per GiB per month){" "}
              <Input
                className="w-24"
                type="number"
                min="0"
                step="any"
                value={rate}
                onChange={(event) => setRate(event.currentTarget.value)}
              />
            </Label>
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
          <p className="mt-2 mb-0 text-xs text-muted-foreground">
            Estimates use the file size reported by this snapshot. Shared files,
            retained history and request charges affect the bill.
          </p>
        </Disclosure>
      )}
    </section>
  );
}
