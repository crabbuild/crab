import { useEffect, useId, useMemo, useRef, useState } from "react";
import { parse, View } from "vega";
import { expressionInterpreter } from "vega-interpreter";
import { compile, type TopLevelSpec } from "vega-lite";
import {
  ChartArea,
  ChartBar,
  ChartBarBig,
  ChartCandlestick,
  ChartNoAxesColumn,
  ChartPie,
  ChartScatter,
  ChartSpline,
  Columns3,
  Grid2x2,
} from "lucide-react";
import {
  Select,
  SelectContent,
  SelectGroup,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import {
  chartColumns,
  plotRows,
  type AggregateKind,
  type ChartKind,
  type ChartSelection,
  type DatasetRow,
  type PlotPoint,
} from "./chart-data";

const KINDS: Record<
  ChartKind,
  { label: string; icon: typeof ChartNoAxesColumn }
> = {
  bar: { label: "Bar chart", icon: ChartBarBig },
  distribution: { label: "Histogram", icon: ChartNoAxesColumn },
  line: { label: "Line", icon: ChartSpline },
  area: { label: "Area", icon: ChartArea },
  scatter: { label: "Scatter", icon: ChartScatter },
  box: { label: "Box plot", icon: ChartCandlestick },
  categories: { label: "Category counts", icon: ChartBar },
  pie: { label: "Donut", icon: ChartPie },
  heatmap: { label: "Heatmap", icon: Grid2x2 },
  missing: { label: "Missing values", icon: Columns3 },
};

const AGGREGATES: { value: AggregateKind; label: string }[] = [
  { value: "raw", label: "Raw rows" },
  { value: "sum", label: "Sum" },
  { value: "mean", label: "Average" },
  { value: "median", label: "Median" },
  { value: "min", label: "Min" },
  { value: "max", label: "Max" },
];

type BuildOptions = {
  group?: string;
  aggregate?: AggregateKind;
  xTemporal?: boolean;
};

function buildPlot(
  kind: ChartKind,
  points: PlotPoint[],
  x: string,
  y: string,
  rowCount: number,
  options: BuildOptions = {},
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
  const labelRows =
    kind === "bar" ||
    kind === "categories" ||
    kind === "missing" ||
    kind === "box";
  const yHeatmapCount =
    kind === "heatmap" ? new Set(points.map((point) => point.y)).size : 0;
  const base = {
    data: { values: points.map((point) => ({ ...point })) },
    width: "container" as const,
    height:
      kind === "pie"
        ? 250
        : kind === "heatmap"
          ? Math.max(180, yHeatmapCount * 28)
          : labelRows
            ? Math.max(120, points.length * 24)
            : 230,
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
      legend: {
        labelColor: "var(--foreground)",
        titleColor: "var(--foreground)",
        labelFontSize: 11,
        titleFontSize: 12,
      },
      view: { stroke: null },
    },
  };

  if (kind === "bar") {
    const agg = options.aggregate ?? "raw";
    const valueTitle = agg === "raw" ? y : `${agg}(${y})`;
    const labelField = { ...nominal("label", x), sort: null };
    const valueField = quantitative("value", valueTitle);
    return {
      spec: {
        ...base,
        mark: { type: "bar", color: "var(--info)", cornerRadiusEnd: 2 },
        encoding: {
          y: labelField,
          x: valueField,
          tooltip: [labelField, valueField, ...(agg !== "raw" ? [count] : [])],
        },
      },
      fields: [
        { key: "label", label: x || "Label" },
        { key: "value", label: valueTitle },
        ...(agg !== "raw" ? [{ key: "count" as const, label: "Rows" }] : []),
      ],
    };
  }

  if (kind === "pie") {
    const labelField = { ...nominal("label", x), sort: null };
    const valueTitle = y ? `sum(${y})` : "Rows";
    const valueField = quantitative("value", valueTitle);
    const shareField = quantitative("share", "Share (%)");
    return {
      spec: {
        ...base,
        mark: {
          type: "arc",
          innerRadius: 56,
          outerRadius: 96,
          stroke: "var(--background)",
          strokeWidth: 1.5,
        },
        encoding: {
          theta: { ...valueField, stack: true },
          color: { ...labelField, scale: { scheme: "tableau10" } },
          tooltip: [labelField, valueField, shareField],
        },
      },
      fields: [
        { key: "label", label: x || "Category" },
        { key: "value", label: valueTitle },
        { key: "share", label: "Share (%)" },
      ],
    };
  }

  if (kind === "box") {
    const groupTitle = x || "Group";
    const groupField = { ...nominal("label", groupTitle), sort: null };
    return {
      spec: {
        ...base,
        encoding: {
          y: groupField,
          tooltip: [
            groupField,
            quantitative("min", "Min"),
            quantitative("q1", "Q1 (25%)"),
            quantitative("median", "Median"),
            quantitative("q3", "Q3 (75%)"),
            quantitative("max", "Max"),
            count,
          ],
        },
        layer: [
          {
            mark: { type: "rule", color: "var(--muted-foreground)" },
            encoding: {
              x: {
                field: "min",
                title: y,
                type: "quantitative",
                scale: { zero: false },
              },
              x2: { field: "max" },
            },
          },
          {
            mark: {
              type: "bar",
              size: 16,
              color: "var(--info)",
              cornerRadius: 2,
            },
            encoding: {
              x: { field: "q1", title: null, type: "quantitative" },
              x2: { field: "q3" },
            },
          },
          {
            mark: {
              type: "tick",
              color: "var(--background)",
              size: 16,
              thickness: 2,
            },
            encoding: {
              x: { field: "median", title: null, type: "quantitative" },
            },
          },
        ],
      },
      fields: [
        { key: "label", label: groupTitle },
        { key: "min", label: "Min" },
        { key: "q1", label: "Q1" },
        { key: "median", label: "Median" },
        { key: "q3", label: "Q3" },
        { key: "max", label: "Max" },
        { key: "count", label: "Rows" },
      ],
    };
  }

  if (kind === "heatmap") {
    const xField = nominal("x", x);
    const yField = nominal("y", y);
    const metricTitle = options.group
      ? `${options.aggregate ?? "mean"}(${options.group})`
      : "Rows";
    const valueField = quantitative("value", metricTitle);
    return {
      spec: {
        ...base,
        mark: {
          type: "rect",
          stroke: "var(--background)",
          strokeWidth: 1,
        },
        encoding: {
          x: xField,
          y: yField,
          color: { ...valueField, scale: { scheme: "tealblues" } },
          tooltip: [xField, yField, valueField, count],
        },
      },
      fields: [
        { key: "x", label: x },
        { key: "y", label: y },
        { key: "value", label: metricTitle },
        { key: "count", label: "Rows" },
      ],
    };
  }

  if (kind === "categories" || kind === "missing") {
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
    // Vega keeps both endpoint labels even when they overlap on phones.
    const longLabels = points.some(
      ({ start, end }) => String(start).length > 12 || String(end).length > 12,
    );
    return {
      spec: {
        ...base,
        mark: { type: "bar", color: "var(--info)" },
        encoding: {
          x: {
            ...start,
            bin: "binned",
            scale: { zero: false },
            axis: { labelAngle: longLabels ? -45 : 0 },
          },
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

  const rowAxis =
    (kind === "line" || kind === "area") && (!x || x === "__row__");
  const horizontal = rowAxis
    ? {
        field: "x",
        title: "Source row",
        type: "quantitative" as const,
        scale: { zero: false },
      }
    : options.xTemporal
      ? { field: "x", title: x, type: "temporal" as const }
      : {
          field: "x",
          title: x,
          type: "quantitative" as const,
          scale: { zero: false },
        };
  const vertical = quantitative("y", y);
  const row = quantitative("row", "Source row");
  const groupField = options.group
    ? nominal("group", options.group)
    : undefined;

  return {
    spec: {
      ...base,
      mark:
        kind === "line"
          ? {
              type: "line",
              ...(groupField ? {} : { color: "var(--info)" }),
              point: { filled: true, size: 42 },
            }
          : kind === "area"
            ? {
                type: "area",
                ...(groupField ? {} : { color: "var(--info)" }),
                line: true,
                opacity: 0.35,
                point: { filled: true, size: 36 },
              }
            : {
                type: "circle",
                ...(groupField ? {} : { color: "var(--info)" }),
                size: 78,
                opacity: 0.85,
              },
      encoding: {
        x: horizontal,
        y: { ...vertical, scale: { zero: false } },
        ...(groupField
          ? { color: { ...groupField, scale: { scheme: "tableau10" } } }
          : {}),
        ...(kind === "line" || kind === "area"
          ? { detail: nominal("segment", "Segment") }
          : {}),
        tooltip: [
          row,
          ...(!rowAxis ? [horizontal] : []),
          vertical,
          ...(groupField ? [groupField] : []),
        ],
      },
    },
    fields: [
      { key: "row", label: "Source row" },
      ...(!rowAxis ? [{ key: "x" as const, label: x }] : []),
      {
        key: "y",
        label: kind === "scatter" && x === y ? `${y} (Y)` : y,
      },
      ...(groupField
        ? [{ key: "group" as const, label: options.group ?? "Group" }]
        : []),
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
  extraOption,
}: {
  label: string;
  options: string[];
  value?: string;
  onChange: (value: string) => void;
  extraOption?: { value: string; label: string };
}) {
  const id = useId();
  // Prefix column names so empty-string columns ("") never collide with Radix SelectItem's non-empty value rule.
  const selectedValue =
    extraOption && value === extraOption.value
      ? extraOption.value
      : value === undefined
        ? ""
        : `col:${value}`;
  return (
    <div className="grid min-w-28 flex-1 gap-1.5 sm:max-w-56">
      <label htmlFor={id} className="text-xs font-medium">
        {label}
      </label>
      <Select
        disabled={!options.length && !extraOption}
        value={selectedValue}
        onValueChange={(next) => {
          if (extraOption && next === extraOption.value) {
            onChange(extraOption.value);
          } else if (next.startsWith("col:")) {
            onChange(next.slice(4));
          }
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
            {extraOption && (
              <SelectItem value={extraOption.value}>
                {extraOption.label}
              </SelectItem>
            )}
            {value !== undefined &&
              value !== extraOption?.value &&
              !options.includes(value) && (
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
  defaultKind,
  ariaLabel = "Dataset charts",
}: {
  rows: DatasetRow[];
  columns: string[];
  page?: number;
  selection: ChartSelection;
  onChange: (selection: ChartSelection) => void;
  defaultKind?: ChartKind;
  ariaLabel?: string;
}) {
  const chartTypeId = useId();
  const aggId = useId();
  const eligible = useMemo(() => chartColumns(rows, columns), [rows, columns]);
  const mode: ChartKind =
    selection.kind ??
    (defaultKind &&
    (defaultKind !== "bar" ||
      (eligible.all.length > 0 && eligible.numeric.length > 0))
      ? defaultKind
      : eligible.numeric.length
        ? "distribution"
        : eligible.categories.length
          ? "categories"
          : "missing");

  const xOptions = useMemo(() => {
    if (mode === "bar") return eligible.all;
    if (
      mode === "categories" ||
      mode === "pie" ||
      mode === "heatmap" ||
      mode === "box"
    )
      return eligible.categories;
    if (mode === "line" || mode === "area")
      return [...new Set([...eligible.temporal, ...eligible.numeric])];
    return eligible.numeric;
  }, [eligible, mode]);

  const x =
    selection.x ??
    (mode === "line" || mode === "area"
      ? "__row__"
      : mode === "box"
        ? (eligible.categories[0] ?? "__none__")
        : xOptions[0]);

  const y =
    selection.y ??
    (mode === "heatmap"
      ? (eligible.categories[1] ?? eligible.categories[0])
      : mode === "pie"
        ? "__none__"
        : eligible.numeric[
            mode === "scatter" && eligible.numeric.length > 1 ? 1 : 0
          ]);

  const group =
    selection.group ??
    (mode === "line" ||
    mode === "area" ||
    mode === "scatter" ||
    mode === "heatmap"
      ? "__none__"
      : undefined);

  const hasDuplicateBarLabels = useMemo(() => {
    if (mode !== "bar" || !x) return false;
    const seen = new Set<unknown>();
    for (const { row } of rows) {
      const value = row[x];
      if (value === null || value === undefined) continue;
      if (seen.has(value)) return true;
      seen.add(value);
    }
    return false;
  }, [mode, rows, x]);

  const aggregate: AggregateKind =
    selection.aggregate ??
    (mode === "bar" ? (hasDuplicateBarLabels ? "sum" : "raw") : "mean");

  const effectiveGroup = group && group !== "__none__" ? group : undefined;
  const effectiveY = y && y !== "__none__" ? y : undefined;
  const effectiveX = x && x !== "__none__" ? x : undefined;
  const xTemporal = Boolean(
    effectiveX &&
    effectiveX !== "__row__" &&
    eligible.temporal.includes(effectiveX),
  );

  const { points, included } = useMemo(
    () =>
      plotRows(rows, columns, mode, effectiveX, effectiveY, {
        group: effectiveGroup,
        aggregate,
        xTemporal,
      }),
    [
      rows,
      columns,
      mode,
      effectiveX,
      effectiveY,
      effectiveGroup,
      aggregate,
      xTemporal,
    ],
  );

  const plot = useMemo(
    () =>
      points.length
        ? buildPlot(
            mode,
            points,
            effectiveX ?? "",
            effectiveY ?? "",
            rows.length,
            {
              group: effectiveGroup,
              aggregate,
              xTemporal,
            },
          )
        : undefined,
    [
      mode,
      points,
      effectiveX,
      effectiveY,
      rows.length,
      effectiveGroup,
      aggregate,
      xTemporal,
    ],
  );

  const { icon: Icon, label } = KINDS[mode];
  const scopeLabel =
    page !== undefined ? `dataset page ${page}` : "query result";
  return (
    <section className="min-w-0" aria-label={ariaLabel}>
      <div className="border-b bg-muted/30 px-3 py-3">
        <div className="flex flex-wrap items-end gap-3">
          <div className="grid min-w-36 flex-1 gap-1.5 sm:max-w-52">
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
                  {Object.entries(KINDS).map(
                    ([value, { label: name, icon: ItemIcon }]) => (
                      <SelectItem key={value} value={value}>
                        <span className="inline-flex items-center gap-2">
                          <ItemIcon
                            size={14}
                            aria-hidden="true"
                            className="text-muted-foreground"
                          />
                          <span>{name}</span>
                        </span>
                      </SelectItem>
                    ),
                  )}
                </SelectGroup>
              </SelectContent>
            </Select>
          </div>
          {mode === "bar" && (
            <>
              <ColumnPicker
                label="Label"
                options={eligible.all}
                value={x}
                onChange={(value) =>
                  onChange({ ...selection, kind: mode, x: value })
                }
              />
              <ColumnPicker
                label="Value"
                options={eligible.numeric}
                value={y}
                onChange={(value) =>
                  onChange({ ...selection, kind: mode, y: value })
                }
              />
              <div className="grid min-w-28 flex-1 gap-1.5 sm:max-w-40">
                <label htmlFor={aggId} className="text-xs font-medium">
                  Aggregate
                </label>
                <Select
                  value={aggregate}
                  onValueChange={(value) => {
                    if (value)
                      onChange({
                        ...selection,
                        kind: mode,
                        aggregate: value as AggregateKind,
                      });
                  }}
                >
                  <SelectTrigger id={aggId} className="w-full">
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent
                    position="popper"
                    align="start"
                    className="border border-border"
                  >
                    <SelectGroup>
                      {AGGREGATES.map((item) => (
                        <SelectItem key={item.value} value={item.value}>
                          {item.label}
                        </SelectItem>
                      ))}
                    </SelectGroup>
                  </SelectContent>
                </Select>
              </div>
            </>
          )}
          {(mode === "distribution" || mode === "categories") && (
            <ColumnPicker
              label="Column"
              options={xOptions}
              value={x}
              onChange={(value) =>
                onChange({ ...selection, kind: mode, x: value })
              }
            />
          )}
          {(mode === "line" || mode === "area") && (
            <>
              <ColumnPicker
                label="X axis"
                options={xOptions}
                value={x}
                extraOption={{ value: "__row__", label: "Source row" }}
                onChange={(value) =>
                  onChange({ ...selection, kind: mode, x: value })
                }
              />
              <ColumnPicker
                label="Y axis"
                options={eligible.numeric}
                value={y}
                onChange={(value) =>
                  onChange({ ...selection, kind: mode, y: value })
                }
              />
              {eligible.categories.length > 0 && (
                <ColumnPicker
                  label="Color by"
                  options={eligible.categories}
                  value={group}
                  extraOption={{ value: "__none__", label: "None" }}
                  onChange={(value) =>
                    onChange({ ...selection, kind: mode, group: value })
                  }
                />
              )}
            </>
          )}
          {mode === "scatter" && (
            <>
              <ColumnPicker
                label="X axis"
                options={eligible.numeric}
                value={x}
                onChange={(value) =>
                  onChange({ ...selection, kind: mode, x: value })
                }
              />
              <ColumnPicker
                label="Y axis"
                options={eligible.numeric}
                value={y}
                onChange={(value) =>
                  onChange({ ...selection, kind: mode, y: value })
                }
              />
              {eligible.categories.length > 0 && (
                <ColumnPicker
                  label="Color by"
                  options={eligible.categories}
                  value={group}
                  extraOption={{ value: "__none__", label: "None" }}
                  onChange={(value) =>
                    onChange({ ...selection, kind: mode, group: value })
                  }
                />
              )}
            </>
          )}
          {mode === "box" && (
            <>
              <ColumnPicker
                label="Group by"
                options={eligible.categories}
                value={x}
                extraOption={{ value: "__none__", label: "All rows" }}
                onChange={(value) =>
                  onChange({ ...selection, kind: mode, x: value })
                }
              />
              <ColumnPicker
                label="Value"
                options={eligible.numeric}
                value={y}
                onChange={(value) =>
                  onChange({ ...selection, kind: mode, y: value })
                }
              />
            </>
          )}
          {mode === "pie" && (
            <>
              <ColumnPicker
                label="Category"
                options={eligible.categories}
                value={x}
                onChange={(value) =>
                  onChange({ ...selection, kind: mode, x: value })
                }
              />
              <ColumnPicker
                label="Value"
                options={eligible.numeric}
                value={y}
                extraOption={{ value: "__none__", label: "Row count" }}
                onChange={(value) =>
                  onChange({ ...selection, kind: mode, y: value })
                }
              />
            </>
          )}
          {mode === "heatmap" && (
            <>
              <ColumnPicker
                label="X axis"
                options={eligible.categories}
                value={x}
                onChange={(value) =>
                  onChange({ ...selection, kind: mode, x: value })
                }
              />
              <ColumnPicker
                label="Y axis"
                options={eligible.categories}
                value={y}
                onChange={(value) =>
                  onChange({ ...selection, kind: mode, y: value })
                }
              />
              <ColumnPicker
                label="Metric"
                options={eligible.numeric}
                value={group}
                extraOption={{ value: "__none__", label: "Row count" }}
                onChange={(value) =>
                  onChange({ ...selection, kind: mode, group: value })
                }
              />
            </>
          )}
          <span className="ml-auto self-center text-xs text-muted-foreground">
            {page !== undefined ? `Page ${page} · ` : ""}
            {included.toLocaleString()} of {rows.length.toLocaleString()}{" "}
            {page !== undefined ? "displayed" : "result"}{" "}
            {rows.length === 1 ? "row" : "rows"} charted
            {included < rows.length &&
              ` · ${(rows.length - included).toLocaleString()} omitted`}
          </span>
        </div>
      </div>
      {plot ? (
        <ChartDisplay
          plot={plot}
          points={points}
          label={`${label} for ${scopeLabel}`}
        />
      ) : (
        <p className="px-3 py-6 text-sm text-muted-foreground" role="status">
          {mode === "distribution" ||
          mode === "line" ||
          mode === "area" ||
          mode === "scatter" ||
          mode === "box" ||
          mode === "bar"
            ? eligible.numeric.length
              ? "No chartable values for the selected columns."
              : "No numeric columns are available for this chart."
            : eligible.categories.length
              ? "No short text or boolean values are available for this chart."
              : "No category columns are available for this chart."}
        </p>
      )}
    </section>
  );
}
