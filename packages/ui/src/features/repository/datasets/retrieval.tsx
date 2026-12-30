import { useState } from "react";
import { useMutation } from "@/components/discussion/mutations";
import { Link } from "@/components/navigation/link";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { useRequestLifetime } from "@/lib/request-lifetime";
import type { RowPage } from "./selection";
import { endpoint, request as read, type Repository } from "@/lib/api";
import { cn } from "@/lib/utils";
import { short } from "@/lib/format";
import { repoHref } from "@/lib/repository-route";
import type { DatasetSplit } from "./model";

type Hit = { key: string; row_idx: number | null; distance: number };
type Snapshot = {
  commit: string;
  table_version: string;
  ranking: {
    metric: string;
    probes: number;
    partitions: number;
    indexed_fragments: number;
    fragments: number;
    hits: Hit[];
  };
};
type Answer = { base: Snapshot | null; head: Snapshot };
type Props = {
  repo: Pick<Repository, "owner" | "name" | "id">;
  rev: string;
  base?: string;
  split: Pick<DatasetSplit, "config" | "split">;
  csrf: string;
};

type Release = {
  generation: number;
  decision: string;
  actor: string;
  activated_ms: number;
  rollback_after_ms: number | null;
  additional: unknown[];
  rollout: { basis_points: number; candidate: boolean } | null;
};

function ReleaseSummary({ repo }: Pick<Props, "repo">) {
  const [release, setRelease] = useState<Release | null>();
  const [loading, setLoading] = useState(false);
  const [failed, setFailed] = useState(false);
  const capture = useRequestLifetime({
    scope: repo.id,
    reset: () => {
      setRelease(undefined);
      setFailed(false);
      setLoading(false);
    },
  });
  async function refresh() {
    const lifetime = capture();
    setLoading(true);
    setFailed(false);
    setRelease(undefined);
    try {
      const { data } = await lifetime.read(() =>
        read<Release | null>(
          endpoint(repo, "datasets/lance/releases"),
          AbortSignal.timeout(10000),
          repo.id,
          undefined,
          undefined,
          lifetime.current,
        ),
      );
      if (lifetime.current()) setRelease(data);
    } catch {
      if (lifetime.current()) setFailed(true);
    } finally {
      if (lifetime.current()) setLoading(false);
    }
  }
  return (
    <div className="my-3 flex flex-wrap items-center gap-2 text-xs">
      <Button
        type="button"
        variant="outline"
        size="sm"
        disabled={loading}
        onClick={() => void refresh()}
      >
        {loading ? "Checking…" : "Check repository release"}
      </Button>
      <span role="status">
        {failed && "Could not load the release."}
        {release === null && "No active release."}
        {release && (
          <>
            Generation {release.generation} · {1 + release.additional.length}{" "}
            table(s)
            {release.rollout && (
              <>
                {" "}
                · {release.rollout.candidate ? "Canary" : "Control"} (
                {release.rollout.basis_points / 100}% canary)
              </>
            )}
            {release.activated_ms > 0 && (
              <>
                {" "}
                · {release.decision} by <code>{release.actor}</code> ·{" "}
                {new Date(release.activated_ms).toLocaleString()}
              </>
            )}
            {release.rollback_after_ms != null && (
              <> · restored after {release.rollback_after_ms} ms</>
            )}
          </>
        )}
      </span>
    </div>
  );
}

export function Retrieval({ repo, rev, base, split, csrf }: Props) {
  const request = useMutation(csrf, repo);
  const [result, setResult] = useState<
    Answer & { required: string; k: number }
  >();
  const [error, setError] = useState("");
  const [byRow, setByRow] = useState(true);
  const [loading, setLoading] = useState(false);
  const capture = useRequestLifetime({
    scope: repo.id,
    reset: () => {
      clear();
      setLoading(false);
    },
  });
  const pending = loading || request.pending;
  function clear() {
    setResult(undefined);
    setError("");
    request.reset();
  }
  async function run(form: FormData) {
    clear();
    let vector: unknown;
    const field = String(form.get("field"));
    if (byRow) {
      // Use the same base embedding even when the candidate moved or edited the row.
      const source = base ?? rev;
      const offset = Number(form.get("row")) - 1;
      const lifetime = capture();
      setLoading(true);
      try {
        const { data } = await lifetime.read(() =>
          read<RowPage>(
            endpoint(repo, "datasets/rows", {
              rev: source,
              config: split.config,
              split: split.split,
              offset: String(offset),
              length: "1",
            }),
            AbortSignal.timeout(30000),
            repo.id,
            undefined,
            undefined,
            lifetime.current,
          ),
        );
        const row = data.rows[0];
        if (
          data.commit !== source ||
          data.config !== split.config ||
          data.split !== split.split ||
          row?.row_idx !== offset
        )
          throw new Error();
        vector = row.row[field];
      } catch {
        if (lifetime.current())
          setError("Could not load this row at the pinned revision.");
        return;
      } finally {
        if (lifetime.current()) setLoading(false);
      }
    } else {
      try {
        vector = JSON.parse(String(form.get("vector")));
      } catch {
        vector = null;
      }
    }
    if (
      !Array.isArray(vector) ||
      !vector.length ||
      vector.length > 4096 ||
      !vector.every(Number.isFinite)
    ) {
      setError(
        byRow
          ? "Choose a row with a populated vector column."
          : "Enter a JSON array of 1–4,096 numbers.",
      );
      return;
    }
    const k = Number(form.get("k"));
    const answer = await request.run<
      Answer & Pick<DatasetSplit, "config" | "split"> & { repository: string }
    >(endpoint(repo, "datasets/lance/nearest"), "POST", {
      target: { rev, config: split.config, split: split.split },
      base,
      field,
      key: form.get("key"),
      vector,
      k,
    });
    if (!answer) return;
    if (
      answer.repository !== repo.id ||
      answer.config !== split.config ||
      answer.split !== split.split ||
      answer.head.commit !== rev ||
      answer.base?.commit !== base
    ) {
      setError(
        "The result does not match the selected repository, split, or revisions. Run the search again.",
      );
      return;
    }
    setResult({
      base: answer.base,
      head: answer.head,
      k,
      required: String(form.get("required") ?? ""),
    });
  }
  return (
    <details className="min-w-0 rounded-md border bg-background p-3 text-sm">
      <summary className="cursor-pointer font-medium">
        {base ? "Compare retrieval" : "Search native vector index"}
      </summary>
      <p className="my-2 text-xs text-muted-foreground">
        IVF_FLAT adjusts the number of partitions searched for each query and
        scans unindexed rows. Approximate search can miss matches.{" "}
        {base
          ? "Replay one vector from the same embedding model on both revisions. Keys must be unique across each split (up to 16,384 rows)."
          : "Select a revision above to compare rankings."}
      </p>
      <ReleaseSummary key={repo.id} repo={repo} />
      <form
        onChange={clear}
        onSubmit={(event) => {
          event.preventDefault();
          void run(new FormData(event.currentTarget));
        }}
      >
        <fieldset
          disabled={pending}
          className="grid min-w-0 grid-cols-2 gap-2 text-xs sm:grid-cols-4"
        >
          <label>
            Vector column
            <Input name="field" required defaultValue="vector" />
          </label>
          <label>
            Record key
            <Input name="key" required defaultValue="id" />
          </label>
          <label>
            Top results
            <Input
              name="k"
              type="number"
              required
              min={1}
              max={100}
              defaultValue="10"
            />
          </label>
          <label>
            Required result
            <Input name="required" placeholder="Optional key" />
          </label>
          <div className="col-span-full flex flex-wrap items-end gap-2">
            {byRow ? (
              <label className="min-w-0 flex-1 basis-36">
                {base ? "Base row number" : "Row number"}
                <Input
                  name="row"
                  type="number"
                  min={1}
                  max={Number.MAX_SAFE_INTEGER}
                  defaultValue="1"
                  required
                />
              </label>
            ) : (
              <label className="min-w-0 flex-1 basis-36">
                Query vector
                <Input
                  name="vector"
                  autoComplete="off"
                  spellCheck={false}
                  className="font-mono"
                  required
                  placeholder="[0.12, -0.43, …]"
                />
              </label>
            )}
            <Button
              size="sm"
              type="button"
              variant="outline"
              onClick={() => {
                clear();
                setByRow(!byRow);
              }}
            >
              {byRow ? "Paste a vector" : "Use a row"}
            </Button>
            <Button className="shrink-0" size="sm" type="submit">
              {loading
                ? "Reading row…"
                : request.pending
                  ? "Searching…"
                  : base
                    ? "Compare rankings"
                    : "Search index"}
            </Button>
          </div>
        </fieldset>
      </form>
      {(error || request.error) && (
        <p role="alert" className="mt-2 text-destructive">
          {error || request.error}
        </p>
      )}
      {result && <Rankings repo={repo} split={split} {...result} />}
    </details>
  );
}

function Rankings({
  repo,
  split,
  base,
  head,
  required,
  k,
}: Pick<Props, "repo" | "split"> & Answer & { required: string; k: number }) {
  const current = head.ranking.hits;
  const previous = base?.ranking.hits ?? [];
  const before = new Map(previous.map((hit, i) => [hit.key, i]));
  const after = new Set(current.map((hit) => hit.key));
  const dropped = previous.filter((hit) => !after.has(hit.key));
  const added = current.filter((hit) => !before.has(hit.key));
  const missing = required && !after.has(required);
  const lost = missing && before.has(required);
  function rank(snapshot: Snapshot, i: number) {
    if (i < 0) return "—";
    const { row_idx, distance, key } = snapshot.ranking.hits[i];
    const label = (
      <>
        {i + 1}{" "}
        <span className="text-xs text-muted-foreground">
          · {distance.toPrecision(4)}
        </span>
      </>
    );
    return row_idx === null ? (
      label
    ) : (
      <Link
        className="underline"
        aria-label={
          "Open " +
          key +
          " at rank " +
          (i + 1) +
          " in " +
          short(snapshot.commit)
        }
        href={repoHref(repo, {
          view: "datasets",
          repository_id: repo.id,
          rev: snapshot.commit,
          config: split.config,
          split: split.split,
          row: String(row_idx + 1),
        })}
      >
        {label}
      </Link>
    );
  }
  return (
    <div className="mt-3 grid min-w-0 gap-2">
      <div role="status" className="space-y-1">
        {required && (
          <p
            className={cn(
              "mb-2 rounded-md border px-3 py-2 wrap-anywhere font-medium",
              missing
                ? "border-warning/40 bg-warning/10"
                : "border-success/30 bg-success/10",
            )}
          >
            {lost
              ? "Required result dropped out"
              : missing
                ? "Required result missing"
                : "Required result present"}{" "}
            · {required}
          </p>
        )}
        {base && (
          <p className="font-medium">
            {added.length} entered · {dropped.length} left the top {k}
          </p>
        )}
        <p className="text-xs text-muted-foreground">
          Rank · {head.ranking.metric} distance.{" "}
          {base
            ? "Select a rank to inspect the pinned row. Leaving the top results does not imply deletion."
            : ""}
        </p>
      </div>
      <div className="flex flex-wrap gap-2 text-xs">
        {[base, head].map(
          (snapshot, i) =>
            snapshot && (
              <span key={i} className="rounded-md bg-muted px-2 py-1.5">
                {i ? "Selected" : "Base"} <code>{short(snapshot.commit)}</code>{" "}
                · Lance v{snapshot.table_version} ·{" "}
                {snapshot.ranking.indexed_fragments}/
                {snapshot.ranking.fragments} fragments indexed ·{" "}
                {snapshot.ranking.probes}/{snapshot.ranking.partitions}{" "}
                partitions probed
              </span>
            ),
        )}
      </div>
      {!current.length && !previous.length ? (
        <p>No matches.</p>
      ) : (
        <div className="max-h-80 overflow-auto rounded-md border">
          <table
            className="w-full text-left text-sm tabular-nums"
            aria-label="Native retrieval results"
          >
            <thead className="sticky top-0 bg-muted">
              <tr>
                <th className="p-2">Key</th>
                {base && <th className="p-2">Base</th>}
                <th className="p-2">Selected</th>
                {base && <th className="p-2">Change</th>}
              </tr>
            </thead>
            <tbody>
              {[...current, ...dropped].map((hit, i) => {
                const from = before.get(hit.key) ?? -1;
                return (
                  <tr
                    className={cn(
                      "border-t hover:bg-muted/50",
                      required === hit.key && "bg-warning/5",
                    )}
                    key={i}
                  >
                    <td className="max-w-56 wrap-anywhere p-2 font-mono">
                      {hit.key}
                    </td>
                    {base && (
                      <td className="whitespace-nowrap p-2">
                        {rank(base, from)}
                      </td>
                    )}
                    <td className="whitespace-nowrap p-2">
                      {rank(head, i < current.length ? i : -1)}
                    </td>
                    {base && (
                      <td
                        className={cn(
                          "whitespace-nowrap p-2 text-xs font-medium",
                          i >= current.length
                            ? "text-destructive"
                            : from < 0
                              ? "text-success"
                              : from === i
                                ? "text-muted-foreground"
                                : "",
                        )}
                      >
                        {i >= current.length
                          ? "Left top " + k
                          : from < 0
                            ? "New to top " + k
                            : from === i
                              ? "Unchanged"
                              : from > i
                                ? "Up " + (from - i)
                                : "Down " + (i - from)}
                      </td>
                    )}
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      )}
    </div>
  );
}
