import type { DiffReviewState } from "./model";
import { lazy, Suspense, useState } from "react";
import { Result } from "@/components/request/result";
import { endpoint, useRequest, type Diff, type Repository } from "@/lib/api";
import type { IcebergBrowserView, IcebergTableView } from "@/lib/contracts";

import { repoHref } from "@/lib/repository-route";
const SemanticDiff = lazy(() => import("../table-review"));
export function TableFileDiff({
  repo,
  file,
  access,
}: {
  repo: Pick<Repository, "owner" | "name">;
  file: Diff;
  access?: DiffReviewState["tableAccess"];
}) {
  const [open, setOpen] = useState(false);
  const match = /^\.iceberg\/((?:[a-z0-9_]+\/)+)([a-z0-9_]+)\.json$/.exec(
    file.path,
  );
  if (!match) return null;
  const [, folder, table] = match;
  const namespace = folder.slice(0, -1).replaceAll("/", ".");
  return (
    <details
      className="border-b px-4 py-3 text-sm"
      onToggle={(event) => setOpen(event.currentTarget.open)}
    >
      <summary className="cursor-pointer font-medium">
        Iceberg table changes
      </summary>
      {open && (
        <Details
          access={access}
          repo={repo}
          namespace={namespace}
          table={table}
          file={file}
        />
      )}
    </details>
  );
}

function Details({
  repo,
  namespace,
  table,
  file,
  access,
}: {
  repo: Pick<Repository, "owner" | "name">;
  namespace: string;
  table: string;
  file: Diff;
  access?: DiffReviewState["tableAccess"];
}) {
  const before = useRequest<IcebergBrowserView>(
    file.base && file.old
      ? endpoint(repo, "tables", { rev: file.base, namespace, table })
      : null,
  );
  const after = useRequest<IcebergBrowserView>(
    file.new
      ? endpoint(repo, "tables", { rev: file.commit, namespace, table })
      : null,
  );
  const display = (
    old: IcebergTableView | null,
    current: IcebergTableView | null,
  ) =>
    old || current ? (
      <>
        {old &&
          current &&
          file.base &&
          (old.location === current.location ? (
            <Suspense fallback={<p role="status">Reading fields…</p>}>
              <SemanticDiff
                access={
                  before.data?.can_compute && after.data?.can_compute
                    ? access
                    : undefined
                }
                namespace={namespace}
                name={table}
                from={file.base}
                repo={repo}
                table={namespace + "." + table}
                commit={file.commit}
                base={old}
                current={current}
                href={repoHref(repo, {
                  view: "tables",
                  rev: file.commit,
                  namespace,
                  table,
                  panel: "compare",
                  from_commit: file.base,
                  to_commit: file.commit,
                  rows: "true",
                })}
              />
            </Suspense>
          ) : (
            <p role="alert" className="py-3 text-sm font-medium">
              Table replaced. Review the two definitions independently.
            </p>
          ))}
        {(!old || !current) && (
          <p className="py-3 font-semibold">
            {current
              ? "Table created"
              : "Table removed · Check downstream readers"}
          </p>
        )}
        <details className="my-3">
          <summary className="cursor-pointer text-xs font-medium">
            Snapshot IDs and schema JSON
          </summary>
          <Comparison old={old} current={current} />
        </details>
      </>
    ) : (
      <p className="mt-2 text-muted-foreground">
        Table metadata is unavailable.
      </p>
    );
  const compare = (old: IcebergTableView | null) =>
    file.new ? (
      <Result state={after}>{(value) => display(old, value.table)}</Result>
    ) : (
      display(old, null)
    );
  return file.base && file.old ? (
    <Result state={before}>{(value) => compare(value.table)}</Result>
  ) : (
    compare(null)
  );
}

function Comparison({
  old,
  current,
}: {
  old: IcebergTableView | null;
  current: IcebergTableView | null;
}) {
  const previousSchema = JSON.stringify(old?.schema, null, 2);
  const currentSchema = JSON.stringify(current?.schema, null, 2);
  const oldIds = new Set(old?.snapshots.map(({ id }) => id));
  const currentIds = new Set(current?.snapshots.map(({ id }) => id));
  const full =
    (old?.snapshot_count ?? 0) === oldIds.size &&
    (current?.snapshot_count ?? 0) === currentIds.size;
  const added = full
    ? (current?.snapshots.filter(({ id }) => !oldIds.has(id)) ?? [])
    : [];
  const removed = full
    ? (old?.snapshots.filter(({ id }) => !currentIds.has(id)) ?? [])
    : [];
  return (
    <div className="mt-3 space-y-3">
      <dl className="grid gap-2 sm:grid-cols-[9rem_minmax(0,1fr)]">
        <dt>Current snapshot</dt>
        <dd className="break-all font-mono">
          {old?.current_snapshot ?? "None"} →{" "}
          {current?.current_snapshot ?? "None"}
        </dd>
        <dt>Snapshot count</dt>
        <dd>
          {old?.snapshot_count ?? 0} → {current?.snapshot_count ?? 0}
        </dd>
      </dl>
      {added.length > 0 && (
        <p className="break-all">
          Added snapshots {added.map(({ id }) => id).join(", ")}
        </p>
      )}
      {removed.length > 0 && (
        <p className="break-all">
          Removed snapshots {removed.map(({ id }) => id).join(", ")}
        </p>
      )}
      {previousSchema !== currentSchema ? (
        <div className="grid gap-3 md:grid-cols-2">
          {[
            [old, previousSchema, "Previous schema"],
            [current, currentSchema, "New schema"],
          ].map(([side, schema, label]) => (
            <section
              key={String(label)}
              className="min-w-0 overflow-hidden rounded-md border"
            >
              <h3 className="border-b px-3 py-2 font-medium">
                {String(label)}
              </h3>
              <pre className="max-h-64 overflow-auto p-3 text-xs">
                {typeof schema === "string" && schema !== "null"
                  ? schema
                  : side
                    ? "Preview unavailable"
                    : "Table absent"}
              </pre>
            </section>
          ))}
        </div>
      ) : (
        <p>
          {old?.schema && current?.schema
            ? "Current schema is unchanged."
            : "Schema preview unavailable."}
        </p>
      )}
    </div>
  );
}
