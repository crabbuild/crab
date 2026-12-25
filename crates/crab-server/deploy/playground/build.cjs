// Build tiny, offline fixtures with the same DuckDB engine as the browser.
const duckdb = require("@duckdb/duckdb-wasm/blocking");
const { chmodSync, mkdirSync, writeFileSync } = require("node:fs");
const path = require("node:path");

async function build() {
  const output = path.resolve("samples");
  mkdirSync(path.join(output, "datasets/expedition"), { recursive: true });
  mkdirSync(path.join(output, "models"), { recursive: true });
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
  // Both chart revisions use the same visits as the SQL exercise.
  for (const [label, filter, file] of [
    ["Morning", "WHERE period = 'morning'", "morning.svg"],
    ["Full day", "", "sightings.svg"],
  ]) {
    const rows = connection.query(`SELECT site, SUM(sightings)::INTEGER AS total
      FROM survey ${filter} GROUP BY site ORDER BY total DESC`);
    const bars = rows.toArray().map(
      ({ site, total }, i) => `
      <g transform="translate(0 ${90 + 65 * i})">
        <text x="36" y="25">${site}</text>
        <rect x="146" width="${16 * total}" height="32" rx="5" fill="#167773"/>
        <text x="516" y="25">${total}</text>
      </g>`,
    );
    writeFileSync(
      path.join(output, file),
      `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 600 310" width="600" height="310">
  <title>Shore survey sightings by site</title>
  <rect width="600" height="310" fill="#fff7e3"/>
  <g fill="#073843" font-family="sans-serif" font-size="20">
    <text x="36" y="54" font-size="26" font-weight="bold">Sightings · ${label}</text>${bars.join("")}
  </g>
</svg>
`,
    );
  }
  // Keep IDs disjoint across splits and build both test formats from the same rows.
  connection.query(`CREATE TABLE expedition AS
    WITH readings AS (
      SELECT id, ['Harbour','Reef','Lagoon'][1 + id % 3] AS site,
        ['winter','spring','summer','autumn'][1 + id % 4] AS season,
        [49.27,49.30,49.28][1 + id % 3] AS latitude,
        [-123.12,-123.18,-123.16][1 + id % 3] AS longitude,
        CASE WHEN id % 100 <> 0 THEN
          [7,11,17,13][1 + id % 4] + (id % 19) / 10.0 END AS temperature_c,
        20 + id * 17 % 41 AS shell_mm, 4 + id * 7 % 37 AS claw_mm
      FROM range(1,10001) AS readings(id)
    )
    SELECT *, CASE WHEN (2 * claw_mm > shell_mm) <> (id % 20 = 0)
      THEN 'fiddler' ELSE 'shore' END AS species FROM readings`);
  for (const [name, first, last] of [
    ["train", 1, 8000],
    ["validation", 8001, 9000],
    ["test", 9001, 10000],
  ]) {
    const rows = `SELECT * FROM expedition WHERE id BETWEEN ${first} AND ${last} ORDER BY id`;
    const file = path.join(output, "datasets/expedition", name + ".parquet");
    connection.query(`COPY (${rows}) TO '${file}' (FORMAT parquet)`);
    chmodSync(file, 0o644);
    if (name === "test") {
      const csv = path.join(output, "models/test.csv");
      connection.query(`COPY (${rows}) TO '${csv}' (FORMAT csv, HEADER true)`);
      chmodSync(csv, 0o644);
    }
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
  for (const [name, weights] of [
    ["baseline", [3, -4, 0, 0]],
    ["classifier", [1, -2, 0, 0]],
  ]) {
    weights.forEach((value, i) =>
      bytes.writeFloatLE(value, 8 + length + i * 4),
    );
    writeFileSync(path.join(output, name + ".safetensors"), bytes);
  }
}

build().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
