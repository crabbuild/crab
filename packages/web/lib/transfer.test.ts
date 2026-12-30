import { describe, expect, it } from "vitest"
import { transferExample } from "./transfer"

describe("illustrated transfer payload", () => {
  it.each([
    [40, 0, 40, 0],
    [40, 95, 2, 38],
    [200, 75, 50, 150],
    [10, 35, 6.5, 3.5],
  ])(
    "compares a new %i GiB object with %i percent matched chunks",
    (size, percent, xet, reused) => {
      expect(transferExample(size, percent)).toEqual({ lfs: size, xet, reused })
    }
  )
})
