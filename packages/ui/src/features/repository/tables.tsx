import { ChevronRightIcon, FolderIcon, Table2Icon } from "lucide-react";
import { useState, type ReactNode } from "react";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  endpoint,
  navigate,
  useRequest,
  type Refs,
  type Repository,
} from "@/lib/api";
import type { IcebergBrowserView, IcebergTableView } from "@/lib/contracts";
import { short } from "@/lib/format";
import { repoHref, revisionAddress } from "@/lib/repository-route";
import { TableActions } from "./table-actions";
import { ComputeAccess } from "./table-compute";
import { TableRows, topLevelColumns } from "./table-rows";
import { TableMaintenance } from "./tables-maintenance";
import { RevisionPicker } from "./refs/picker";

type Props = {
  repo: Repository;
  refs: Refs;
  revision?: string;
  url: URL;
  account: boolean;
  csrf: string;
};

export default function RepositoryTables({
  repo,
  refs,
  revision,
  url,
  account,
  csrf,
}: Props) {
  const namespace = url.searchParams.get("namespace") ?? undefined;
  const table = url.searchParams.get("table") ?? undefined;
  const snapshot = table
    ? (url.searchParams.get("snapshot") ?? undefined)
    : undefined;
  const cursor = table
    ? undefined
    : url.searchParams.get("cursor") || undefined;
  const params = { view: "tables", rev: revision };
  const firstPage = repoHref(repo, { ...params, namespace });
  const state = useRequest<IcebergBrowserView>(
    endpoint(repo, "tables", {
      rev: revision,
      namespace,
      table,
      cursor,
      snapshot,
    }),
    repo.id,
  );
  return (
    <section className="mx-auto w-full max-w-5xl min-w-0 space-y-5 p-4 md:p-6">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <h1 className="text-lg font-semibold">Tables</h1>
        {revision && (
          <RevisionPicker
            refs={refs}
            revision={revision}
            onSelect={(name) =>
              navigate(
                repoHref(repo, {
                  view: "tables",
                  rev: revisionAddress(refs, name),
                }),
              )
            }
          />
        )}
      </div>
      <Result state={state} timingLabel="Iceberg tables">
        {({
          can_compute,
          connection,
          commit,
          namespaces,
          tables,
          next_cursor,
          table: detail,
        }) =>
          connection ? (
            <div className="space-y-5">
              <nav
                aria-label="Table namespace"
                className="flex flex-wrap items-center gap-2 text-sm"
              >
                <Link className="hover:underline" href={repoHref(repo, params)}>
                  Namespaces
                </Link>
                {namespace?.split(".").map((level, index, levels) => {
                  const path = levels.slice(0, index + 1).join(".");
                  return (
                    <span key={path} className="flex gap-2">
                      <span aria-hidden="true">/</span>
                      <Link
                        className="hover:underline"
                        href={repoHref(repo, { ...params, namespace: path })}
                      >
                        {level}
                      </Link>
                    </span>
                  );
                })}
                {table && <span aria-current="page">/ {table}</span>}
              </nav>
              {account &&
                !cursor &&
                snapshot === undefined &&
                repo.access === "write" &&
                !repo.archived &&
                commit &&
                connection.reference.startsWith("refs/heads/") && (
                  <TableActions
                    key={`${connection.reference}:${commit}:${namespace}:${table}`}
                    repo={repo}
                    csrf={csrf}
                    reference={connection.reference}
                    expectedHead={commit}
                    snapshots={detail?.snapshots.filter(
                      (item) => item.id !== detail.current_snapshot,
                    )}
                    namespace={namespace}
                    table={table}
                    onRefresh={state.retry}
                    onComplete={(namespace, table) => {
                      if (table) {
                        navigate(
                          repoHref(repo, { ...params, namespace, table }),
                        );
                      } else {
                        navigate(repoHref(repo, { ...params, namespace }));
                      }
                      state.retry();
                    }}
                  />
                )}
              {detail ? (
                <TableDetails
                  table={detail}
                  selected={snapshot}
                  snapshotLink={(id) =>
                    repoHref(repo, {
                      view: "tables",
                      rev: commit ?? revision,
                      namespace,
                      table,
                      snapshot: id,
                    })
                  }
                >
                  {(schema) =>
                    commit &&
                    namespace &&
                    table && (
                      <TableRows
                        key={JSON.stringify([
                          repo.id,
                          commit,
                          namespace,
                          table,
                          snapshot,
                          url.searchParams.get("other"),
                        ])}
                        csrf={csrf}
                        canCompute={can_compute}
                        reference={connection.reference}
                        current={detail.current_snapshot}
                        schema={schema}
                        other={url.searchParams.get("other") ?? undefined}
                        snapshot={snapshot}
                        repo={repo}
                        commit={commit}
                        namespace={namespace}
                        table={table}
                      />
                    )
                  }
                </TableDetails>
              ) : (
                <section className="space-y-3" aria-label="Catalog entries">
                  {namespaces.length + tables.length === 0 ? (
                    <p className="rounded-md border px-4 py-6 text-sm text-muted-foreground">
                      {cursor || next_cursor
                        ? "No catalog entries on this page."
                        : namespace
                          ? "This namespace is empty."
                          : "This revision has no Iceberg namespaces."}
                    </p>
                  ) : (
                    <ul className="divide-y rounded-md border">
                      {namespaces.map((name) => (
                        <CatalogEntry
                          key={`namespace:${name}`}
                          label={name.split(".").at(-1) ?? name}
                          kind="Namespace"
                          href={repoHref(repo, {
                            ...params,
                            rev: cursor && commit ? commit : revision,
                            namespace: name,
                          })}
                        />
                      ))}
                      {tables.map((name) => (
                        <CatalogEntry
                          key={`table:${name}`}
                          label={name}
                          kind="Table"
                          href={repoHref(repo, {
                            ...params,
                            rev: cursor && commit ? commit : revision,
                            namespace,
                            table: name,
                          })}
                        />
                      ))}
                    </ul>
                  )}
                  {(cursor || next_cursor) && (
                    <nav
                      aria-label="Catalog pages"
                      className="flex flex-wrap items-center justify-between gap-3"
                    >
                      {commit && (
                        <p className="text-xs text-muted-foreground">
                          Pinned to{" "}
                          <Link
                            className="font-mono underline-offset-4 hover:underline"
                            href={repoHref(repo, {
                              view: "commit",
                              rev: commit,
                            })}
                          >
                            {short(commit)}
                          </Link>
                        </p>
                      )}
                      <div className="ml-auto flex flex-wrap items-center gap-2">
                        {cursor && (
                          <Button asChild variant="ghost" size="sm">
                            <Link href={firstPage}>Back to first page</Link>
                          </Button>
                        )}
                        {next_cursor && (
                          <Button asChild variant="outline" size="sm">
                            <Link
                              href={repoHref(repo, {
                                ...params,
                                namespace,
                                cursor: next_cursor,
                              })}
                            >
                              Next page
                              <ChevronRightIcon
                                data-icon="inline-end"
                                aria-hidden="true"
                              />
                            </Link>
                          </Button>
                        )}
                      </div>
                    </nav>
                  )}
                </section>
              )}
              <details className="rounded-md border px-4 py-3">
                <summary className="cursor-pointer font-medium">
                  Connection settings
                </summary>
                <dl className="mt-3 grid gap-2 text-sm sm:grid-cols-[10rem_minmax(0,1fr)]">
                  <dt>REST catalog URI</dt>
                  <dd className="break-all font-mono">
                    {url.origin}/api/iceberg
                  </dd>
                  <dt>Warehouse</dt>
                  <dd className="break-all font-mono">
                    {connection.warehouse}
                  </dd>
                  <dt>S3 endpoint</dt>
                  <dd className="break-all font-mono">
                    {connection.s3_endpoint ??
                      "Use the S3 endpoint provided by your server operator"}
                  </dd>
                  <dt>Signing region</dt>
                  <dd className="font-mono">{connection.region}</dd>
                  <dt>Signing service</dt>
                  <dd className="font-mono">execute-api</dd>
                  <dt>S3 addressing</dt>
                  <dd>Path style</dd>
                  {commit && (
                    <>
                      <dt>Displayed commit</dt>
                      <dd>
                        <Link
                          className="font-mono hover:underline"
                          href={repoHref(repo, { view: "commit", rev: commit })}
                        >
                          {short(commit)}
                        </Link>
                      </dd>
                    </>
                  )}
                </dl>
                {account && (
                  <Link
                    className="mt-3 inline-block text-sm underline"
                    href="/-/settings/s3-keys"
                  >
                    Manage S3 access keys
                  </Link>
                )}
              </details>
              {account && repo.can_admin && !table && (
                <ComputeAccess repo={repo} csrf={csrf} />
              )}
              <TableMaintenance repo={repo} csrf={csrf} refs={refs} />
            </div>
          ) : (
            <p className="rounded-md border px-4 py-6 text-sm text-muted-foreground">
              Iceberg is unavailable for this repository.
            </p>
          )
        }
      </Result>
      {snapshot !== undefined && state.error && (
        <Button asChild variant="outline" size="sm">
          <Link href={repoHref(repo, { ...params, namespace, table })}>
            Back to current table
          </Link>
        </Button>
      )}
      {cursor && state.error && (
        <Button asChild variant="outline" size="sm">
          <Link href={firstPage}>Back to first page</Link>
        </Button>
      )}
    </section>
  );
}

function CatalogEntry({
  href,
  kind,
  label,
}: {
  href: string;
  kind: "Namespace" | "Table";
  label: string;
}) {
  const Icon = kind === "Namespace" ? FolderIcon : Table2Icon;
  return (
    <li>
      <Link
        className="flex min-w-0 items-center gap-3 px-4 py-2.5 text-sm hover:bg-muted focus-visible:bg-muted"
        href={href}
      >
        <Icon
          className="size-4 shrink-0 text-muted-foreground"
          aria-hidden="true"
        />
        <span className="min-w-0 grow break-all font-medium">{label}</span>
        <span className="shrink-0 text-xs text-muted-foreground">{kind}</span>
      </Link>
    </li>
  );
}

function TableDetails({
  table,
  selected,
  snapshotLink,
  children,
}: {
  table: IcebergTableView;
  selected?: string;
  snapshotLink: (id?: string) => string;
  children: (schema: ReturnType<typeof topLevelColumns>) => ReactNode;
}) {
  const recent = table.snapshots.length;
  const schema = topLevelColumns(table.schema);
  return (
    <article className="min-w-0 space-y-4">
      <div>
        <h2 className="break-all text-base font-medium">{table.name}</h2>
        <code className="break-all text-xs text-muted-foreground">
          {table.location}
        </code>
      </div>
      {selected !== undefined && (
        <div className="flex flex-wrap items-center justify-between gap-2 rounded-md border bg-muted/40 px-3 py-2 text-sm">
          <span>
            Viewing snapshot <code className="break-all">{selected}</code>
          </span>
          <Link className="underline" href={snapshotLink()}>
            Back to current table
          </Link>
        </div>
      )}
      <SnapshotStats table={table} selected={selected} />
      {children(schema)}
      <section className="space-y-2">
        <h3 className="text-sm font-semibold">
          {selected === undefined ? "Current schema" : "Snapshot schema"}
        </h3>
        {schema.length > 0 && (
          <div
            data-tab-scroll="schema"
            className="overflow-x-auto rounded-md border"
          >
            <table className="w-full text-left text-sm">
              <thead className="border-b bg-muted/40 text-muted-foreground">
                <tr>
                  <th scope="col" className="px-3 py-2 font-medium">
                    Column
                  </th>
                  <th scope="col" className="px-3 py-2 font-medium">
                    Type
                  </th>
                  <th scope="col" className="px-3 py-2 font-medium">
                    Required
                  </th>
                </tr>
              </thead>
              <tbody className="divide-y">
                {schema.map((column) => (
                  <tr key={column.name}>
                    <th scope="row" className="px-3 py-2 font-mono font-medium">
                      {column.name}
                    </th>
                    <td className="px-3 py-2 font-mono">{column.type}</td>
                    <td className="px-3 py-2">
                      {column.required ? "Yes" : "No"}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
        {table.schema ? (
          <details>
            <summary className="cursor-pointer text-sm text-muted-foreground">
              Schema JSON
            </summary>
            <pre className="mt-2 max-h-80 overflow-auto rounded-md border p-3 text-xs">
              {JSON.stringify(table.schema, null, 2)}
            </pre>
          </details>
        ) : (
          <p className="text-sm text-muted-foreground">
            Schema exceeds the preview limit.
          </p>
        )}
      </section>
      <section className="space-y-2">
        <h3 className="text-sm font-semibold">Snapshots</h3>
        {recent === 0 ? (
          <p className="text-sm text-muted-foreground">
            No snapshots have been committed.
          </p>
        ) : (
          <>
            {recent < table.snapshot_count && (
              <p className="text-sm text-muted-foreground">
                Showing the {recent} latest snapshots of {table.snapshot_count}.
              </p>
            )}
            <ul className="divide-y rounded-md border">
              {table.snapshots.map((snapshot) => (
                <li
                  className="flex flex-wrap items-center gap-x-4 gap-y-1 px-3 py-2 text-sm"
                  key={snapshot.id}
                >
                  <Link
                    href={snapshotLink(snapshot.id)}
                    aria-current={selected === snapshot.id ? "page" : undefined}
                    aria-label={`View snapshot ${snapshot.id}`}
                    className="font-mono underline underline-offset-4 aria-[current=page]:font-semibold"
                  >
                    {snapshot.id}
                  </Link>
                  <span>{snapshot.operation}</span>
                  <span>
                    {new Date(snapshot.timestamp_ms).toLocaleString()}
                  </span>
                  {table.current_snapshot === snapshot.id && (
                    <Badge variant="outline">Current</Badge>
                  )}
                </li>
              ))}
            </ul>
          </>
        )}
      </section>
    </article>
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
  table,
  selected,
}: {
  table: IcebergTableView;
  selected?: string;
}) {
  const [rate, setRate] = useState("");
  const current = table.snapshots.find(
    (item) => item.id === table.current_snapshot,
  );
  const snapshot =
    selected === undefined
      ? current
      : table.snapshots.find((item) => item.id === selected);
  if (!snapshot?.totals) return null;
  const compare = current && current.id !== snapshot.id ? current : undefined;
  const metrics = snapshotMetrics.filter(
    ([key]) =>
      snapshot.totals[key] !== undefined || compare?.totals[key] !== undefined,
  );
  if (!metrics.length) return null;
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
      )}
      <p className="text-xs text-muted-foreground">
        Writer-reported totals. Estimates cover files in this snapshot only.
        Shared files, retained history and request charges affect the bill.
      </p>
    </section>
  );
}
