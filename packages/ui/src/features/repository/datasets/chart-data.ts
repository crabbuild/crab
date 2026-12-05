export type DatasetRow = { row_idx: number; row: Record<string, unknown> };
export type ChartKind =
  | "distribution"
  | "line"
  | "scatter"
  | "categories"
  | "missing";
export type ChartSelection = { kind?: ChartKind; x?: string; y?: string };
export type PlotPoint = {
  row?: number;
  x?: number;
  y?: number;
  start?: number;
  end?: number;
  label?: string;
  count?: number;
  segment?: number;
};

const numeric = (value: unknown): value is number =>
  typeof value === "number" && Number.isFinite(value);

function category(value: unknown) {
  if (typeof value === "boolean") return String(value);
  if (typeof value === "string" && value.length <= 120)
    return value.trim() ? value : "(blank text)";
}

export function chartColumns(rows: DatasetRow[], names: string[]) {
  return {
    numeric: names.filter((name) => rows.some(({ row }) => numeric(row[name]))),
    categories: names.filter((name) =>
      rows.some(({ row }) => category(row[name]) !== undefined),
    ),
  };
}

export function plotRows(
  rows: DatasetRow[],
  columns: string[],
  kind: ChartKind,
  x?: string,
  y?: string,
): { points: PlotPoint[]; included: number } {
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
  if (
    (kind !== "line" && x === undefined) ||
    ((kind === "line" || kind === "scatter") && y === undefined)
  )
    return { points: [], included: 0 };
  if (kind === "categories") {
    const counts = new Map<string, number>();
    let included = 0;
    for (const { row } of rows) {
      const value = row[x ?? ""];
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
  if (kind === "distribution") {
    const values = rows.map(({ row }) => row[x ?? ""]).filter(numeric);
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
  let segment = 0;
  const points = rows.flatMap(({ row_idx, row }) => {
    const vertical = row[y ?? ""];
    const horizontal = kind === "line" ? row_idx + 1 : row[x ?? ""];
    if (!numeric(vertical) || !numeric(horizontal)) {
      segment++;
      return [];
    }
    return [{ row: row_idx + 1, x: horizontal, y: vertical, segment }];
  });
  return { points, included: points.length };
}
