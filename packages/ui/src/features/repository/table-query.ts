import { tableFromIPC } from "apache-arrow";
import { endpoint, type Repository } from "@/lib/api";
import type { RequestLifetime } from "@/lib/request-lifetime";
import type {
  IcebergRun,
  IcebergQuery,
  IcebergQueryInput,
  IcebergSource,
} from "@/lib/contracts";
import { batchesToTableData } from "./files/previews/data/arrow-result";

export type Input = IcebergSource & { current: string | null };

// The server bounds retry pin retention by UUIDv7 issuance time. Keep the
// random suffix and RFC variant from Web Crypto, replacing time and version.
export function queryId() {
  const ms = Date.now().toString(16).padStart(12, "0");
  return (
    ms.slice(0, 8) + "-" + ms.slice(8) + "-7" + crypto.randomUUID().slice(15)
  );
}

async function failure(
  response: Response,
  kind: "Query" | "Comparison" = "Query",
) {
  const body = await response.json().catch(() => null);
  const message = body?.error?.message;
  const reason =
    typeof message === "string"
      ? message
      : `${kind} failed (HTTP ${response.status}).`;
  if (kind === "Comparison") return new Error(reason);
  const hint: Record<number, string> = {
    400: "Use one read-only SELECT. Reduce columns or rows with filters and LIMIT.",
    401: "Sign in again to run SQL.",
    403: "Ask a repository administrator for SQL compute and table access.",
    404: "Reopen the table and check the pinned revision and snapshot.",
    409: "Run again with a new request.",
    503: "Wait for capacity, then retry or narrow the scan.",
  };
  return new Error([reason, hint[response.status]].filter(Boolean).join(" "));
}

function readInputs(response: Response, commit: string, inputs: Input[]) {
  const raw = response.headers.get("X-Crab-Table-Inputs");
  const actual: IcebergQueryInput[] = raw ? JSON.parse(raw) : [];
  if (
    response.headers.get("X-Crab-Commit") !== commit ||
    !Array.isArray(actual) ||
    actual.length !== inputs.length ||
    !inputs.every(({ alias, snapshot, current }, index) => {
      const bound = actual[index];
      const scan = bound?.scan;
      return (
        bound?.alias === alias &&
        bound.snapshot === (snapshot ?? current) &&
        Number.isInteger(bound.schema) &&
        typeof bound.uuid === "string" &&
        scan &&
        [
          scan.read_bytes,
          scan.reads,
          scan.selected_rows,
          scan.selected_files,
          scan.files,
          scan.groups,
          scan.selected_groups,
          scan.manifests,
          scan.selected_manifests,
          scan.manifest_bytes,
          scan.remote_tasks,
          scan.exchange_bytes,
        ].every((n) => Number.isSafeInteger(n) && n >= 0)
      );
    })
  )
    throw new Error(
      "The server returned different or incomplete query inputs. Reload the table.",
    );
  return actual;
}

// A proxy can lose the 202 after admission. Check private receipts by the
// original request ID. Reposting with a fresh ID could bill a second scan.
export async function confirmBackground(
  kind: "Query" | "Comparison",
  repo: Repository,
  id: string,
  pending: Promise<Response>,
  signal: AbortSignal,
  lifetime: RequestLifetime,
) {
  const response = await pending.catch(() => undefined);
  signal.throwIfAborted();
  lifetime.check();
  if (response?.status === 202) {
    const receipt: { id?: unknown } | null = await lifetime.read(() =>
      response.json().catch(() => null),
    );
    if (typeof receipt?.id === "string" && receipt.id) return receipt.id;
  }
  if (response && response.status >= 400 && response.status < 500)
    throw await failure(response, kind);
  for (const delay of [0, 500, 1500]) {
    if (delay)
      await new Promise((resolve) => window.setTimeout(resolve, delay));
    signal.throwIfAborted();
    const list = await lifetime
      .fetch(endpoint(repo, "tables/queries"), {
        signal,
        headers: { "X-Crab-Repository-Id": repo.id },
      })
      .catch(() => undefined);
    signal.throwIfAborted();
    lifetime.check();
    if (!list || list.status >= 500) continue;
    if (!list.ok) throw await failure(list, kind);
    const runs: IcebergRun[] | null = await lifetime.read(() =>
      list.json().catch(() => null),
    );
    if (!Array.isArray(runs)) continue;
    const match = runs.find((run) => run?.background && run.request_id === id);
    if (match) return match.id;
  }
  throw new Error(
    kind === "Comparison"
      ? "Submission unconfirmed. Check Saved comparisons before retrying."
      : "Submission unconfirmed. Check Query history before retrying.",
  );
}

function submitQuery(
  repo: Repository,
  csrf: string,
  commit: string,
  inputs: Input[],
  sql: string,
  signal: AbortSignal,
  lifetime: RequestLifetime,
  options: { background: boolean; recover: boolean } | "explain",
) {
  if (new TextEncoder().encode(sql).length > 8192)
    throw new Error("Shorten the query to 8 KiB or less.");
  const request: IcebergQuery = {
    request_id: queryId(),
    rev: commit,
    sql,
    inputs: inputs.map(({ alias, namespace, table, snapshot }) => ({
      alias,
      namespace,
      table,
      snapshot,
    })),
  };
  const { background, recover } =
    options === "explain" ? { background: false, recover: false } : options;
  const pending = lifetime.fetch(
    endpoint(repo, "tables/query", {
      explain: options === "explain" ? "true" : undefined,
      background: background ? "true" : undefined,
      recover: recover ? "true" : undefined,
    }),
    {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        "X-CSRF-Token": csrf,
        "X-Crab-Repository-Id": repo.id,
      },
      body: JSON.stringify(request),
      signal,
    },
  );
  return { id: request.request_id, pending };
}

export type Plan = {
  commit: string;
  steps: [depth: number, operator: string][];
  inputs: {
    alias: string;
    snapshot: string | null;
    columns: string[];
    filters: number;
    estimate: {
      bytes: string;
      rows: string;
      files: number;
      manifests: number;
      selected_manifests: number;
    };
  }[];
};

export async function explainQuery(
  repo: Repository,
  csrf: string,
  commit: string,
  inputs: Input[],
  sql: string,
  signal: AbortSignal,
  lifetime: RequestLifetime,
) {
  const { pending } = submitQuery(
    repo,
    csrf,
    commit,
    inputs,
    sql,
    signal,
    lifetime,
    "explain",
  );
  const response = await pending;
  if (!response.ok) throw await failure(response);
  const plan: Plan = await lifetime.read(() => response.json());
  if (
    plan?.commit !== commit ||
    !Array.isArray(plan.steps) ||
    !plan.steps.length ||
    !plan.steps.every(
      (step) =>
        Array.isArray(step) &&
        Number.isSafeInteger(step[0]) &&
        step[0] >= 0 &&
        typeof step[1] === "string",
    ) ||
    !Array.isArray(plan.inputs) ||
    plan.inputs.length !== inputs.length ||
    !inputs.every(({ alias, snapshot, current }, i) => {
      const source = plan.inputs[i];
      const stats = source?.estimate;
      return (
        source?.alias === alias &&
        source.snapshot === (snapshot ?? current) &&
        Array.isArray(source.columns) &&
        source.columns.every((c) => typeof c === "string") &&
        stats &&
        [stats.bytes, stats.rows].every(
          (n) => typeof n === "string" && /^\d{1,39}$/.test(n),
        ) &&
        [
          source.filters,
          stats.files,
          stats.manifests,
          stats.selected_manifests,
        ].every((n) => Number.isSafeInteger(n) && n >= 0)
      );
    })
  )
    throw new Error("Plan inputs changed or are incomplete. Reload the table.");
  return plan;
}

export async function runQuery(
  repo: Repository,
  csrf: string,
  commit: string,
  inputs: Input[],
  sql: string,
  signal: AbortSignal,
  lifetime: RequestLifetime,
  background: boolean,
  recover = false,
) {
  const start = performance.now();
  const { id, pending } = submitQuery(
    repo,
    csrf,
    commit,
    inputs,
    sql,
    signal,
    lifetime,
    { background, recover },
  );
  if (background)
    return {
      id: await confirmBackground("Query", repo, id, pending, signal, lifetime),
    };
  const response = await pending;
  if (!response.ok) throw await failure(response);
  const bound = readInputs(response, commit, inputs);
  const bytes = await lifetime.read(() => response.arrayBuffer());
  signal.throwIfAborted();
  const { data, lineage } = decode(bytes);
  return {
    sql,
    data,
    lineage,
    bound,
    elapsed: performance.now() - start,
  };
}

export type Origin = [alias: string, column: string];
export type Lineage = { outputs: Origin[][]; controls: Origin[] };

function decode(bytes: ArrayBuffer) {
  const table = tableFromIPC(new Uint8Array(bytes));
  const columns = table.schema.fields.map((field) => field.name);
  const metadata = table.schema.metadata.get("crab.lineage");
  const lineage: Lineage | undefined = metadata
    ? JSON.parse(metadata)
    : undefined;
  return {
    data: batchesToTableData(table.batches, columns, table.numRows),
    lineage,
  };
}

export async function resultData(
  repo: Repository,
  run: IcebergRun,
  lifetime: RequestLifetime,
  signal: AbortSignal,
  page?: string,
) {
  const response = await lifetime.fetch(
    endpoint(repo, "tables/queries", { result: run.id, page }),
    { signal, headers: { "X-Crab-Repository-Id": repo.id } },
  );
  if (!response.ok) throw await failure(response);
  if (
    !run.commit ||
    !run.inputs ||
    response.headers.get("X-Crab-Commit") !== run.commit ||
    response.headers.get("X-Crab-Table-Inputs") !== run.inputs
  )
    throw new Error("Result revision changed. Refresh query history.");
  const bytes = await lifetime.read(() => response.arrayBuffer());
  signal.throwIfAborted();
  const expected = page
    ? Number(response.headers.get("X-Crab-Result-Bytes"))
    : run.result_bytes;
  if (!expected || bytes.byteLength !== expected)
    throw new Error("Incomplete result. Retry the download.");
  return { ...decode(bytes), next: response.headers.get("X-Crab-Next-Page") };
}

export type Execution = Extract<
  Awaited<ReturnType<typeof runQuery>>,
  { sql: string }
>;
