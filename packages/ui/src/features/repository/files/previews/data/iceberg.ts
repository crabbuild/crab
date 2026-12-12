import {
  type AsyncDuckDB,
  type AsyncDuckDBConnection,
} from "@duckdb/duckdb-wasm";
import { sqlIdentifier, sqlString } from "./query";

const MAX_FILES = 64;
const MAX_ROWS = 100_000n;
const MAX_SCHEMA_BYTES = 512 * 1024;
const MAX_STORED_BYTES = 16 * 1024 * 1024;
const MAX_EXPANDED_BYTES = 32n * 1024n * 1024n;

const sqlTypes = new Map([
  ["boolean", "BOOLEAN"],
  ["int", "INTEGER"],
  ["long", "BIGINT"],
  ["float", "FLOAT"],
  ["double", "DOUBLE"],
  ["string", "VARCHAR"],
]);

type IcebergColumn = {
  id: number;
  name: string;
  type: string;
  missing: string | null;
};

function icebergColumns(schema: unknown): IcebergColumn[] {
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
      required?: unknown;
      "initial-default"?: unknown;
    } | null;
    const type =
      typeof field?.type === "string" ? sqlTypes.get(field.type) : undefined;
    if (
      !field ||
      typeof field.id !== "number" ||
      !Number.isSafeInteger(field.id) ||
      field.id < 0 ||
      ids.has(field.id) ||
      typeof field.name !== "string" ||
      !field.name ||
      /[\u0000-\u001f\u007f]/u.test(field.name) ||
      !type ||
      typeof field.required !== "boolean"
    )
      throw error();
    const folded = field.name.replace(/[A-Z]/g, (letter) =>
      letter.toLowerCase(),
    );
    if (names.has(folded)) throw error();
    ids.add(field.id);
    names.add(folded);
    const initial = field["initial-default"];
    const missing =
      initial == null
        ? field.required
          ? null
          : `NULL::${type}`
        : defaultExpression(type, initial);
    return { id: field.id, name: field.name, type, missing };
  });
}

function defaultExpression(type: string, value: unknown): string {
  // Metadata represents primitive defaults as typed values. Numeric lexemes
  // arrive as strings to preserve every bit of an Iceberg long.
  if (type === "BOOLEAN" && typeof value === "boolean")
    return value ? "TRUE" : "FALSE";
  if (typeof value === "string") {
    if (type === "VARCHAR") return sqlString(value);
    if ((type === "BIGINT" || type === "INTEGER") && /^-?\d+$/.test(value))
      return `CAST(${sqlString(value)} AS ${type})`;
    if (
      (type === "FLOAT" || type === "DOUBLE") &&
      (/^-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?$/.test(value) ||
        ["NaN", "Infinity", "-Infinity"].includes(value))
    )
      return `CAST(${sqlString(value)} AS ${type})`;
  }
  throw incompatibleSchema();
}

export async function loadIcebergSource(
  database: AsyncDuckDB,
  connection: AsyncDuckDBConnection,
  bytes: Uint8Array,
) {
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const malformed = () => new Error("The Iceberg data response is incomplete.");
  const limit = () =>
    new Error(
      "This snapshot exceeds the browser row or byte limit. Use the catalog connection to query it in your Iceberg engine.",
    );
  const take = (length: number) => {
    if (length > bytes.byteLength - offset) throw malformed();
    const content = bytes.subarray(offset, offset + length);
    offset += length;
    return content;
  };
  const readInt = () => {
    take(4);
    return view.getUint32(offset - 4, true);
  };
  let offset = 0;
  const schemaLength = readInt();
  if (schemaLength === 0 || schemaLength > MAX_SCHEMA_BYTES) throw malformed();
  const schema: unknown = JSON.parse(
    new TextDecoder("utf-8", { fatal: true }).decode(take(schemaLength)),
  );
  const columns = icebergColumns(schema);
  const identityIds = new Set(
    (schema as { "identity-ids"?: number[] })["identity-ids"],
  );

  await connection.query("SET memory_limit = '256MiB'");
  const definitions = columns.map(
    ({ name, type }) => `${sqlIdentifier(name)} ${type}`,
  );
  await connection.query(`CREATE TABLE data (${definitions.join(", ")})`);
  let rows = 0n;
  let expanded = 0n;
  let stored = 0;
  let count = 0;
  for (; offset < bytes.byteLength; ) {
    if (count >= MAX_FILES) throw limit();
    const length = readInt();
    const deletedCount = readInt();
    stored += length;
    if (!length || deletedCount > Number(MAX_ROWS)) throw malformed();
    if (stored > MAX_STORED_BYTES) throw limit();
    const deleted = take(deletedCount * 4);
    const file = `iceberg-${count++}.parquet`;
    const input = sqlString(file);
    // Registration transfers ownership of the file buffer to the worker.
    await database.registerFileBuffer(file, take(length).slice());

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
      await connection.query(`SELECT name, field_id, type, converted_type, repetition_type
      FROM parquet_schema(${input})`)
    ).toArray();
    if (fields.length < 2 || fields[0]?.type !== null)
      throw incompatibleSchema();
    const physical = new Map<number, (typeof fields)[number]>();
    const names = new Set<string>();
    for (const field of fields.slice(1)) {
      // Spark can assign ID zero. Coercing a missing Parquet ID with
      // Number(null) would silently map an unrelated column to it.
      const id = field.field_id == null ? NaN : Number(field.field_id);
      const name = String(field.name).replace(/[A-Z]/g, (letter) =>
        letter.toLowerCase(),
      );
      if (
        id < 0 ||
        !Number.isSafeInteger(id) ||
        physical.has(id) ||
        names.has(name) ||
        !field.type ||
        field.repetition_type === "REPEATED"
      )
        throw incompatibleSchema();
      physical.set(id, field);
      names.add(name);
    }
    // A dropped field can remain in older files. Project by ID and use the
    // initial default only if the physical field is absent altogether.
    const projection = columns.map(({ id, type, missing }) => {
      const field = physical.get(id);
      if (!field && missing && !identityIds.has(id)) return missing;
      if (!field || !compatibleType(type, field.type, field.converted_type))
        throw incompatibleSchema();
      return `CAST(source.${sqlIdentifier(String(field.name))} AS ${type})`;
    });
    const positions = new DataView(
      deleted.buffer,
      deleted.byteOffset,
      deleted.byteLength,
    );
    const deletes = `iceberg-${count}.csv`;
    const deleteInput = sqlString(deletes);
    let scan = `read_parquet(${input}) AS source`;
    if (deletedCount > 0) {
      if (names.has("file_row_number")) throw incompatibleSchema();
      const entries: number[] = [];
      let previous = -1;
      for (let index = 0; index < deletedCount; index++) {
        const position = positions.getUint32(index * 4, true);
        if (position <= previous || position >= Number(fileRows))
          throw malformed();
        entries.push(position);
        previous = position;
      }
      await database.registerFileText(deletes, entries.join("\n") + "\n");
      scan = `read_parquet(${input}, file_row_number=true) AS source
        ANTI JOIN read_csv(${deleteInput}, delim=',', header=false, columns={'position':'BIGINT'}) AS deleted
        ON source.file_row_number = deleted.position`;
    }
    await connection.query(
      `INSERT INTO data SELECT ${projection.join(", ")} FROM ${scan}`,
    );
    if (deletedCount) await database.dropFile(deletes);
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
