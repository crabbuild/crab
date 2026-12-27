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
import { queryId } from "./table-query";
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
) {
  const { repo, csrf, namespace, table } = source;
  const id = queryId();
  const path = endpoint(repo, "tables/compare");
  const job = endpoint(repo, "tables/compare", { id });
  const headers = { "X-Crab-Repository-Id": repo.id };
  const writeHeaders = { ...headers, "X-CSRF-Token": csrf };
  const release = () => {
    // The POST may have disconnected behind a proxy. Explicitly cancel the
    // owner task or release its cached pages even when this view unmounts.
    const acknowledged = fetch(job, {
      method: "DELETE",
      headers: writeHeaders,
      keepalive: true,
      signal: AbortSignal.timeout(5000),
    }).then(
      (response) => response.ok || response.status === 404,
      () => false,
    );
    if (signal.reason === "cancel") void acknowledged.then(stopped);
  };
  signal.addEventListener("abort", release, { once: true });
  const status = new AbortController();
  let timer: number;
  async function poll() {
    try {
      const response = await lifetime.fetch(job, {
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
  timer = window.setTimeout(poll, 750);
  const start = performance.now();
  try {
    const response = await lifetime.fetch(path, {
      method: "POST",
      signal,
      headers: { ...writeHeaders, "Content-Type": "application/json" },
      body: JSON.stringify({
        request_id: id,
        namespace: namespace.split("."),
        table,
        from,
        to,
        keys: keys.map((k) => k.id),
      }),
    });
    const result = await body(response, lifetime);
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
    return {
      counts,
      page,
      bytes: result.bytes as number,
      elapsed: performance.now() - start,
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
