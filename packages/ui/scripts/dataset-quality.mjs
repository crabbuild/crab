import { readFileSync } from "node:fs";
import { qualityGate } from "../src/features/repository/datasets/quality-gate.ts";

const [baseline, candidate, commit, tolerance = "0"] = process.argv.slice(2);
try {
  if (!baseline || !candidate || !commit)
    throw new Error(
      "Usage: node scripts/dataset-quality.mjs baseline.json candidate.json expected-commit [missing-pp]",
    );
  const read = (path) => JSON.parse(readFileSync(path, "utf8"));
  const gate = qualityGate(
    read(baseline),
    read(candidate),
    commit,
    Number(tolerance),
  );
  console.log(JSON.stringify(gate, null, 2));
  if (!gate.passed) process.exitCode = 1;
} catch (error) {
  console.error("Quality gate unavailable.", error.message);
  process.exitCode = 2;
}
