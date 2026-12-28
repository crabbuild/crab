import { expect, it } from "vitest";
import { changedCells, verifiedRows } from "./row-diff";
const base = {
  row_idx: 0,
  row: { key: 9007199254740992n, other: { x: 1, y: [true, null] } },
};
const head = {
  row_idx: 0,
  row: {
    key: 9007199254740993n,
    other: { y: [true, null], x: 1 },
    extra: null,
  },
};
it("compares nested JSON semantically and distinguishes absent, null and exact IDs", () => {
  expect(changedCells(base, head)).toEqual([
    { name: "key", before: "9007199254740992", after: "9007199254740993" },
    { name: "extra", before: "Absent", after: "null" },
  ]);
});
it("preserves array order and handles prototype-named fields", () => {
  expect(
    changedCells(
      { row_idx: 0, row: { items: [1, 2] } },
      { row_idx: 0, row: { items: [2, 1], constructor: "value" } },
    ).map((c) => c.name),
  ).toEqual(["items", "constructor"]);
});
const page = {
  commit: "a",
  config: "main",
  split: "train",
  rows: [base],
  next_offset: null,
};
it.each([
  { commit: "b" },
  { split: "test" },
  { rows: [head, head] },
  { next_offset: 3 },
  { rows: [], next_offset: 0 },
])("rejects unaligned pages %o", (invalid) => {
  expect(
    verifiedRows({ ...page, ...invalid }, "a", "main", "train", 0),
  ).toBeUndefined();
});
