import { useState, useRef } from "react";
import {
  CheckCircle2,
  Ban,
  CircleDashed,
  CircleX,
  Clock3,
  LoaderCircle,
  Minus,
  Network,
  Scan,
  Plus,
  SkipForward,
} from "lucide-react";
import { ButtonGroup } from "@/components/ui/button-group";
import { Button } from "@/components/ui/button";

export type Timings = Record<
  string,
  { started_ms: number; finished_ms?: number | null }
>;

export function StatusIcon({
  state,
  size = 16,
}: {
  state: string;
  size?: number;
}) {
  const failed = [
    "failure",
    "timed_out",
    "invalid_workflow",
    "check_limit",
  ].includes(state);
  const running = ["running", "executing"].includes(state);
  const Icon = failed
    ? CircleX
    : state === "success"
      ? CheckCircle2
      : running
        ? LoaderCircle
        : state === "skipped"
          ? SkipForward
          : state === "cancelled"
            ? Ban
            : state === "queued"
              ? Clock3
              : CircleDashed;
  const color = failed
    ? "text-destructive"
    : running
      ? "text-amber-600 motion-safe:animate-spin"
      : state === "success"
        ? "text-success"
        : "text-muted-foreground";
  return <Icon aria-hidden size={size} className={"shrink-0 " + color} />;
}

export function duration(timing: Timings[string] | undefined) {
  if (!timing) return "";
  const seconds = Math.max(
    0,
    Math.floor(((timing.finished_ms ?? Date.now()) - timing.started_ms) / 1000),
  );
  return (
    (seconds >= 60 ? Math.floor(seconds / 60) + "m " : "") +
    (seconds % 60) +
    "s"
  );
}

export interface Job {
  workflow?: string;
  id: string;
  state: string;
  runner: string;
  needs: string[];
}

const width = 184;
const height = 60;
const stride = 228;
const row = 80;

export function JobGraph({
  jobs,
  executing,
  timings,
  selected,
  select,
}: {
  jobs: Job[];
  executing?: string[];
  timings?: Timings;
  selected: Job;
  select: (id: string) => void;
}) {
  const [zoom, setZoom] = useState(100);
  const viewport = useRef<HTMLElement>(null);
  // The frozen plan is topologically ordered, including expanded matrix legs.
  const nodes = new Map<string, { x: number; y: number }>();
  const counts: number[] = [];
  for (const job of jobs) {
    const x = Math.max(
      0,
      ...job.needs.map((id) => (nodes.get(id)?.x ?? -1) + 1),
    );
    const y = counts[x] ?? 0;
    counts[x] = y + 1;
    nodes.set(job.id, { x, y });
  }
  // Route edges that skip columns above the intermediate jobs.
  const gutter = jobs.some((job) =>
    job.needs.some((id) => nodes.get(job.id)!.x - (nodes.get(id)?.x ?? 0) > 1),
  )
    ? 18
    : 0;
  const rows = Math.max(...counts);
  const positions = Array.from(
    nodes,
    ([id, { x, y }]) =>
      [
        id,
        {
          x: x * stride,
          y: gutter + (y + (rows - counts[x]) / 2) * row,
        },
      ] as const,
  );
  const layout = new Map(positions);
  const graphWidth = (counts.length - 1) * stride + width;
  const graphHeight = gutter + (rows - 1) * row + height;
  function fit() {
    const node = viewport.current;
    if (!node) return;
    const scale = Math.min(
      (node.clientWidth - 48) / graphWidth,
      336 / graphHeight,
      1,
    );
    setZoom(Math.max(25, Math.floor(scale * 100)));
    node.scrollTo(0, 0);
  }
  return (
    <section
      aria-label="Job graph"
      className="min-w-0 overflow-hidden rounded-lg border"
    >
      <div className="flex flex-wrap items-center justify-between gap-1 border-b px-3 py-1.5">
        <h2 className="flex items-center gap-2 text-sm font-semibold">
          <Network className="size-4" aria-hidden />
          Job graph
        </h2>
        <div className="flex items-center gap-1">
          <Button
            variant="ghost"
            size="icon-sm"
            aria-label="Fit graph"
            title="Fit graph"
            onClick={fit}
          >
            <Scan />
          </Button>
          <ButtonGroup aria-label="Graph zoom">
            <Button
              type="button"
              variant="ghost"
              size="sm"
              aria-label="Zoom out"
              disabled={zoom <= 25}
              onClick={() => setZoom(Math.max(25, zoom - 25))}
            >
              <Minus size={14} />
            </Button>
            <Button
              type="button"
              variant="ghost"
              size="sm"
              aria-label="Reset zoom"
              onClick={() => setZoom(100)}
            >
              <span aria-live="polite" className="text-xs tabular-nums">
                {zoom}%
              </span>
            </Button>
            <Button
              type="button"
              variant="ghost"
              size="sm"
              aria-label="Zoom in"
              disabled={zoom >= 175}
              onClick={() => setZoom(Math.min(175, zoom + 25))}
            >
              <Plus size={14} />
            </Button>
          </ButtonGroup>
        </div>
      </div>
      <nav
        aria-label="Job dependencies"
        ref={viewport}
        className="min-w-0 max-h-96 overflow-auto bg-muted/25 p-6"
        style={{
          backgroundImage:
            "radial-gradient(var(--border) 0.8px, transparent 0.8px)",
          backgroundSize: "14px 14px",
        }}
      >
        <div
          className="relative mx-auto"
          style={{
            zoom: zoom / 100,
            width: graphWidth,
            height: graphHeight,
          }}
        >
          <svg
            aria-hidden="true"
            className="absolute inset-0 size-full"
            fill="none"
          >
            {jobs.map((job) => {
              const end = layout.get(job.id)!;
              return job.needs.map((id) => {
                const start = layout.get(id);
                if (!start) return null;
                const x = start.x + width,
                  y = start.y + height / 2,
                  bottom = end.y + height / 2;
                const highlight = job.id === selected.id || id === selected.id;
                return (
                  <path
                    key={JSON.stringify([id, job.id])}
                    d={
                      end.x - start.x > stride
                        ? `M${x} ${y} h16 V4 H${end.x - 16} V${bottom} h16`
                        : `M${x} ${y} C${x + 28} ${y} ${end.x - 28} ${bottom} ${end.x} ${bottom}`
                    }
                    strokeLinejoin="round"
                    className={
                      highlight ? "stroke-info" : "stroke-muted-foreground/50"
                    }
                    strokeWidth={highlight ? 2 : 1.5}
                  />
                );
              });
            })}
          </svg>
          {jobs.map((job, i) => {
            const point = layout.get(job.id)!;
            const state = executing?.includes(job.id) ? "running" : job.state;
            const elapsed = duration(timings?.[i]);
            const time = elapsed && " · " + elapsed;
            const label =
              state.replaceAll("_", " ") +
              time +
              (job.needs.length ? " · Needs " + job.needs.join(", ") : "");
            return (
              <Button
                variant="outline"
                key={job.id}
                aria-label={job.id}
                aria-description={label}
                aria-pressed={selected.id === job.id}
                title={job.id + " · " + label}
                className="absolute justify-start items-center gap-2 rounded-lg border bg-background px-3 text-left text-sm shadow-xs hover:border-info focus-visible:outline-2 aria-pressed:border-info aria-pressed:ring-1 aria-pressed:ring-info"
                style={{ left: point.x, top: point.y, width, height }}
                onClick={() => select(job.id)}
              >
                <StatusIcon state={state} size={18} />
                <span className="grid min-w-0">
                  <strong className="truncate">{job.id}</strong>
                  <span className="text-xs text-muted-foreground capitalize">
                    {state.replaceAll("_", " ")}
                    {time}
                  </span>
                </span>
              </Button>
            );
          })}
        </div>
      </nav>
    </section>
  );
}
