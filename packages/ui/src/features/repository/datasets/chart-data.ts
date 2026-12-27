export type DatasetRow = { row_idx: number; row: Record<string, unknown> };
export const chartLabels = {
  bar: "Bar chart",
  distribution: "Histogram",
  line: "Line",
  area: "Area",
  scatter: "Scatter",
  box: "Box plot",
  categories: "Category counts",
  pie: "Donut",
  heatmap: "Heatmap",
  missing: "Missing values",
};
export type ChartKind = keyof typeof chartLabels;
export const aggregateLabels = {
  raw: "Raw rows",
  sum: "Sum",
  mean: "Average",
  median: "Median",
  min: "Min",
  max: "Max",
};
export type AggregateKind = keyof typeof aggregateLabels;
export type ChartSelection = {
  kind?: ChartKind;
  x?: string;
  y?: string;
  group?: string;
  aggregate?: AggregateKind;
};
export type PlotPoint = {
  row?: number;
  x?: number | string;
  y?: number | string;
  start?: number;
  end?: number;
  label?: string;
  group?: string;
  value?: number;
  share?: number;
  count?: number;
  min?: number;
  q1?: number;
  median?: number;
  q3?: number;
  max?: number;
  segment?: number;
};

export type PlotOptions = {
  group?: string;
  aggregate?: AggregateKind;
  xTemporal?: boolean;
};

const INTEGER_STRING = /^-?(?:0|[1-9]\d*)$/;
const ISO_TEMPORAL =
  /^\d{4}-\d{2}-\d{2}(?:[T ]\d{2}:\d{2}(?::\d{2}(?:\.\d+)?)?(?:Z|[+-]\d{2}:?\d{2})?)?$/;

function unsafeInteger(value: unknown) {
  if (
    typeof value === "string" &&
    value.length >= 16 &&
    INTEGER_STRING.test(value)
  )
    return !Number.isSafeInteger(Number(value));
  if (typeof value === "bigint") return !Number.isSafeInteger(Number(value));
  return (
    typeof value === "number" &&
    Number.isInteger(value) &&
    !Number.isSafeInteger(value)
  );
}

function unsafeColumn(rows: DatasetRow[], name: string) {
  return rows.some(({ row }) => unsafeInteger(row[name]));
}

export function toNumeric(
  value: unknown,
  allowNumericString = false,
): number | undefined {
  if (typeof value === "number")
    return Number.isFinite(value) && !unsafeInteger(value) ? value : undefined;
  if (
    typeof value === "bigint" ||
    (allowNumericString &&
      typeof value === "string" &&
      INTEGER_STRING.test(value))
  ) {
    const converted = Number(value);
    return Number.isSafeInteger(converted) ? converted : undefined;
  }
  return undefined;
}

export function toTemporal(value: unknown): string | undefined {
  if (value instanceof Date && !Number.isNaN(value.getTime())) {
    return value.toISOString();
  }
  if (typeof value === "string") {
    const trimmed = value.trim();
    if (ISO_TEMPORAL.test(trimmed) && !Number.isNaN(Date.parse(trimmed))) {
      return trimmed;
    }
  }
  return undefined;
}

function category(value: unknown) {
  if (typeof value === "boolean") return String(value);
  if (typeof value === "string" && value.length <= 120)
    return value.trim() ? value : "(blank text)";
}

function rowLabel(value: unknown): string | undefined {
  if (value === null || value === undefined) return undefined;
  if (typeof value === "boolean") return String(value);
  if (typeof value === "number" || typeof value === "bigint")
    return String(value);
  if (value instanceof Date && !Number.isNaN(value.getTime()))
    return value.toISOString();
  if (typeof value === "string") {
    const trimmed = value.trim();
    const label = trimmed ? value : "(blank text)";
    return label.length > 80 ? `${label.slice(0, 77)}...` : label;
  }
  return undefined;
}

function isNumericStringColumn(rows: DatasetRow[], name: string) {
  let sawString = false;
  for (const { row } of rows) {
    const value = row[name];
    if (value === null || value === undefined) continue;
    if (typeof value === "number" || typeof value === "bigint") continue;
    if (typeof value === "string" && INTEGER_STRING.test(value)) {
      sawString = true;
      continue;
    }
    return false;
  }
  return sawString;
}

function isTemporalColumn(rows: DatasetRow[], name: string) {
  let saw = false;
  for (const { row } of rows) {
    const value = row[name];
    if (value === null || value === undefined) continue;
    if (toTemporal(value) === undefined) return false;
    saw = true;
  }
  return saw;
}

export function chartColumns(rows: DatasetRow[], names: string[]) {
  // Exclude the entire measure. Dropping only the large rows would make
  // otherwise plausible sums and averages disagree with the table.
  const unsafe = new Set(names.filter((name) => unsafeColumn(rows, name)));
  return {
    unsafe: [...unsafe],
    numeric: names.filter(
      (name) =>
        !unsafe.has(name) &&
        (isNumericStringColumn(rows, name) ||
          rows.some(({ row }) => toNumeric(row[name]) !== undefined)),
    ),
    categories: names.filter((name) =>
      rows.some(({ row }) => category(row[name]) !== undefined),
    ),
    temporal: names.filter((name) => isTemporalColumn(rows, name)),
    all: names,
  };
}

// Resolve automatic choices once so the controls, plot and shared links agree.
export function chartSettings(
  rows: DatasetRow[],
  columns: string[],
  selection: ChartSelection,
  preferBars = false,
) {
  const eligible = chartColumns(rows, columns);
  const { numeric, categories, temporal } = eligible;
  const kind =
    selection.kind ??
    (numeric.length
      ? preferBars
        ? "bar"
        : "distribution"
      : categories.length
        ? "categories"
        : "missing");
  const series = kind === "line" || kind === "area";
  const xOptions =
    kind === "bar"
      ? columns
      : series
        ? [...new Set([...temporal, ...numeric])]
        : kind === "scatter" || kind === "distribution"
          ? numeric
          : categories;
  const x =
    kind === "missing"
      ? undefined
      : (selection.x ??
        (series
          ? "__row__"
          : kind === "box"
            ? (categories[0] ?? "__none__")
            : xOptions[0]));
  const y =
    kind === "missing" || kind === "distribution" || kind === "categories"
      ? undefined
      : (selection.y ??
        (kind === "heatmap"
          ? (categories[1] ?? categories[0])
          : kind === "pie"
            ? "__none__"
            : numeric[
                (kind === "scatter" || (kind === "bar" && x === numeric[0])) &&
                numeric.length > 1
                  ? 1
                  : 0
              ]));
  const group =
    series || kind === "scatter" || kind === "heatmap"
      ? (selection.group ?? "__none__")
      : undefined;
  const aggregate =
    kind === "bar"
      ? (selection.aggregate ?? (x && duplicateLabels(rows, x) ? "sum" : "raw"))
      : undefined;
  return { eligible, xOptions, current: { kind, x, y, group, aggregate } };
}

function duplicateLabels(rows: DatasetRow[], x: string) {
  const seen = new Set<unknown>();
  for (const { row } of rows) {
    const value = row[x];
    if (value === null || value === undefined) continue;
    if (seen.has(value)) return true;
    seen.add(value);
  }
  return false;
}

function quantile(sorted: number[], p: number): number {
  if (sorted.length === 1) return sorted[0];
  const index = (sorted.length - 1) * p;
  const lo = Math.floor(index);
  const hi = Math.ceil(index);
  if (lo === hi) return sorted[lo];
  const fraction = index - lo;
  return sorted[lo] * (1 - fraction) + sorted[hi] * fraction;
}

function aggregateValues(values: number[], kind: AggregateKind) {
  if (kind === "sum" || kind === "mean") {
    let total = 0;
    for (const value of values) {
      total += value;
      if (unsafeInteger(total)) return;
    }
    return kind === "mean" ? total / values.length : total;
  }
  if (kind === "min") return Math.min(...values);
  if (kind === "max") return Math.max(...values);
  const sorted = [...values].sort((a, b) => a - b);
  return quantile(sorted, 0.5);
}

// Group limits can hide entire buckets. Count only rows represented in the plot.
function groupedPlot(points: (PlotPoint & { count: number })[]) {
  return {
    points,
    included: points.reduce((total, point) => total + point.count, 0),
  };
}

const overflow = { points: [], included: 0, overflow: true };

export function plotRows(
  rows: DatasetRow[],
  columns: string[],
  kind: ChartKind,
  x?: string,
  y?: string,
  options: PlotOptions = {},
): { points: PlotPoint[]; included: number; overflow?: boolean } {
  if (kind === "missing") {
    const points = columns
      .map((label) => ({
        label,
        count: rows.reduce(
          (total, { row }) =>
            total + Number(!Object.hasOwn(row, label) || row[label] === null),
          0,
        ),
      }))
      .sort((a, b) => b.count - a.count);
    return { points, included: rows.length };
  }

  // An existing selection may become unsafe after a search is cleared.
  const numericX =
    kind === "distribution" ||
    kind === "scatter" ||
    ((kind === "line" || kind === "area") && !options.xTemporal);
  const measure =
    kind === "heatmap"
      ? options.group
      : kind === "categories" || kind === "distribution"
        ? undefined
        : y;
  if (
    (numericX && x && unsafeColumn(rows, x)) ||
    (measure && unsafeColumn(rows, measure))
  )
    return { points: [], included: 0 };

  const xNumericStr = x ? isNumericStringColumn(rows, x) : false;
  const yNumericStr = y ? isNumericStringColumn(rows, y) : false;
  const groupNumericStr = options.group
    ? isNumericStringColumn(rows, options.group)
    : false;

  if (kind === "bar") {
    if (x === undefined || y === undefined) return { points: [], included: 0 };
    const mode = options.aggregate ?? "raw";
    if (mode === "raw") {
      const points: PlotPoint[] = [];
      for (const { row_idx, row } of rows) {
        if (points.length >= 40) break;
        const label = rowLabel(row[x]);
        const value = toNumeric(row[y], yNumericStr);
        if (label === undefined || value === undefined) continue;
        points.push({ row: row_idx + 1, label, value });
      }
      return { points, included: points.length };
    }
    const buckets = new Map<string, number[]>();
    for (const { row } of rows) {
      const label = rowLabel(row[x]);
      const value = toNumeric(row[y], yNumericStr);
      if (label === undefined || value === undefined) continue;
      let list = buckets.get(label);
      if (!list) {
        list = [];
        buckets.set(label, list);
      }
      list.push(value);
    }
    const points = [];
    for (const [label, values] of buckets) {
      const value = aggregateValues(values, mode);
      if (value === undefined) return overflow;
      points.push({ label, value, count: values.length });
    }
    points.sort((a, b) => b.value - a.value || a.label.localeCompare(b.label));
    return groupedPlot(points.slice(0, 30));
  }

  if (kind === "categories") {
    if (x === undefined) return { points: [], included: 0 };
    const counts = new Map<string, number>();
    let included = 0;
    for (const { row } of rows) {
      const value = row[x];
      const label = category(value);
      if (label === undefined) continue;
      // Keep typed values and literal placeholder text in distinct bars.
      const name =
        typeof value === "string" && value.trim()
          ? JSON.stringify(label)
          : label;
      counts.set(name, (counts.get(name) ?? 0) + 1);
      included++;
    }
    return {
      points: [...counts]
        .map(([label, count]) => ({ label, count }))
        .sort((a, b) => b.count - a.count || a.label.localeCompare(b.label)),
      included,
    };
  }

  if (kind === "pie") {
    if (x === undefined) return { points: [], included: 0 };
    const totals = new Map<string, number>();
    let included = 0;
    for (const { row } of rows) {
      const label = category(row[x]);
      if (label === undefined) continue;
      const weight = y !== undefined ? toNumeric(row[y], yNumericStr) : 1;
      if (weight === undefined || weight <= 0) continue;
      totals.set(label, (totals.get(label) ?? 0) + weight);
      included++;
    }
    const sorted = [...totals.entries()].sort(
      (a, b) => b[1] - a[1] || a[0].localeCompare(b[0]),
    );
    const grandTotal = sorted.reduce((sum, [, val]) => sum + val, 0);
    if (unsafeInteger(grandTotal)) return overflow;
    if (!grandTotal) return { points: [], included: 0 };
    const top = sorted.slice(0, 8).map(([label, value]) => ({
      label,
      value,
      share: Math.round((value / grandTotal) * 1000) / 10,
    }));
    if (sorted.length > 8) {
      const rest = sorted.slice(8).reduce((sum, [, val]) => sum + val, 0);
      top.push({
        label: "Other",
        value: rest,
        share: Math.round((rest / grandTotal) * 1000) / 10,
      });
    }
    return { points: top, included };
  }

  if (kind === "box") {
    if (y === undefined) return { points: [], included: 0 };
    const buckets = new Map<string, number[]>();
    for (const { row } of rows) {
      const value = toNumeric(row[y], yNumericStr);
      if (value === undefined) continue;
      const group = x ? category(row[x]) : "All rows";
      if (group === undefined) continue;
      let list = buckets.get(group);
      if (!list) {
        list = [];
        buckets.set(group, list);
      }
      list.push(value);
    }
    const points = [...buckets.entries()]
      .map(([label, values]) => {
        const sorted = [...values].sort((a, b) => a - b);
        return {
          label,
          min: sorted[0],
          q1: quantile(sorted, 0.25),
          median: quantile(sorted, 0.5),
          q3: quantile(sorted, 0.75),
          max: sorted[sorted.length - 1],
          count: sorted.length,
        };
      })
      .sort((a, b) => b.median - a.median || a.label.localeCompare(b.label))
      .slice(0, 20);
    return groupedPlot(points);
  }

  if (kind === "heatmap") {
    if (x === undefined || y === undefined) return { points: [], included: 0 };
    const cells = new Map<string, { x: string; y: string; values: number[] }>();
    const xTotals = new Map<string, number>();
    const yTotals = new Map<string, number>();
    for (const { row } of rows) {
      const xv = category(row[x]);
      const yv = category(row[y]);
      if (xv === undefined || yv === undefined) continue;
      const metric = options.group
        ? toNumeric(row[options.group], groupNumericStr)
        : 1;
      if (metric === undefined) continue;
      const key = `${xv}\u0000${yv}`;
      let cell = cells.get(key);
      if (!cell) {
        cell = { x: xv, y: yv, values: [] };
        cells.set(key, cell);
      }
      cell.values.push(metric);
      xTotals.set(xv, (xTotals.get(xv) ?? 0) + 1);
      yTotals.set(yv, (yTotals.get(yv) ?? 0) + 1);
    }
    const keepX = new Set(
      [...xTotals.entries()]
        .sort((a, b) => b[1] - a[1])
        .slice(0, 20)
        .map(([k]) => k),
    );
    const keepY = new Set(
      [...yTotals.entries()]
        .sort((a, b) => b[1] - a[1])
        .slice(0, 20)
        .map(([k]) => k),
    );
    const mode = options.aggregate ?? (options.group ? "mean" : "sum");
    const points = [];
    for (const cell of cells.values()) {
      if (!keepX.has(cell.x) || !keepY.has(cell.y)) continue;
      const value = aggregateValues(cell.values, mode);
      if (value === undefined) return overflow;
      points.push({
        x: cell.x,
        y: cell.y,
        value,
        count: cell.values.length,
      });
    }
    return groupedPlot(points);
  }

  if (kind === "distribution") {
    if (x === undefined) return { points: [], included: 0 };
    const values = rows
      .map(({ row }) => toNumeric(row[x], xNumericStr))
      .filter((value): value is number => value !== undefined);
    if (!values.length) return { points: [], included: 0 };
    const min = Math.min(...values);
    const max = Math.max(...values);
    if (min === max)
      return {
        points: [{ label: String(min), count: values.length }],
        included: values.length,
      };
    const bins = Math.min(10, Math.ceil(Math.sqrt(values.length)));
    const boundaries = Array.from({ length: bins + 1 }, (_, index) => {
      const fraction = index / bins;
      return min * (1 - fraction) + max * fraction;
    });
    const points = boundaries
      .slice(0, -1)
      .map((start, index) => ({
        start,
        end: boundaries[index + 1],
        count: 0,
      }))
      .filter(({ start, end }) => start < end);
    for (const value of values) {
      const bin = points.find(({ end }) => value < end) ?? points.at(-1);
      if (bin) bin.count++;
    }
    return { points, included: values.length };
  }

  if (
    (kind === "scatter" && x === undefined) ||
    ((kind === "line" || kind === "area" || kind === "scatter") &&
      y === undefined)
  )
    return { points: [], included: 0 };

  const seriesSegments = new Map<string, number>();
  const seriesColumn = options.group;
  const xTemporal = Boolean(x && options.xTemporal);
  let included = 0;
  const points = rows.flatMap(({ row_idx, row }) => {
    const vertical = toNumeric(row[y ?? ""], yNumericStr);
    const horizontal =
      (kind === "line" || kind === "area") &&
      (x === undefined || x === "__row__")
        ? row_idx + 1
        : xTemporal
          ? toTemporal(row[x ?? ""])
          : toNumeric(row[x ?? ""], xNumericStr);
    const group = seriesColumn ? category(row[seriesColumn]) : undefined;
    const valid =
      vertical !== undefined &&
      horizontal !== undefined &&
      (!seriesColumn || group !== undefined);
    if (!valid) {
      const key = group ?? "";
      seriesSegments.set(key, (seriesSegments.get(key) ?? 0) + 1);
      return [];
    }
    const segment = seriesSegments.get(group ?? "") ?? 0;
    included++;
    return [
      {
        row: row_idx + 1,
        x: horizontal,
        y: vertical,
        segment,
        ...(group !== undefined ? { group } : {}),
      },
    ];
  });
  return { points, included };
}
