import { describe, expect, it } from "vitest"
import { registryBudget, replaySurvey } from "./exercises"

describe("Reproducing a survey report", () => {
  it.each([
    [true, false, 23, "Harbour", false],
    [false, true, 48, "Reef", false],
    [false, false, 48, "Harbour", true],
  ] as const)(
    "compares the ordered result with morning=%s and descending=%s",
    (morning, descending, total, first, matches) => {
      const replay = replaySurvey(morning, descending)
      expect([replay.total, replay.rows[0].site, replay.matches]).toEqual([
        total,
        first,
        matches,
      ])
    }
  )
  it("shows the same filter and sort as the selected result", () => {
    expect(replaySurvey(true, true).sql).toContain(
      "WHERE period = 'morning'\nGROUP BY site\nORDER BY site DESC"
    )
  })
})
describe("OCI release storage", () => {
  it.each([
    [864, false, false, -2],
    [960, true, false, -32770],
    [960, false, true, 32766],
    [960, true, true, -98306],
  ] as const)(
    "accounts for the new manifest at %i MiB with runtime rebuild=%s and debug symbols=%s",
    (quota, rebuild, debug, room) => {
      expect(registryBudget(quota, rebuild, debug).remainingKiB).toBe(room)
    }
  )
})
