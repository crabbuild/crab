// Match the survey fixture in server/deploy/playground/build.cjs.
export const survey = [
  { site: "Harbour", morning: 12, evening: 8 },
  { site: "Lagoon", morning: 4, evening: 6 },
  { site: "Reef", morning: 7, evening: 11 },
]

export type Period = "all" | "morning" | "evening"

export function summarizeSurvey(
  period: Period,
  metric: "sightings" | "readings"
) {
  const readings = period === "all" ? 2 : 1
  const rows = survey.map(({ site, ...values }) => {
    const sightings =
      period === "all" ? values.morning + values.evening : values[period]
    return { site, total: metric === "readings" ? readings : sightings }
  })
  const aggregate = metric === "readings" ? "COUNT(*)" : "SUM(sightings)"
  const filter = period === "all" ? "" : `\nWHERE period = '${period}'`
  const sql = `SELECT site, ${aggregate} AS total\nFROM data${filter}\nGROUP BY site\nORDER BY site`
  return { rows, sql, total: rows.reduce((sum, row) => sum + row.total, 0) }
}
