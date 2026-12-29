import { Retrieval } from "./retrieval";
import { qualityReport } from "./quality";
import { GateResult } from "./quality-checks";
import { KeyReview } from "./key-review";
import { RowReview } from "./row-review";
import { Disclosure } from "@/components/ui/collapsible";
import { FieldSelect } from "@/components/ui/field-select";
import { Label } from "@/components/ui/label";
import { Checkbox } from "@/components/ui/checkbox";
import type { SearchIndex } from "./similar";
import { useState } from "react";
import { Link } from "@/components/navigation/link";
import { endpoint, useRequest, type Repository } from "@/lib/api";
import { formatCount, short } from "@/lib/format";
import { repoHref } from "@/lib/repository-route";
import { columnTypes, type Column, type Ready } from "./profile";
import type { PendingPreparation } from "./preparation";
import { loadManifest } from "./manifest";
import type { DatasetManifest, DatasetSplit } from "./model";

type Repo = Pick<Repository, "id" | "owner" | "name">;
type Side = { repo: Repo; rev: string };
type Split = Pick<DatasetSplit, "config" | "split">;
const key = ({ config, split }: Split) => JSON.stringify([config, split]);
function useProfile(
  { repo, rev }: Side,
  split: Split | undefined,
  indexes: boolean,
) {
  const state = useRequest<Ready | PendingPreparation>(
    split
      ? endpoint(repo, "datasets/profile", {
          rev,
          config: split.config,
          split: split.split,
        })
      : null,
    repo.id,
  );
  const binding = useRequest<SearchIndex | null>(
    indexes && split
      ? endpoint(repo, "datasets/search-index", {
          rev,
          config: split.config,
          split: split.split,
        })
      : null,
    repo.id,
  );
  const data = state.data;
  return {
    loading: state.loading,
    binding,
    profile:
      data?.state === "ready" &&
      data.commit === rev &&
      data.config === split?.config &&
      data.split === split.split
        ? data
        : undefined,
  };
}

function Metrics({ column }: { column?: Column }) {
  if (!column) return <>—</>;
  return (
    <>
      <strong>{columnTypes(column).join(" | ") || "null"}</strong> ·{" "}
      {column.nulls.toLocaleString()} null · {column.absent.toLocaleString()}{" "}
      absent
      {column.numeric && (
        <div>
          Range {column.numeric.min} to {column.numeric.max}
        </div>
      )}
      {column.categories.length > 0 && (
        <div className="text-xs text-muted-foreground">
          {column.categories
            .map(
              (item) =>
                JSON.stringify(item.value) +
                " × " +
                item.count.toLocaleString(),
            )
            .join(" · ")}
        </div>
      )}
    </>
  );
}
function changes(
  old: Column | undefined,
  next: Column | undefined,
  base?: Ready,
  head?: Ready,
) {
  const flags: string[] = [];
  if (!next) return head?.truncated || head?.sharded ? [] : ["Removed"];
  if (!old) return base?.truncated || base?.sharded ? [] : ["Added"];
  if (columnTypes(old).join() !== columnTypes(next).join())
    flags.push("Type changed");
  if (base?.rows && head?.rows) {
    const delta =
      (next.nulls + next.absent) / head.rows -
      (old.nulls + old.absent) / base.rows;
    if (delta) {
      const amount = (100 * Math.abs(delta)).toLocaleString(undefined, {
        maximumFractionDigits: 3,
      });
      flags.push(
        "Missing rate " +
          (delta > 0 ? "increased" : "decreased") +
          " · " +
          (delta > 0 ? "+" : "−") +
          (amount === "0" ? "<0.001" : amount) +
          " pp",
      );
    } else if (old.nulls / base.rows !== next.nulls / head.rows)
      flags.push("Null and absent shares changed");
    const distribution = (column: Column, rows: number) =>
      JSON.stringify([
        column.numeric?.bins.map((b) => [b.lower, b.upper, b.count / rows]),
        column.categories.map((c) => [c.value, c.count / rows]).sort(),
      ]);
    if (distribution(old, base.rows) !== distribution(next, head.rows))
      flags.push("Distribution changed");
  }
  if (
    old.numeric?.min !== next.numeric?.min ||
    old.numeric?.max !== next.numeric?.max
  )
    flags.push("Range changed");
  return flags;
}

function classChanges(name: string, base: Ready, head: Ready) {
  const labels = (profile: Ready) =>
    profile.class_names && Object.hasOwn(profile.class_names, name)
      ? profile.class_names[name]
      : undefined;
  const from = labels(base);
  const to = labels(head);
  // Old or conflicting profiles can omit a dictionary. Absence on one side
  // cannot establish that the other revision added or removed every label.
  if (!from || !to) return from || to ? null : [];
  const changes: string[] = [];
  for (let id = 0; id < Math.max(from.length, to.length); id++) {
    if (from[id] === to[id]) continue;
    const previous = JSON.stringify(from[id]);
    const next = JSON.stringify(to[id]);
    changes.push(
      "ID " +
        id +
        " · " +
        (previous === undefined
          ? "Added " + next
          : next === undefined
            ? "Removed " + previous
            : previous + " → " + next),
    );
  }
  return changes;
}

function profileLink(side: Side, split: Split, column?: number) {
  return repoHref(side.repo, {
    repository_id: side.repo.id,
    view: "datasets",
    rev: side.rev,
    config: split.config,
    split: split.split,
    panel: "profile",
    column: column?.toString(),
  });
}

export function ProfileComparison({
  before,
  after,
  split,
  review,
}: {
  review?: DatasetSplit;
  before?: Side;
  after?: Side;
  split: Split;
}) {
  const [changedOnly, setChangedOnly] = useState(false);
  const [indexes, setIndexes] = useState(false);
  const base = useProfile(
    before ?? after!,
    before ? split : undefined,
    indexes,
  );
  const head = useProfile(after ?? before!, after ? split : undefined, indexes);
  const left = base.profile,
    right = head.profile;
  const columns = (profile?: Ready) =>
    new Map(profile?.columns.map((c) => [c.name, c]));
  const a = columns(left),
    b = columns(right);
  const names = new Set([...a.keys(), ...b.keys()]);
  const comparing = !!(left && right);
  const fields = Array.from(names, (name) => {
    const old = a.get(name),
      next = b.get(name);
    const flags = before ? changes(old, next, left, right) : [];
    const labels =
      left && right && old && next ? classChanges(name, left, right) : [];
    const changed = flags.length > 0 || !!labels?.length;
    if (comparing && !old && !changed) flags.push("Outside base profile");
    if (comparing && !next && !changed) flags.push("Outside head profile");
    if (next && columnTypes(next).length > 1) flags.push("Mixed types");
    if (next && next.absent + next.nulls > 0) {
      if (next.absent + next.nulls === right?.rows)
        flags.push("No populated values");
      else if (!flags.some((flag) => flag.startsWith("Missing rate")))
        flags.push("Missing values");
    }
    return { name, old, next, flags, changed, labels };
  });
  const changed = fields.filter((f) => f.changed);
  const visible = comparing && changedOnly ? changed : fields;
  const unknown = fields.filter((f) => f.labels === null);
  const model = (b: SearchIndex) =>
    JSON.stringify([
      b.search.field,
      b.search.dimension,
      b.search.model,
      b.search.revision,
      b.search.metric,
    ]);
  const incompatible =
    base.binding.data &&
    head.binding.data &&
    model(base.binding.data) !== model(head.binding.data);
  const pending = !!((before && !left) || (after && !right));
  return (
    <div className="min-w-0 space-y-2 text-sm">
      <div className="flex flex-wrap gap-3">
        {([before, after] as const).map((side, i) => {
          if (!side) return null;
          const { profile, loading } = i ? head : base;
          return (
            <Link key={i} className="underline" href={profileLink(side, split)}>
              {i ? "Selected" : "Base"} {short(side.rev)} ·{" "}
              {profile?.lance && (
                <>
                  {profile.lance.path} · Lance v{profile.lance.table_version}{" "}
                  ·{" "}
                </>
              )}
              {profile
                ? formatCount(profile.rows, "row")
                : loading
                  ? "Loading profile…"
                  : "Profile unavailable · Open Data Studio"}
            </Link>
          );
        })}
      </div>
      {left && right && before && after && (
        <GateResult
          baseline={qualityReport(left, before.repo.id, 0)}
          current={qualityReport(right, after.repo.id, 0)}
        />
      )}
      {review && before && after && (
        <>
          {left && right && (
            <KeyReview
              before={before}
              after={after}
              left={left}
              right={right}
            />
          )}
          {!review.sharded && !left?.sharded && !right?.sharded && (
            <RowReview before={before} after={after} split={review} />
          )}
        </>
      )}
      <details onToggle={(event) => setIndexes(event.currentTarget.open)}>
        <summary className="cursor-pointer font-medium">
          Vector search indexes
        </summary>
        {indexes &&
          ([base, head] as const).map(({ binding }, i) => {
            if (!(i ? after : before)) return null;
            const index = binding.data;
            if (!index)
              return (
                <p key={i} className="text-xs">
                  {i ? "Selected" : "Base"} ·{" "}
                  {binding.loading
                    ? "Loading…"
                    : (binding.error ?? "No published index")}
                </p>
              );
            const { field, model, revision, dimension, metric } = index.search;
            return (
              <p key={i} className="break-words text-xs">
                {i ? "Selected" : "Base"} · {field} · {model} @ {revision} ·{" "}
                {dimension} dimensions · {metric} ·{" "}
                {index.rows.toLocaleString()} indexed rows · exact ·{" "}
                {index.spec}
              </p>
            );
          })}
        {incompatible && (
          <p role="status">
            Different vector fields, models or metrics. Distances cannot be
            compared.
          </p>
        )}
      </details>
      {pending ? (
        <p>Checks require a prepared profile for each selected revision.</p>
      ) : (
        <>
          {((!right && left) || right?.rows === 0) && (
            <p role="status">{right ? "Empty split" : "Split removed"}</p>
          )}
          <p className="text-xs text-muted-foreground">
            Observed types, ranges and top values. Distribution compares
            histogram bins and top-value shares. Checks are advisory.
            {[left, right].some((p) => p?.truncated || p?.sharded) &&
              " Partial column coverage. Unprofiled fields are unknown."}
          </p>
          {comparing && (
            <div className="flex flex-wrap items-center justify-between gap-2">
              <Label className="flex items-center gap-2 font-medium">
                <Checkbox
                  checked={changedOnly}
                  onCheckedChange={(v) => setChangedOnly(v === true)}
                />
                Changed fields only
              </Label>
              <span className="text-xs text-muted-foreground">
                {changed.length} of {fields.length} fields changed · pp =
                percentage points
              </span>
            </div>
          )}
          {fields.some((f) => f.labels?.length) && (
            <p
              role="status"
              className="rounded-md border border-warning p-2 font-medium"
            >
              Class mappings changed. Check label IDs before reusing a model or
              training data.
            </p>
          )}
          {unknown.length > 0 && (
            <p role="status" className="break-words">
              Class mapping unavailable on one revision for{" "}
              {unknown.map((f) => f.name).join(", ")}. Compatibility is unknown.
            </p>
          )}
          {!visible.length && (
            <p role="status">No confirmed field changes in these profiles.</p>
          )}
          <div className="max-h-96 overflow-auto">
            <table
              className="profile-comparison w-full text-left text-sm"
              aria-label="Schema and distribution comparison"
            >
              <thead className="sticky top-0 bg-muted [&_th]:p-2">
                <tr>
                  <th>Field</th>
                  {left && <th>Base</th>}
                  {right && <th>Selected</th>}
                  <th>Checks</th>
                </tr>
              </thead>
              <tbody>
                {visible.map(({ name, old, next, flags, changed, labels }) => (
                  <tr
                    key={name}
                    className="border-t align-top [&>*]:p-2 [&>*]:wrap-anywhere"
                  >
                    <th scope="row">{name}</th>
                    {left && before && (
                      <td>
                        <Link
                          className="mb-1 block text-xs underline"
                          aria-label={"Base profile for " + name}
                          href={profileLink(
                            before,
                            split,
                            old ? left.columns.indexOf(old) : undefined,
                          )}
                        >
                          Base
                        </Link>
                        <Metrics column={old} />
                      </td>
                    )}
                    {right && after && (
                      <td>
                        <Link
                          className="mb-1 block text-xs underline"
                          aria-label={"Selected profile for " + name}
                          href={profileLink(
                            after,
                            split,
                            next ? right.columns.indexOf(next) : undefined,
                          )}
                        >
                          Selected
                        </Link>
                        <Metrics column={next} />
                      </td>
                    )}
                    <td>
                      {!!labels?.length && (
                        <Disclosure
                          summary={
                            formatCount(labels.length, "class ID") + " changed"
                          }
                          summaryClassName="font-medium"
                        >
                          <ul className="max-h-48 overflow-auto font-mono text-xs">
                            {labels.map((label) => (
                              <li key={label}>{label}</li>
                            ))}
                          </ul>
                        </Disclosure>
                      )}
                      {flags.length
                        ? flags.map((flag) => (
                            <div
                              key={flag}
                              className={
                                changed
                                  ? "mb-1 font-medium text-info"
                                  : "text-muted-foreground"
                              }
                            >
                              {flag}
                            </div>
                          ))
                        : labels?.length
                          ? null
                          : "—"}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </>
      )}
    </div>
  );
}

export function PullDatasets({
  before,
  after,
  csrf,
}: {
  before: Side;
  after: Side;
  csrf: string;
}) {
  const [open, setOpen] = useState(false);
  const [chosen, choose] = useState("");
  const address = ({ repo, rev }: Side) =>
    open ? endpoint(repo, "datasets/splits", { rev }) : null;
  const left = useRequest<DatasetManifest | null>(
    address(before),
    before.repo.id,
    loadManifest,
  );
  const right = useRequest<DatasetManifest | null>(
    address(after),
    after.repo.id,
    loadManifest,
  );
  const entries = (data?: DatasetManifest | null) =>
    new Map(data?.splits.map((s) => [key(s), s]));
  const a = entries(left.data),
    b = entries(right.data);
  const keys = Array.from(new Set([...a.keys(), ...b.keys()]));
  const selection = keys.includes(chosen) ? chosen : keys[0];
  const split = b.get(selection) ?? a.get(selection);
  return (
    <Disclosure
      className="my-2 min-w-0 rounded-lg border p-3 text-sm"
      onOpenChange={setOpen}
      summaryClassName="font-medium"
      summary="Dataset changes"
    >
      {open &&
        (left.error || right.error ? (
          <p role="alert">Dataset metadata unavailable for this comparison.</p>
        ) : left.loading || right.loading ? (
          <p>Loading datasets…</p>
        ) : !split ? (
          <p>No datasets detected at either commit.</p>
        ) : (
          <>
            <p className="mt-2 text-xs text-muted-foreground">
              {formatCount(keys.length, "split")} across revisions ·{" "}
              {keys.filter((k) => !a.has(k)).length} added ·{" "}
              {keys.filter((k) => !b.has(k)).length} removed
            </p>
            <FieldSelect
              className="my-2"
              label="Compare dataset split"
              value={selection}
              onValueChange={choose}
              options={keys.map((value) => {
                const split = b.get(value) ?? a.get(value);
                const change = !a.has(value)
                  ? " · Added"
                  : !b.has(value)
                    ? " · Removed"
                    : JSON.stringify(a.get(value)?.files) !==
                        JSON.stringify(b.get(value)?.files)
                      ? " · File list changed"
                      : "";
                return {
                  value,
                  label: split?.config + " / " + split?.split + change,
                };
              })}
            />
            {before.repo.id === after.repo.id &&
              a.get(selection)?.lance &&
              b.get(selection)?.lance &&
              a.get(selection)?.viewer &&
              b.get(selection)?.viewer && (
                <Retrieval
                  key={"retrieval:" + selection}
                  repo={after.repo}
                  rev={after.rev}
                  base={before.rev}
                  split={split}
                  csrf={csrf}
                />
              )}
            <ProfileComparison
              key={selection}
              review={
                a.get(selection)?.viewer && b.get(selection)?.viewer
                  ? a.get(selection)?.sharded
                    ? a.get(selection)
                    : split
                  : undefined
              }
              before={a.has(selection) ? before : undefined}
              after={b.has(selection) ? after : undefined}
              split={split}
            />
          </>
        ))}
    </Disclosure>
  );
}
