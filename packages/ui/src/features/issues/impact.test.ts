import { expect, it } from "vitest";
import { analyzeImpact } from "./impact";

it("counts a shared destination once and highlights a deterministic longest chain", () => {
  const edges = [
    [1, 3],
    [1, 2],
    [3, 4],
    [2, 4],
    [4, 5],
    [5, 6],
    [4, 6],
  ].map(([blocker, blocked]) => ({ blocker, blocked }));
  const result = analyzeImpact(4, edges);
  expect(result.chain).toEqual([1, 2, 4, 5, 6]);
  expect(result.upstream).toBe(3);
  expect(result.downstream).toBe(2);
  expect(result.levels.get(1)).toBe(-2);
  expect(result.levels.get(6)).toBe(2);
  expect(analyzeImpact(4, edges.reverse()).chain).toEqual(result.chain);
});
it("keeps an isolated issue at the center", () => {
  expect(analyzeImpact(42, [])).toMatchObject({
    chain: [42],
    upstream: 0,
    downstream: 0,
  });
});
it("follows the longer branch when the shortcut is visited first", () => {
  const result = analyzeImpact(1, [
    { blocker: 1, blocked: 3 },
    { blocker: 1, blocked: 2 },
    { blocker: 2, blocked: 3 },
    { blocker: 3, blocked: 4 },
  ]);
  expect(result.chain).toEqual([1, 2, 3, 4]);
  expect(result.levels.get(4)).toBe(3);
});
