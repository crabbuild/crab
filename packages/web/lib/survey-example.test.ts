import { describe, expect, it } from "vitest"
import { summarizeSurvey } from "./survey-example"

describe("Playground survey", () => {
  it.each([
    ["all", [20, 10, 18], 48],
    ["morning", [12, 4, 7], 23],
    ["evening", [8, 6, 11], 25],
  ] as const)("adds sightings by site for %s", (period, values, total) => {
    const result = summarizeSurvey(period, "sightings")
    expect({
      sites: result.rows.map((row) => row.total),
      total: result.total,
    }).toEqual({ sites: values, total })
  })
  it("counts each visit once when filtered", () => {
    expect(summarizeSurvey("morning", "readings")).toMatchObject({
      total: 3,
      sql: "SELECT site, COUNT(*) AS total\nFROM data\nWHERE period = 'morning'\nGROUP BY site\nORDER BY site",
    })
  })
  it("includes every period by default", () => {
    expect(summarizeSurvey("all", "readings").total).toBe(6)
  })
})
