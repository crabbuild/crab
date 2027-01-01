export type Timings = Record<
  string,
  { started_ms: number; finished_ms?: number | null }
>;

export interface Job {
  workflow?: string;
  id: string;
  state: string;
  runner: string;
  needs: string[];
  matrix?: Record<string, unknown>;
  max_parallel?: number;
  timeout_minutes?: number;
  continue_on_error?: boolean;
  fail_fast?: boolean;
}

export type StatusBucket =
  | "failed"
  | "running"
  | "cancelled"
  | "queued"
  | "blocked"
  | "success"
  | "skipped";

export const FAILED_STATES = [
  "failure",
  "timed_out",
  "invalid_workflow",
  "check_limit",
];

export function statusBucket(state: string): StatusBucket {
  if (FAILED_STATES.includes(state)) return "failed";
  if (state === "running" || state === "executing") return "running";
  if (state === "cancelled") return "cancelled";
  if (state === "queued" || state === "pending") return "queued";
  if (state === "blocked") return "blocked";
  if (state === "success") return "success";
  return "skipped";
}

export function bucketLabel(bucket: StatusBucket): string {
  switch (bucket) {
    case "failed":
      return "Failed";
    case "running":
      return "Running";
    case "cancelled":
      return "Cancelled";
    case "queued":
      return "Queued";
    case "blocked":
      return "Blocked";
    case "success":
      return "Passed";
    case "skipped":
      return "Skipped";
  }
}

export function durationMs(
  timing: Timings[string] | undefined,
  now = Date.now(),
): number | null {
  if (!timing) return null;
  return Math.max(0, (timing.finished_ms ?? now) - timing.started_ms);
}

export function formatDurationMs(ms: number | null): string {
  if (ms === null) return "";
  if (ms < 1000) return `${Math.round(ms)}ms`;
  const seconds = Math.floor(ms / 1000);
  if (seconds < 60) return `${seconds}s`;
  const minutes = Math.floor(seconds / 60);
  const remSeconds = seconds % 60;
  if (minutes < 60) return `${minutes}m ${remSeconds}s`;
  const hours = Math.floor(minutes / 60);
  return `${hours}h ${minutes % 60}m`;
}

export function parseJobIdentity(id: string): {
  baseName: string;
  legIndex: number | null;
} {
  const match = /^(.*)\[(\d+)\]$/.exec(id);
  if (!match) return { baseName: id, legIndex: null };
  return { baseName: match[1], legIndex: Number(match[2]) };
}

export function formatMatrixValue(value: unknown): string {
  if (typeof value === "string") return value;
  if (
    typeof value === "number" ||
    typeof value === "boolean" ||
    value === null
  ) {
    return String(value);
  }
  try {
    return JSON.stringify(value);
  } catch {
    return String(value);
  }
}

export function formatMatrixSummary(
  matrix: Record<string, unknown> | undefined,
  fallbackId: string,
): string {
  if (!matrix) return fallbackId;
  const entries = Object.entries(matrix);
  if (entries.length === 0) return fallbackId;
  if (entries.length === 1) return formatMatrixValue(entries[0][1]);
  return entries.map(([, v]) => formatMatrixValue(v)).join(" · ");
}

export interface JobLeg {
  job: Job;
  index: number;
  state: string;
  bucket: StatusBucket;
  label: string;
  timing?: Timings[string];
  durationMs: number | null;
  matrixEntries: Array<[string, string]>;
}

export interface GroupNode {
  id: string;
  label: string;
  workflow?: string;
  isMatrix: boolean;
  legs: JobLeg[];
  dimensionKeys: string[];
  runnerSummary: string;
  state: string;
  bucket: StatusBucket;
  counts: Record<StatusBucket, number>;
  needs: string[];
  hasFailedLeg: boolean;
  durationMs: number | null;
  timeoutMinutes?: number;
}

const AGGREGATE_PRIORITY: StatusBucket[] = [
  "failed",
  "running",
  "cancelled",
  "queued",
  "blocked",
  "success",
  "skipped",
];

function emptyCounts(): Record<StatusBucket, number> {
  return {
    failed: 0,
    running: 0,
    cancelled: 0,
    queued: 0,
    blocked: 0,
    success: 0,
    skipped: 0,
  };
}

function representativeState(legs: JobLeg[]): {
  state: string;
  bucket: StatusBucket;
} {
  for (const bucket of AGGREGATE_PRIORITY) {
    const match = legs.find((leg) => leg.bucket === bucket);
    if (match) return { state: match.state, bucket };
  }
  return { state: legs[0]?.state ?? "queued", bucket: "queued" };
}

export function groupJobs(
  jobs: Job[],
  executing?: string[],
  timings?: Timings,
  now = Date.now(),
): {
  groups: GroupNode[];
  jobToGroup: Map<string, string>;
} {
  const execSet = new Set(executing ?? []);
  const buckets = new Map<string, JobLeg[]>();
  const meta = new Map<
    string,
    { baseName: string; workflow?: string; firstIndex: number }
  >();

  jobs.forEach((job, index) => {
    const { baseName } = parseJobIdentity(job.id);
    const key = `${job.workflow ?? ""}\0${baseName}`;
    const state = execSet.has(job.id) ? "running" : (job.state ?? "queued");
    const timing = timings?.[index] ?? timings?.[job.id];
    const matrixEntries = Object.entries(job.matrix ?? {}).map(
      ([k, v]) => [k, formatMatrixValue(v)] as [string, string],
    );
    const leg: JobLeg = {
      job,
      index,
      state,
      bucket: statusBucket(state),
      label:
        matrixEntries.length > 0
          ? formatMatrixSummary(job.matrix, job.id)
          : job.id,
      timing,
      durationMs: durationMs(timing, now),
      matrixEntries,
    };
    const existing = buckets.get(key);
    if (existing) {
      existing.push(leg);
    } else {
      buckets.set(key, [leg]);
      meta.set(key, { baseName, workflow: job.workflow, firstIndex: index });
    }
  });

  const jobToGroup = new Map<string, string>();
  const rawEntries = Array.from(buckets.entries()).sort(
    (a, b) =>
      (meta.get(a[0])?.firstIndex ?? 0) - (meta.get(b[0])?.firstIndex ?? 0),
  );

  for (const [key, legs] of rawEntries) {
    for (const leg of legs) {
      jobToGroup.set(leg.job.id, key);
    }
  }

  const groups: GroupNode[] = rawEntries.map(([key, legs]) => {
    const info = meta.get(key)!;
    const isMatrix = legs.length > 1;
    const counts = emptyCounts();
    const dims = new Set<string>();
    const runners = new Set<string>();
    let maxDuration: number | null = null;

    for (const leg of legs) {
      counts[leg.bucket] += 1;
      runners.add(leg.job.runner);
      for (const [dk] of leg.matrixEntries) dims.add(dk);
      if (leg.durationMs !== null) {
        maxDuration = Math.max(maxDuration ?? 0, leg.durationMs);
      }
      if (isMatrix && leg.matrixEntries.length === 0) {
        const { legIndex } = parseJobIdentity(leg.job.id);
        leg.label = legIndex !== null ? `Leg ${legIndex + 1}` : leg.job.id;
      }
    }

    const rep = representativeState(legs);
    const needSet = new Set<string>();
    for (const leg of legs) {
      for (const needId of leg.job.needs) {
        const targetGroup = jobToGroup.get(needId);
        if (targetGroup && targetGroup !== key) {
          needSet.add(targetGroup);
        }
      }
    }

    const runnerSummary =
      runners.size === 1 ? Array.from(runners)[0] : `${runners.size} runners`;

    return {
      id: key,
      label: info.baseName,
      workflow: info.workflow,
      isMatrix,
      legs,
      dimensionKeys: Array.from(dims),
      runnerSummary,
      state: rep.state,
      bucket: rep.bucket,
      counts,
      needs: Array.from(needSet),
      hasFailedLeg: counts.failed > 0,
      durationMs: maxDuration,
      timeoutMinutes: legs[0]?.job.timeout_minutes,
    };
  });

  return { groups, jobToGroup };
}

export interface StageColumn {
  stage: number;
  x: number;
  width: number;
  jobCount: number;
  groupCount: number;
}

export interface PositionedNode {
  group: GroupNode;
  stage: number;
  order: number;
  x: number;
  y: number;
  width: number;
  height: number;
  expanded: boolean;
}

export interface RoutedEdge {
  key: string;
  sourceId: string;
  targetId: string;
  path: string;
  startX: number;
  startY: number;
  endX: number;
  endY: number;
  waypoints?: Array<{ x: number; y: number }>;
  isSkip: boolean;
  skipSide?: "top" | "bottom";
  lane: number;
  targetBucket: StatusBucket;
  sourceBucket: StatusBucket;
}

export interface GraphLayout {
  nodes: PositionedNode[];
  nodeMap: Map<string, PositionedNode>;
  edges: RoutedEdge[];
  stages: StageColumn[];
  graphWidth: number;
  graphHeight: number;
  headerHeight: number;
  skipGutter: number;
}

export const CARD_WIDTH = 228;
export const COLUMN_STRIDE = 312;
export const ROW_GAP = 16;
export const DUMMY_HEIGHT = 18;
export const DUMMY_GAP = 10;
export const COMPONENT_GAP = 28;
export const SINGLE_HEIGHT = 58;
export const MATRIX_HEADER_HEIGHT = 90;
export const MATRIX_LEG_HEIGHT = 32;
export const MATRIX_FOOTER_PAD = 8;
export const STAGE_HEADER_HEIGHT = 26;
export const SKIP_LANE_STEP = 16;
export const CANVAS_PAD_X = 36;
export const CANVAS_PAD_TOP = 16;
export const CANVAS_PAD_BOTTOM = 24;

export function nodeHeight(group: GroupNode, expanded: boolean): number {
  if (!group.isMatrix) return SINGLE_HEIGHT;
  if (!expanded) return MATRIX_HEADER_HEIGHT;
  return (
    MATRIX_HEADER_HEIGHT +
    group.legs.length * MATRIX_LEG_HEIGHT +
    MATRIX_FOOTER_PAD
  );
}

interface LayoutItem {
  id: string;
  stage: number;
  height: number;
  portOffset: number;
  isDummy: boolean;
  group?: GroupNode;
  expanded: boolean;
  originalOrder: number;
  y: number;
}

interface UnitEdge {
  from: string;
  to: string;
}

function itemGap(a: LayoutItem, b: LayoutItem): number {
  return a.isDummy || b.isDummy ? DUMMY_GAP : ROW_GAP;
}

function medianOf(values: number[]): number {
  const sorted = [...values].sort((a, b) => a - b);
  const mid = Math.floor(sorted.length / 2);
  if (sorted.length % 2 === 1) return sorted[mid];
  return (sorted[mid - 1] + sorted[mid]) / 2;
}

function averageOf(values: number[]): number {
  return values.reduce((sum, v) => sum + v, 0) / values.length;
}

// Exact inversion count between two adjacent layers for unit-span edges.
function countLayerPairCrossings(
  leftLayer: LayoutItem[],
  rightLayer: LayoutItem[],
  adjRight: Map<string, string[]>,
): number {
  const rightPos = new Map<string, number>();
  rightLayer.forEach((item, idx) => rightPos.set(item.id, idx));

  const pairs: Array<[number, number]> = [];
  leftLayer.forEach((item, li) => {
    const targets = adjRight.get(item.id);
    if (!targets) return;
    for (const tid of targets) {
      const ri = rightPos.get(tid);
      if (ri !== undefined) pairs.push([li, ri]);
    }
  });

  // Sort by left index ascending, then right index ascending.
  pairs.sort((a, b) => a[0] - b[0] || a[1] - b[1]);
  let crossings = 0;
  for (let i = 0; i < pairs.length; i++) {
    for (let j = i + 1; j < pairs.length; j++) {
      if (pairs[j][0] > pairs[i][0] && pairs[j][1] < pairs[i][1]) {
        crossings += 1;
      }
    }
  }
  return crossings;
}

function countTotalCrossings(
  layers: LayoutItem[][],
  adjRight: Map<string, string[]>,
): number {
  let total = 0;
  for (let s = 0; s < layers.length - 1; s++) {
    total += countLayerPairCrossings(layers[s], layers[s + 1], adjRight);
  }
  return total;
}

function localSwapCrossings(
  layers: LayoutItem[][],
  stage: number,
  adjRight: Map<string, string[]>,
): number {
  let c = 0;
  if (stage > 0) {
    c += countLayerPairCrossings(layers[stage - 1], layers[stage], adjRight);
  }
  if (stage < layers.length - 1) {
    c += countLayerPairCrossings(layers[stage], layers[stage + 1], adjRight);
  }
  return c;
}

function transposePass(
  layers: LayoutItem[][],
  adjRight: Map<string, string[]>,
): void {
  let improved = true;
  while (improved) {
    improved = false;
    for (let s = 0; s < layers.length; s++) {
      const layer = layers[s];
      for (let i = 0; i < layer.length - 1; i++) {
        const before = localSwapCrossings(layers, s, adjRight);
        const tmp = layer[i];
        layer[i] = layer[i + 1];
        layer[i + 1] = tmp;
        const after = localSwapCrossings(layers, s, adjRight);
        if (after < before) {
          improved = true;
        } else {
          // Revert swap if it did not strictly improve crossings.
          layer[i + 1] = layer[i];
          layer[i] = tmp;
        }
      }
    }
  }
}

// Monotonic collision-free layer packing with gentle block centering toward desired Y.
function packLayer(layer: LayoutItem[], desiredYs: number[]): void {
  if (layer.length === 0) return;

  // Initial monotonic pass from desired positions.
  const placed = new Array<number>(layer.length);
  placed[0] = desiredYs[0];
  for (let i = 1; i < layer.length; i++) {
    const minNext =
      placed[i - 1] + layer[i - 1].height + itemGap(layer[i - 1], layer[i]);
    placed[i] = Math.max(desiredYs[i], minNext);
  }

  // Group tightly packed adjacent items into blocks and shift each block toward mean desired delta.
  let blockStart = 0;
  while (blockStart < layer.length) {
    let blockEnd = blockStart;
    while (blockEnd + 1 < layer.length) {
      const minGap = itemGap(layer[blockEnd], layer[blockEnd + 1]);
      if (
        Math.abs(
          placed[blockEnd + 1] -
            (placed[blockEnd] + layer[blockEnd].height + minGap),
        ) < 0.5
      ) {
        blockEnd += 1;
      } else {
        break;
      }
    }
    let deltaSum = 0;
    for (let i = blockStart; i <= blockEnd; i++) {
      deltaSum += desiredYs[i] - placed[i];
    }
    let shift = deltaSum / (blockEnd - blockStart + 1);
    if (shift < 0 && blockStart > 0) {
      const floorY =
        placed[blockStart - 1] +
        layer[blockStart - 1].height +
        itemGap(layer[blockStart - 1], layer[blockStart]);
      shift = Math.max(shift, floorY - placed[blockStart]);
    }
    if (shift > 0 && blockEnd + 1 < layer.length) {
      const ceilY =
        placed[blockEnd + 1] -
        itemGap(layer[blockEnd], layer[blockEnd + 1]) -
        layer[blockEnd].height;
      shift = Math.min(shift, ceilY - placed[blockEnd]);
    }
    for (let i = blockStart; i <= blockEnd; i++) {
      placed[i] += shift;
    }
    blockStart = blockEnd + 1;
  }

  // Final strict top-to-bottom gap enforcement.
  layer[0].y = placed[0];
  for (let i = 1; i < layer.length; i++) {
    const minNext =
      layer[i - 1].y + layer[i - 1].height + itemGap(layer[i - 1], layer[i]);
    layer[i].y = Math.max(placed[i], minNext);
  }
}

function segmentSpline(x1: number, y1: number, x2: number, y2: number): string {
  if (Math.abs(y1 - y2) < 0.5) return `L${x2} ${y2}`;
  const midX = (x1 + x2) / 2;
  return `C${midX} ${y1}, ${midX} ${y2}, ${x2} ${y2}`;
}

export function layoutGraph(
  groups: GroupNode[],
  expandedIds: Set<string>,
): GraphLayout {
  if (groups.length === 0) {
    return {
      nodes: [],
      nodeMap: new Map(),
      edges: [],
      stages: [],
      graphWidth: 400,
      graphHeight: 160,
      headerHeight: STAGE_HEADER_HEIGHT,
      skipGutter: 0,
    };
  }

  const byId = new Map(groups.map((g) => [g.id, g]));
  const originalOrderMap = new Map(groups.map((g, idx) => [g.id, idx]));

  // Phase 1a: Global ASAP longest-path topological staging (handles arbitrary order & cycles).
  const stageOf = new Map<string, number>();
  const visiting = new Set<string>();
  function computeStage(id: string): number {
    const cached = stageOf.get(id);
    if (cached !== undefined) return cached;
    if (visiting.has(id)) return 0;
    visiting.add(id);
    const group = byId.get(id);
    let stage = 0;
    if (group) {
      for (const needId of group.needs) {
        if (byId.has(needId)) {
          stage = Math.max(stage, computeStage(needId) + 1);
        }
      }
    }
    visiting.delete(id);
    stageOf.set(id, stage);
    return stage;
  }

  let maxStage = 0;
  for (const g of groups) {
    maxStage = Math.max(maxStage, computeStage(g.id));
  }

  // Phase 0: Weakly connected component decomposition (undirected BFS over needs).
  const undirected = new Map<string, Set<string>>();
  for (const g of groups) undirected.set(g.id, new Set());
  for (const g of groups) {
    for (const needId of g.needs) {
      if (!byId.has(needId)) continue;
      undirected.get(g.id)?.add(needId);
      undirected.get(needId)?.add(g.id);
    }
  }

  const visitedComp = new Set<string>();
  const components: GroupNode[][] = [];
  for (const g of groups) {
    if (visitedComp.has(g.id)) continue;
    const comp: GroupNode[] = [];
    const queue = [g.id];
    visitedComp.add(g.id);
    while (queue.length > 0) {
      const cur = queue.shift()!;
      const node = byId.get(cur);
      if (node) comp.push(node);
      for (const nbr of undirected.get(cur) ?? []) {
        if (!visitedComp.has(nbr)) {
          visitedComp.add(nbr);
          queue.push(nbr);
        }
      }
    }
    components.push(comp);
  }

  // Largest primary pipeline first; break ties by earliest YAML appearance.
  components.sort((a, b) => {
    if (b.length !== a.length) return b.length - a.length;
    const firstA = Math.min(...a.map((g) => originalOrderMap.get(g.id) ?? 0));
    const firstB = Math.min(...b.map((g) => originalOrderMap.get(g.id) ?? 0));
    return firstA - firstB;
  });

  const nodes: PositionedNode[] = [];
  const nodeMap = new Map<string, PositionedNode>();
  const edges: RoutedEdge[] = [];
  const topOffset = CANVAS_PAD_TOP + STAGE_HEADER_HEIGHT + 12;
  let componentY = topOffset;
  let skipCorridorCount = 0;

  // Lay out each connected component independently into clean horizontal swimlanes.
  for (const comp of components) {
    const compIds = new Set(comp.map((g) => g.id));
    const itemById = new Map<string, LayoutItem>();
    const layers: LayoutItem[][] = Array.from(
      { length: maxStage + 1 },
      () => [],
    );

    const minStage = Math.min(...comp.map((g) => stageOf.get(g.id) ?? 0));
    const compMaxStage = Math.max(...comp.map((g) => stageOf.get(g.id) ?? 0));

    for (const g of comp) {
      const s = stageOf.get(g.id) ?? 0;
      const expanded = g.isMatrix && expandedIds.has(g.id);
      const height = nodeHeight(g, expanded);
      const item: LayoutItem = {
        id: g.id,
        stage: s,
        height,
        portOffset: g.isMatrix ? MATRIX_HEADER_HEIGHT / 2 : height / 2,
        isDummy: false,
        group: g,
        expanded,
        originalOrder: originalOrderMap.get(g.id) ?? 0,
        y: 0,
      };
      itemById.set(item.id, item);
      layers[s].push(item);
    }

    // Phase 1b: Insert virtual dummy nodes along multi-stage edges to reserve corridors.
    const unitEdges: UnitEdge[] = [];
    const edgeChains = new Map<string, LayoutItem[]>();
    let dummySeq = 0;

    for (const target of comp) {
      const ts = stageOf.get(target.id) ?? 0;
      for (const needId of target.needs) {
        if (!compIds.has(needId)) continue;
        const ss = stageOf.get(needId) ?? 0;
        if (ts <= ss) continue;
        const edgeKey = `${needId}\u2192${target.id}`;
        if (ts - ss === 1) {
          unitEdges.push({ from: needId, to: target.id });
        } else {
          const dummies: LayoutItem[] = [];
          let prevId = needId;
          for (let s = ss + 1; s < ts; s++) {
            const dummyId = `__dummy_${dummySeq++}`;
            const dummy: LayoutItem = {
              id: dummyId,
              stage: s,
              height: DUMMY_HEIGHT,
              portOffset: DUMMY_HEIGHT / 2,
              isDummy: true,
              expanded: false,
              originalOrder: 100_000 + dummySeq,
              y: 0,
            };
            itemById.set(dummyId, dummy);
            layers[s].push(dummy);
            dummies.push(dummy);
            unitEdges.push({ from: prevId, to: dummyId });
            prevId = dummyId;
          }
          unitEdges.push({ from: prevId, to: target.id });
          edgeChains.set(edgeKey, dummies);
        }
      }
    }

    const adjRight = new Map<string, string[]>();
    const adjLeft = new Map<string, string[]>();
    for (const e of unitEdges) {
      const r = adjRight.get(e.from);
      if (r) r.push(e.to);
      else adjRight.set(e.from, [e.to]);
      const l = adjLeft.get(e.to);
      if (l) l.push(e.from);
      else adjLeft.set(e.to, [e.from]);
    }

    // Phase 2: 4-pass bidirectional median/barycenter crossing minimization + transpose.
    let bestLayers = layers.map((l) => [...l]);
    let bestCrossings = countTotalCrossings(layers, adjRight);

    const sortLayerByNeighbors = (
      s: number,
      neighborMap: Map<string, string[]>,
      refStage: number,
    ) => {
      const refPos = new Map<string, number>();
      layers[refStage].forEach((item, idx) => refPos.set(item.id, idx));
      const curPos = new Map<string, number>();
      layers[s].forEach((item, idx) => curPos.set(item.id, idx));

      layers[s].sort((a, b) => {
        const score = (item: LayoutItem) => {
          const vals = (neighborMap.get(item.id) ?? [])
            .map((id) => refPos.get(id))
            .filter((p): p is number => p !== undefined);
          if (vals.length === 0)
            return {
              med: curPos.get(item.id) ?? 0,
              avg: curPos.get(item.id) ?? 0,
            };
          return { med: medianOf(vals), avg: averageOf(vals) };
        };
        const sa = score(a);
        const sb = score(b);
        return (
          sa.med - sb.med ||
          sa.avg - sb.avg ||
          (curPos.get(a.id) ?? 0) - (curPos.get(b.id) ?? 0) ||
          a.originalOrder - b.originalOrder
        );
      });
    };

    const snapshotIfBetter = () => {
      const c = countTotalCrossings(layers, adjRight);
      if (c < bestCrossings) {
        bestCrossings = c;
        bestLayers = layers.map((l) => [...l]);
      }
    };

    for (let pass = 0; pass < 4; pass++) {
      for (let s = minStage + 1; s <= compMaxStage; s++) {
        sortLayerByNeighbors(s, adjLeft, s - 1);
      }
      transposePass(layers, adjRight);
      snapshotIfBetter();

      for (let s = compMaxStage - 1; s >= minStage; s--) {
        sortLayerByNeighbors(s, adjRight, s + 1);
      }
      transposePass(layers, adjRight);
      snapshotIfBetter();

      if (bestCrossings === 0) break;
    }

    // Use the lowest-crossing ordering.
    for (let s = 0; s <= maxStage; s++) {
      layers[s] = bestLayers[s];
    }

    // Phase 3: Horizontal-alignment coordinate assignment (Brandes-Kopf-inspired relaxation).
    for (let s = minStage; s <= compMaxStage; s++) {
      let y = 0;
      const layer = layers[s];
      layer.forEach((item, idx) => {
        item.y = y;
        if (idx < layer.length - 1) {
          y += item.height + itemGap(item, layer[idx + 1]);
        }
      });
    }

    const relaxLayer = (s: number, neighborMap: Map<string, string[]>) => {
      const layer = layers[s];
      if (layer.length === 0) return;
      const desiredYs = layer.map((item) => {
        const nbrs = (neighborMap.get(item.id) ?? [])
          .map((id) => itemById.get(id))
          .filter((n): n is LayoutItem => Boolean(n));
        if (nbrs.length === 0) return item.y;
        const avgPortY = averageOf(nbrs.map((n) => n.y + n.portOffset));
        return avgPortY - item.portOffset;
      });
      packLayer(layer, desiredYs);
    };

    for (let pass = 0; pass < 2; pass++) {
      for (let s = minStage + 1; s <= compMaxStage; s++) {
        relaxLayer(s, adjLeft);
      }
      for (let s = compMaxStage - 1; s >= minStage; s--) {
        relaxLayer(s, adjRight);
      }
    }

    // Normalize component vertical bounds to start at y = 0, then offset to swimlane Y.
    const allItems = layers.flat();
    const minY = Math.min(...allItems.map((it) => it.y));
    const maxY = Math.max(...allItems.map((it) => it.y + it.height));
    const compHeight = maxY - minY;
    const compMidY = componentY + compHeight / 2;

    for (const item of allItems) {
      item.y = item.y - minY + componentY;
      if (!item.isDummy && item.group) {
        const node: PositionedNode = {
          group: item.group,
          stage: item.stage,
          order: layers[item.stage].indexOf(item),
          x: CANVAS_PAD_X + item.stage * COLUMN_STRIDE,
          y: item.y,
          width: CARD_WIDTH,
          height: item.height,
          expanded: item.expanded,
        };
        nodes.push(node);
        nodeMap.set(item.id, node);
      }
    }

    // Phase 4: Monotonic cubic-spline routing through virtual dummy corridors.
    for (const target of comp) {
      const endNode = nodeMap.get(target.id);
      if (!endNode) continue;
      const endItem = itemById.get(target.id)!;
      for (const needId of target.needs) {
        const startNode = nodeMap.get(needId);
        if (!startNode) continue;
        const startItem = itemById.get(needId)!;
        const edgeKey = `${needId}\u2192${target.id}`;
        const startX = startNode.x + startNode.width;
        const startY = startItem.y + startItem.portOffset;
        const endX = endNode.x;
        const endY = endItem.y + endItem.portOffset;
        const dummies = edgeChains.get(edgeKey);

        if (!dummies || dummies.length === 0) {
          edges.push({
            key: edgeKey,
            sourceId: needId,
            targetId: target.id,
            path: `M${startX} ${startY} ${segmentSpline(startX, startY, endX, endY)}`,
            startX,
            startY,
            endX,
            endY,
            isSkip: false,
            lane: 0,
            sourceBucket: startNode.group.bucket,
            targetBucket: endNode.group.bucket,
          });
        } else {
          const waypoints: Array<{ x: number; y: number }> = [];
          let path = `M${startX} ${startY}`;
          let prevX = startX;
          let prevY = startY;
          let sumY = 0;

          for (const d of dummies) {
            const dx = CANVAS_PAD_X + d.stage * COLUMN_STRIDE;
            const dy = d.y + d.portOffset;
            path += ` ${segmentSpline(prevX, prevY, dx, dy)}`;
            path += ` L${dx + CARD_WIDTH} ${dy}`;
            waypoints.push({ x: dx, y: dy }, { x: dx + CARD_WIDTH, y: dy });
            prevX = dx + CARD_WIDTH;
            prevY = dy;
            sumY += dy;
          }
          path += ` ${segmentSpline(prevX, prevY, endX, endY)}`;
          const avgCorridorY = sumY / dummies.length;
          const skipSide: "top" | "bottom" =
            avgCorridorY < compMidY ? "top" : "bottom";

          edges.push({
            key: edgeKey,
            sourceId: needId,
            targetId: target.id,
            path,
            startX,
            startY,
            endX,
            endY,
            waypoints,
            isSkip: true,
            skipSide,
            lane: skipCorridorCount++,
            sourceBucket: startNode.group.bucket,
            targetBucket: endNode.group.bucket,
          });
        }
      }
    }

    componentY += compHeight + COMPONENT_GAP;
  }

  // Build global stage column headers.
  const stages: StageColumn[] = [];
  for (let s = 0; s <= maxStage; s++) {
    const colNodes = nodes.filter((n) => n.stage === s);
    stages.push({
      stage: s,
      x: CANVAS_PAD_X + s * COLUMN_STRIDE,
      width: CARD_WIDTH,
      jobCount: colNodes.reduce((sum, n) => sum + n.group.legs.length, 0),
      groupCount: colNodes.length,
    });
  }

  const graphWidth = CANVAS_PAD_X * 2 + maxStage * COLUMN_STRIDE + CARD_WIDTH;
  const nodesBottom =
    nodes.length > 0
      ? Math.max(...nodes.map((n) => n.y + n.height))
      : topOffset + SINGLE_HEIGHT;
  const graphHeight = nodesBottom + CANVAS_PAD_BOTTOM;

  return {
    nodes,
    nodeMap,
    edges,
    stages,
    graphWidth,
    graphHeight,
    headerHeight: STAGE_HEADER_HEIGHT,
    skipGutter: skipCorridorCount > 0 ? DUMMY_HEIGHT : 0,
  };
}

export function computeLineage(
  groups: GroupNode[],
  activeGroupId: string | null,
): {
  nodeIds: Set<string>;
  edgeKeys: Set<string>;
  upstreamCount: number;
  downstreamCount: number;
} {
  if (!activeGroupId) {
    return {
      nodeIds: new Set(),
      edgeKeys: new Set(),
      upstreamCount: 0,
      downstreamCount: 0,
    };
  }
  const parents = new Map<string, string[]>();
  const children = new Map<string, string[]>();
  for (const g of groups) {
    parents.set(g.id, g.needs);
    for (const p of g.needs) {
      const list = children.get(p);
      if (list) list.push(g.id);
      else children.set(p, [g.id]);
    }
  }

  const upstream = new Set<string>();
  const edgeKeys = new Set<string>();
  const upQueue = [activeGroupId];
  while (upQueue.length > 0) {
    const cur = upQueue.shift()!;
    for (const p of parents.get(cur) ?? []) {
      edgeKeys.add(`${p}\u2192${cur}`);
      if (!upstream.has(p) && p !== activeGroupId) {
        upstream.add(p);
        upQueue.push(p);
      }
    }
  }

  const downstream = new Set<string>();
  const downQueue = [activeGroupId];
  while (downQueue.length > 0) {
    const cur = downQueue.shift()!;
    for (const c of children.get(cur) ?? []) {
      edgeKeys.add(`${cur}\u2192${c}`);
      if (!downstream.has(c) && c !== activeGroupId) {
        downstream.add(c);
        downQueue.push(c);
      }
    }
  }

  const nodeIds = new Set<string>([activeGroupId, ...upstream, ...downstream]);
  return {
    nodeIds,
    edgeKeys,
    upstreamCount: upstream.size,
    downstreamCount: downstream.size,
  };
}

export function computeCriticalPath(groups: GroupNode[]): {
  nodeIds: Set<string>;
  jobIds: Set<string>;
  edgeKeys: Set<string>;
  totalMs: number | null;
} {
  if (groups.length === 0) {
    return {
      nodeIds: new Set(),
      jobIds: new Set(),
      edgeKeys: new Set(),
      totalMs: null,
    };
  }
  const hasRealTimings = groups.some((g) => g.durationMs !== null);
  const byId = new Map(groups.map((g) => [g.id, g]));
  const weight = (g: GroupNode) => {
    if (hasRealTimings) return Math.max(1, g.durationMs ?? 1);
    return Math.max(1, g.timeoutMinutes ?? 1);
  };

  const bestCost = new Map<string, number>();
  const bestPrev = new Map<string, string | null>();
  const visiting = new Set<string>();

  function solve(id: string): number {
    const cached = bestCost.get(id);
    if (cached !== undefined) return cached;
    if (visiting.has(id)) return 0;
    visiting.add(id);
    const group = byId.get(id);
    if (!group) {
      visiting.delete(id);
      return 0;
    }
    let maxParent = 0;
    let prev: string | null = null;
    for (const nid of group.needs) {
      if (!byId.has(nid)) continue;
      const cost = solve(nid);
      if (cost >= maxParent) {
        maxParent = cost;
        prev = nid;
      }
    }
    visiting.delete(id);
    const total = maxParent + weight(group);
    bestCost.set(id, total);
    bestPrev.set(id, prev);
    return total;
  }

  let endId = groups[0].id;
  let endCost = -1;
  for (const g of groups) {
    const c = solve(g.id);
    if (c > endCost) {
      endCost = c;
      endId = g.id;
    }
  }

  const nodeIds = new Set<string>();
  const jobIds = new Set<string>();
  const edgeKeys = new Set<string>();
  let cur: string | null = endId;
  while (cur) {
    nodeIds.add(cur);
    const group = byId.get(cur);
    if (group) {
      if (!group.isMatrix) {
        if (group.legs[0]) jobIds.add(group.legs[0].job.id);
      } else {
        const timedLegs = group.legs.filter((l) => l.durationMs !== null);
        const bottleneck =
          timedLegs.length > 0
            ? timedLegs.reduce((best, l) =>
                (l.durationMs ?? -1) > (best.durationMs ?? -1) ? l : best,
              )
            : (group.legs.find(
                (l) => l.bucket === "failed" || l.bucket === "running",
              ) ?? group.legs[0]);
        if (bottleneck) jobIds.add(bottleneck.job.id);
      }
    }
    const prev: string | null = bestPrev.get(cur) ?? null;
    if (prev) edgeKeys.add(`${prev}\u2192${cur}`);
    cur = prev;
  }

  return {
    nodeIds,
    jobIds,
    edgeKeys,
    totalMs: hasRealTimings ? endCost : null,
  };
}

export interface TimelineRow {
  job: Job;
  groupId: string;
  label: string;
  stage: number;
  state: string;
  bucket: StatusBucket;
  startMs: number;
  endMs: number;
  durationMs: number | null;
  onCriticalPath: boolean;
  isStagedEstimate: boolean;
}

export function computeTimeline(
  jobs: Job[],
  groups: GroupNode[],
  layout: GraphLayout,
  criticalJobIds: Set<string>,
  executing?: string[],
  timings?: Timings,
  now = Date.now(),
): {
  rows: TimelineRow[];
  totalSpanMs: number;
  isEstimated: boolean;
} {
  const execSet = new Set(executing ?? []);
  const jobToGroup = new Map<string, GroupNode>();
  for (const g of groups) {
    for (const leg of g.legs) {
      jobToGroup.set(leg.job.id, g);
    }
  }

  const timedEntries = jobs
    .map((job, index) => ({
      job,
      timing: timings?.[index] ?? timings?.[job.id],
    }))
    .filter((entry) => entry.timing !== undefined);

  if (timedEntries.length > 0) {
    const origin = Math.min(...timedEntries.map((e) => e.timing!.started_ms));
    let maxEnd = 1000;
    const rows: TimelineRow[] = jobs.map((job, index) => {
      const group = jobToGroup.get(job.id);
      const pos = group ? layout.nodeMap.get(group.id) : undefined;
      const timing = timings?.[index] ?? timings?.[job.id];
      const state = execSet.has(job.id) ? "running" : (job.state ?? "queued");
      const startMs = timing ? Math.max(0, timing.started_ms - origin) : 0;
      const dur = durationMs(timing, now);
      const endMs = dur !== null ? startMs + dur : startMs;
      maxEnd = Math.max(maxEnd, endMs);
      const { baseName } = parseJobIdentity(job.id);
      const legSummary =
        group?.isMatrix && Object.keys(job.matrix ?? {}).length > 0
          ? `${baseName} (${formatMatrixSummary(job.matrix, job.id)})`
          : group?.isMatrix
            ? job.id
            : baseName;

      return {
        job,
        groupId: group?.id ?? job.id,
        label: legSummary,
        stage: pos?.stage ?? 0,
        state,
        bucket: statusBucket(state),
        startMs,
        endMs,
        durationMs: dur,
        onCriticalPath: criticalJobIds.has(job.id),
        isStagedEstimate: !timing,
      };
    });

    rows.sort(
      (a, b) =>
        (a.isStagedEstimate ? 1 : 0) - (b.isStagedEstimate ? 1 : 0) ||
        a.startMs - b.startMs ||
        a.stage - b.stage,
    );
    return { rows, totalSpanMs: maxEnd, isEstimated: false };
  }

  // Without live timings, render an evenly scaled staged dependency waterfall.
  const maxStage = Math.max(0, ...layout.stages.map((s) => s.stage));
  const stageSlot = 1000;
  const rows: TimelineRow[] = jobs.map((job) => {
    const group = jobToGroup.get(job.id);
    const pos = group ? layout.nodeMap.get(group.id) : undefined;
    const stage = pos?.stage ?? 0;
    const state = execSet.has(job.id) ? "running" : (job.state ?? "queued");
    const { baseName } = parseJobIdentity(job.id);
    const legSummary =
      group?.isMatrix && Object.keys(job.matrix ?? {}).length > 0
        ? `${baseName} (${formatMatrixSummary(job.matrix, job.id)})`
        : group?.isMatrix
          ? job.id
          : baseName;
    return {
      job,
      groupId: group?.id ?? job.id,
      label: legSummary,
      stage,
      state,
      bucket: statusBucket(state),
      startMs: stage * stageSlot,
      endMs: (stage + 1) * stageSlot,
      durationMs: null,
      onCriticalPath: criticalJobIds.has(job.id),
      isStagedEstimate: true,
    };
  });

  rows.sort((a, b) => a.stage - b.stage || a.label.localeCompare(b.label));
  return {
    rows,
    totalSpanMs: (maxStage + 1) * stageSlot,
    isEstimated: true,
  };
}
