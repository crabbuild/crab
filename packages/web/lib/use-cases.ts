import { createPageMetadata } from "./metadata"

export const scenarios = {
  "ml-ai": {
    label: "ML & AI",
    file: "metrics/evaluation.json",
    name: "Review a fraud model",
    title: "Compare ML experiments and model thresholds in Git",
    description:
      "Test a fraud classifier on labeled transactions. Compare precision, recall and the review queue, then record the evaluation with the model revision in Crab.",
  },
  "data-research": {
    label: "Data & research",
    file: "observations.parquet",
    name: "Audit a field survey",
    title: "Review Parquet data quality at a Git commit",
    description:
      "Investigate missing and duplicate readings in a field survey. Use Crab Server to compare dataset quality, pin the input revision and share the corrected result.",
  },
  "creative-assets": {
    label: "Media & games",
    file: "shots/ridge/terrain.usd",
    name: "Load one mountain shot",
    title: "Version large 3D assets with Git and selective downloads",
    description:
      "Build a shot from terrain, textures and lighting. See how a studio can load just the assets it needs with Crab CLI and return clean files to pointers.",
  },
  "ci-release": {
    label: "CI & release",
    file: ".crab/manifests/ci.txt",
    name: "Build a CI manifest",
    title: "Reduce CI downloads with versioned file manifests",
    description:
      "Plan a test run, download its input manifest and hydrate only the required paths. See how a release team verifies fixtures and publishes a build with Crab.",
  },
  "platform-security": {
    label: "Platform & security",
    file: "team / research",
    name: "Plan repository access",
    title: "Choose Git hosting and object storage access for teams",
    description:
      "Compare a team Git server, direct cloud credentials and federated access. Choose a Crab deployment for developers, contractors and CI runners.",
  },
}
export type Scenario = keyof typeof scenarios
export const scenarioKeys = Object.keys(scenarios) as Scenario[]

export function scenarioMetadata(key: Scenario) {
  const { title, description } = scenarios[key]
  return createPageMetadata({ title, description, path: `/use-cases/${key}` })
}
