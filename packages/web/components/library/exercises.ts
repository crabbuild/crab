import { summarizeSurvey } from "@/lib/survey-example"

export function replaySurvey(morningOnly: boolean, descending: boolean) {
  const reference = summarizeSurvey("all", "sightings")
  const result = summarizeSurvey(morningOnly ? "morning" : "all", "sightings")
  const rows = descending ? [...result.rows].reverse() : result.rows
  return {
    reference,
    rows,
    total: result.total,
    sql: result.sql + (descending ? " DESC" : ""),
    matches: rows.every(
      (row, i) =>
        row.site === reference.rows[i].site &&
        row.total === reference.rows[i].total
    ),
  }
}

export function registryBudget(
  quota: number,
  rebuild: boolean,
  debug: boolean
) {
  // Payloads are in MiB. Keep the manifest in KiB so the exact-fit case stays visible.
  const layers = [
    { name: "Base", size: 320, shared: true },
    { name: "Runtime", size: 128, shared: !rebuild },
    { name: "App", size: 96, shared: false },
    ...(debug ? [{ name: "Debug", size: 64, shared: false }] : []),
  ]
  const added = layers.reduce(
    (sum, layer) => sum + (layer.shared ? 0 : layer.size),
    0
  )
  const used = 768
  const manifestKiB = 2
  const remainingKiB = (quota - used - added) * 1024 - manifestKiB
  return { layers, used, added, manifestKiB, remainingKiB }
}
