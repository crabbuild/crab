import { expect, it } from "vitest";
import type { Ready, Column } from "./profile";
import { qualityReport } from "./quality";

const field: Column = {
  name: "x",
  absent: 0,
  nulls: 0,
  types: { boolean: 0, number: 0, array: 0, text: 100, object: 0 },
  categories: [],
  numeric: null,
};
const data: Ready = {
  commit: "a".repeat(40),
  config: "default",
  split: "train",
  state: "ready",
  rows: 100,
  truncated: false,
  columns: [field],
};
it("uses a strict missing threshold and counts null and absent separately", () => {
  const column = {
    ...field,
    types: { ...field.types, text: 95 },
    absent: 2,
    nulls: 3,
  };
  const profile = { ...data, columns: [column] };
  expect(qualityReport(profile, "repo", 5).flagged).toBe(0);
  expect(qualityReport(profile, "repo", 1).fields[0]).toMatchObject({
    missing: 5,
    absent: 2,
    nulls: 3,
    findings: ["Missing above limit"],
  });
});
it("distinguishes partial coverage from empty data and complete checks", () => {
  expect(
    [
      data,
      { ...data, sharded: true },
      { ...data, truncated: true },
      { ...data, columns: [] },
      { ...data, rows: 0, columns: [] },
    ].map((p) => qualityReport(p, "repo", 0).status),
  ).toEqual([
    "No findings",
    "Limited coverage",
    "Limited coverage",
    "Limited coverage",
    "Empty split",
  ]);
});
it("does not infer a constant from an incomplete category list or expose values", () => {
  const result = qualityReport(
    {
      ...data,
      columns: [99, 100].map((count) => ({
        ...field,
        categories: [{ value: "private", count }],
      })),
    },
    "repo",
    0,
  );
  expect(result.fields.map((f) => f.findings)).toEqual([
    [],
    ["Constant value"],
  ]);
  expect(JSON.stringify(result)).not.toContain("private");
});
it("flags mixed types and empty fields regardless of the missing limit", () => {
  const result = qualityReport(
    {
      ...data,
      columns: [
        { ...field, types: { ...field.types, text: 99, number: 1 } },
        { ...field, types: { ...field.types, text: 0 }, nulls: 100 },
      ],
    },
    "repo",
    25,
  );
  expect(result.fields.map((f) => f.findings)).toEqual([
    ["Mixed types"],
    ["No populated values"],
  ]);
});
