import type { IcebergRun, IcebergQuery } from "@/lib/contracts";
import { repoHref } from "@/lib/repository-route";
import { endpoint } from "@/lib/api";
import type { RequestLifetime } from "@/lib/request-lifetime";
import type { Version } from "./table-compare";
import {
  pageSize,
  type Change,
  type Counts,
  type Pair,
  type Shared,
  type compareRows,
} from "./table-diff";
import { confirmBackground, queryId } from "./table-query";
import type { TableSource } from "./table-rows";

export const stages = {
  queued: "Waiting for compute",
  planning: "Preparing snapshots",
  reading: "Reading row groups",
  matching: "Matching rows",
};
export type Progress = {
  stage: keyof typeof stages;
  groups: number;
  bytes: number;
  reconnecting?: boolean;
};
type Row = [number, string[], [number, string | null, string | null][]];
const kinds = ["Added", "Removed", "Modified"] as const;
const valid = (n: unknown) =>
  typeof n === "number" && Number.isSafeInteger(n) && n >= 0;

async function body(response: Response, lifetime: RequestLifetime) {
  const payload = await lifetime.read(() => response.json().catch(() => null));
  if (!response.ok)
    throw new Error(
      payload?.error?.message ??
        "Comparison failed (HTTP " + response.status + ").",
    );
  return payload;
}

export function savedComparison(run: IcebergRun) {
  if (!run.comparison) return;
  const [spec, request] = JSON.parse(run.comparison) as [
    { base: string; keys: number[] },
    IcebergQuery,
  ];
  const [a, b] = request.inputs;
  return {
    id: run.request_id,
    run: run.id,
    state: run.state,
    keys: spec.keys,
    table: a.table,
    namespace: a.namespace.join("."),
    from: { commit: spec.base, snapshot: a.snapshot ?? undefined },
    to: { commit: request.rev, snapshot: b.snapshot ?? undefined },
  };
}
export function comparisonHref(
  repo: Pick<TableSource["repo"], "owner" | "name">,
  job: NonNullable<ReturnType<typeof savedComparison>>,
) {
  return repoHref(repo, {
    view: "tables",
    rev: job.to.commit,
    namespace: job.namespace,
    table: job.table,
    panel: "compare",
    from_commit: job.from.commit,
    from_snapshot: job.from.snapshot,
    to_commit: job.to.commit,
    to_snapshot: job.to.snapshot,
    comparison: job.run,
  });
}

export async function serverComparison(
  source: TableSource,
  from: Version,
  to: Version,
  fields: Pair[],
  keys: Shared[],
  lifetime: RequestLifetime,
  signal: AbortSignal,
  progress: (p: Progress) => void,
  stopped: (confirmed: boolean) => void,
  background: boolean,
  saved?: ReturnType<typeof savedComparison>,
) {
  const { repo, csrf, namespace, table } = source;
  const id = saved?.id ?? queryId();
  let run = saved?.run;
  const path = endpoint(repo, "tables/compare");
  const job = () => endpoint(repo, "tables/compare", { id, run });
  const headers = { "X-Crab-Repository-Id": repo.id };
  const writeHeaders = { ...headers, "X-CSRF-Token": csrf };
  let completed = false;
  const release = () => {
    // Keep an unfinished background job alive. After completion DELETE
    // releases only the in-memory index, leaving the private receipt intact.
    if (background && !completed && signal.reason !== "cancel") return;
    // The POST may have disconnected behind a proxy. Explicitly cancel the
    // owner task or release its cached pages even when this view unmounts.
    const acknowledged = fetch(job(), {
      method: "DELETE",
      headers: writeHeaders,
      keepalive: true,
      signal: AbortSignal.timeout(5000),
    }).then(
      // A background job may still be running on a different replica.
      (response) => response.ok || (!background && response.status === 404),
      () => false,
    );
    if (signal.reason === "cancel") void acknowledged.then(stopped);
  };
  signal.addEventListener("abort", release, { once: true });
  const status = new AbortController();
  let timer: number | undefined;
  async function poll() {
    try {
      const response = await lifetime.fetch(job(), {
        signal: AbortSignal.any([signal, status.signal]),
        headers,
      });
      if (response.ok) {
        const update = await lifetime.read(() => response.json());
        if (
          !status.signal.aborted &&
          update?.id === id &&
          Object.hasOwn(stages, update.stage) &&
          valid(update.groups) &&
          valid(update.bytes)
        )
          progress(update);
      }
    } catch {
      // The foreground response is authoritative, including admission failures.
    } finally {
      if (lifetime.current() && !status.signal.aborted)
        timer = window.setTimeout(poll, 1500);
    }
  }
  if (!background) timer = window.setTimeout(poll, 750);
  const start = performance.now();
  try {
    let result;
    if (!saved) {
      const pending = lifetime.fetch(path, {
        method: "POST",
        signal,
        headers: { ...writeHeaders, "Content-Type": "application/json" },
        body: JSON.stringify({
          background: background || undefined,
          request_id: id,
          namespace: namespace.split("."),
          table,
          from,
          to,
          keys: keys.map((k) => k.id),
        }),
      });
      if (background)
        run = await confirmBackground(
          "Comparison",
          repo,
          id,
          pending,
          signal,
          lifetime,
        );
      else result = await body(await pending, lifetime);
    }
    if (background) {
      let misses = 0;
      let last: Progress = { stage: "queued", groups: 0, bytes: 0 };
      while (true) {
        signal.throwIfAborted();
        const response = await lifetime
          .fetch(job(), { signal, headers })
          .catch(() => undefined);
        signal.throwIfAborted();
        lifetime.check();
        if (!response || response.status >= 500) {
          if (++misses > 2)
            throw new Error(
              "Lost contact with the server. Open Saved comparisons to check this run before starting another.",
            );
          progress({ ...last, reconnecting: true });
          await new Promise((resolve) =>
            window.setTimeout(resolve, 1500 * misses),
          );
          continue;
        }
        misses = 0;
        result = await body(response, lifetime);
        if (result?.id !== id) throw new Error("Unexpected comparison ID.");
        if (result.counts) break;
        if (
          !Object.hasOwn(stages, result.stage) ||
          !valid(result.bytes) ||
          !valid(result.groups)
        )
          throw new Error("Invalid comparison progress.");
        last = result;
        progress(last);
        await new Promise((resolve) => window.setTimeout(resolve, 1500));
      }
    }
    const counts: Counts = result?.counts;
    if (
      result?.id !== id ||
      !counts ||
      ![...kinds, "Unchanged" as const].every((kind) => valid(counts[kind])) ||
      !valid(result.bytes)
    )
      throw new Error(
        "Could not verify comparison totals. Run the comparison again.",
      );
    const byId = new Map(fields.map((field) => [field.id, field]));
    async function page(
      filter: Change | undefined,
      index: number,
      request?: AbortSignal,
    ) {
      const url = endpoint(repo, "tables/compare", {
        id,
        run,
        page: String(index),
        filter,
      });
      const response = await lifetime.fetch(url, {
        headers,
        signal: request ? AbortSignal.any([signal, request]) : signal,
      });
      const data = await body(response, lifetime);
      const total = filter
        ? counts[filter]
        : counts.Added + counts.Modified + counts.Removed;
      if (
        data?.id !== id ||
        data.page !== index ||
        !Array.isArray(data.rows) ||
        data.rows.length !== Math.min(pageSize, total - index * pageSize)
      )
        throw new Error("Incomplete comparison page. Retry this page.");
      return (data.rows as Row[]).map(([kind, values, cells]) => {
        const change = kinds[kind];
        if (
          !change ||
          (filter && change !== filter) ||
          values.length !== keys.length ||
          !cells.length
        )
          throw new Error("Invalid comparison row.");
        const key = keys.map((field, i) => ({
          name: field.after.name,
          value: values[i],
        }));
        const columns = cells.map(([id, before, after]) => {
          const field = byId.get(id);
          if (!field) throw new Error("The schema changed. Reload the table.");
          return { field, before, after };
        });
        return { change, key, columns };
      });
    }
    async function download() {
      const response = await lifetime.fetch(
        endpoint(repo, "tables/compare", { id, run, download: "true" }),
        { headers, signal },
      );
      if (
        !response.ok ||
        response.headers.get("content-type")?.split(";")[0] !==
          "application/x-ndjson"
      )
        throw new Error(
          "Download unavailable. Reopen the comparison and try again.",
        );
      // Each change ends with a newline, even the last one. A proxy can
      // truncate an export at a row boundary and still return valid NDJSON.
      const bytes = new Uint8Array(
        await lifetime.read(() => response.arrayBuffer()),
      );
      let lines = 0;
      for (let i = 0; i < bytes.length; i++) if (bytes[i] === 10) lines++;
      if (
        lines !== counts.Added + counts.Removed + counts.Modified ||
        (bytes.length && bytes.at(-1) !== 10)
      )
        throw new Error("Incomplete comparison export. Retry the download.");
      const blob = new Blob([bytes], { type: "application/x-ndjson" });
      const link = document.createElement("a");
      link.href = URL.createObjectURL(blob);
      link.download = table + "-changes.ndjson";
      link.click();
      window.setTimeout(() => URL.revokeObjectURL(link.href), 30000);
    }
    completed = true;
    return {
      download,
      retained: !!run,
      counts,
      page,
      bytes: result.bytes as number,
      elapsed: saved ? undefined : performance.now() - start,
    };
  } catch (error) {
    signal.removeEventListener("abort", release);
    throw error;
  } finally {
    status.abort();
    window.clearTimeout(timer);
  }
}

export type RowResult =
  | Awaited<ReturnType<typeof compareRows>>
  | Awaited<ReturnType<typeof serverComparison>>;
