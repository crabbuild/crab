import { useBrowserPreference } from "@/lib/browser-preference";
import { useMediaQuery } from "@/lib/media-query";
import {
  useMemo,
  useState,
  useEffect,
  lazy,
  Suspense,
  useRef,
  type ReactNode,
} from "react";
import { OverlayContainer } from "@/components/ui/overlay-container";
import { Spinner } from "@/components/ui/spinner";
import { Button } from "@/components/ui/button";
import {
  ChevronDownIcon,
  DownloadIcon,
  TableIcon,
  GraphIcon,
} from "@primer/octicons-react";
import { MaximizeIcon, MinimizeIcon } from "lucide-react";
import type { TableData } from "../model";
import { serializeQueryResult } from "./query";
import { sqlChart, type SqlChart, type ChartParams } from "./sql-chart";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { DataExplorer, type TableRows, useTableRows } from "./explorer";
import { QueryPlan } from "./plan";
import type { ChartSelection } from "../../../datasets/chart-data";
const DataCharts = lazy(() => import("../../../datasets/charts"));

function downloadResult(data: TableData, format: "csv" | "json", name: string) {
  const blob = new Blob([serializeQueryResult(data, format)], {
    type: format === "csv" ? "text/csv;charset=utf-8" : "application/json",
  });
  const href = URL.createObjectURL(blob);
  const anchor = document.createElement("a");
  anchor.href = href;
  anchor.download = `${name}.${format}`;
  anchor.hidden = true;
  document.body.append(anchor);
  anchor.click();
  anchor.remove();
  window.setTimeout(() => URL.revokeObjectURL(href), 0);
}

function ResultDownloads({
  data,
  state,
  name,
}: {
  data: TableData;
  state: TableRows;
  name: string;
}) {
  const base = `${name.replace(/\.[^.]+$/, "")}-query`;
  const { searching } = state;
  return (
    <div className="data-result-downloads">
      {(["csv", "json"] as const).map((format) => {
        const label = format.toUpperCase();
        const downloadAll = () =>
          downloadResult({ ...data, rows: state.ordered }, format, base);
        const button = (
          <Button
            key={format}
            variant="outline"
            aria-label={`Download query result as ${label}`}
            onClick={searching ? undefined : downloadAll}
          >
            {!searching && format === "csv" && (
              <DownloadIcon data-icon="inline-start" />
            )}
            {label}
            {searching && <ChevronDownIcon data-icon="inline-end" />}
          </Button>
        );
        if (!searching) return button;
        return (
          <DropdownMenu key={format}>
            <DropdownMenuTrigger asChild>{button}</DropdownMenuTrigger>
            <DropdownMenuContent side="top" align="end" className="w-auto">
              <DropdownMenuItem
                disabled={!state.filtered.length}
                onSelect={() =>
                  downloadResult(
                    { ...data, rows: state.filtered },
                    format,
                    `${base}-filtered`,
                  )
                }
              >
                Filtered rows · {state.filtered.length.toLocaleString()}
              </DropdownMenuItem>
              <DropdownMenuItem onSelect={downloadAll}>
                All loaded rows · {state.ordered.length.toLocaleString()}
              </DropdownMenuItem>
            </DropdownMenuContent>
          </DropdownMenu>
        );
      })}
    </div>
  );
}

function ResultChart({
  chart,
  selection,
  onChange,
}: {
  chart: ReturnType<typeof sqlChart>;
  selection: ChartSelection;
  onChange: (selection: ChartSelection) => void;
}) {
  const { columns, rows, settings } = chart;
  if (!rows.length)
    return (
      <div className="data-chart-empty" role="status">
        Run a query that returns rows to create a chart.
      </div>
    );

  return (
    <div className="data-chart">
      <Suspense
        fallback={
          <div className="data-chart-empty" role="status">
            <Spinner /> Loading charts…
          </div>
        }
      >
        <DataCharts
          rows={rows}
          columns={columns}
          selection={selection}
          onChange={onChange}
          settings={settings}
          ariaLabel="Query result chart"
        />
      </Suspense>
    </div>
  );
}

export function useSqlResultView() {
  const mobile = useMediaQuery("(max-width: 640px)");
  const desktopView = useBrowserPreference("crab-sql-view-desktop", [
    "table",
    "chart",
  ]);
  const mobileView = useBrowserPreference("crab-sql-view-mobile", [
    "table",
    "chart",
  ]);
  return mobile ? mobileView : desktopView;
}

export function useResultControls(
  data: TableData | undefined,
  showChart: boolean,
  initial?: SqlChart,
  layoutKey?: string,
) {
  const state = useTableRows(data, initial, layoutKey);
  const [selection, setSelection] = useState<ChartSelection>(
    initial?.selection ?? {},
  );
  useEffect(() => setSelection(initial?.selection ?? {}), [data, initial]);
  const chart = useMemo(
    () =>
      showChart && data ? sqlChart(data, state.filtered, selection) : undefined,
    [showChart, data, state.filtered, selection],
  );
  return { state, selection, setSelection, chart };
}

export function resultChartParams(
  { chart, state }: ReturnType<typeof useResultControls>,
  sql: string,
): ChartParams | undefined {
  if (!chart?.rows.length) return;
  const { kind, ...axes } = chart.settings.current;
  return {
    sql,
    chart: kind,
    ...axes,
    search: state.searching ? state.query : undefined,
    sort: state.sort ? chart.columns[state.sort.column] : undefined,
    desc: state.sort?.direction === "descending" ? "1" : undefined,
  };
}

type ResultProps = {
  layoutKey?: string;
  tableTools?: boolean;
  server?: boolean;
  stale?: boolean;
  data?: TableData;
  explain?: "SQLite" | "DuckDB";
  shortName: string;
  view: "chart" | "table";
  setView: (view: "chart" | "table") => void;
  stats: ReactNode;
};

export function QueryResults(props: ResultProps) {
  const controls = useResultControls(
    props.data,
    props.view === "chart" && !props.explain,
    undefined,
    props.layoutKey,
  );
  return <ResultPanel {...props} controls={controls} />;
}

export function ResultPanel({
  tableTools,
  data,
  explain,
  shortName,
  view,
  setView,
  stats,
  controls,
  server,
  stale,
}: ResultProps & { controls: ReturnType<typeof useResultControls> }) {
  const { state, selection, setSelection, chart } = controls;
  const [surface, setSurface] = useState<HTMLDialogElement | null>(null);
  const [focused, setFocused] = useState(false);
  const trigger = useRef<HTMLButtonElement>(null);
  function expand(next: boolean) {
    if (!surface) return;
    // Keep the grid mounted and portal its menus into the modal's top layer.
    surface.close();
    if (next) surface.showModal();
    else surface.show();
    setFocused(next);
    trigger.current?.focus({ preventScroll: true });
  }
  return (
    <dialog
      open
      ref={setSurface}
      className="data-results"
      aria-label="SQL results"
      onCancel={(e) => {
        e.preventDefault();
        expand(false);
      }}
    >
      <OverlayContainer.Provider
        value={focused ? (surface ?? undefined) : undefined}
      >
        <div className="data-results-toolbar">
          {!data ? (
            <strong>Results</strong>
          ) : explain ? (
            <strong>Query plan</strong>
          ) : (
            <ToggleGroup
              role="group"
              type="single"
              variant="outline"
              spacing={0}
              aria-label="Result view"
              value={view}
              onValueChange={(value) => {
                if (value === "chart" || value === "table") setView(value);
              }}
            >
              <ToggleGroupItem
                value="table"
                role="button"
                aria-pressed={view === "table"}
                aria-checked={undefined}
              >
                <TableIcon /> Table
              </ToggleGroupItem>
              <ToggleGroupItem
                value="chart"
                role="button"
                aria-pressed={view === "chart"}
                aria-checked={undefined}
              >
                <GraphIcon /> Chart
              </ToggleGroupItem>
            </ToggleGroup>
          )}
          <div className="data-results-actions">
            {focused && stale && (
              <strong className="text-xs">SQL edited · Earlier results</strong>
            )}
            {stats}
            {data && (
              <div className="flex items-center gap-1">
                <ResultDownloads data={data} state={state} name={shortName} />
                <Button
                  ref={trigger}
                  size="icon"
                  variant="outline"
                  aria-label={
                    focused ? "Exit full screen" : "Full screen results"
                  }
                  title={focused ? "Exit full screen" : "Full screen results"}
                  onClick={() => expand(!focused)}
                >
                  {focused ? <MinimizeIcon /> : <MaximizeIcon />}
                </Button>
              </div>
            )}
          </div>
        </div>
        {data &&
          (explain ? (
            <QueryPlan data={data} engine={explain} state={state} />
          ) : (
            <DataExplorer
              tableTools={tableTools}
              data={data}
              name="Query results"
              state={state}
              server={server}
            >
              {chart ? (
                <ResultChart
                  chart={chart}
                  selection={selection}
                  onChange={setSelection}
                />
              ) : null}
            </DataExplorer>
          ))}
      </OverlayContainer.Provider>
    </dialog>
  );
}
