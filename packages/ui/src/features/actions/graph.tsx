import { CheckCircle2, CircleDashed, CircleX } from "lucide-react";

export interface Job {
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
  selected,
  select,
}: {
  jobs: Job[];
  executing?: string[];
  selected: Job;
  select: (id: string) => void;
}) {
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
  return (
    <nav
      aria-label="Job dependencies"
      className="min-w-0 overflow-auto rounded-lg border bg-muted/40 p-4"
    >
      <div
        className="relative mx-auto"
        style={{
          width: (counts.length - 1) * stride + width,
          height: gutter + (rows - 1) * row + height,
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
        {jobs.map((job) => {
          const point = layout.get(job.id)!;
          const state = executing?.includes(job.id) ? "running" : job.state;
          const failed = state === "failure" || state === "timed_out";
          const Icon =
            state === "success"
              ? CheckCircle2
              : failed
                ? CircleX
                : CircleDashed;
          const label =
            state.replaceAll("_", " ") +
            (job.needs.length ? " · Needs " + job.needs.join(", ") : "");
          return (
            <button
              type="button"
              key={job.id}
              aria-label={job.id}
              aria-description={label}
              aria-pressed={selected.id === job.id}
              title={job.id + " · " + label}
              className="absolute flex cursor-pointer items-center gap-2 rounded-lg border bg-background px-3 text-left text-sm shadow-xs hover:border-info focus-visible:outline-2 aria-pressed:border-info aria-pressed:ring-1 aria-pressed:ring-info"
              style={{ left: point.x, top: point.y, width, height }}
              onClick={() => select(job.id)}
            >
              <Icon
                aria-hidden
                size={16}
                className={
                  failed
                    ? "shrink-0 text-destructive"
                    : state === "success"
                      ? "shrink-0 text-success"
                      : "shrink-0 text-muted-foreground"
                }
              />
              <span className="grid min-w-0">
                <strong className="truncate">{job.id}</strong>
                <span className="text-xs text-muted-foreground">
                  {state.replaceAll("_", " ")}
                </span>
              </span>
            </button>
          );
        })}
      </div>
    </nav>
  );
}
