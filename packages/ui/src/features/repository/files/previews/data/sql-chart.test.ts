import { describe, it, expect } from "vitest";
import { chartLabels, type ChartKind } from "../../../datasets/chart-data";
import { readChartParams, sharedChart, sqlChart } from "./sql-chart";

const data = {
  columns: ["site", "period", "score", "score"],
  rows: [
    ["A", "day", 5, 4],
    ["A", "night", 3, 7],
  ],
  totalRows: 2,
};
const sql = "SELECT * FROM data";

describe("shared SQL charts", () => {
  it.each(Object.keys(chartLabels) as ChartKind[])(
    "restores resolved %s controls",
    (kind) => {
      const { settings } = sqlChart(data, data.rows, { kind });
      const { kind: chart, ...fields } = settings.current;
      const params = new URLSearchParams({ sql, chart });
      for (const [key, value] of Object.entries(fields))
        if (value !== undefined) params.set(key, value);
      const parsed = readChartParams(params)!;
      expect(sharedChart(parsed, data)?.selection).toEqual(settings.current);
    },
  );

  it("keeps duplicate field labels, grouping and descending order", () => {
    const selection = {
      kind: "scatter",
      x: "score",
      y: "score (2)",
      group: "period",
    } as const;
    const restored = sharedChart(
      {
        sql,
        chart: selection.kind,
        x: selection.x,
        y: selection.y,
        group: selection.group,
        sort: selection.y,
        desc: "1",
      },
      data,
    );
    expect(restored).toEqual({
      selection,
      sort: { column: 3, direction: "descending" },
    });
  });

  it.each([
    "chart=constructor",
    "chart=bar&aggregate=unknown",
    "chart=bar&desc=1",
  ])("rejects malformed controls in %s", (spec) => {
    expect(
      readChartParams(new URLSearchParams("sql=select+1&" + spec)),
    ).toBeUndefined();
  });
  it.each([
    { x: "missing" },
    { y: "period" },
    { sort: "gone" },
    { search: "not present" },
    { group: "site" },
  ])("rejects unavailable chart settings %o", (change) => {
    expect(
      sharedChart(
        {
          sql,
          chart: "bar",
          x: "site",
          y: "score",
          aggregate: "sum",
          ...change,
        },
        data,
      ),
    ).toBeUndefined();
  });
});
