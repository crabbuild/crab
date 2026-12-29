// Keep this module usable by the offline CI command without the browser runtime.
import type { qualityReport } from "./quality";
type Report = ReturnType<typeof qualityReport>;
const count = (n: number) => Number.isSafeInteger(n) && n >= 0;
const kinds = new Set(["boolean", "text", "number", "object", "array"]);
function validate(report: Report) {
  if (
    !report ||
    report.version !== 1 ||
    ![report.repository_id, report.split, report.config].every(
      (v) => typeof v === "string" && v.length,
    ) ||
    typeof report.commit !== "string" ||
    !/^[a-f0-9]{40}$/.test(report.commit) ||
    report.partial !== false ||
    !count(report.rows) ||
    !report.rows ||
    !Array.isArray(report.fields) ||
    !report.fields.length ||
    report.fields.length > 256
  )
    throw new Error("Requires a complete, non-empty version 1 quality report.");
  const schema = new Map<string, { types: string; missing: number }>();
  for (const { name, types, missing, absent, nulls } of report.fields) {
    if (
      typeof name !== "string" ||
      schema.has(name) ||
      !count(absent) ||
      !count(nulls) ||
      missing !== absent + nulls ||
      !types ||
      typeof types !== "object" ||
      Array.isArray(types) ||
      Object.entries(types).some(([k, n]) => !kinds.has(k) || !count(n)) ||
      Object.values(types).reduce((sum, n) => sum + n, missing) !== report.rows
    )
      throw new Error("Invalid or incomplete column counts.");
    schema.set(name, {
      types: Object.entries(types)
        .filter(([, n]) => n > 0)
        .map(([k]) => k)
        .sort()
        .join(", "),
      missing,
    });
  }
  if (report.uniqueness !== undefined) {
    const { field, duplicates } = report.uniqueness;
    if (
      (field !== null && !schema.has(field)) ||
      !count(duplicates) ||
      duplicates >= report.rows
    )
      throw new Error("Invalid uniqueness report.");
  }
  return schema;
}

export function qualityGate(
  baseline: Report,
  current: Report,
  commit: string,
  tolerance = 0,
) {
  const a = validate(baseline),
    b = validate(current);
  if (
    current.commit !== commit ||
    current.repository_id !== baseline.repository_id ||
    current.config !== baseline.config ||
    current.split !== baseline.split
  )
    throw new Error("Repository, split or expected revision does not match.");
  if (!count(tolerance) || tolerance > 100)
    throw new Error("Use a whole percentage point tolerance from 0 to 100.");
  const failures: string[] = [];
  const labels = new Set([
    ...Object.keys(baseline.class_names ?? {}),
    ...Object.keys(current.class_names ?? {}),
  ]);
  for (const name of labels)
    if (
      JSON.stringify(baseline.class_names?.[name]) !==
      JSON.stringify(current.class_names?.[name])
    )
      failures.push(name + " · class labels changed");
  for (const [name, from] of a) {
    const to = b.get(name);
    if (!to) {
      failures.push(name + " · field removed");
      continue;
    }
    if (from.types !== to.types)
      failures.push(
        name + " · " + (from.types || "empty") + " → " + (to.types || "empty"),
      );
    // Compare integer ratios at the boundary without rounding percentages.
    const left = BigInt(baseline.rows),
      right = BigInt(current.rows);
    if (
      100n * (BigInt(to.missing) * left - BigInt(from.missing) * right) >
      BigInt(tolerance) * left * right
    )
      failures.push(
        name +
          " · missing increased from " +
          from.missing +
          "/" +
          baseline.rows +
          " to " +
          to.missing +
          "/" +
          current.rows,
      );
  }
  for (const name of b.keys())
    if (!a.has(name)) failures.push(name + " · field added");
  if (baseline.uniqueness) {
    if (
      !current.uniqueness ||
      baseline.uniqueness.field !== current.uniqueness.field
    )
      throw new Error("Run the same duplicate scan as the baseline.");
    if (current.uniqueness.duplicates)
      failures.push(current.uniqueness.duplicates + " duplicate records");
  }
  return {
    baseline: baseline.commit,
    commit,
    tolerance,
    passed: !failures.length,
    failures,
  };
}
