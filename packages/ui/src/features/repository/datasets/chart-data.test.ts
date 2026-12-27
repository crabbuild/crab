import { describe, expect, it } from "vitest";
import { chartColumns, plotRows, type DatasetRow } from "./chart-data";

const rows = (...data: Record<string, unknown>[]): DatasetRow[] =>
  data.map((row, row_idx) => ({ row, row_idx }));

describe("dataset chart values", () => {
  it.each([
    "9007199254740992",
    "-9007199254740993",
    "18446744073709551615",
    9007199254740993n,
    2 ** 53,
  ])("rejects the whole measure when a filter reveals %s", (n) => {
    const data = rows({ label: "a", n: 3 }, { label: "a", n });
    const columns = ["label", "n"];
    expect(chartColumns(data, columns)).toMatchObject({
      numeric: [],
      unsafe: ["n"],
    });
    expect(
      plotRows(data, columns, "bar", "label", "n", { aggregate: "sum" }).points,
    ).toEqual([]);
    expect(plotRows(data, columns, "distribution", "n").points).toEqual([]);
  });

  it("preserves distinct int64 labels and both safe numeric boundaries", () => {
    const data = rows(
      { id: "9007199254740992", n: "9007199254740991" },
      { id: "9007199254740993", n: -9007199254740991n },
    );
    expect(plotRows(data, ["id", "n"], "bar", "id", "n").points).toEqual([
      { row: 1, label: "9007199254740992", value: Number.MAX_SAFE_INTEGER },
      { row: 2, label: "9007199254740993", value: Number.MIN_SAFE_INTEGER },
    ]);
  });

  it.each(["bar", "pie", "heatmap"] as const)(
    "blocks unsafe %s totals from individually safe inputs",
    (kind) => {
      const data = rows(
        { label: "a", n: Number.MAX_SAFE_INTEGER },
        { label: "a", n: 2 },
      );
      const y = kind === "heatmap" ? "label" : "n";
      expect(
        plotRows(data, ["label", "n"], kind, "label", y, {
          group: "n",
          aggregate: "sum",
        }),
      ).toMatchObject({ overflow: true, points: [] });
    },
  );

  it.each([
    ["bar", 30],
    ["box", 20],
    ["heatmap", 20],
  ] as const)("counts rows in the visible %s groups", (kind, limit) => {
    const data = rows(
      ...Array.from({ length: 32 }, (_, n) => ({
        label: `group-${n}`,
        value: n,
        category: "all",
      })),
    );
    const y = kind === "heatmap" ? "category" : "value";
    const { included } = plotRows(
      [...data, ...data],
      ["label", y],
      kind,
      "label",
      y,
      {
        aggregate: "sum",
      },
    );
    expect(included).toBe(limit * 2);
  });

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

  it("supports bar raw rows and aggregated metrics", () => {
    const data = rows(
      { region: "us-east", spend: 10 },
      { region: "eu-west", spend: 5 },
      { region: "us-east", spend: 20 },
    );
    expect(
      plotRows(data, ["region", "spend"], "bar", "region", "spend", {
        aggregate: "raw",
      }),
    ).toEqual({
      included: 3,
      points: [
        { row: 1, label: "us-east", value: 10 },
        { row: 2, label: "eu-west", value: 5 },
        { row: 3, label: "us-east", value: 20 },
      ],
    });
    expect(
      plotRows(data, ["region", "spend"], "bar", "region", "spend", {
        aggregate: "sum",
      }),
    ).toEqual({
      included: 3,
      points: [
        { label: "us-east", value: 30, count: 2 },
        { label: "eu-west", value: 5, count: 1 },
      ],
    });
    expect(
      plotRows(data, ["region", "spend"], "bar", "region", "spend", {
        aggregate: "mean",
      }).points,
    ).toEqual([
      { label: "us-east", value: 15, count: 2 },
      { label: "eu-west", value: 5, count: 1 },
    ]);
  });

  it("supports area charts with temporal x axis and series grouping", () => {
    const { points, included } = plotRows(
      rows(
        { day: "2026-01-01", env: "prod", latency: 12 },
        { day: "2026-01-02", env: "prod", latency: 18 },
        { day: "2026-01-02", env: "stage", latency: null },
        { day: "2026-01-03", env: "stage", latency: 9 },
      ),
      ["day", "env", "latency"],
      "area",
      "day",
      "latency",
      { group: "env", xTemporal: true },
    );
    expect(included).toBe(3);
    expect(points).toEqual([
      { row: 1, x: "2026-01-01", y: 12, segment: 0, group: "prod" },
      { row: 2, x: "2026-01-02", y: 18, segment: 0, group: "prod" },
      { row: 4, x: "2026-01-03", y: 9, segment: 1, group: "stage" },
    ]);
  });

  it("computes box plot quartiles per group", () => {
    const { points, included } = plotRows(
      rows(
        { tier: "pro", score: 10 },
        { tier: "pro", score: 20 },
        { tier: "pro", score: 30 },
        { tier: "pro", score: 40 },
        { tier: "free", score: 5 },
      ),
      ["tier", "score"],
      "box",
      "tier",
      "score",
    );
    expect(included).toBe(5);
    expect(points).toEqual([
      {
        label: "pro",
        min: 10,
        q1: 17.5,
        median: 25,
        q3: 32.5,
        max: 40,
        count: 4,
      },
      { label: "free", min: 5, q1: 5, median: 5, q3: 5, max: 5, count: 1 },
    ]);
  });

  it("computes donut shares and rolls up entries past top 8 into Other", () => {
    const data = rows(
      ...Array.from({ length: 10 }, (_, idx) => ({
        tag: `t${idx}`,
        weight: 10 - idx,
      })),
    );
    const { points } = plotRows(
      data,
      ["tag", "weight"],
      "pie",
      "tag",
      "weight",
    );
    expect(points).toHaveLength(9);
    expect(points[0]).toEqual({ label: "t0", value: 10, share: 18.2 });
    expect(points.at(-1)).toEqual({ label: "Other", value: 3, share: 5.5 });
  });

  it("computes 2D heatmap counts and metric averages", () => {
    const data = rows(
      { region: "us", tier: "pro", score: 10 },
      { region: "us", tier: "pro", score: 20 },
      { region: "eu", tier: "free", score: 40 },
    );
    expect(
      plotRows(data, ["region", "tier", "score"], "heatmap", "region", "tier", {
        group: "score",
        aggregate: "mean",
      }).points,
    ).toEqual([
      { x: "us", y: "pro", value: 15, count: 2 },
      { x: "eu", y: "free", value: 40, count: 1 },
    ]);
  });

  it("detects v2 int64 decimal strings and DuckDB bigints as numeric", () => {
    const data = rows(
      { id: "10", total: 4n, created_at: "2026-01-01", name: "a" },
      { id: "20", total: 8n, created_at: "2026-01-02", name: "b" },
    );
    const cols = chartColumns(data, ["id", "total", "created_at", "name"]);
    expect(cols.numeric).toEqual(["id", "total"]);
    expect(cols.temporal).toEqual(["created_at"]);
    expect(
      plotRows(data, ["id", "total"], "scatter", "id", "total").points,
    ).toEqual([
      { row: 1, x: 10, y: 4, segment: 0 },
      { row: 2, x: 20, y: 8, segment: 0 },
    ]);
  });
});
