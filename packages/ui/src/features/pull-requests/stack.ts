import { request } from "@/lib/api";
import type { Page, PullListItem, PullSummary } from "./model";
import { branch } from "./presentation";

type Pull = Pick<
  PullSummary,
  | "number"
  | "title"
  | "draft"
  | "state"
  | "base_ref"
  | "head_ref"
  | "head_repository"
> & {
  branches_available?: boolean;
  rollup?: PullListItem["rollup"];
};

export interface StackNode<T extends Pull = Pull> {
  pull: T;
  children: StackNode<T>[];
}

// A fork can target a local branch, but its own branch cannot be a local
// base. Detached forks lose their repository address and their live head.
export function localHead(pull: Pull) {
  const missing =
    pull.rollup?.head_oid === null || pull.branches_available === false;
  return pull.head_repository || missing ? "" : pull.head_ref;
}

export function stacks<T extends Pull>(pulls: T[]) {
  const nodes: StackNode<T>[] = [];
  const heads = new Map<string, StackNode<T> | null>();
  for (const pull of pulls) {
    if (pull.state !== "open" || !pull.head_ref) continue;
    const node = { pull, children: [] };
    nodes.push(node);
    const head = localHead(pull);
    // Several PRs may propose the same head against different bases.
    // Leave that edge out rather than guessing which PR is the parent.
    if (head) heads.set(head, heads.has(head) ? null : node);
  }
  const roots: StackNode<T>[] = [];
  // Keep siblings in the same order across list sorts and entry points.
  nodes.sort((a, b) => a.pull.number - b.pull.number);
  for (const node of nodes) {
    const parent = heads.get(node.pull.base_ref);
    if (parent) parent.children.push(node);
    else roots.push(node);
  }
  // Each node has at most one parent. Cycles have no root and cannot
  // enter the rendered forest.
  return roots.filter((root) => root.children.length);
}

type Neighbors = { items: PullListItem[]; partial: boolean };

export function stackLoader(base: string, head: string) {
  return async (
    ...[path, ...context]: Parameters<typeof request<Neighbors>>
  ) => {
    const start = performance.now();
    const found = new Map<number, PullListItem>();
    const searched = new Set<string>();
    let partial = false;
    let frontier = [{ base, head }];
    // Batch one level per search. Never page through the whole repository
    // or start a request for each child of a wide stack.
    for (let depth = 0; ; depth++) {
      const bases = new Set(frontier.map((p) => p.base));
      const heads = new Set(frontier.map((p) => p.head).filter(Boolean));
      const terms = [
        ...Array.from(bases, (ref) => "head:" + JSON.stringify(branch(ref))),
        ...Array.from(heads, (ref) => "base:" + JSON.stringify(branch(ref))),
      ].filter((term) => !searched.has(term));
      if (!terms.length) break;
      if (depth === 4) {
        partial = true;
        break;
      }
      // The discussion API accepts at most 256 characters per query.
      let group = "";
      for (const term of terms) {
        const next = group ? group + " OR " + term : term;
        if (Array.from(`is:open (${next})`).length > 256) {
          partial = true;
          continue;
        }
        group = next;
        searched.add(term);
      }
      if (!group) break;
      const query = new URLSearchParams({
        q: `is:open (${group})`,
        limit: "50",
      });
      const { data } = await request<Page<PullListItem, string>>(
        path + query,
        ...context,
      );
      if (data.next) partial = true;
      frontier = [];
      for (const pull of data.items) {
        if (found.has(pull.number) || !pull.head_ref) continue;
        const local = localHead(pull);
        // Search treats head: as a prefix. Only exact refs form edges.
        if (!heads.has(pull.base_ref) && !bases.has(local)) continue;
        found.set(pull.number, pull);
        frontier.push({ base: pull.base_ref, head: local });
      }
    }
    return {
      data: { items: [...found.values()], partial },
      timing: { url: path, roundtrip: performance.now() - start, server: null },
    };
  };
}
