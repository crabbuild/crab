import { afterEach, expect, it, vi } from "vitest";
import { stackLoader, stacks } from "./stack";

function pull(number: number, head: string, base = "main") {
  return {
    number,
    title: head,
    draft: false,
    state: "open" as const,
    base_ref: "refs/heads/" + base,
    head_ref: "refs/heads/" + head,
  };
}

it("keeps exact local parents when a fork uses the same name", () => {
  const local = pull(1, "docs");
  const fork = { id: "fork", owner: "team", name: "other" };
  const child = { ...pull(3, "guide", "docs"), head_repository: fork };
  const pulls = [
    local,
    { ...pull(2, "docs"), head_repository: fork },
    child,
    pull(4, "examples", "guide"),
    pull(5, "notes", "Docs"),
    { ...pull(6, "old", "docs"), state: "merged" as const },
    { ...pull(7, "private", "docs"), head_ref: "" },
  ];
  expect(stacks(pulls)).toEqual([
    { pull: local, children: [{ pull: child, children: [] }] },
  ]);
});

it("omits ambiguous parents and cycles without losing independent stacks", () => {
  const roots = stacks([
    pull(1, "docs"),
    pull(2, "docs", "release"),
    pull(3, "guide", "docs"),
    pull(4, "a", "b"),
    pull(5, "b", "a"),
    pull(6, "storage"),
    pull(7, "cache", "storage"),
  ]);
  expect(roots.map((root) => root.pull.number)).toEqual([6]);
});

afterEach(() => vi.unstubAllGlobals());

it("limits deep stacks to four batched searches and marks the result partial", async () => {
  let level = 0;
  vi.stubGlobal(
    "fetch",
    vi.fn(async () => {
      const n = ++level;
      return Response.json({
        items: [pull(n + 1, "step" + n, "step" + (n - 1))],
        next: null,
      });
    }),
  );
  const { data } = await stackLoader("refs/heads/main", "refs/heads/step0")(
    "/api/repos/team/project/pulls?",
    new AbortController().signal,
  );
  expect({ reads: level, partial: data.partial }).toEqual({
    reads: 4,
    partial: true,
  });
});

it("does not treat a truncated prefix search as a complete stack", async () => {
  vi.stubGlobal(
    "fetch",
    vi.fn(async () =>
      Response.json({ items: [pull(2, "docs-next")], next: "cursor" }),
    ),
  );
  const { data } = await stackLoader("refs/heads/docs", "refs/heads/guide")(
    "/api/repos/team/project/pulls?",
    new AbortController().signal,
  );
  expect(data).toEqual({ items: [], partial: true });
});
