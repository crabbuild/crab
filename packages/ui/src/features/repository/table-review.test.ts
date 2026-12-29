import { expect, it } from "vitest";
import { evaluate } from "./table-quality-query";
import { binding } from "./table-impact";

const policy = {
  version: 1 as const,
  table: "analytics.events",
  column: "id",
  minRows: 100,
  maxNullPercent: 1,
  unique: true,
};
it.each([
  [{ rows: 100, nulls: 1, duplicates: 0 }, [true, true, true]],
  [{ rows: 0, nulls: 0, duplicates: 0 }, [false, false, true]],
  [{ rows: 150, nulls: 2, duplicates: 1 }, [true, false, false]],
] as const)("evaluates quality on unrounded values %#", (stats, want) => {
  expect(evaluate(policy, stats).map((check) => check.pass)).toEqual(want);
});
it("distinguishes a dashboard binding from a possible SQL match", () => {
  const names = new Set(["amount"]);
  const inspect = (file: string, text: string) =>
    binding(file, text, policy.table, names);
  expect([
    inspect("a.sql", "select total_amount from data"),
    inspect("b.sql", "select AMOUNT from data"),
    inspect(
      "a.dashboard.json",
      JSON.stringify({ inputs: [{ table: "other.events" }] }),
    ),
    inspect(
      "b.dashboard.json",
      JSON.stringify({ inputs: [{ table: policy.table }] }),
    ),
  ]).toEqual([
    undefined,
    "Possible reference · amount",
    undefined,
    "Dashboard uses this table",
  ]);
});

it("narrows dashboard hints to panels with matching column tokens", () => {
  const file = {
    inputs: [{ table: policy.table }],
    panels: [
      { name: "Sales", sql: "select AMOUNT from data" },
      { name: "Totals", sql: "select total_amount from data" },
    ],
  };
  expect(
    binding(
      "overview.dashboard.json",
      JSON.stringify(file),
      policy.table,
      new Set(["amount"]),
    ),
  ).toBe("Dashboard uses this table · Possible panels · Sales");
});

it.each([
  ["SELECT * FROM data", true],
  ["SELECT DISTINCT * FROM data", true],
  ["SELECT data.* FROM data", true],
  ["SELECT count(*) FROM data", false],
  ["SELECT price * units FROM data", false],
] as const)("checks wildcard dependencies in %s", (sql, hit) => {
  expect(binding("query.sql", sql, policy.table, new Set(["amount"]))).toBe(
    hit ? "Possible wildcard reference" : undefined,
  );
});
