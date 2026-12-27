import {
  aggregateLabels,
  chartLabels,
  type ChartKind,
  type AggregateKind,
  chartSettings,
  type ChartSelection,
  type DatasetRow,
} from "../../../datasets/chart-data";
import type { TableData } from "../model";
import { matchingRows, type Sort } from "./explorer";

export type ChartParams = Omit<ChartSelection, "kind"> & {
  sql: string;
  chart: ChartKind;
  search?: string;
  sort?: string;
  desc?: string;
};

export type SqlChart = {
  selection: ChartSelection;
  search?: string;
  sort?: Sort;
};

export function sqlChart(
  data: TableData,
  source: TableData["rows"],
  selection: ChartSelection,
) {
  const counts = new Map<string, number>();
  const names = data.columns.map((raw) => {
    const seen = (counts.get(raw) ?? 0) + 1;
    counts.set(raw, seen);
    return seen === 1 ? raw : `${raw} (${seen})`;
  });
  const mapped: DatasetRow[] = source.map((cells, row_idx) => {
    const record: Record<string, unknown> = {};
    for (let index = 0; index < names.length; index++) {
      record[names[index]] = cells[index];
    }
    return { row_idx, row: record };
  });
  const settings = chartSettings(mapped, names, selection, true);
  return { columns: names, rows: mapped, settings };
}

export function readChartSelection(
  params: URLSearchParams,
): ChartSelection | undefined {
  const kind = params.get("chart");
  if (!kind || !Object.hasOwn(chartLabels, kind)) return;
  const aggregate = params.get("aggregate") ?? undefined;
  if (aggregate !== undefined && !Object.hasOwn(aggregateLabels, aggregate))
    return;
  return {
    kind: kind as ChartKind,
    aggregate: aggregate as AggregateKind | undefined,
    x: params.get("x") ?? undefined,
    y: params.get("y") ?? undefined,
    group: params.get("group") ?? undefined,
  };
}

export function matchesChart(
  selection: ChartSelection,
  settings: ReturnType<typeof chartSettings>,
) {
  const { kind, x, y, group, aggregate } = selection;
  if (!kind) return false;
  const { eligible, xOptions, current } = settings;
  // Check the roles against the filtered result. Never substitute another axis
  // or silently change an aggregate when a shared column is unavailable.
  if (
    x !== current.x ||
    y !== current.y ||
    group !== current.group ||
    aggregate !== current.aggregate
  )
    return false;
  const rowAxis = (kind === "line" || kind === "area") && x === "__row__";
  const allRows = kind === "box" && x === "__none__";
  if (
    kind !== "missing" &&
    !rowAxis &&
    !allRows &&
    (!x || !xOptions.includes(x))
  )
    return false;
  const values = kind === "heatmap" ? eligible.categories : eligible.numeric;
  const needsY =
    kind !== "missing" && kind !== "categories" && kind !== "distribution";
  if (
    needsY &&
    !(kind === "pie" && y === "__none__") &&
    (!y || !values.includes(y))
  )
    return false;
  const groups = kind === "heatmap" ? eligible.numeric : eligible.categories;
  if (group !== undefined && group !== "__none__" && !groups.includes(group))
    return false;
  return true;
}

export function readChartParams(
  params: URLSearchParams,
): ChartParams | undefined {
  const sql = params.get("sql");
  const selection = readChartSelection(params);
  if (!sql || !selection?.kind) return;
  const { kind: chart, ...axes } = selection;
  const sort = params.get("sort") ?? undefined;
  const desc = params.get("desc") ?? undefined;
  if (desc !== undefined && (desc !== "1" || !sort)) return;
  return {
    sql,
    chart,
    ...axes,
    search: params.get("search") ?? undefined,
    sort,
    desc,
  };
}

export function sharedChart(
  params: ChartParams,
  data: TableData,
): SqlChart | undefined {
  const { chart: kind, x, y, group, aggregate, search, sort, desc } = params;
  const selection = { kind, x, y, group, aggregate };
  const { columns, rows, settings } = sqlChart(
    data,
    matchingRows(data.rows, search ?? ""),
    selection,
  );
  if (!rows.length || !matchesChart(selection, settings)) return;
  if (sort === undefined) return { selection, search };
  const column = columns.indexOf(sort);
  if (column < 0) return;
  return {
    selection,
    search,
    sort: { column, direction: desc ? "descending" : "ascending" },
  };
}
