import { expect, it } from "vitest";
import type { HydrationEntry } from "../src/ipc";
import { defaults, planOffline } from "../src/lib/offline-files";

function file(path: string, state: HydrationEntry["state"], logical = 20): HydrationEntry {
  return { path, state, logical, on_disk: state === "hydrated" ? logical : 0, kind: "pointer" };
}

it("pins exact directories, never similarly named neighbors, and excludes edited or missing paths", () => {
  const policy = { pins: ["models/", "one"], budget: 80, evict: true };
  const inventory = [
    file("models/a", "pointer"), file("models/deep/b", "hydrated"), file("models-other/c", "hydrated", 100),
    file("models/gone", "missing"), file("models/partial", "partial"), file("one", "pointer"),
    file("edited", "hydrated"), file("models/d", "pointer"),
  ];
  expect(planOffline(inventory, policy, { edited: " M", "models/d": "D " })).toMatchObject({
    hydrate: ["models/a", "one"], dehydrate: ["models-other/c"], over: false, needed: 40, skipped: 3,
  });
});

it("does not evict by default or to fit an impossible pin", () => {
  const inventory = [file("a", "hydrated"), file("b", "pointer", 200)];
  expect(planOffline(inventory, defaults, {}).dehydrate).toEqual([]);
  expect(planOffline(inventory, { budget: 50, evict: true, pins: ["b"] }, {})).toMatchObject({ over: true, dehydrate: [] });
});

it("keeps pinned data when there is no room and frees the largest eligible files first", () => {
  const inventory = [file("a", "hydrated", 30), file("b", "hydrated", 80), file("c", "hydrated", 100)];
  expect(planOffline(inventory, { budget: 140, evict: true, pins: ["c"] }, {}).dehydrate).toEqual(["b"]);
  expect(planOffline(inventory, { budget: 90, evict: true, pins: ["c"] }, {}).over).toBe(true);
});
