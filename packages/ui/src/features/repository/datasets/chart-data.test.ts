import { describe, expect, it } from "vitest";
import { plotRows, type DatasetRow } from "./chart-data";

const rows = (...data: Record<string, unknown>[]): DatasetRow[] =>
  data.map((row, row_idx) => ({ row, row_idx }));

describe("dataset chart values", () => {
  it("counts both ends of a numeric distribution and skips nulls", () => {
    const result = plotRows(
      rows({ n: -2 }, { n: 0 }, { n: 2 }, { n: null }),
      ["n"],
      "distribution",
      "n",
    );
    expect(result).toEqual({
      included: 3,
      points: [
        { start: -2, end: 0, count: 1 },
        { start: 0, end: 2, count: 2 },
      ],
    });
  });

  it("breaks trend lines at missing values", () => {
    const { points } = plotRows(
      rows({ n: 1 }, { n: null }, { n: 3 }),
      ["n"],
      "line",
      undefined,
      "n",
    );
    expect(points).toEqual([
      { row: 1, x: 1, y: 1, segment: 0 },
      { row: 3, x: 3, y: 3, segment: 1 },
    ]);
  });

  it("counts missing and null fields without counting false or zero", () => {
    const { points } = plotRows(
      rows({ a: null, b: false }, { b: 0 }),
      ["a", "b"],
      "missing",
    );
    expect(points).toEqual([
      { label: "a", count: 2 },
      { label: "b", count: 0 },
    ]);
  });
});
