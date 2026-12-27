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
function useProfile({ repo, rev }: Side, split: Split | undefined) {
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
  const data = state.data;
  return {
    loading: state.loading,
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
function check(
  old: Column | undefined,
  next: Column | undefined,
  base?: Ready,
  head?: Ready,
) {
  if (!next)
    return head?.truncated || head?.sharded
      ? "Outside head profile"
      : "Removed";
  const flags: string[] = [];
  if (base && !old)
    flags.push(
      base.truncated || base.sharded ? "Outside base profile" : "Added",
    );
  if (old && columnTypes(old).join() !== columnTypes(next).join())
    flags.push("Type changed");
  if (columnTypes(next).length > 1) flags.push("Mixed types");
  const missing = next.nulls + next.absent;
  if (missing && head?.rows === missing) flags.push("No populated values");
  else if (missing)
    flags.push(
      old &&
        base &&
        head &&
        missing * base.rows > (old.nulls + old.absent) * head.rows
        ? "Missing rate increased"
        : "Missing values",
    );
  return flags.join(" · ") || "—";
}

export function ProfileComparison({
  before,
  after,
  split,
}: {
  before?: Side;
  after?: Side;
  split: Split;
}) {
  const base = useProfile(before ?? after!, before ? split : undefined);
  const head = useProfile(after ?? before!, after ? split : undefined);
  const left = base.profile,
    right = head.profile;
  const columns = (profile?: Ready) =>
    new Map(profile?.columns.map((c) => [c.name, c]));
  const a = columns(left),
    b = columns(right);
  const names = new Set([...a.keys(), ...b.keys()]);
  const pending = !!((before && !left) || (after && !right));
  return (
    <div className="min-w-0 space-y-2 text-sm">
      <div className="flex flex-wrap gap-3">
        {([before, after] as const).map((side, i) => {
          if (!side) return null;
          const { profile, loading } = i ? head : base;
          return (
            <Link
              key={i}
              className="underline"
              href={repoHref(side.repo, {
                repository_id: side.repo.id,
                view: "datasets",
                rev: side.rev,
                config: split.config,
                split: split.split,
                panel: "profile",
              })}
            >
              {i ? "Selected" : "Base"} {short(side.rev)} ·{" "}
              {profile
                ? formatCount(profile.rows, "row")
                : loading
                  ? "Loading profile…"
                  : "Profile unavailable · Open Data Studio"}
            </Link>
          );
        })}
      </div>
      {pending ? (
        <p>Checks require a prepared profile for each selected revision.</p>
      ) : (
        <>
          {((!right && left) || right?.rows === 0) && (
            <p role="status">{right ? "Empty split" : "Split removed"}</p>
          )}
          <p className="text-xs text-muted-foreground">
            Full split · Observed types, ranges and top values by count. Checks
            flag missing values and mixed types.
            {[left, right].some((p) => p?.truncated || p?.sharded) &&
              " Partial column coverage. Unprofiled fields are unknown."}
          </p>
          <div className="max-h-96 overflow-auto">
            <table
              className="w-full text-left text-sm"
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
                {Array.from(names, (name) => (
                  <tr
                    key={name}
                    className="border-t align-top [&>*]:min-w-28 [&>*]:p-2 [&>*]:wrap-anywhere"
                  >
                    <th>{name}</th>
                    {left && (
                      <td>
                        <Metrics column={a.get(name)} />
                      </td>
                    )}
                    {right && (
                      <td>
                        <Metrics column={b.get(name)} />
                      </td>
                    )}
                    <td>{check(a.get(name), b.get(name), left, right)}</td>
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

export function PullDatasets({ before, after }: { before: Side; after: Side }) {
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
    <details
      className="my-2 min-w-0 rounded-lg border p-3 text-sm"
      onToggle={(e) => setOpen(e.currentTarget.open)}
    >
      <summary className="cursor-pointer font-medium">Dataset changes</summary>
      {open &&
        (left.error || right.error ? (
          <p role="alert">Dataset metadata unavailable for this comparison.</p>
        ) : left.loading || right.loading ? (
          <p>Loading datasets…</p>
        ) : !split ? (
          <p>No datasets detected at either commit.</p>
        ) : (
          <>
            <select
              className="my-2 max-w-full rounded-md border p-2"
              aria-label="Compare dataset split"
              value={selection}
              onChange={(e) => choose(e.target.value)}
            >
              {keys.map((k) => {
                const s = b.get(k) ?? a.get(k);
                return (
                  <option value={k} key={k}>
                    {s?.config} / {s?.split}
                    {!a.has(k)
                      ? " · Added"
                      : !b.has(k)
                        ? " · Removed"
                        : JSON.stringify(a.get(k)?.files) !==
                            JSON.stringify(b.get(k)?.files)
                          ? " · File list changed"
                          : ""}
                  </option>
                );
              })}
            </select>
            <ProfileComparison
              before={a.has(selection) ? before : undefined}
              after={b.has(selection) ? after : undefined}
              split={split}
            />
          </>
        ))}
    </details>
  );
}
