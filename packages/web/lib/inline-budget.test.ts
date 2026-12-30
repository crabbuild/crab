import { expect, it } from "vitest"
import { inlineBudget } from "./inline-budget"

it.each([
  [900, 4, 4, "Within the decoded limits"],
  [901, 1, 0, "Above the inline file limit"],
  [512, 8, 8, "Within the decoded limits"],
  [512, 9, 8, "Above the batch limit"],
  [1, 1000, 1000, "Within the decoded limits"],
] as const)(
  "checks %i KiB per file for a batch of %i files",
  (size, count, limit, reason) => {
    expect(inlineBudget(size, count)).toEqual({
      total: size * count,
      limit,
      reason,
    })
  }
)
