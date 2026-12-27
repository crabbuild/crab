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

async function failure(response: Response) {
  const body = await response.json().catch(() => null);
  const hint: Record<number, string> = {
    400: "Use one read-only SELECT. Reduce columns or rows with filters and LIMIT.",
    401: "Sign in again to run SQL.",
    403: "Ask a repository administrator for SQL compute and table access.",
    404: "Reopen the table and check the pinned revision and snapshot.",
    409: "Run again with a new request.",
    503: "Wait for capacity, then retry or narrow the scan.",
  };
  const message = body?.error?.message;
  return new Error(
    [
      typeof message === "string"
        ? message
        : `Query failed (HTTP ${response.status}).`,
      hint[response.status],
    ]
      .filter(Boolean)
      .join(" "),
  );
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

async function submitQuery(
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
  const response = await lifetime.fetch(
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
  if (!response.ok) throw await failure(response);
  return response;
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
  const response = await submitQuery(
    repo,
    csrf,
    commit,
    inputs,
    sql,
    signal,
    lifetime,
    "explain",
  );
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
  const response = await submitQuery(
    repo,
    csrf,
    commit,
    inputs,
    sql,
    signal,
    lifetime,
    { background, recover },
  );
  if (background) {
    const receipt = await lifetime.read(() => response.json());
    if (response.status !== 202 || typeof receipt?.id !== "string")
      throw new Error(
        "Submission could not be verified. Check query history before retrying.",
      );
    return { id: receipt.id as string };
  }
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
) {
  const response = await lifetime.fetch(
    endpoint(repo, "tables/queries", { result: run.id }),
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
  if (bytes.byteLength !== run.result_bytes)
    throw new Error("Incomplete result. Retry the download.");
  return decode(bytes);
}

export type Execution = Extract<
  Awaited<ReturnType<typeof runQuery>>,
  { sql: string }
>;
