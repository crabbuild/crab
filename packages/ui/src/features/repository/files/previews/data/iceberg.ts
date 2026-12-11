import {
  type AsyncDuckDB,
  type AsyncDuckDBConnection,
} from "@duckdb/duckdb-wasm";
import { sqlIdentifier, sqlString } from "./query";

const MAX_FILES = 64;
const MAX_ROWS = 100_000n;
const MAX_EXPANDED_BYTES = 32n * 1024n * 1024n;

const sqlTypes = new Map([
  ["boolean", "BOOLEAN"],
  ["int", "INTEGER"],
  ["long", "BIGINT"],
  ["float", "FLOAT"],
  ["double", "DOUBLE"],
  ["string", "VARCHAR"],
]);

export type IcebergColumn = { id: number; name: string; type: string };

export function icebergColumns(schema: unknown): IcebergColumn[] {
  const fields = (schema as { fields?: unknown[] } | null)?.fields;
  const error = () =>
    new Error(
      "This schema is unavailable for browser queries. Use the catalog connection to query it in your Iceberg engine.",
    );
  if (!Array.isArray(fields) || fields.length === 0 || fields.length > 128)
    throw error();
  const ids = new Set<number>();
  const names = new Set<string>();
  return fields.map((value) => {
    const field = value as {
      id?: unknown;
      name?: unknown;
      type?: unknown;
    } | null;
    const type =
      typeof field?.type === "string" ? sqlTypes.get(field.type) : undefined;
    if (
      !field ||
      typeof field.id !== "number" ||
      !Number.isSafeInteger(field.id) ||
      field.id < 1 ||
      ids.has(field.id) ||
      typeof field.name !== "string" ||
      !field.name ||
      /[\u0000-\u001f\u007f]/u.test(field.name) ||
      !type
    )
      throw error();
    const folded = field.name.replace(/[A-Z]/g, (letter) =>
      letter.toLowerCase(),
    );
    if (names.has(folded)) throw error();
    ids.add(field.id);
    names.add(folded);
    return { id: field.id, name: field.name, type };
  });
}

export async function loadIcebergSource(
  database: AsyncDuckDB,
  connection: AsyncDuckDBConnection,
  bytes: Uint8Array,
  columns: readonly IcebergColumn[],
) {
  await connection.query("SET memory_limit = '256MiB'");
  const definitions = columns.map(
    ({ name, type }) => `${sqlIdentifier(name)} ${type}`,
  );
  await connection.query(`CREATE TABLE data (${definitions.join(", ")})`);
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const malformed = () => new Error("The Iceberg data response is incomplete.");
  const limit = () =>
    new Error(
      "This snapshot exceeds the browser row or decompressed byte limit. Use the catalog connection to query it in your Iceberg engine.",
    );
  const types = new Map(columns.map(({ id, type }) => [id, type]));
  const schema = columns.map(
    ({ id, name, type }) =>
      `${id}: {name: ${sqlString(name)}, type: ${sqlString(type)}, default_value: NULL}`,
  );
  let rows = 0n;
  let expanded = 0n;
  let count = 0;
  for (let offset = 0; offset < bytes.byteLength; ) {
    if (count >= MAX_FILES || bytes.byteLength - offset < 4) throw malformed();
    const length = view.getUint32(offset, true);
    offset += 4;
    if (length === 0 || length > bytes.byteLength - offset) throw malformed();
    const file = `iceberg-${count++}.parquet`;
    const input = sqlString(file);
    // Registration transfers ownership of the file buffer to the worker.
    await database.registerFileBuffer(
      file,
      bytes.slice(offset, offset + length),
    );
    offset += length;
    const totals = (
      await connection.query(`
      SELECT num_rows AS rows,
             (SELECT CAST(sum(total_uncompressed_size) AS BIGINT) FROM parquet_metadata(${input})) AS bytes,
             (SELECT min(total_uncompressed_size) FROM parquet_metadata(${input})) AS min_bytes
      FROM parquet_file_metadata(${input})
    `)
    ).toArray()[0];
    if (!totals) throw malformed();
    const fileRows = BigInt(String(totals.rows));
    if (fileRows < 0n || BigInt(String(totals.min_bytes ?? 0)) < 0n)
      throw malformed();
    rows += fileRows;
    expanded += BigInt(String(totals.bytes ?? 0));
    if (rows > MAX_ROWS || expanded > MAX_EXPANDED_BYTES) throw limit();

    const fields = (
      await connection.query(`SELECT field_id, type, converted_type, repetition_type
      FROM parquet_schema(${input})`)
    ).toArray();
    if (fields.length !== columns.length + 1 || fields[0]?.type !== null)
      throw incompatibleSchema();
    const seen = new Set<number>();
    for (const field of fields.slice(1)) {
      const id = Number(field.field_id);
      const type = types.get(id);
      if (
        !type ||
        seen.has(id) ||
        field.repetition_type === "REPEATED" ||
        !compatibleType(type, field.type, field.converted_type)
      )
        throw incompatibleSchema();
      seen.add(id);
    }
    // Field IDs preserve logical column names across metadata-only renames.
    await connection.query(
      `INSERT INTO data SELECT * FROM read_parquet(${input}, schema=MAP {${schema.join(", ")}})`,
    );
    await database.dropFile(file);
  }
  // User SQL only sees the materialized snapshot, including after retries.
  await connection.query("SET enable_external_access = false");
}

function compatibleType(type: string, physical: unknown, converted: unknown) {
  switch (type) {
    case "BOOLEAN":
      return physical === "BOOLEAN" && converted === null;
    case "INTEGER":
      return (
        physical === "INT32" && (converted === null || converted === "INT_32")
      );
    case "BIGINT":
      return (
        (physical === "INT64" &&
          (converted === null || converted === "INT_64")) ||
        (physical === "INT32" && (converted === null || converted === "INT_32"))
      );
    case "FLOAT":
      return physical === "FLOAT" && converted === null;
    case "DOUBLE":
      return (
        (physical === "DOUBLE" || physical === "FLOAT") && converted === null
      );
    case "VARCHAR":
      return physical === "BYTE_ARRAY" && converted === "UTF8";
    default:
      return false;
  }
}

function incompatibleSchema() {
  return new Error(
    "The snapshot includes a different Parquet column layout. Use the catalog connection to query it in your Iceberg engine.",
  );
}
