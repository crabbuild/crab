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
function queryId() {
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

export async function runQuery(
  repo: Repository,
  csrf: string,
  commit: string,
  inputs: Input[],
  sql: string,
  signal: AbortSignal,
  lifetime: RequestLifetime,
  background: boolean,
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
  const start = performance.now();
  const response = await lifetime.fetch(
    endpoint(repo, "tables/query", {
      background: background ? "true" : undefined,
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
  return {
    sql,
    data: decode(bytes),
    bound,
    elapsed: performance.now() - start,
  };
}

function decode(bytes: ArrayBuffer) {
  const table = tableFromIPC(new Uint8Array(bytes));
  const columns = table.schema.fields.map((field) => field.name);
  return batchesToTableData(table.batches, columns, table.numRows);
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
