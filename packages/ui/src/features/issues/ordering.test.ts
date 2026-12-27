import { expect, it } from "vitest";
import { planOrder } from "./ordering";

it("undo restores every sibling position including hidden neighbors", () => {
  const ids = [5, 8, 2, 9, 12];
  for (const child of ids)
    for (const sibling of ids) {
      if (child === sibling) continue;
      for (const position of ["before", "after"] as const) {
        const move = planOrder(ids, child, { sibling, position });
        const after = move?.expected ?? ids;
        expect(after.indexOf(child) - after.indexOf(sibling)).toBe(
          position === "before" ? -1 : 1,
        );
        if (move)
          expect(planOrder(after, child, move.inverse)?.expected).toEqual(ids);
      }
    }
});
it("rejects a sibling that left the branch", () => {
  expect(() => planOrder([1, 2], 1, { sibling: 3, position: "after" })).toThrow(
    "branch changed",
  );
});
