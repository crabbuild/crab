import checker from "./check-split.py?raw";
import type { qualityReport } from "./quality";
import { qualityGate } from "./quality-gate";

export function workflow(
  report: ReturnType<typeof qualityReport>,
  files: string[],
  cadence: string,
  tolerance: number,
  definition: import("./model").DatasetManifest["definition"],
  shrink: number,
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
  const policy = {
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
