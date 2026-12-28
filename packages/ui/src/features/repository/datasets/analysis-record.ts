import { sha256 } from "@noble/hashes/sha2.js";
import { bytesToHex } from "@noble/hashes/utils.js";
import type { TableData } from "../files/previews/model";

export type AnalysisSource = {
  repository_id: string;
  commit: string;
  config: string;
  split: string;
  engine: "browser" | "server";
  scan: "full" | "interactive" | "summary" | "source";
  sql: string;
};

// Fingerprint the completed workbench result before local sort, search or
// charts. The SQL, execution scope and source are part of the same digest.
export function analysisRecord(source: AnalysisSource, data: TableData) {
  if (
    data.note ||
    data.totalRows !== data.rows.length ||
    data.rows.length > 1000
  )
    throw new Error(
      "Result capped. Add a LIMIT or aggregate the query before sharing.",
    );
  const { repository_id, commit, config, split, engine, scan, sql } = source;
  const record = {
    version: 1,
    repository_id,
    commit,
    config,
    split,
    engine,
    scan,
    sql,
    columns: data.columns,
    rows: data.rows.length,
  };
  const hash = sha256.create();
  const encoder = new TextEncoder();
  let bytes = 0;
  function append(value: unknown) {
    const part = encoder.encode(JSON.stringify(value) + "\n");
    bytes += part.length;
    if (bytes > 8 * 1024 * 1024)
      throw new Error("Result exceeds 8 MiB. Narrow your query.");
    hash.update(part);
  }
  append(record);
  for (const row of data.rows) {
    if (
      row.length !== data.columns.length ||
      row.some(
        (value) =>
          value !== null &&
          typeof value !== "string" &&
          typeof value !== "boolean" &&
          !(
            typeof value === "number" &&
            Number.isFinite(value) &&
            (!Number.isInteger(value) || Number.isSafeInteger(value))
          ),
      )
    )
      throw new Error(
        "Select scalar columns and cast nested values or large numbers to text before comparing.",
      );
    append(row);
  }
  return { ...record, sha256: bytesToHex(hash.digest()) };
}
