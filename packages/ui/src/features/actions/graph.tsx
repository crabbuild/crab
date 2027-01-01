import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type PointerEvent as ReactPointerEvent,
  type WheelEvent as ReactWheelEvent,
} from "react";
import {
  Ban,
  Box,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  CircleDashed,
  CircleX,
  Clock3,
  FileCode2,
  GanttChart,
  Layers,
  LoaderCircle,
  Minus,
  Network,
  Play,
  Plus,
  Route,
  Scan,
  Search,
  SkipForward,
  Terminal,
  Workflow,
  X,
} from "lucide-react";
import { Link } from "@/components/navigation/link";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { ButtonGroup } from "@/components/ui/button-group";
import { Input } from "@/components/ui/input";
import {
  bucketLabel,
  CANVAS_PAD_TOP,
  computeCriticalPath,
  computeLineage,
  computeTimeline,
  formatDurationMs,
  formatMatrixValue,
  groupJobs,
  layoutGraph,
  MATRIX_HEADER_HEIGHT,
  MATRIX_LEG_HEIGHT,
  statusBucket,
  type Job,
  type StatusBucket,
  type Timings,
} from "./graph-layout";
import type { WorkflowJobMeta } from "./workflow-yaml";

export type { Job, Timings };

export function StatusIcon({
  state,
  size = 16,
}: {
  state: string;
  size?: number;
}) {
  const bucket = statusBucket(state);
  const Icon =
    bucket === "failed"
      ? CircleX
      : bucket === "success"
        ? CheckCircle2
        : bucket === "running"
          ? LoaderCircle
          : bucket === "skipped"
            ? SkipForward
            : bucket === "cancelled"
              ? Ban
              : bucket === "queued"
                ? Clock3
                : CircleDashed;
  const color =
    bucket === "failed"
      ? "text-destructive"
      : bucket === "running"
        ? "text-warning motion-safe:animate-spin"
        : bucket === "success"
          ? "text-success"
          : bucket === "queued"
            ? "text-info"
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

function accentColorVar(bucket: StatusBucket): string {
  switch (bucket) {
    case "failed":
      return "var(--destructive)";
    case "running":
      return "var(--warning)";
    case "success":
      return "var(--success)";
    case "queued":
      return "var(--info)";
    default:
      return "var(--muted-foreground)";
  }
}

function bucketBarClass(bucket: StatusBucket): string {
  switch (bucket) {
    case "failed":
      return "bg-destructive";
    case "running":
      return "bg-warning";
    case "success":
      return "bg-success";
    case "queued":
      return "bg-info";
    default:
      return "bg-muted-foreground/40";
  }
}

function displayStateText(state: string | undefined): string {
  if (!state) return "queued";
  if (state === "executing") return "In progress";
  return state.replaceAll("_", " ");
}

const FILTER_ORDER: StatusBucket[] = [
  "failed",
  "running",
  "queued",
  "blocked",
  "cancelled",
  "success",
  "skipped",
];

function JobStepsPanel({
  meta,
  selectedJobId,
}: {
  meta: WorkflowJobMeta;
  selectedJobId: string;
}) {
  const [expandedSteps, setExpandedSteps] = useState<Set<number>>(
    () => new Set(),
  );

  useEffect(() => {
    setExpandedSteps(new Set());
  }, [selectedJobId]);

  const toggleStep = (index: number) => {
    setExpandedSteps((prev) => {
      const next = new Set(prev);
      if (next.has(index)) next.delete(index);
      else next.add(index);
      return next;
    });
  };

  return (
    <div
      role="region"
      aria-label="Job steps"
      className="border-t bg-background"
    >
      <div className="flex flex-wrap items-center justify-between gap-2 border-b bg-muted/20 px-4 py-2.5 text-xs">
        <div className="flex min-w-0 flex-wrap items-center gap-2">
          <Workflow size={14} className="shrink-0 text-info" aria-hidden />
          <strong className="truncate font-semibold text-foreground">
            {meta.displayName}
          </strong>
          {meta.displayName !== meta.id && (
            <span className="font-mono text-[11px] text-muted-foreground">
              {meta.id}
            </span>
          )}
          <Badge variant="secondary" className="h-5 font-mono text-[10px]">
            {meta.runner}
          </Badge>
          {meta.environment && (
            <Badge variant="outline" className="h-5 text-[10px] font-normal">
              env: {meta.environment}
            </Badge>
          )}
          {meta.permissions && (
            <Badge
              variant="outline"
              className="h-5 font-mono text-[10px] font-normal"
            >
              {meta.permissions}
            </Badge>
          )}
          {meta.ifCondition && (
            <Badge
              variant="outline"
              className="h-5 max-w-[20rem] truncate font-mono text-[10px] font-normal"
              title={`if: ${meta.ifCondition}`}
            >
              if: {meta.ifCondition}
            </Badge>
          )}
        </div>
        <span className="text-[11px] text-muted-foreground tabular-nums">
          {meta.uses
            ? "Reusable workflow"
            : `${meta.steps.length} ${meta.steps.length === 1 ? "step" : "steps"}`}
        </span>
      </div>

      {meta.uses && meta.steps.length === 0 ? (
        <div className="flex items-center gap-2 px-4 py-3 text-xs text-muted-foreground">
          <Play size={13} className="shrink-0" aria-hidden />
          <span>Calls reusable workflow</span>
          <code className="rounded bg-muted px-1.5 py-0.5 font-mono text-[11px] text-foreground">
            {meta.uses}
          </code>
        </div>
      ) : meta.steps.length === 0 ? (
        <p className="px-4 py-3 text-xs text-muted-foreground">
          No steps defined in this job.
        </p>
      ) : (
        <ol className="relative px-4 py-3">
          {meta.steps.map((step, idx) => {
            const isLast = idx === meta.steps.length - 1;
            const isMultiline = Boolean(step.run && step.run.includes("\n"));
            const hasDetails = isMultiline || step.withEntries.length > 0;
            const expanded = expandedSteps.has(step.index);

            return (
              <li
                key={`${step.index}-${step.name}`}
                className={"relative flex gap-3 " + (isLast ? "" : "pb-2.5")}
              >
                {/* Vertical connector line between numbered step nodes */}
                {!isLast && (
                  <span
                    aria-hidden
                    className="absolute top-6 bottom-0 left-[11px] w-px bg-border"
                  />
                )}
                <span
                  aria-hidden
                  className="relative z-10 flex size-6 shrink-0 items-center justify-center rounded-full border border-border/90 bg-card font-mono text-[10px] font-medium text-muted-foreground tabular-nums"
                >
                  {step.index}
                </span>
                <div className="min-w-0 flex-1 rounded-lg border border-border/75 bg-card transition-colors hover:border-foreground/20">
                  <button
                    type="button"
                    aria-expanded={hasDetails ? expanded : undefined}
                    disabled={!hasDetails}
                    onClick={() => hasDetails && toggleStep(step.index)}
                    className={
                      "flex w-full min-w-0 items-center justify-between gap-3 px-3 py-2 text-left text-xs " +
                      (hasDetails ? "cursor-pointer" : "cursor-default")
                    }
                  >
                    <span className="flex min-w-0 flex-1 flex-wrap items-center gap-2">
                      {step.kind === "action" ? (
                        <Box
                          size={13}
                          className="shrink-0 text-info"
                          aria-hidden
                        />
                      ) : (
                        <Terminal
                          size={13}
                          className="shrink-0 text-muted-foreground"
                          aria-hidden
                        />
                      )}
                      <span className="truncate font-medium text-foreground">
                        {step.name}
                      </span>
                      {step.ifCondition && (
                        <Badge
                          variant="outline"
                          className="h-4 max-w-[16rem] truncate font-mono text-[10px] font-normal text-muted-foreground"
                          title={`if: ${step.ifCondition}`}
                        >
                          if: {step.ifCondition}
                        </Badge>
                      )}
                    </span>

                    <span className="flex shrink-0 items-center gap-1.5">
                      {step.kind === "action" && step.uses ? (
                        <code className="max-w-[18rem] truncate rounded bg-muted px-1.5 py-0.5 font-mono text-[10px] text-muted-foreground">
                          {step.uses}
                        </code>
                      ) : (
                        !expanded &&
                        step.summary && (
                          <code className="max-w-[20rem] truncate font-mono text-[10px] text-muted-foreground">
                            {step.summary}
                          </code>
                        )
                      )}
                      {hasDetails &&
                        (expanded ? (
                          <ChevronDown
                            size={13}
                            className="shrink-0 text-muted-foreground"
                            aria-hidden
                          />
                        ) : (
                          <ChevronRight
                            size={13}
                            className="shrink-0 text-muted-foreground"
                            aria-hidden
                          />
                        ))}
                    </span>
                  </button>

                  {expanded && hasDetails && (
                    <div className="grid gap-2 border-t bg-muted/30 px-3 py-2.5 text-[11px]">
                      {step.withEntries.length > 0 && (
                        <div className="grid gap-1">
                          {step.withEntries.map(([key, value]) => (
                            <div
                              key={key}
                              className="grid grid-cols-[minmax(88px,auto)_1fr] items-start gap-2"
                            >
                              <span className="font-mono text-muted-foreground">
                                {key}:
                              </span>
                              <pre className="m-0 overflow-x-auto whitespace-pre-wrap break-words font-mono text-foreground">
                                {value}
                              </pre>
                            </div>
                          ))}
                        </div>
                      )}
                      {isMultiline && step.run && (
                        <pre className="m-0 max-h-60 overflow-auto rounded-md border bg-background px-2.5 py-2 font-mono text-[11px] leading-relaxed text-foreground">
                          {step.run}
                        </pre>
                      )}
                    </div>
                  )}
                </div>
              </li>
            );
          })}
        </ol>
      )}
    </div>
  );
}

export function JobGraph({
  jobs,
  executing,
  timings,
  selected,
  select,
  workflowPath,
  workflowTitle,
  trigger,
  triggers,
  mode = "run",
  jobMeta,
  workflowHref,
  totalSteps,
  waitingJobs,
  reusedJobs,
  onFocusJob,
}: {
  jobs: Job[];
  executing?: string[];
  timings?: Timings;
  selected: Job;
  select: (id: string) => void;
  workflowPath?: string;
  workflowTitle?: string;
  trigger?: string;
  triggers?: string[];
  mode?: "run" | "preview" | "definition";
  jobMeta?: Record<string, WorkflowJobMeta>;
  workflowHref?: string;
  totalSteps?: number;
  waitingJobs?: Record<string, string>;
  reusedJobs?: Record<string, number>;
  onFocusJob?: (id: string) => void;
}) {
  const [view, setView] = useState<"graph" | "timeline">("graph");
  const [showCritical, setShowCritical] = useState(false);
  const [statusFilter, setStatusFilter] = useState<StatusBucket | "all">("all");
  const [query, setQuery] = useState("");
  const [hoveredGroupId, setHoveredGroupId] = useState<string | null>(null);
  const [scale, setScale] = useState(1);
  const [pan, setPan] = useState({ x: 0, y: 0 });
  const [dragging, setDragging] = useState(false);
  const [viewportSize, setViewportSize] = useState({ width: 0, height: 0 });

  const viewportRef = useRef<HTMLDivElement>(null);
  const dragStartRef = useRef<{
    x: number;
    y: number;
    panX: number;
    panY: number;
  } | null>(null);

  const { groups, jobToGroup } = useMemo(
    () => groupJobs(jobs, executing, timings),
    [jobs, executing, timings],
  );

  const matrixGroups = useMemo(
    () => groups.filter((g) => g.isMatrix),
    [groups],
  );

  const selectedGroupId = jobToGroup.get(selected.id) ?? null;

  // Auto-expand matrices that contain a failed leg or the currently selected job.
  const [expandedIds, setExpandedIds] = useState<Set<string>>(() => {
    const initial = new Set<string>();
    for (const g of groups) {
      if (g.isMatrix && g.hasFailedLeg) initial.add(g.id);
    }
    return initial;
  });

  useEffect(() => {
    setExpandedIds((prev) => {
      const next = new Set(prev);
      let changed = false;
      for (const g of groups) {
        if (
          g.isMatrix &&
          (g.hasFailedLeg || g.id === selectedGroupId) &&
          !next.has(g.id)
        ) {
          next.add(g.id);
          changed = true;
        }
      }
      return changed ? next : prev;
    });
  }, [groups, selectedGroupId]);

  const layout = useMemo(
    () => layoutGraph(groups, expandedIds),
    [groups, expandedIds],
  );

  const activeGroupId = hoveredGroupId ?? selectedGroupId;
  const lineage = useMemo(
    () => computeLineage(groups, activeGroupId),
    [groups, activeGroupId],
  );
  const selectedLineage = useMemo(
    () => computeLineage(groups, selectedGroupId),
    [groups, selectedGroupId],
  );
  const critical = useMemo(() => computeCriticalPath(groups), [groups]);

  const timeline = useMemo(
    () =>
      computeTimeline(
        jobs,
        groups,
        layout,
        critical.jobIds,
        executing,
        timings,
      ),
    [jobs, groups, layout, critical.jobIds, executing, timings],
  );

  // Count jobs across status buckets for interactive filter pills.
  const jobBucketCounts = useMemo(() => {
    const counts = new Map<StatusBucket, number>();
    const execSet = new Set(executing ?? []);
    for (const job of jobs) {
      const bucket = statusBucket(
        execSet.has(job.id) ? "running" : (job.state ?? "queued"),
      );
      counts.set(bucket, (counts.get(bucket) ?? 0) + 1);
    }
    return counts;
  }, [jobs, executing]);

  const normalizedQuery = query.trim().toLowerCase();
  const isFiltered = statusFilter !== "all" || normalizedQuery.length > 0;
  const isDefinition = mode === "definition";
  const isSingleNodeGraph =
    layout.stages.length === 1 && layout.nodes.length === 1;
  const distinctBuckets = useMemo(
    () => FILTER_ORDER.filter((b) => (jobBucketCounts.get(b) ?? 0) > 0),
    [jobBucketCounts],
  );
  const showFilterBar =
    !isDefinition &&
    (distinctBuckets.length >= 2 ||
      jobs.length >= 6 ||
      matrixGroups.length > 0);
  const canvasHeight = isSingleNodeGraph
    ? Math.max(112, Math.ceil(layout.graphHeight) + 4)
    : Math.min(520, Math.max(180, Math.ceil(layout.graphHeight) + 28));
  const selectedMeta = jobMeta?.[selected.id];
  const triggerList =
    triggers && triggers.length > 0 ? triggers : trigger ? [trigger] : [];
  const graphSignature = useMemo(
    () => jobs.map((j) => j.id).join("\0"),
    [jobs],
  );

  const matchingGroupIds = useMemo(() => {
    if (!isFiltered) return null;
    const matched = new Set<string>();
    for (const g of groups) {
      const legMatch = g.legs.some((leg) => {
        const statusOk = statusFilter === "all" || leg.bucket === statusFilter;
        const textOk =
          !normalizedQuery ||
          leg.label.toLowerCase().includes(normalizedQuery) ||
          leg.job.id.toLowerCase().includes(normalizedQuery) ||
          g.label.toLowerCase().includes(normalizedQuery) ||
          leg.job.runner.toLowerCase().includes(normalizedQuery);
        return statusOk && textOk;
      });
      if (legMatch) matched.add(g.id);
    }
    return matched;
  }, [groups, isFiltered, statusFilter, normalizedQuery]);

  // Measure viewport for responsive fit-to-view and minimap visibility.
  useEffect(() => {
    const node = viewportRef.current;
    if (!node) return;
    const measure = () =>
      setViewportSize({ width: node.clientWidth, height: node.clientHeight });
    measure();
    const ro = new ResizeObserver(measure);
    ro.observe(node);
    return () => ro.disconnect();
  }, [view]);

  const userAdjustedRef = useRef(false);

  const fitGraph = useCallback(() => {
    const node = viewportRef.current;
    if (!node || layout.graphWidth === 0 || layout.graphHeight === 0) return;
    const vw = node.clientWidth;
    const vh = node.clientHeight;
    if (vw === 0 || vh === 0) return;
    userAdjustedRef.current = false;
    const nextScale = Math.min(
      Math.max(
        0.35,
        Math.min((vw - 32) / layout.graphWidth, (vh - 24) / layout.graphHeight),
      ),
      1,
    );
    const x = (vw - layout.graphWidth * nextScale) / 2;
    const y = (vh - layout.graphHeight * nextScale) / 2;
    setScale(Number(nextScale.toFixed(2)));
    setPan({ x: Math.round(x), y: Math.round(y) });
  }, [layout.graphWidth, layout.graphHeight]);

  useEffect(() => {
    userAdjustedRef.current = false;
  }, [graphSignature]);

  useEffect(() => {
    if (
      userAdjustedRef.current ||
      viewportSize.width === 0 ||
      view !== "graph"
    ) {
      return;
    }
    fitGraph();
  }, [
    view,
    viewportSize.width,
    viewportSize.height,
    layout.graphWidth,
    layout.graphHeight,
    graphSignature,
    fitGraph,
  ]);

  function zoomBy(delta: number) {
    userAdjustedRef.current = true;
    const node = viewportRef.current;
    const nextScale = Math.min(
      1.75,
      Math.max(0.25, Math.round((scale + delta) * 100) / 100),
    );
    if (!node || nextScale === scale) {
      setScale(nextScale);
      return;
    }
    const cx = node.clientWidth / 2;
    const cy = node.clientHeight / 2;
    const ratio = nextScale / scale;
    setPan((prev) => ({
      x: cx - (cx - prev.x) * ratio,
      y: cy - (cy - prev.y) * ratio,
    }));
    setScale(nextScale);
  }

  function resetZoom() {
    userAdjustedRef.current = true;
    const node = viewportRef.current;
    if (!node) {
      setScale(1);
      setPan({ x: 0, y: 0 });
      return;
    }
    setScale(1);
    setPan({
      x: (node.clientWidth - layout.graphWidth) / 2,
      y: (node.clientHeight - layout.graphHeight) / 2,
    });
  }

  function handlePointerDown(event: ReactPointerEvent<HTMLDivElement>) {
    if (event.button !== 0) return;
    if ((event.target as HTMLElement).closest("button, input, a")) return;
    event.currentTarget.setPointerCapture(event.pointerId);
    dragStartRef.current = {
      x: event.clientX,
      y: event.clientY,
      panX: pan.x,
      panY: pan.y,
    };
    setDragging(true);
  }

  function handlePointerMove(event: ReactPointerEvent<HTMLDivElement>) {
    const start = dragStartRef.current;
    if (!start) return;
    const dx = event.clientX - start.x;
    const dy = event.clientY - start.y;
    if (dx !== 0 || dy !== 0) userAdjustedRef.current = true;
    setPan({
      x: start.panX + dx,
      y: start.panY + dy,
    });
  }

  function handlePointerUp() {
    dragStartRef.current = null;
    setDragging(false);
  }

  function handleWheel(event: ReactWheelEvent<HTMLDivElement>) {
    if (!event.ctrlKey && !event.metaKey) return;
    event.preventDefault();
    userAdjustedRef.current = true;
    const node = viewportRef.current;
    if (!node) return;
    const rect = node.getBoundingClientRect();
    const cursorX = event.clientX - rect.left;
    const cursorY = event.clientY - rect.top;
    const factor = event.deltaY < 0 ? 1.12 : 1 / 1.12;
    const nextScale = Math.min(1.75, Math.max(0.25, scale * factor));
    const ratio = nextScale / scale;
    setPan({
      x: cursorX - (cursorX - pan.x) * ratio,
      y: cursorY - (cursorY - pan.y) * ratio,
    });
    setScale(Number(nextScale.toFixed(2)));
  }

  function toggleMatrix(groupId: string) {
    setExpandedIds((prev) => {
      const next = new Set(prev);
      if (next.has(groupId)) next.delete(groupId);
      else next.add(groupId);
      return next;
    });
  }

  const allMatricesExpanded =
    matrixGroups.length > 0 && matrixGroups.every((g) => expandedIds.has(g.id));

  function toggleAllMatrices() {
    if (allMatricesExpanded) {
      setExpandedIds(new Set());
    } else {
      setExpandedIds(new Set(matrixGroups.map((g) => g.id)));
    }
  }

  const selectedIndex = jobs.findIndex((j) => j.id === selected.id);
  const selectedTiming =
    selectedIndex >= 0
      ? (timings?.[selectedIndex] ?? timings?.[selected.id])
      : undefined;
  const selectedState = executing?.includes(selected.id)
    ? "running"
    : (selected.state ?? "queued");
  const selectedBucket = statusBucket(selectedState);
  const selectedMatrixEntries = Object.entries(selected.matrix ?? {});
  const workflowFile = workflowPath?.split("/").at(-1);
  const zoomPercent = Math.round(scale * 100);

  // Minimap renders when the transformed graph extends beyond the viewport.
  const showMinimap =
    view === "graph" &&
    viewportSize.width > 0 &&
    (layout.graphWidth * scale > viewportSize.width + 24 ||
      layout.graphHeight * scale > viewportSize.height + 24);
  const minimapW = 152;
  const minimapH = 92;
  const mmScale = Math.min(
    (minimapW - 12) / Math.max(1, layout.graphWidth),
    (minimapH - 12) / Math.max(1, layout.graphHeight),
  );

  function jumpFromMinimap(event: React.MouseEvent<SVGSVGElement>) {
    const rect = event.currentTarget.getBoundingClientRect();
    const clickX = (event.clientX - rect.left - 6) / mmScale;
    const clickY = (event.clientY - rect.top - 6) / mmScale;
    setPan({
      x: viewportSize.width / 2 - clickX * scale,
      y: viewportSize.height / 2 - clickY * scale,
    });
  }

  return (
    <section
      aria-label="Job graph"
      className="min-w-0 overflow-hidden rounded-xl border bg-card shadow-xs"
    >
      {/* Header toolbar */}
      <div className="flex flex-wrap items-center justify-between gap-2 border-b bg-muted/35 px-3.5 py-2.5">
        <div className="flex min-w-0 flex-wrap items-center gap-2">
          <span className="inline-flex items-center gap-1.5 text-sm font-semibold tracking-tight">
            {workflowFile ? (
              <Workflow className="size-4 shrink-0 text-info" aria-hidden />
            ) : (
              <Network className="size-4 shrink-0 text-info" aria-hidden />
            )}
            <span className="truncate">{workflowFile ?? "Job graph"}</span>
          </span>
          {mode === "preview" && (
            <Badge variant="outline" className="font-mono text-[11px]">
              Preview
            </Badge>
          )}
          {isDefinition && (
            <Badge variant="outline" className="font-mono text-[11px]">
              Definition
            </Badge>
          )}
          {workflowTitle && workflowTitle !== workflowFile && (
            <span className="truncate text-xs text-muted-foreground">
              {workflowTitle}
            </span>
          )}
          {triggerList.slice(0, 3).map((t) => (
            <Badge
              key={t}
              variant="secondary"
              className="font-mono text-[11px] font-normal"
            >
              on: {t}
            </Badge>
          ))}
          {triggerList.length > 3 && (
            <Badge
              variant="secondary"
              className="font-mono text-[11px] font-normal"
            >
              +{triggerList.length - 3} more
            </Badge>
          )}
          <span className="text-xs text-muted-foreground tabular-nums">
            {layout.stages.length}{" "}
            {layout.stages.length === 1 ? "stage" : "stages"} · {jobs.length}{" "}
            {jobs.length === 1 ? "job" : "jobs"}
            {matrixGroups.length > 0 &&
              ` · ${matrixGroups.length} ${matrixGroups.length === 1 ? "matrix" : "matrices"}`}
            {totalSteps !== undefined &&
              ` · ${totalSteps} ${totalSteps === 1 ? "step" : "steps"}`}
          </span>
        </div>

        <div className="flex flex-wrap items-center gap-1.5">
          {workflowHref && (
            <Button
              asChild
              variant="ghost"
              size="xs"
              className="h-7 gap-1 px-2 text-xs"
            >
              <Link href={workflowHref}>
                <FileCode2 size={12} aria-hidden />
                View YAML
              </Link>
            </Button>
          )}
          {!isDefinition && (
            <div
              role="tablist"
              aria-label="Visualizer view"
              className="inline-flex items-center rounded-md border bg-background p-0.5"
            >
              <Button
                type="button"
                role="tab"
                aria-selected={view === "graph"}
                variant={view === "graph" ? "secondary" : "ghost"}
                size="xs"
                className="h-6 gap-1 px-2 text-xs"
                onClick={() => setView("graph")}
              >
                <Network size={12} aria-hidden />
                Graph
              </Button>
              <Button
                type="button"
                role="tab"
                aria-selected={view === "timeline"}
                variant={view === "timeline" ? "secondary" : "ghost"}
                size="xs"
                className="h-6 gap-1 px-2 text-xs"
                onClick={() => setView("timeline")}
              >
                <GanttChart size={12} aria-hidden />
                Timeline
              </Button>
            </div>
          )}

          {!isDefinition && groups.length >= 3 && layout.stages.length >= 2 && (
            <Button
              type="button"
              variant={showCritical ? "secondary" : "outline"}
              size="xs"
              aria-pressed={showCritical}
              className={
                showCritical
                  ? "h-7 gap-1 border-done/50 bg-done/10 px-2 text-xs text-done"
                  : "h-7 gap-1 px-2 text-xs"
              }
              onClick={() => setShowCritical((v) => !v)}
            >
              <Route size={12} aria-hidden />
              Critical path
              {critical.totalMs !== null && showCritical && (
                <span className="font-mono text-[11px] tabular-nums">
                  {formatDurationMs(critical.totalMs)}
                </span>
              )}
            </Button>
          )}

          {view === "graph" && (
            <>
              <Button
                type="button"
                variant="ghost"
                size="icon-sm"
                aria-label="Fit graph"
                title="Fit graph"
                onClick={fitGraph}
              >
                <Scan size={14} />
              </Button>
              <ButtonGroup aria-label="Graph zoom">
                <Button
                  type="button"
                  variant="ghost"
                  size="sm"
                  aria-label="Zoom out"
                  disabled={zoomPercent <= 25}
                  onClick={() => zoomBy(-0.25)}
                >
                  <Minus size={14} />
                </Button>
                <Button
                  type="button"
                  variant="ghost"
                  size="sm"
                  aria-label="Reset zoom"
                  onClick={resetZoom}
                >
                  <span
                    aria-live="polite"
                    className="min-w-[3.2ch] font-mono text-xs tabular-nums"
                  >
                    {zoomPercent}%
                  </span>
                </Button>
                <Button
                  type="button"
                  variant="ghost"
                  size="sm"
                  aria-label="Zoom in"
                  disabled={zoomPercent >= 175}
                  onClick={() => zoomBy(0.25)}
                >
                  <Plus size={14} />
                </Button>
              </ButtonGroup>
            </>
          )}
        </div>
      </div>

      {/* Interactive status filter pills, search, and matrix toggle */}
      {showFilterBar && (
        <div className="flex flex-wrap items-center justify-between gap-2 border-b bg-background px-3.5 py-2">
          <div className="flex flex-wrap items-center gap-1.5">
            {distinctBuckets.length >= 2 && (
              <div
                role="group"
                aria-label="Filter jobs by status"
                className="flex flex-wrap items-center gap-1.5"
              >
                <Button
                  type="button"
                  size="xs"
                  variant={statusFilter === "all" ? "secondary" : "ghost"}
                  aria-pressed={statusFilter === "all"}
                  className="h-6 rounded-full px-2.5 text-xs"
                  onClick={() => setStatusFilter("all")}
                >
                  All
                  <span className="ml-1 font-mono text-[11px] text-muted-foreground tabular-nums">
                    {jobs.length}
                  </span>
                </Button>
                {distinctBuckets.map((bucket) => (
                  <Button
                    key={bucket}
                    type="button"
                    size="xs"
                    variant={statusFilter === bucket ? "secondary" : "ghost"}
                    aria-pressed={statusFilter === bucket}
                    className="h-6 gap-1 rounded-full px-2.5 text-xs"
                    onClick={() =>
                      setStatusFilter(statusFilter === bucket ? "all" : bucket)
                    }
                  >
                    <span
                      className={
                        "size-2 rounded-full " + bucketBarClass(bucket)
                      }
                      aria-hidden
                    />
                    {bucketLabel(bucket)}
                    <span className="font-mono text-[11px] text-muted-foreground tabular-nums">
                      {jobBucketCounts.get(bucket)}
                    </span>
                  </Button>
                ))}
              </div>
            )}
          </div>

          <div className="flex flex-wrap items-center gap-1.5">
            {jobs.length >= 6 && (
              <div className="relative">
                <Search
                  size={13}
                  aria-hidden
                  className="pointer-events-none absolute top-1/2 left-2 -translate-y-1/2 text-muted-foreground"
                />
                <Input
                  value={query}
                  onChange={(e) => setQuery(e.target.value)}
                  placeholder="Filter jobs…"
                  aria-label="Filter jobs"
                  className="h-7 w-40 pl-7 pr-6 text-xs"
                />
                {query && (
                  <button
                    type="button"
                    aria-label="Clear job filter"
                    onClick={() => setQuery("")}
                    className="absolute top-1/2 right-1.5 -translate-y-1/2 text-muted-foreground hover:text-foreground"
                  >
                    <X size={12} />
                  </button>
                )}
              </div>
            )}
            {matrixGroups.length > 0 && view === "graph" && (
              <Button
                type="button"
                variant="outline"
                size="xs"
                className="h-7 gap-1 px-2 text-xs"
                onClick={toggleAllMatrices}
              >
                <Layers size={12} aria-hidden />
                {allMatricesExpanded
                  ? "Collapse matrices"
                  : "Expand all matrices"}
              </Button>
            )}
          </div>
        </div>
      )}

      {/* Main Canvas: Graph or Timeline */}
      {view === "graph" ? (
        <div className="relative min-w-0">
          <nav
            aria-label="Job dependencies"
            ref={viewportRef}
            onPointerDown={handlePointerDown}
            onPointerMove={handlePointerMove}
            onPointerUp={handlePointerUp}
            onPointerCancel={handlePointerUp}
            onWheel={handleWheel}
            onDoubleClick={(e) => {
              if ((e.target as HTMLElement).closest("button")) return;
              fitGraph();
            }}
            className={
              "relative min-w-0 overflow-hidden bg-muted/15 select-none " +
              (dragging ? "cursor-grabbing" : "cursor-grab")
            }
            style={{
              height: canvasHeight,
              backgroundImage:
                "radial-gradient(color-mix(in oklch, var(--border) 60%, transparent) 1px, transparent 1px)",
              backgroundSize: "20px 20px",
            }}
          >
            <div
              className="absolute top-0 left-0 origin-top-left will-change-transform"
              style={{
                width: layout.graphWidth,
                height: layout.graphHeight,
                transform: `translate3d(${pan.x}px, ${pan.y}px, 0) scale(${scale})`,
              }}
            >
              {/* Stage column headers */}
              {!isSingleNodeGraph &&
                layout.stages.map((stage) => (
                  <div
                    key={stage.stage}
                    className="pointer-events-none absolute flex items-center justify-between text-[11px]"
                    style={{
                      left: stage.x,
                      top: CANVAS_PAD_TOP,
                      width: stage.width,
                    }}
                  >
                    <span className="font-medium text-muted-foreground/75">
                      Stage {stage.stage + 1}
                    </span>
                    <span className="text-muted-foreground/60 tabular-nums">
                      {stage.jobCount} {stage.jobCount === 1 ? "job" : "jobs"}
                    </span>
                  </div>
                ))}

              {/* Edge SVG layer */}
              <svg
                aria-hidden="true"
                className="pointer-events-none absolute inset-0 size-full overflow-visible"
                fill="none"
              >
                {layout.edges.map((edge) => {
                  const inLineage = lineage.edgeKeys.has(edge.key);
                  const onCritical =
                    showCritical && critical.edgeKeys.has(edge.key);
                  const isRunningEdge = edge.targetBucket === "running";
                  const dimmed =
                    (isFiltered &&
                      matchingGroupIds &&
                      (!matchingGroupIds.has(edge.sourceId) ||
                        !matchingGroupIds.has(edge.targetId))) ||
                    (hoveredGroupId !== null && !inLineage && !onCritical);

                  const strokeClass = onCritical
                    ? "stroke-done"
                    : inLineage
                      ? "stroke-info"
                      : "stroke-muted-foreground/45";

                  return (
                    <path
                      key={edge.key}
                      d={edge.path}
                      strokeLinecap="round"
                      strokeLinejoin="round"
                      strokeWidth={onCritical || inLineage ? 2 : 1.4}
                      strokeDasharray={isRunningEdge ? "5 5" : undefined}
                      className={
                        strokeClass +
                        " transition-opacity duration-150" +
                        (dimmed ? " opacity-20" : " opacity-100")
                      }
                    >
                      {isRunningEdge && (
                        <animate
                          attributeName="stroke-dashoffset"
                          from="20"
                          to="0"
                          dur="1s"
                          repeatCount="indefinite"
                        />
                      )}
                    </path>
                  );
                })}
              </svg>

              {/* Node Cards */}
              {layout.nodes.map((node) => {
                const { group } = node;
                const isSelectedGroup = group.id === selectedGroupId;
                const inLineage = lineage.nodeIds.has(group.id);
                const onCritical =
                  showCritical && critical.nodeIds.has(group.id);
                const matchesFilter =
                  !matchingGroupIds || matchingGroupIds.has(group.id);
                const dimmed =
                  !matchesFilter ||
                  (hoveredGroupId !== null && !inLineage && !onCritical);

                if (!group.isMatrix) {
                  const leg = group.legs[0];
                  const durText = formatDurationMs(leg.durationMs);
                  const ariaDesc =
                    displayStateText(leg.state) +
                    (durText ? " · " + durText : "") +
                    (leg.job.needs.length
                      ? " · Needs " + leg.job.needs.join(", ")
                      : "");

                  return (
                    <button
                      type="button"
                      key={group.id}
                      aria-label={leg.job.id}
                      aria-description={ariaDesc}
                      aria-pressed={selected.id === leg.job.id}
                      title={`${leg.job.id} · ${ariaDesc}`}
                      onClick={() => select(leg.job.id)}
                      onDoubleClick={() => onFocusJob?.(leg.job.id)}
                      onMouseEnter={() => setHoveredGroupId(group.id)}
                      onMouseLeave={() => setHoveredGroupId(null)}
                      style={{
                        left: node.x,
                        top: node.y,
                        width: node.width,
                        height: node.height,
                      }}
                      className={
                        "absolute flex flex-col justify-center gap-0.5 rounded-lg border bg-card px-3 py-2 text-left shadow-[0_1px_2px_rgba(0,0,0,0.03)] transition-[border-color,box-shadow,opacity] duration-150 " +
                        (selected.id === leg.job.id && onCritical
                          ? "border-done ring-2 ring-info/25"
                          : selected.id === leg.job.id
                            ? "border-info/80 ring-2 ring-info/20"
                            : onCritical
                              ? "border-done/75 ring-2 ring-done/15"
                              : "border-border/80 hover:border-foreground/25 hover:shadow-xs") +
                        (dimmed ? " opacity-30" : " opacity-100")
                      }
                    >
                      <span className="flex min-w-0 items-center gap-2">
                        {isDefinition ? (
                          <Box
                            size={15}
                            className="shrink-0 text-info"
                            aria-hidden
                          />
                        ) : (
                          <StatusIcon state={leg.state} size={16} />
                        )}
                        <strong className="min-w-0 flex-1 truncate text-[13px] font-semibold leading-tight text-foreground">
                          {jobMeta?.[leg.job.id]?.displayName ?? group.label}
                        </strong>
                        {durText && (
                          <span className="shrink-0 font-mono text-[11px] text-muted-foreground tabular-nums">
                            {durText}
                          </span>
                        )}
                      </span>
                      <span className="flex min-w-0 items-center justify-between gap-2 pl-6 text-[11px] text-muted-foreground">
                        <span className="truncate font-mono">
                          {leg.job.runner}
                        </span>
                        <span className="shrink-0 tabular-nums">
                          {isDefinition
                            ? jobMeta?.[leg.job.id]?.uses
                              ? "reusable"
                              : `${jobMeta?.[leg.job.id]?.steps.length ?? 0} ${jobMeta?.[leg.job.id]?.steps.length === 1 ? "step" : "steps"}`
                            : displayStateText(leg.state)}
                        </span>
                      </span>
                    </button>
                  );
                }

                // Matrix group card (with proportional status bar + expandable legs)
                const total = group.legs.length;
                const passedCount = group.counts.success;
                const failedCount = group.counts.failed;
                const runningCount = group.counts.running;
                const durText = formatDurationMs(group.durationMs);
                const firstMeta = group.legs[0]
                  ? jobMeta?.[group.legs[0].job.id]
                  : undefined;
                const summaryText = isDefinition
                  ? `${total} matrix jobs · ${firstMeta?.steps.length ?? 0} ${firstMeta?.steps.length === 1 ? "step" : "steps"}`
                  : failedCount > 0
                    ? `${failedCount} failed · ${passedCount}/${total} passed`
                    : runningCount > 0
                      ? `${runningCount} running · ${passedCount}/${total} passed`
                      : passedCount === total
                        ? `${total}/${total} passed`
                        : `${total} jobs · ${displayStateText(group.state)}`;

                return (
                  <div
                    key={group.id}
                    onMouseEnter={() => setHoveredGroupId(group.id)}
                    onMouseLeave={() => setHoveredGroupId(null)}
                    style={{
                      left: node.x,
                      top: node.y,
                      width: node.width,
                      height: node.height,
                    }}
                    className={
                      "absolute flex flex-col overflow-hidden rounded-lg border bg-card shadow-[0_1px_2px_rgba(0,0,0,0.03)] transition-[border-color,box-shadow,opacity] duration-150 " +
                      (isSelectedGroup && onCritical
                        ? "border-done ring-2 ring-info/25"
                        : isSelectedGroup
                          ? "border-info/80 ring-2 ring-info/20"
                          : onCritical
                            ? "border-done/75 ring-2 ring-done/15"
                            : "border-border/80 hover:border-foreground/25 hover:shadow-xs") +
                      (dimmed ? " opacity-30" : " opacity-100")
                    }
                  >
                    <button
                      type="button"
                      aria-expanded={node.expanded}
                      aria-label={`Matrix ${group.label} (${total} jobs)`}
                      onClick={() => toggleMatrix(group.id)}
                      className="flex w-full shrink-0 flex-col justify-center gap-1 px-3 py-2 text-left hover:bg-muted/40"
                      style={{ height: MATRIX_HEADER_HEIGHT }}
                    >
                      <span className="flex min-w-0 items-center gap-1.5">
                        {isDefinition ? (
                          <Layers
                            size={14}
                            className="shrink-0 text-info"
                            aria-hidden
                          />
                        ) : (
                          <StatusIcon state={group.state} size={15} />
                        )}
                        <strong className="min-w-0 flex-1 truncate text-[13px] font-semibold leading-tight text-foreground">
                          {group.label}
                        </strong>
                        <Badge
                          variant="secondary"
                          className="h-4 shrink-0 px-1.5 font-mono text-[10px] font-normal"
                        >
                          {total}
                        </Badge>
                        {node.expanded ? (
                          <ChevronDown
                            size={13}
                            className="shrink-0 text-muted-foreground"
                            aria-hidden
                          />
                        ) : (
                          <ChevronRight
                            size={13}
                            className="shrink-0 text-muted-foreground"
                            aria-hidden
                          />
                        )}
                      </span>

                      <span className="flex min-w-0 items-center justify-between gap-2 text-[11px] text-muted-foreground">
                        <span className="truncate">{summaryText}</span>
                        {durText && (
                          <span className="shrink-0 font-mono tabular-nums">
                            {durText}
                          </span>
                        )}
                      </span>

                      {/* Proportional multi-segment status bar (run/preview modes only) */}
                      {!isDefinition && (
                        <span
                          className="flex h-1 w-full overflow-hidden rounded-full bg-muted"
                          aria-hidden
                        >
                          {(
                            [
                              "success",
                              "failed",
                              "running",
                              "queued",
                              "blocked",
                              "cancelled",
                              "skipped",
                            ] as StatusBucket[]
                          ).map((b) => {
                            const count = group.counts[b];
                            if (!count) return null;
                            return (
                              <span
                                key={b}
                                className={bucketBarClass(b)}
                                style={{ width: `${(count / total) * 100}%` }}
                              />
                            );
                          })}
                        </span>
                      )}

                      <span className="truncate font-mono text-[10px] text-muted-foreground/85">
                        {group.dimensionKeys.length > 0
                          ? `matrix: ${group.dimensionKeys.join(", ")}`
                          : group.runnerSummary}
                      </span>
                    </button>

                    {node.expanded && (
                      <div className="flex-1 divide-y divide-border/60 border-t bg-muted/15 py-1">
                        {group.legs.map((leg) => {
                          const legDur = formatDurationMs(leg.durationMs);
                          const isLegSelected = selected.id === leg.job.id;
                          const isLegCritical =
                            showCritical && critical.jobIds.has(leg.job.id);
                          const legDimmed =
                            statusFilter !== "all" &&
                            leg.bucket !== statusFilter;
                          return (
                            <button
                              type="button"
                              key={leg.job.id}
                              aria-label={leg.job.id}
                              aria-pressed={isLegSelected}
                              title={`${leg.job.id} · ${displayStateText(leg.state)}${legDur ? " · " + legDur : ""}`}
                              onClick={() => select(leg.job.id)}
                              onDoubleClick={() => onFocusJob?.(leg.job.id)}
                              style={{ height: MATRIX_LEG_HEIGHT }}
                              className={
                                "flex w-full items-center gap-2 px-3 text-left text-xs transition-colors hover:bg-muted/70 " +
                                (isLegSelected
                                  ? "bg-info/10 font-medium text-foreground"
                                  : "text-foreground/90") +
                                (legDimmed ? " opacity-35" : "")
                              }
                            >
                              <StatusIcon state={leg.state} size={13} />
                              <span className="min-w-0 flex-1 truncate font-mono text-[11px]">
                                {leg.label}
                              </span>
                              {legDur ? (
                                <span
                                  className={
                                    "shrink-0 font-mono text-[10px] tabular-nums " +
                                    (isLegCritical
                                      ? "font-medium text-done"
                                      : "text-muted-foreground")
                                  }
                                >
                                  {legDur}
                                </span>
                              ) : (
                                isLegCritical && (
                                  <span
                                    aria-label="Critical path leg"
                                    className="size-1.5 shrink-0 rounded-full bg-done"
                                  />
                                )
                              )}
                            </button>
                          );
                        })}
                      </div>
                    )}
                  </div>
                );
              })}

              {/* Crisp circular port anchors rendered above node card borders */}
              <svg
                aria-hidden="true"
                className="pointer-events-none absolute inset-0 size-full overflow-visible"
                fill="none"
              >
                {(() => {
                  const ports = new Map<
                    string,
                    {
                      x: number;
                      y: number;
                      critical: boolean;
                      lineage: boolean;
                    }
                  >();
                  const addPort = (
                    x: number,
                    y: number,
                    onCritical: boolean,
                    inLineage: boolean,
                  ) => {
                    const key = `${x},${y}`;
                    const prev = ports.get(key);
                    if (prev) {
                      prev.critical = prev.critical || onCritical;
                      prev.lineage = prev.lineage || inLineage;
                    } else {
                      ports.set(key, {
                        x,
                        y,
                        critical: onCritical,
                        lineage: inLineage,
                      });
                    }
                  };
                  for (const edge of layout.edges) {
                    const onCritical =
                      showCritical && critical.edgeKeys.has(edge.key);
                    const inLineage = lineage.edgeKeys.has(edge.key);
                    addPort(edge.startX, edge.startY, onCritical, inLineage);
                    addPort(edge.endX, edge.endY, onCritical, inLineage);
                  }
                  return Array.from(ports.entries()).map(([key, port]) => (
                    <circle
                      key={key}
                      cx={port.x}
                      cy={port.y}
                      r={3.5}
                      fill="var(--card)"
                      strokeWidth={1.6}
                      className={
                        port.critical
                          ? "stroke-done"
                          : port.lineage
                            ? "stroke-info"
                            : "stroke-muted-foreground/55"
                      }
                    />
                  ));
                })()}
              </svg>
            </div>

            {/* Minimap overlay for large graphs */}
            {showMinimap && (
              <div className="pointer-events-auto absolute right-3 bottom-3 overflow-hidden rounded-lg border bg-background/90 shadow-sm backdrop-blur-xs">
                <svg
                  width={minimapW}
                  height={minimapH}
                  aria-label="Graph minimap"
                  className="block cursor-pointer"
                  onClick={jumpFromMinimap}
                >
                  <g transform={`translate(6, 6) scale(${mmScale})`}>
                    {layout.nodes.map((n) => (
                      <rect
                        key={n.group.id}
                        x={n.x}
                        y={n.y}
                        width={n.width}
                        height={n.height}
                        rx={10}
                        fill={accentColorVar(n.group.bucket)}
                        opacity={n.group.id === selectedGroupId ? 1 : 0.65}
                      />
                    ))}
                    <rect
                      x={-pan.x / scale}
                      y={-pan.y / scale}
                      width={viewportSize.width / scale}
                      height={viewportSize.height / scale}
                      fill="none"
                      stroke="var(--info)"
                      strokeWidth={Math.max(2, 1.5 / mmScale)}
                      rx={8}
                    />
                  </g>
                </svg>
              </div>
            )}
          </nav>
        </div>
      ) : (
        /* Execution Waterfall Timeline View */
        <div
          role="region"
          aria-label="Execution timeline"
          className="min-w-0 overflow-x-auto bg-background"
        >
          <div className="min-w-[560px]">
            {/* Ruler header */}
            <div className="grid grid-cols-[minmax(180px,240px)_1fr_68px] items-center gap-3 border-b bg-muted/25 px-4 py-2 text-[11px] text-muted-foreground">
              <span className="font-medium">Job</span>
              <div className="relative flex justify-between font-mono tabular-nums">
                {timeline.isEstimated
                  ? layout.stages.map((s) => (
                      <span key={s.stage}>Stage {s.stage + 1}</span>
                    ))
                  : [0, 0.25, 0.5, 0.75, 1].map((frac) => (
                      <span key={frac}>
                        {frac === 0
                          ? "0s"
                          : formatDurationMs(timeline.totalSpanMs * frac) ||
                            "0s"}
                      </span>
                    ))}
              </div>
              <span className="text-right font-medium">Duration</span>
            </div>

            <div className="divide-y">
              {timeline.rows
                .filter((row) => {
                  const statusOk =
                    statusFilter === "all" || row.bucket === statusFilter;
                  const textOk =
                    !normalizedQuery ||
                    row.label.toLowerCase().includes(normalizedQuery) ||
                    row.job.id.toLowerCase().includes(normalizedQuery);
                  return statusOk && textOk;
                })
                .map((row) => {
                  const isSel = selected.id === row.job.id;
                  const leftPct = (row.startMs / timeline.totalSpanMs) * 100;
                  const widthPct = Math.max(
                    2,
                    ((row.endMs - row.startMs) / timeline.totalSpanMs) * 100,
                  );
                  const highlightCritical = showCritical && row.onCriticalPath;
                  return (
                    <button
                      type="button"
                      key={row.job.id}
                      aria-label={row.job.id}
                      aria-pressed={isSel}
                      onClick={() => select(row.job.id)}
                      onDoubleClick={() => onFocusJob?.(row.job.id)}
                      className={
                        "grid w-full grid-cols-[minmax(180px,240px)_1fr_68px] items-center gap-3 px-4 py-2 text-left text-xs transition-colors hover:bg-muted/50 " +
                        (isSel ? "bg-info/8" : "")
                      }
                    >
                      <span className="flex min-w-0 items-center gap-2">
                        <StatusIcon state={row.state} size={14} />
                        <span className="min-w-0 truncate font-medium text-foreground">
                          {row.label}
                        </span>
                      </span>
                      <span className="relative flex h-5 items-center rounded-sm bg-muted/50">
                        {!timeline.isEstimated && row.isStagedEstimate ? (
                          <span className="ml-2 inline-flex items-center rounded-full border border-border/70 bg-background/80 px-2 py-0.5 text-[10px] font-medium capitalize text-muted-foreground">
                            {displayStateText(row.state)}
                          </span>
                        ) : (
                          <span
                            className={
                              "absolute top-1 h-3 rounded-sm transition-all " +
                              (highlightCritical
                                ? "bg-done"
                                : bucketBarClass(row.bucket)) +
                              (row.isStagedEstimate ? " opacity-60" : "")
                            }
                            style={{
                              left: `${leftPct}%`,
                              width: `${Math.min(100 - leftPct, widthPct)}%`,
                            }}
                          />
                        )}
                      </span>
                      <span className="text-right font-mono text-[11px] text-muted-foreground tabular-nums">
                        {row.durationMs !== null
                          ? formatDurationMs(row.durationMs)
                          : timeline.isEstimated
                            ? `S${row.stage + 1}`
                            : "—"}
                      </span>
                    </button>
                  );
                })}
            </div>
            {timeline.isEstimated && (
              <p className="border-t bg-muted/20 px-4 py-1.5 text-[11px] text-muted-foreground">
                Showing dependency stages. Live execution timings appear once a
                runner starts this run.
              </p>
            )}
          </div>
        </div>
      )}

      {/* Visual Job Steps Flow Panel in definition mode, or Inspector Strip in run/preview mode */}
      {isDefinition && selectedMeta ? (
        <JobStepsPanel meta={selectedMeta} selectedJobId={selected.id} />
      ) : (
        <div className="flex flex-wrap items-center justify-between gap-2 border-t bg-muted/25 px-3.5 py-2 text-xs">
          <div className="flex min-w-0 flex-wrap items-center gap-2">
            <StatusIcon state={selectedState} size={14} />
            <strong className="truncate font-mono text-[12px] text-foreground">
              {selected.id}
            </strong>
            <Badge variant="outline" className="h-5 text-[11px] capitalize">
              {displayStateText(selectedState)}
            </Badge>
            <span className="font-mono text-[11px] text-muted-foreground">
              {selected.runner}
            </span>
            {selectedTiming && (
              <span className="font-mono text-[11px] text-muted-foreground tabular-nums">
                {duration(selectedTiming)}
              </span>
            )}
            {selectedMatrixEntries.map(([k, v]) => (
              <Badge
                key={k}
                variant="secondary"
                className="h-5 font-mono text-[10px] font-normal"
              >
                {k}={formatMatrixValue(v)}
              </Badge>
            ))}
            {selected.continue_on_error && (
              <Badge variant="outline" className="h-5 text-[10px] font-normal">
                continue-on-error
              </Badge>
            )}
            {waitingJobs?.[selected.id] && (
              <Badge variant="outline" className="h-5 text-[10px] font-normal">
                waiting: {waitingJobs[selected.id]}
              </Badge>
            )}
            {reusedJobs?.[selected.id] !== undefined && (
              <Badge variant="outline" className="h-5 text-[10px] font-normal">
                reused attempt #{reusedJobs[selected.id]}
              </Badge>
            )}
            <span className="text-[11px] text-muted-foreground tabular-nums">
              {selectedLineage.upstreamCount} upstream ·{" "}
              {selectedLineage.downstreamCount} downstream
            </span>
          </div>

          <div className="flex items-center gap-1.5">
            {selectedBucket === "failed" && onFocusJob && (
              <Button
                type="button"
                size="xs"
                variant="destructive"
                className="h-6 gap-1 px-2 text-xs"
                onClick={() => onFocusJob(selected.id)}
              >
                <Terminal size={12} aria-hidden />
                Inspect failure
              </Button>
            )}
            {selectedBucket !== "failed" && onFocusJob && (
              <Button
                type="button"
                size="xs"
                variant="outline"
                className="h-6 gap-1 px-2 text-xs"
                onClick={() => onFocusJob(selected.id)}
              >
                <Terminal size={12} aria-hidden />
                Focus logs
              </Button>
            )}
          </div>
        </div>
      )}
    </section>
  );
}
