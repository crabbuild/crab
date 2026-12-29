import { useState } from "react";
import { AlertTriangleIcon, GitCompareArrowsIcon } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Link } from "@/components/navigation/link";
import type { Repository } from "@/lib/api";
import { repoHref } from "@/lib/repository-route";
import { ImpactScan } from "./table-impact";
import type { IcebergTableView } from "@/lib/contracts";
import type { DiffReviewState } from "./diff/model";
import { MigrationPreview } from "./table-migration";
import { Quality } from "./table-quality";
import { Rows3Icon, ShieldCheckIcon, Columns3Icon } from "lucide-react";
import { SchemaDiff, RowDiff } from "./table-diff-view";
import { risks, compareSchema, type Pair } from "./table-diff";

type Repo = Pick<Repository, "owner" | "name">;
export function Review({
  repo,
  commit,
  snapshot,
  table,
  fields,
  href,
}: {
  repo: Repo;
  commit: string;
  snapshot?: string;
  table: string;
  fields: Pair[];
  href?: string;
}) {
  const dot = table.lastIndexOf(".");
  const changed = fields.filter((f) => f.change);
  const warnings = changed.flatMap((f) =>
    risks(f).map((reason) => ({ field: f, reason })),
  );
  const names = new Set(
    changed.flatMap((f) => (f.before ? [f.before.name] : [])),
  );
  return (
    <section
      aria-label="Review impact"
      className="space-y-3 rounded-lg border bg-muted/20 p-4"
    >
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-2 text-sm font-semibold">
          {warnings.length ? (
            <>
              <AlertTriangleIcon className="size-4 text-amber-600" />
              {warnings.length} potential breaking{" "}
              {warnings.length === 1 ? "change" : "changes"}
            </>
          ) : (
            <>
              <GitCompareArrowsIcon className="size-4 text-info" />
              {changed.length
                ? "Review downstream impact"
                : "No schema changes"}
            </>
          )}
        </div>
        {!!changed.length && (
          <MigrationPreview
            fields={fields}
            table={table}
            commit={commit}
            snapshot={snapshot}
            href={repoHref(repo, {
              view: "tables",
              rev: commit,
              namespace: table.slice(0, dot),
              table: table.slice(dot + 1),
              snapshot,
              panel: "sql",
            })}
          />
        )}
        {href && (
          <Link
            className="inline-flex items-center gap-1 text-sm font-medium text-info hover:underline"
            href={href}
          >
            Open in Tables →
          </Link>
        )}
      </div>
      {!!warnings.length && (
        <ul className="max-h-44 divide-y overflow-auto text-xs">
          {warnings.map(({ field, reason }) => (
            <li
              key={field.id + reason}
              className="flex flex-wrap justify-between gap-2 py-2"
            >
              <code className="wrap-anywhere">
                {field.before?.name ?? field.after?.name}
                {reason === "Renamed" ? " → " + field.after?.name : ""}
              </code>
              <span>{reason}</span>
            </li>
          ))}
        </ul>
      )}
      <div className="text-xs text-muted-foreground">
        Scan up to 20 shared files for dashboard bindings and SQL references. No
        queries will run.
      </div>
      <ImpactScan
        key={commit + table}
        repo={repo}
        commit={commit}
        table={table}
        names={names}
      />
    </section>
  );
}

function records(view: IcebergTableView) {
  const snapshot = [...view.snapshot_context, ...view.snapshots].find(
    (s) => s.id === view.current_snapshot,
  );
  const value = snapshot?.totals["total-records"];
  return value && /^\d+$/.test(value)
    ? BigInt(value).toLocaleString()
    : "Unknown";
}

export default function SemanticDiff({
  base,
  current,
  access,
  namespace,
  name,
  from,
  ...props
}: {
  access?: DiffReviewState["tableAccess"];
  namespace: string;
  name: string;
  from: string;
  repo: Repo;
  table: string;
  commit: string;
  href: string;
  base: IcebergTableView;
  current: IcebergTableView;
}) {
  const schema = compareSchema(base.schema, current.schema);
  const [tab, setTab] = useState("Schema");
  const source = access && {
    ...access,
    commit: props.commit,
    namespace,
    table: name,
    current: current.current_snapshot,
  };
  const versions = { from: { commit: from }, to: { commit: props.commit } };
  return (
    <div className="min-w-0 space-y-3 py-4 text-sm">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <strong className="wrap-anywhere">{props.table}</strong>
        <span className="text-xs text-muted-foreground">
          Physical records · {records(base)} → {records(current)}
        </span>
      </div>
      {schema ? (
        <>
          <Review {...props} fields={schema.fields} />
          {source && (
            <div className="inline-flex max-w-full rounded-lg bg-muted p-1">
              {(["Schema", "Rows", "Quality"] as const).map((label) => {
                const Icon =
                  label === "Schema"
                    ? Columns3Icon
                    : label === "Rows"
                      ? Rows3Icon
                      : ShieldCheckIcon;
                return (
                  <Button
                    key={label}
                    size="sm"
                    variant={tab === label ? "outline" : "ghost"}
                    aria-pressed={tab === label}
                    onClick={() => setTab(label)}
                  >
                    <Icon className="max-sm:hidden" />
                    {label}
                  </Button>
                );
              })}
            </div>
          )}
          <div hidden={!!source && tab !== "Schema"}>
            <SchemaDiff {...schema} />
          </div>
          {source && (
            <>
              <div hidden={tab !== "Rows"}>
                <RowDiff
                  source={source}
                  canCompute
                  {...versions}
                  fields={schema.fields}
                />
              </div>
              <div hidden={tab !== "Quality"}>
                <Quality
                  source={source}
                  {...versions}
                  fields={schema.fields}
                  branch=""
                  left={base.current_snapshot}
                  right={current.current_snapshot}
                />
              </div>
            </>
          )}
        </>
      ) : (
        <p role="alert">Schema unavailable. Review the snapshot metadata.</p>
      )}
    </div>
  );
}
