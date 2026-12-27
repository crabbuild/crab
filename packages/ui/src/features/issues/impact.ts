import type { Work } from "@/features/projects/model";

export type Edge = { blocker: number; blocked: number };
export interface Impact {
  nodes: Work[];
  edges: Edge[];
  ready: number[];
  partial: boolean;
}

// The server rejects cycles. Memoizing each suffix avoids enumerating all
// paths through a diamond. Break equal-length ties by issue number.
export function analyzeImpact(root: number, edges: Edge[]) {
  const before = new Map<number, number[]>(),
    after = new Map<number, number[]>();
  for (const { blocker, blocked } of edges) {
    if (!before.has(blocked)) before.set(blocked, []);
    if (!after.has(blocker)) after.set(blocker, []);
    before.get(blocked)!.push(blocker);
    after.get(blocker)!.push(blocked);
  }
  const levels = new Map([[root, 0]]);
  function trace(direction: Map<number, number[]>, sign: number) {
    const paths = new Map<number, number[]>();
    function longest(id: number): number[] {
      const saved = paths.get(id);
      if (saved) return saved;
      let best: number[] = [];
      for (const next of direction.get(id) ?? []) {
        const candidate = longest(next);
        if (
          candidate.length > best.length ||
          (candidate.length === best.length && next < best[0])
        )
          best = candidate;
      }
      const path = [id, ...best];
      paths.set(id, path);
      return path;
    }
    const chain = longest(root).slice(1);
    // A shared node belongs beyond all its predecessors, even if another
    // edge connects it directly to the root.
    for (const id of Array.from(paths.keys()).reverse()) {
      const depth = Math.abs(levels.get(id) ?? 0) + 1;
      for (const child of direction.get(id) ?? []) {
        if (Math.abs(levels.get(child) ?? 0) < depth)
          levels.set(child, sign * depth);
      }
    }
    return { chain, count: paths.size - 1 };
  }
  const upstream = trace(before, -1),
    downstream = trace(after, 1);
  const chain = [...upstream.chain.reverse(), root, ...downstream.chain];
  return {
    chain,
    levels,
    before,
    after,
    upstream: upstream.count,
    downstream: downstream.count,
  };
}
