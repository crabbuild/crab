import { it, expect } from "vitest"
import { accessPlan, buildManifest, evaluateModel } from "./examples"

it("flags a score exactly on the review threshold", () => {
  expect(evaluateModel(56)).toEqual({
    queued: 9,
    missed: 2,
    falseAlarms: 2,
    recall: 78,
    precision: 78,
  })
})
it("leaves precision undefined when nothing enters review", () => {
  expect(evaluateModel(100).precision).toBeNull()
})
it("includes the shared playback fixtures only once", () => {
  expect(buildManifest([true, false, true])).toEqual({
    paths: [
      "fixtures/player/smoke.bin",
      "fixtures/codecs/**",
      "fixtures/exports/**",
    ],
    size: 28,
  })
})
it("does not create an all-files manifest when every check is off", () => {
  expect(buildManifest([false, false, false])).toEqual({ paths: [], size: 0 })
})
it.each([
  [false, true, "server"],
  [false, false, "server"],
  [true, false, "provider"],
  [true, true, "broker"],
] as const)(
  "chooses access for direct storage %s and central policy %s",
  (bucket, policy, expected) => {
    expect(accessPlan(bucket, policy)).toBe(expected)
  }
)
