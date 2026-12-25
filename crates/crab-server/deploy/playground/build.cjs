// Build tiny, offline fixtures with the same DuckDB engine as the browser.
const duckdb = require("@duckdb/duckdb-wasm/blocking");
const { chmodSync, mkdirSync, writeFileSync } = require("node:fs");
const path = require("node:path");

async function build() {
  const output = "/build/samples";
  mkdirSync(output, { recursive: true });
  const db = await duckdb.createDuckDB(
    {
      mvp: {
        mainModule: require.resolve("@duckdb/duckdb-wasm/dist/duckdb-mvp.wasm"),
      },
    },
    new duckdb.VoidLogger(),
    duckdb.NODE_RUNTIME,
  );
  await db.instantiate();
  db.open({});
  const connection = db.connect();
  connection.query(`CREATE TABLE survey AS SELECT * FROM (VALUES
    ('Harbour', 'morning', 12), ('Reef', 'morning', 7), ('Lagoon', 'morning', 4),
    ('Harbour', 'evening', 8), ('Reef', 'evening', 11), ('Lagoon', 'evening', 6)
    ) AS sightings(site, period, sightings)`);
  for (const format of ["csv", "parquet"]) {
    const file = path.join(output, "survey." + format);
    connection.query(`COPY survey TO '${file}' (FORMAT ${format})`);
    chmodSync(file, 0o644);
  }
  connection.close();

  // A valid Safetensors file with one 2x2 float32 weight matrix.
  const header = JSON.stringify({
    "classifier.weight": { dtype: "F32", shape: [2, 2], data_offsets: [0, 16] },
  });
  const length = Math.ceil(header.length / 8) * 8;
  const bytes = Buffer.alloc(8 + length + 16, 32);
  bytes.writeBigUInt64LE(BigInt(length));
  bytes.write(header, 8);
  [0.5, -0.25, 0.75, 1].forEach((value, i) =>
    bytes.writeFloatLE(value, 8 + length + i * 4),
  );
  writeFileSync(path.join(output, "classifier.safetensors"), bytes);
}

build().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
