export type Placement = { sibling: number; position: "before" | "after" };

// Calculate the inverse against the entire branch, including filtered siblings.
export function planOrder(ids: number[], child: number, placement: Placement) {
  const index = ids.indexOf(child);
  const rest = ids.filter((id) => id !== child);
  const anchor = rest.indexOf(placement.sibling);
  if (index < 0 || anchor < 0)
    throw new Error("The branch changed. Refresh and try again.");
  const target = anchor + Number(placement.position === "after");
  if (target === index) return;
  const inverse: Placement =
    index < rest.length
      ? { sibling: rest[index], position: "before" }
      : { sibling: rest[index - 1], position: "after" };
  rest.splice(target, 0, child);
  return { expected: rest, inverse };
}
