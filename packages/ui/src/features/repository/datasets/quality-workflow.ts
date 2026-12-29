import checker from "./check-split.py?raw";
import type { qualityReport } from "./quality";
import { qualityGate } from "./quality-gate";
import type { DatasetRow } from "./chart-data";

type Path = (string | null)[];
export function capture(rows: DatasetRow[], labels: Record<string, string[]>) {
  const shapes = new Map<string, Path>();
  const counts = Object.fromEntries(
    Object.entries(labels).map(([k, names]) => [k, names.map(() => 0)]),
  );
  // null denotes an array element. Object keys (including "*" and "0")
  // remain literal strings, even when they contain a slash.
  function visit(value: unknown, path: Path) {
    if (path.length > 16) throw new Error("Nested schema exceeds 16 levels.");
    if (path.length > 1) {
      const kind =
        value === null
          ? "null"
          : Array.isArray(value)
            ? "array"
            : typeof value === "string"
              ? "text"
              : typeof value === "bigint"
                ? "number"
                : typeof value;
      const entry = [...path, kind];
      shapes.set(JSON.stringify(entry), entry);
      if (shapes.size > 256)
        throw new Error("Nested schema exceeds 256 observed types.");
    }
    if (Array.isArray(value)) {
      for (const item of value) visit(item, [...path, null]);
    } else if (value && typeof value === "object") {
      for (const [key, item] of Object.entries(value))
        visit(item, [...path, key]);
    }
  }
  for (const { row } of rows) {
    for (const [name, value] of Object.entries(row)) {
      visit(value, [name]);
      if (!Object.hasOwn(counts, name) || value === null) continue;
      if (
        typeof value !== "number" ||
        !Number.isInteger(value) ||
        value < 0 ||
        value >= counts[name].length
      )
        throw new Error("Class distribution requires valid numeric class IDs.");
      counts[name][value]++;
    }
  }
  return { shapes: [...shapes.values()], counts };
}

export function workflow(
  report: ReturnType<typeof qualityReport>,
  files: string[],
  cadence: string,
  tolerance: number,
  definition: import("./model").DatasetManifest["definition"],
  shrink: number,
  evidence?: ReturnType<typeof capture> & { shift: number },
) {
  if (
    !files.length ||
    files.some(
      (path) =>
        path.startsWith("/") ||
        path.split("/").some((p) => !p || p === "." || p === "..") ||
        (!path.endsWith(".jsonl") && !path.endsWith(".parquet")),
    ) ||
    new Set(files).size !== files.length
  )
    throw new Error("Select an explicit set of JSONL or Parquet files.");
  if (!qualityGate(report, report, report.commit, tolerance).passed)
    throw new Error("Resolve duplicate keys before requiring uniqueness.");
  const { config, split, commit, rows } = report;
  const fields = Object.fromEntries(
    report.fields.map((f) => [
      f.name,
      [
        Object.entries(f.types)
          .filter(([, n]) => n > 0)
          .map(([k]) => k)
          .sort(),
        f.missing,
      ],
    ]),
  );
  if (!Number.isInteger(shrink) || shrink < 0 || shrink > 100)
    throw new Error("Choose a row decrease between 0 and 100%.");
  if (
    evidence &&
    (!Number.isInteger(evidence.shift) ||
      evidence.shift < 0 ||
      evidence.shift > 100)
  )
    throw new Error("Choose a class share change between 0 and 100 pp.");
  if (evidence) {
    const { counts, shapes } = evidence;
    if (
      !counts ||
      Array.isArray(counts) ||
      Object.keys(counts).length !== Object.keys(report.class_names).length ||
      Object.entries(report.class_names).some(([name, labels]) => {
        const bins = counts[name];
        const field = report.fields.find((f) => f.name === name);
        return (
          !field ||
          !Array.isArray(bins) ||
          bins.length !== labels.length ||
          bins.some((n) => !Number.isSafeInteger(n) || n < 0) ||
          bins.reduce((a, b) => a + b, 0) !== rows - field.missing
        );
      }) ||
      !Array.isArray(shapes) ||
      shapes.length > 256 ||
      shapes.some(
        (path) =>
          !Array.isArray(path) ||
          path.length < 3 ||
          path.length > 17 ||
          !report.fields.some((f) => f.name === path[0]) ||
          path.some((p) => p !== null && typeof p !== "string") ||
          !["text", "number", "boolean", "null", "object", "array"].includes(
            path.at(-1) ?? "",
          ),
      )
    )
      throw new Error("Incomplete detailed checks. Clear the scan and retry.");
    // Only put verified aggregates into the runner contract.
    evidence = { counts, shapes, shift: evidence.shift };
  }
  const policy = {
    evidence,
    definition,
    shrink,
    labels: report.class_names,
    config,
    split,
    commit,
    rows,
    fields,
    files,
    tolerance,
    unique: report.uniqueness?.field,
  };
  // Keep repository paths and field names out of shell and Actions syntax.
  const bytes = new TextEncoder().encode(JSON.stringify(policy));
  if (bytes.length > 6000)
    throw new Error("This contract is too large for an inline check.");
  const encoded = btoa(String.fromCharCode(...bytes));
  const script =
    "python3 -I - '" +
    encoded +
    "' <<'CRAB_DATASET_CHECK'\n" +
    checker.trimEnd() +
    "\nCRAB_DATASET_CHECK\n";
  if (new TextEncoder().encode(script).length > 16 * 1024)
    throw new Error("This contract is too large for an inline check.");
  return [
    "name: Dataset quality",
    "on:",
    "  pull_request:",
    "    types: [opened, synchronize, reopened]",
    "  schedule:",
    "    - cron: '" +
      (cadence === "weekly" ? "30 5 * * 1" : "30 5 * * *") +
      "'",
    "jobs:",
    "  check-split:",
    "    runs-on: ubuntu-latest",
    "    steps:",
    "      - uses: actions/checkout@v4",
    "      - name: Check pinned split contract",
    "        run: |",
    ...script
      .trimEnd()
      .split("\n")
      .map((line) => (line ? "          " + line : "")),
    "",
  ].join("\n");
}
