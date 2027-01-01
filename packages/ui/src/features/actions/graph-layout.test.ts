import { describe, expect, it } from "vitest";
import {
  computeCriticalPath,
  computeLineage,
  computeTimeline,
  groupJobs,
  layoutGraph,
  type Job,
  type Timings,
} from "./graph-layout";

const sampleJobs: Job[] = [
  {
    id: "lint[0]",
    workflow: ".github/workflows/ci.yml",
    state: "success",
    runner: "ubuntu-latest",
    needs: [],
    matrix: {},
  },
  {
    id: "security-audit[0]",
    workflow: ".github/workflows/ci.yml",
    state: "success",
    runner: "ubuntu-latest",
    needs: [],
    matrix: {},
  },
  {
    id: "build[0]",
    workflow: ".github/workflows/ci.yml",
    state: "success",
    runner: "ubuntu-latest",
    needs: ["lint[0]"],
    matrix: { target: "linux-x86_64" },
  },
  {
    id: "build[1]",
    workflow: ".github/workflows/ci.yml",
    state: "failure",
    runner: "ubuntu-latest",
    needs: ["lint[0]"],
    matrix: { target: "linux-aarch64" },
  },
  {
    id: "build[2]",
    workflow: ".github/workflows/ci.yml",
    state: "success",
    runner: "macos-14",
    needs: ["lint[0]"],
    matrix: { target: "macos-aarch64" },
  },
  {
    id: "release-gate[0]",
    workflow: ".github/workflows/ci.yml",
    state: "blocked",
    runner: "ubuntu-latest",
    needs: ["build[0]", "build[1]", "build[2]", "security-audit[0]"],
    matrix: {},
  },
];

describe("actions graph layout", () => {
  it("groups multi-leg matrix jobs and cleans [0] noise on single jobs", () => {
    const { groups } = groupJobs(sampleJobs);
    expect(groups).toHaveLength(4);

    const lint = groups.find((g) => g.label === "lint")!;
    expect(lint.isMatrix).toBe(false);
    expect(lint.state).toBe("success");

    const build = groups.find((g) => g.label === "build")!;
    expect(build.isMatrix).toBe(true);
    expect(build.legs).toHaveLength(3);
    expect(build.hasFailedLeg).toBe(true);
    expect(build.bucket).toBe("failed");
    expect(build.counts.success).toBe(2);
    expect(build.counts.failed).toBe(1);
    expect(build.dimensionKeys).toEqual(["target"]);
    expect(build.legs[0].label).toBe("linux-x86_64");
  });

  it("assigns distinct skip-edge lanes and aligns stages topologically", () => {
    const jobs: Job[] = [
      ...sampleJobs,
      {
        id: "final-audit[0]",
        workflow: ".github/workflows/ci.yml",
        state: "queued",
        runner: "ubuntu-latest",
        needs: ["lint[0]", "security-audit[0]", "release-gate[0]"],
      },
    ];
    const { groups } = groupJobs(jobs);
    const layout = layoutGraph(groups, new Set());
    expect(layout.stages).toHaveLength(4);

    const skips = layout.edges.filter((e) => e.isSkip);
    expect(skips.length).toBeGreaterThanOrEqual(2);
    expect(skips.some((e) => e.skipSide === "bottom")).toBe(true);
    const lanes = skips.map((e) => `${e.skipSide}:${e.lane}`);
    expect(new Set(lanes).size).toBe(skips.length);
  });

  it("computes full transitive upstream and downstream lineage", () => {
    const { groups } = groupJobs(sampleJobs);
    const build = groups.find((g) => g.label === "build")!;
    const lineage = computeLineage(groups, build.id);

    expect(lineage.upstreamCount).toBe(1);
    expect(lineage.downstreamCount).toBe(1);
    expect(lineage.nodeIds.size).toBe(3);
    expect(lineage.edgeKeys.size).toBe(2);
  });

  it("computes critical path weighted by real execution timings", () => {
    const timings: Timings = {
      0: { started_ms: 0, finished_ms: 45_000 }, // lint
      1: { started_ms: 0, finished_ms: 10_000 }, // security-audit
      2: { started_ms: 45_000, finished_ms: 90_000 }, // build[0] 45s
      3: { started_ms: 45_000, finished_ms: 120_000 }, // build[1] 75s
      4: { started_ms: 45_000, finished_ms: 100_000 }, // build[2] 55s
      5: { started_ms: 120_000, finished_ms: 150_000 }, // release-gate 30s
    };
    const { groups } = groupJobs(sampleJobs, undefined, timings);
    const critical = computeCriticalPath(groups);
    const labels = groups
      .filter((g) => critical.nodeIds.has(g.id))
      .map((g) => g.label);
    expect(labels).toEqual(["lint", "build", "release-gate"]);
    expect(Array.from(critical.jobIds).sort()).toEqual([
      "build[1]",
      "lint[0]",
      "release-gate[0]",
    ]);
    expect(critical.totalMs).toBe(150_000);
  });

  it("sorts untimed jobs after timed jobs in execution timeline", () => {
    const timings: Timings = {
      0: { started_ms: 0, finished_ms: 20_000 }, // lint
      2: { started_ms: 20_000, finished_ms: 80_000 }, // build[0]
      3: { started_ms: 20_000, finished_ms: 110_000 }, // build[1]
    };
    const { groups } = groupJobs(sampleJobs, undefined, timings);
    const layout = layoutGraph(groups, new Set());
    const critical = computeCriticalPath(groups);
    const timeline = computeTimeline(
      sampleJobs,
      groups,
      layout,
      critical.jobIds,
      undefined,
      timings,
    );
    expect(timeline.isEstimated).toBe(false);
    expect(timeline.rows.slice(0, 3).every((r) => !r.isStagedEstimate)).toBe(
      true,
    );
    expect(timeline.rows.slice(3).every((r) => r.isStagedEstimate)).toBe(true);
    expect(
      timeline.rows.filter((r) => r.onCriticalPath).map((r) => r.job.id),
    ).toEqual(["lint[0]", "build[1]", "release-gate[0]"]);
  });

  it("falls back to staged waterfall when no timings exist", () => {
    const { groups } = groupJobs(sampleJobs);
    const layout = layoutGraph(groups, new Set());
    const critical = computeCriticalPath(groups);
    const timeline = computeTimeline(
      sampleJobs,
      groups,
      layout,
      critical.jobIds,
    );
    expect(timeline.isEstimated).toBe(true);
    expect(timeline.rows).toHaveLength(sampleJobs.length);
    expect(timeline.totalSpanMs).toBe(3000);
  });

  function hasNodeOverlap(nodes: ReturnType<typeof layoutGraph>["nodes"]) {
    for (let i = 0; i < nodes.length; i++) {
      for (let j = i + 1; j < nodes.length; j++) {
        const a = nodes[i];
        const b = nodes[j];
        const overlapX = a.x < b.x + b.width && a.x + a.width > b.x;
        const overlapY = a.y < b.y + b.height && a.y + a.height > b.y;
        if (overlapX && overlapY) return true;
      }
    }
    return false;
  }

  function hasEdgeThroughCard(layout: ReturnType<typeof layoutGraph>) {
    for (const edge of layout.edges) {
      for (const wp of edge.waypoints ?? []) {
        for (const node of layout.nodes) {
          if (
            wp.x >= node.x &&
            wp.x <= node.x + node.width &&
            wp.y > node.y &&
            wp.y < node.y + node.height
          ) {
            return true;
          }
        }
      }
    }
    return false;
  }

  it("keeps linear chains perfectly level with zero overlaps", () => {
    const jobs: Job[] = [
      { id: "build[0]", state: "success", runner: "ubuntu-latest", needs: [] },
      {
        id: "verify[0]",
        state: "success",
        runner: "ubuntu-latest",
        needs: ["build[0]"],
      },
    ];
    const { groups } = groupJobs(jobs);
    const layout = layoutGraph(groups, new Set());
    expect(hasNodeOverlap(layout.nodes)).toBe(false);
    expect(layout.edges).toHaveLength(1);
    expect(layout.edges[0].startY).toBe(layout.edges[0].endY);
  });

  it("reorders reversed YAML roots cleanly and routes skip edges through corridors", () => {
    // security-audit intentionally appears BEFORE lint in YAML to test backward sweep.
    const jobs: Job[] = [
      {
        id: "security-audit[0]",
        state: "success",
        runner: "ubuntu-latest",
        needs: [],
      },
      { id: "lint[0]", state: "success", runner: "ubuntu-latest", needs: [] },
      {
        id: "build[0]",
        state: "success",
        runner: "ubuntu-latest",
        needs: ["lint[0]"],
        matrix: { target: "x86_64" },
      },
      {
        id: "build[1]",
        state: "failure",
        runner: "ubuntu-latest",
        needs: ["lint[0]"],
        matrix: { target: "aarch64" },
      },
      {
        id: "build[2]",
        state: "success",
        runner: "ubuntu-latest",
        needs: ["lint[0]"],
        matrix: { target: "musl" },
      },
      {
        id: "docs-check[0]",
        state: "skipped",
        runner: "ubuntu-latest",
        needs: ["lint[0]"],
      },
      {
        id: "test[0]",
        state: "success",
        runner: "ubuntu-latest",
        needs: ["build[0]", "build[1]", "build[2]"],
        matrix: { suite: "unit" },
      },
      {
        id: "test[1]",
        state: "running",
        runner: "ubuntu-latest",
        needs: ["build[0]", "build[1]", "build[2]"],
        matrix: { suite: "integration" },
      },
      {
        id: "bench-verify[0]",
        state: "blocked",
        runner: "ubuntu-latest",
        needs: ["build[0]", "build[1]", "build[2]"],
      },
      {
        id: "release-gate[0]",
        state: "blocked",
        runner: "ubuntu-latest",
        needs: [
          "security-audit[0]",
          "docs-check[0]",
          "test[0]",
          "test[1]",
          "bench-verify[0]",
        ],
      },
    ];
    const { groups } = groupJobs(jobs);
    const expanded = new Set(groups.filter((g) => g.isMatrix).map((g) => g.id));
    const layout = layoutGraph(groups, expanded);

    expect(hasNodeOverlap(layout.nodes)).toBe(false);
    expect(hasEdgeThroughCard(layout)).toBe(false);

    // Every multi-stage skip edge gets explicit intermediate waypoints outside cards.
    const skipEdges = layout.edges.filter((e) => e.isSkip);
    expect(skipEdges.length).toBeGreaterThanOrEqual(2);
    for (const edge of skipEdges) {
      expect((edge.waypoints ?? []).length).toBeGreaterThanOrEqual(2);
    }
  });

  it("separates disconnected monorepo sub-pipelines into horizontal swimlanes", () => {
    const jobs: Job[] = [
      { id: "checks[0]", state: "success", runner: "ubuntu-latest", needs: [] },
      {
        id: "browser[0]",
        state: "success",
        runner: "ubuntu-latest",
        needs: ["checks[0]"],
      },
      {
        id: "export[0]",
        state: "success",
        runner: "ubuntu-latest",
        needs: [],
      },
      {
        id: "restore[0]",
        state: "success",
        runner: "ubuntu-latest",
        needs: ["export[0]"],
      },
      {
        id: "witness[0]",
        state: "success",
        runner: "ubuntu-latest",
        needs: ["restore[0]"],
      },
      {
        id: "native[0]",
        state: "success",
        runner: "ubuntu-latest",
        needs: [],
      },
    ];
    const { groups } = groupJobs(jobs);
    const layout = layoutGraph(groups, new Set());
    expect(hasNodeOverlap(layout.nodes)).toBe(false);
    expect(hasEdgeThroughCard(layout)).toBe(false);

    // The 3-node component (export -> restore -> witness) appears first (top swimlane).
    const witness = layout.nodes.find((n) => n.group.label === "witness")!;
    const checks = layout.nodes.find((n) => n.group.label === "checks")!;
    const native = layout.nodes.find((n) => n.group.label === "native")!;
    expect(witness.y).toBeLessThan(checks.y);
    expect(checks.y).toBeLessThan(native.y);
    expect(witness.stage).toBe(2);
  });
});
