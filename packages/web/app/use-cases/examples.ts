// Fixed labels let a reviewer replay every threshold against exactly the same cases.
export const transactions = [
  { score: 8, fraud: false },
  { score: 13, fraud: false },
  { score: 16, fraud: false },
  { score: 20, fraud: false },
  { score: 26, fraud: false },
  { score: 30, fraud: false },
  { score: 34, fraud: true },
  { score: 39, fraud: false },
  { score: 43, fraud: false },
  { score: 47, fraud: true },
  { score: 52, fraud: false },
  { score: 56, fraud: true },
  { score: 59, fraud: false },
  { score: 63, fraud: true },
  { score: 69, fraud: true },
  { score: 72, fraud: false },
  { score: 78, fraud: true },
  { score: 83, fraud: true },
  { score: 89, fraud: true },
  { score: 95, fraud: true },
]

export function evaluateModel(threshold: number) {
  const flagged = transactions.filter((tx) => tx.score >= threshold)
  const caught = flagged.filter((tx) => tx.fraud).length
  const positives = transactions.filter((tx) => tx.fraud).length
  return {
    queued: flagged.length,
    missed: positives - caught,
    falseAlarms: flagged.length - caught,
    recall: Math.round((caught / positives) * 100),
    precision: flagged.length
      ? Math.round((caught / flagged.length) * 100)
      : null,
  }
}

const assets = [
  { path: "fixtures/player/smoke.bin", size: 1 },
  { path: "fixtures/codecs/**", size: 7 },
  { path: "snapshots/desktop/**", size: 12 },
  { path: "fixtures/exports/**", size: 20 },
]
export const jobs = [
  { name: "Playback", inputs: [0, 1] },
  { name: "Snapshots", inputs: [0, 2] },
  { name: "Export", inputs: [0, 1, 3] },
]
export function buildManifest(enabled: boolean[]) {
  const selected = assets.filter((_, index) =>
    jobs.some((job, i) => enabled[i] && job.inputs.includes(index))
  )
  const paths = selected.map((asset) => asset.path)
  return { paths, size: selected.reduce((sum, file) => sum + file.size, 0) }
}

export function accessPlan(bucket: boolean, policy: boolean) {
  if (!bucket) return "server"
  return policy ? "broker" : "provider"
}
