import { useEffect, useId, useMemo, useRef, useState } from "react";
import {
  Select,
  SelectContent,
  SelectGroup,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { parse, View } from "vega";
import { expressionInterpreter } from "vega-interpreter";
import { compile, type TopLevelSpec } from "vega-lite";
import {
  ChartNoAxesColumn,
  ChartScatter,
  ChartSpline,
  ChartBar,
  Columns3,
} from "lucide-react";
import {
  chartColumns,
  plotRows,
  type ChartKind,
  type ChartSelection,
  type DatasetRow,
  type PlotPoint,
} from "./chart-data";

const KINDS = {
  distribution: { label: "Histogram", icon: ChartNoAxesColumn },
  line: { label: "Line", icon: ChartSpline },
  scatter: { label: "Scatter", icon: ChartScatter },
  categories: { label: "Category counts", icon: ChartBar },
  missing: { label: "Missing values", icon: Columns3 },
};

function buildPlot(
  kind: ChartKind,
  points: PlotPoint[],
  x: string,
  y: string,
  rowCount: number,
): {
  spec: TopLevelSpec;
  fields: { key: keyof PlotPoint; label: string }[];
} {
  const quantitative = (field: string, title: string) => ({
    field,
    title,
    type: "quantitative" as const,
  });
  const nominal = (field: string, title: string) => ({
    field,
    title,
    type: "nominal" as const,
  });
  const count = quantitative("count", "Rows");
  const countMax =
    kind === "missing"
      ? rowCount
      : Math.max(1, ...points.map(({ count }) => count ?? 0));
  const step = Math.ceil(countMax / 5);
  const countAxis = {
    values: Array.from(
      { length: Math.floor(countMax / step) + 1 },
      (_, index) => index * step,
    ),
    format: "d",
  };
  const labeled = points[0]?.label !== undefined;
  const base = {
    data: { values: points.map((point) => ({ ...point })) },
    width: "container" as const,
    height:
      labeled && kind !== "distribution"
        ? Math.max(100, points.length * 23)
        : 220,
    config: {
      font: "Geist Variable, sans-serif",
      axis: {
        domainColor: "var(--border)",
        tickColor: "var(--border)",
        gridColor: "var(--border)",
        labelColor: "var(--foreground)",
        titleColor: "var(--foreground)",
        labelLimit: 115,
        titleLimit: 160,
        labelFontSize: 11,
        titleFontSize: 12,
      },
      view: { stroke: null },
    },
  };
  if (labeled) {
    const label = nominal("label", kind === "missing" ? "Column" : x);
    const measure =
      kind === "missing" ? { ...count, title: "Rows missing a value" } : count;
    return {
      spec: {
        ...base,
        mark: { type: "bar", color: "var(--info)" },
        encoding: {
          x: {
            ...measure,
            axis: countAxis,
            scale: kind === "missing" ? { domain: [0, rowCount] } : undefined,
          },
          y: { ...label, sort: null },
          tooltip: [label, measure],
        },
      },
      fields: [
        { key: "label", label: label.title },
        { key: "count", label: measure.title },
      ],
    };
  }
  if (kind === "distribution") {
    const start = quantitative("start", x);
    const end = quantitative("end", "Bin end");
    return {
      spec: {
        ...base,
        mark: { type: "bar", color: "var(--info)" },
        encoding: {
          x: { ...start, bin: "binned", scale: { zero: false } },
          x2: { field: "end" },
          y: { ...count, axis: countAxis },
          tooltip: [{ ...start, title: "Bin start" }, end, count],
        },
      },
      fields: [
        { key: "start", label: "Bin start" },
        { key: "end", label: "Bin end" },
        { key: "count", label: "Rows" },
      ],
    };
  }
  const horizontal = quantitative("x", kind === "line" ? "Source row" : x);
  const vertical = quantitative("y", y);
  const row = quantitative("row", "Source row");
  return {
    spec: {
      ...base,
      mark:
        kind === "line"
          ? {
              type: "line",
              color: "var(--info)",
              point: { filled: true, size: 42 },
            }
          : { type: "circle", color: "var(--info)", size: 78, opacity: 0.85 },
      encoding: {
        x: { ...horizontal, scale: { zero: false } },
        y: { ...vertical, scale: { zero: false } },
        detail: kind === "line" ? nominal("segment", "Segment") : undefined,
        tooltip:
          kind === "line" ? [row, vertical] : [row, horizontal, vertical],
      },
    },
    fields: [
      { key: "row", label: "Source row" },
      ...(kind === "scatter" ? [{ key: "x" as const, label: x }] : []),
      { key: "y", label: kind === "scatter" && x === y ? `${y} (Y)` : y },
    ],
  };
}

function Plot({ spec, label }: { spec: TopLevelSpec; label: string }) {
  const target = useRef<HTMLDivElement>(null);
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    const node = target.current;
    if (!node) return;
    let view: View | undefined;
    let disposed = false;
    setFailed(false);
    try {
      const runtime = parse(compile(spec).spec, undefined, { ast: true });
      view = new View(runtime, {
        container: node,
        expr: expressionInterpreter,
        renderer: "svg",
      });
      void view.runAsync().catch(() => {
        if (!disposed) setFailed(true);
      });
    } catch {
      setFailed(true);
    }
    return () => {
      disposed = true;
      view?.finalize();
      node.replaceChildren();
    };
  }, [spec]);
  return (
    <>
      <div className="w-full min-w-0" role="img" aria-label={label}>
        <div ref={target} aria-hidden="true" />
      </div>
      {failed && (
        <p className="notice error" role="alert">
          Unable to draw this chart. Its data is available below.
        </p>
      )}
    </>
  );
}

function ChartDisplay({
  plot,
  points,
  label,
}: {
  plot: ReturnType<typeof buildPlot>;
  points: PlotPoint[];
  label: string;
}) {
  return (
    <>
      <div className="px-3 py-3">
        <Plot spec={plot.spec} label={label} />
      </div>
      <details className="border-t">
        <summary className="cursor-pointer px-3 py-2 text-sm font-medium">
          Chart data
        </summary>
        <div
          className="data-grid-scroll"
          role="region"
          aria-label="Chart values"
          tabIndex={0}
        >
          <table className="data-grid">
            <caption className="sr-only">{label} values</caption>
            <thead>
              <tr>
                {plot.fields.map(({ key, label: name }) => (
                  <th key={key} scope="col">
                    {name}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {points.map((point, index) => (
                <tr key={index}>
                  {plot.fields.map(({ key }) => (
                    <td key={key}>{point[key]}</td>
                  ))}
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </details>
    </>
  );
}

export function ProfileHistogram({
  name,
  distribution,
  count,
}: {
  name: string;
  distribution: {
    min: string;
    max: string;
    bins: { lower: number; upper: number; count: number }[];
  };
  count: number;
}) {
  const { points, plot } = useMemo(() => {
    const points = distribution.bins.map(({ lower, upper, count: size }) =>
      lower === upper
        ? {
            label:
              distribution.min === distribution.max
                ? distribution.min
                : `${distribution.min}–${distribution.max}`,
            count: size,
          }
        : { start: lower, end: upper, count: size },
    );
    return { points, plot: buildPlot("distribution", points, name, "", count) };
  }, [distribution, name, count]);
  return (
    <ChartDisplay
      plot={plot}
      points={points}
      label={`Whole-split histogram for ${name}`}
    />
  );
}

function ColumnPicker({
  label,
  options,
  value,
  onChange,
}: {
  label: string;
  options: string[];
  value?: string;
  onChange: (value: string) => void;
}) {
  const id = useId();
  // Prefix values so unnamed columns ("") never collide with Radix SelectItem's non-empty value rule.
  const selectedValue = value === undefined ? "" : `col:${value}`;
  return (
    <div className="grid min-w-28 flex-1 gap-1.5 sm:max-w-60">
      <label htmlFor={id} className="text-xs font-medium">
        {label}
      </label>
      <Select
        disabled={!options.length}
        value={selectedValue}
        onValueChange={(next) => {
          if (next.startsWith("col:")) onChange(next.slice(4));
        }}
      >
        <SelectTrigger id={id} className="w-full">
          <SelectValue placeholder="No matching columns" />
        </SelectTrigger>
        <SelectContent
          position="popper"
          align="start"
          className="border border-border"
        >
          <SelectGroup>
            {value !== undefined && !options.includes(value) && (
              <SelectItem value={`col:${value}`}>
                {value || "Unnamed column"} (no values here)
              </SelectItem>
            )}
            {options.map((column, index) => (
              <SelectItem key={`col:${column}`} value={`col:${column}`}>
                {column || `Unnamed column ${index + 1}`}
              </SelectItem>
            ))}
          </SelectGroup>
        </SelectContent>
      </Select>
    </div>
  );
}

export default function DatasetCharts({
  rows,
  columns,
  page,
  selection,
  onChange,
}: {
  rows: DatasetRow[];
  columns: string[];
  page: number;
  selection: ChartSelection;
  onChange: (selection: ChartSelection) => void;
}) {
  const eligible = useMemo(() => chartColumns(rows, columns), [rows, columns]);
  const { kind, x: pickX, y: pickY } = selection;
  const mode =
    kind ??
    (eligible.numeric.length
      ? "distribution"
      : eligible.categories.length
        ? "categories"
        : "missing");
  const xColumns =
    mode === "categories" ? eligible.categories : eligible.numeric;
  const x = pickX ?? xColumns[0];
  const y =
    pickY ??
    eligible.numeric[mode === "scatter" && eligible.numeric.length > 1 ? 1 : 0];
  const { points, included } = useMemo(
    () => plotRows(rows, columns, mode, x, y),
    [rows, columns, mode, x, y],
  );
  const plot = useMemo(
    () =>
      points.length ? buildPlot(mode, points, x, y, rows.length) : undefined,
    [mode, points, x, y, rows.length],
  );
  const chartTypeId = useId();
  const { icon: Icon, label } = KINDS[mode];
  return (
    <section className="min-w-0" aria-label="Dataset charts">
      <div className="border-b bg-muted/30 px-3 py-3">
        <div className="flex flex-wrap items-end gap-3">
          <div className="grid min-w-36 flex-1 gap-1.5 sm:max-w-60">
            <label
              htmlFor={chartTypeId}
              className="flex items-center gap-1.5 text-xs font-medium"
            >
              <Icon size={14} aria-hidden="true" /> Chart type
            </label>
            <Select
              value={mode}
              onValueChange={(value) => {
                if (value) onChange({ kind: value as ChartKind });
              }}
            >
              <SelectTrigger id={chartTypeId} className="w-full">
                <SelectValue />
              </SelectTrigger>
              <SelectContent
                position="popper"
                align="start"
                className="border border-border"
              >
                <SelectGroup>
                  {Object.entries(KINDS).map(([value, { label: name }]) => (
                    <SelectItem key={value} value={value}>
                      {name}
                    </SelectItem>
                  ))}
                </SelectGroup>
              </SelectContent>
            </Select>
          </div>
          {mode !== "line" && mode !== "missing" && (
            <ColumnPicker
              label={mode === "scatter" ? "X axis" : "Column"}
              options={xColumns}
              value={x}
              onChange={(value) => onChange({ ...selection, x: value })}
            />
          )}
          {(mode === "line" || mode === "scatter") && (
            <ColumnPicker
              label="Y axis"
              options={eligible.numeric}
              value={y}
              onChange={(value) => onChange({ ...selection, y: value })}
            />
          )}
        </div>
        <p className="mt-2 text-xs text-muted-foreground" role="status">
          Page {page} · {included.toLocaleString()} of{" "}
          {rows.length.toLocaleString()} displayed rows charted
        </p>
      </div>
      {plot ? (
        <ChartDisplay
          plot={plot}
          points={points}
          label={`${label} for dataset page ${page}`}
        />
      ) : (
        <p className="px-3 py-8 text-sm text-muted-foreground" role="status">
          {mode === "categories"
            ? "Choose a column with short text or boolean values on this page."
            : mode === "scatter"
              ? "Choose two columns with numeric values in the same rows."
              : "Choose a column with numeric values on this page."}
        </p>
      )}
    </section>
  );
}
