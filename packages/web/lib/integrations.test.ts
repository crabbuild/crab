import { expect, it } from "vitest"
import { filterIntegrations, integrations } from "./integrations"

it("finds a workflow by description within a category", () => {
  const results = filterIntegrations("ml", integrations, "  DATASET  ")
  expect(results.map((item) => item.name)).toEqual(["MLflow", "Hugging Face"])
})

it("keeps category filters active when the search is cleared", () => {
  expect(
    filterIntegrations("clients", integrations, "").map((item) => item.name)
  ).toEqual(["Git & Git LFS", "GitHub CLI"])
})
