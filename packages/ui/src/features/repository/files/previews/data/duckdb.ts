import * as duckdb from "@duckdb/duckdb-wasm";
import { loadIcebergSource } from "./iceberg";
import duckdbWasm from "@duckdb/duckdb-wasm/dist/duckdb-mvp.wasm?url";
import duckdbWorker from "@duckdb/duckdb-wasm/dist/duckdb-browser-mvp.worker.js?url";
import { DataType } from "apache-arrow/type";
import {
  boundedReadQuery,
  defaultDataQuery,
  explainReadQuery,
  MAX_QUERY_ROWS,
  profileDataQuery,
  sourceBytes,
  sqlString,
  type QueryFormat,
  type QueryResult,
  type QuerySchemaField,
  type QuerySession,
  type QuerySource,
} from "./query";
import {
  decodeDelimitedText,
  MAX_PREVIEW_BYTES,
  type TableData,
} from "../model";

// Worker responses carry CSP and are cached immutably. Change this revision
// whenever the worker's allowed network policy changes to avoid stale policy.
const DUCKDB_WORKER_POLICY = "duckdb-extensions-v1";

type ArrowResult = {
  getChildAt(index: number): {
    get(index: number): unknown;
    type: DataType;
  } | null;
  numRows: number;
  schema: { fields: Array<{ name: string }> };
};

function batchesToTableData(
  batches: ArrowResult[],
  columns: string[],
): TableData {
  const totalRows = batches.reduce((total, batch) => total + batch.numRows, 0);
  const rows: unknown[][] = [];
  for (const batch of batches) {
    const vectors = columns.map((_, index) => batch.getChildAt(index));
    for (
      let row = 0;
      row < batch.numRows && rows.length < MAX_QUERY_ROWS;
      row += 1
    )
      rows.push(
        vectors.map((vector) => {
          const value = vector?.get(row);
          if (value == null || !DataType.isDecimal(vector?.type)) return value;
          // Arrow's decimal values stringify to unscaled integer digits.
          // Keep HUGEINT exact and apply the scale without rounding in JS.
          const scale = vector.type.scale;
          const integer = BigInt(String(value));
          if (scale <= 0) return integer * 10n ** BigInt(-scale);
          const negative = integer < 0n;
          const digits = String(negative ? -integer : integer).padStart(
            scale + 1,
            "0",
          );
          return `${negative ? "-" : ""}${digits.slice(0, -scale)}.${digits.slice(-scale)}`;
        }),
      );
  }
  return {
    columns,
    rows,
    totalRows: rows.length,
    note:
      totalRows > MAX_QUERY_ROWS
        ? `Result capped at ${MAX_QUERY_ROWS.toLocaleString()} rows. Add filters or aggregation to narrow it.`
        : undefined,
  };
}

function sourceExpression(format: QueryFormat, fileName: string) {
  const file = sqlString(fileName);
  if (format === "tsv")
    return `read_csv_auto(${file}, delim='\\t', header=true)`;
  if (format === "csv") return `read_csv_auto(${file}, header=true)`;
  return `read_json_auto(${file}, format='auto')`;
}

function valueAt(table: ArrowResult, row: number, column: number) {
  return table.getChildAt(column)?.get(row);
}

async function loadArrowSource(
  connection: duckdb.AsyncDuckDBConnection,
  source: QuerySource,
  signal: AbortSignal,
) {
  const bytes = await sourceBytes(source, signal);
  const { tableFromIPC, tableToIPC } = await import("apache-arrow");
  const stream = tableToIPC(tableFromIPC(bytes), "stream");
  await connection.insertArrowFromIPCStream(stream, {
    create: true,
    name: "data",
  });
}

export async function createDuckDbQuerySession(
  source: QuerySource,
  onProgress: (loaded: number, total: number) => void,
  signal: AbortSignal,
): Promise<QuerySession> {
  signal.throwIfAborted();
  const workerUrl = new URL(duckdbWorker, window.location.href);
  workerUrl.searchParams.set("worker-policy", DUCKDB_WORKER_POLICY);
  const worker = new Worker(workerUrl);
  const database = new duckdb.AsyncDuckDB(new duckdb.VoidLogger(), worker);
  const lifetime = new AbortController();
  const close = (reason = new Error("The DuckDB session is closed.")) => {
    if (lifetime.signal.aborted) return;
    signal.removeEventListener("abort", abort);
    lifetime.abort(reason);
    database.detach();
    worker.terminate();
  };
  const abort = () => close();
  signal.addEventListener("abort", abort, { once: true });
  worker.addEventListener("error", (event) =>
    close(new Error(event.message || "The DuckDB worker stopped.")),
  );
  // DuckDB-Wasm termination leaves its pending tasks unresolved. Settle the
  // workbench's promises when a reader switches files or splits.
  const whileOpen = <T>(run: () => Promise<T>) =>
    new Promise<T>((resolve, reject) => {
      lifetime.signal.throwIfAborted();
      const onAbort = () => reject(lifetime.signal.reason);
      lifetime.signal.addEventListener("abort", onAbort, { once: true });
      void run()
        .then(resolve, reject)
        .finally(() => lifetime.signal.removeEventListener("abort", onAbort));
    });
  const initialize = async () => {
    let sourceEncoding: string | undefined;
    await database.instantiate(duckdbWasm, null, (progress) =>
      onProgress(progress.bytesLoaded, progress.bytesTotal),
    );
    await database.open({
      query: {
        castBigIntToDouble: false,
        castDecimalToDouble: false,
        castDurationToTime64: false,
        castTimestampToDate: true,
      },
    });
    const connection = await database.connect();
    if (source.format === "iceberg" && source.iceberg) {
      await loadIcebergSource(
        database,
        connection,
        await sourceBytes(source, lifetime.signal),
        source.iceberg,
      );
    } else if (source.format === "arrow") {
      await loadArrowSource(connection, source, lifetime.signal);
    } else if (source.format === "parquet") {
      const names = [];
      for (const [index, url] of (source.shardUrls ?? [source.url]).entries()) {
        const name = `shard-${index}.parquet`;
        await database.registerFileURL(
          name,
          new URL(url, window.location.href).toString(),
          duckdb.DuckDBDataProtocol.HTTP,
          false,
        );
        names.push(sqlString(name));
      }
      // Read every declared shard through one view. Match columns by name
      // because different writers can emit the same schema in a different order.
      const files =
        names.length === 1
          ? names[0]
          : `[${names.join(", ")}], union_by_name = true`;
      await connection.query(
        `CREATE VIEW data AS SELECT * FROM read_parquet(${files})`,
      );
    } else {
      const fileName = `source.${source.format === "jsonl" ? "json" : source.format}`;
      if (
        (source.format === "csv" || source.format === "tsv") &&
        source.size <= MAX_PREVIEW_BYTES
      ) {
        // This DuckDB version reads UTF-8. Normalize bounded text inputs only;
        // large datasets retain HTTP scans and the stored blob stays untouched.
        const decoded = decodeDelimitedText(
          await sourceBytes(source, lifetime.signal),
        );
        sourceEncoding = decoded.encoding;
        await database.registerFileText(fileName, decoded.text);
      } else
        await database.registerFileURL(
          fileName,
          new URL(source.url, window.location.href).toString(),
          duckdb.DuckDBDataProtocol.HTTP,
          false,
        );
      await connection.query(
        `CREATE VIEW data AS SELECT * FROM ${sourceExpression(source.format, fileName)}`,
      );
    }
    const description = (await connection.query(
      "DESCRIBE data",
    )) as ArrowResult;
    const fields: QuerySchemaField[] = Array.from(
      { length: description.numRows },
      (_, row) => ({
        name: String(valueAt(description, row, 0) ?? ""),
        type: String(valueAt(description, row, 1) ?? "unknown"),
        nullable: String(valueAt(description, row, 2) ?? "YES") === "YES",
      }),
    );
    let sourceRows: number | bigint | undefined;
    if (source.format === "parquet" || source.format === "arrow") {
      const count = (await connection.query(
        "SELECT count(*) AS rows FROM data",
      )) as ArrowResult;
      const value = valueAt(count, 0, 0);
      sourceRows = typeof value === "bigint" ? value : Number(value);
    }
    const execute = async (sql: string) => {
      const reader = await connection.send(sql);
      const batches = (await reader.readAll()) as ArrowResult[];
      return {
        batches,
        columns: batches[0]?.schema.fields.map((field) => field.name) ?? [],
        numRows: batches.reduce((total, batch) => total + batch.numRows, 0),
      };
    };
    const result = async (sql: string, explain: boolean) => {
      const started = performance.now();
      const table = await execute(
        explain ? explainReadQuery(sql) : boundedReadQuery(sql),
      );
      return {
        data: batchesToTableData(table.batches, table.columns),
        elapsedMs: performance.now() - started,
        truncated: !explain && table.numRows > MAX_QUERY_ROWS,
      } satisfies QueryResult;
    };
    return {
      defaultQuery: defaultDataQuery(),
      relations: [{ name: "data", type: "view", fields }],
      sourceEncoding,
      sourceRows,
      cancel: () => whileOpen(() => connection.cancelSent()),
      explain: (sql) => whileOpen(() => result(sql, true)),
      profileQuery: profileDataQuery,
      query: (sql) => whileOpen(() => result(sql, false)),
      close: async () => close(),
    } satisfies QuerySession;
  };
  try {
    return await whileOpen(initialize);
  } catch (error) {
    close();
    throw error;
  }
}
