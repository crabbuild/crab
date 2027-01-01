"use client"

import { useState } from "react"
import { Check, RotateCcw, TriangleAlert } from "lucide-react"

const readings = [
  { id: "T-01", site: "North", value: 13 },
  { id: "T-02", site: "East", value: 7 },
  { id: "T-03", site: "South", value: 11 },
  { id: "T-04", site: "West", value: 5 },
]

export function SurveyAudit() {
  const [fixed, setFixed] = useState(false)
  const [deduped, setDeduped] = useState(false)
  const rows = readings.map((r) => ({
    ...r,
    value: !fixed && r.id === "T-04" ? null : r.value,
  }))
  if (!deduped) rows.splice(2, 0, rows[1])
  const clean = fixed && deduped
  const sum = rows.reduce((total, r) => total + (r.value ?? 0), 0)
  const Icon = clean ? Check : TriangleAlert
  return (
    <div className="grid overflow-hidden rounded-2xl border bg-card shadow-sm md:grid-cols-[1.25fr_1fr]">
      <div className="min-w-0 p-4 sm:p-7">
        <table className="w-full text-left text-sm tabular-nums">
          <caption className="pb-5 text-left font-mono text-xs font-semibold text-primary">
            observations.parquet · Sample rows
          </caption>
          <thead className="text-xs text-muted-foreground">
            <tr>
              <th className="pb-3 font-medium">Plot ID</th>
              <th className="pb-3 font-medium">Site</th>
              <th className="pb-3 text-right font-medium">Saplings</th>
            </tr>
          </thead>
          <tbody>
            {rows.map((r, i) => {
              const repeated = i === 2 && !deduped
              return (
                <tr
                  key={r.id + (repeated ? "-copy" : "")}
                  className="border-t data-[issue=true]:bg-orange-400/10"
                  data-issue={repeated || r.value === null}
                >
                  <th scope="row" className="py-3 font-mono font-normal">
                    {r.id}
                  </th>
                  <td>
                    {r.site}
                    {repeated && (
                      <span className="ml-1.5 text-xs font-semibold text-orange-800 dark:text-orange-300">
                        Copy
                      </span>
                    )}
                  </td>
                  <td className="text-right font-mono">
                    <div className="flex items-center justify-end gap-4">
                      <span
                        aria-hidden="true"
                        className="hidden h-2 w-24 rounded-sm bg-muted sm:block lg:w-36"
                      >
                        {r.value !== null && (
                          <span
                            className="block h-full rounded-sm bg-primary"
                            style={{ width: `${(100 * r.value) / 13}%` }}
                          />
                        )}
                      </span>
                      <span className="min-w-9">
                        {r.value ?? (
                          <span className="text-orange-800 dark:text-orange-300">
                            NULL
                          </span>
                        )}
                      </span>
                    </div>
                  </td>
                </tr>
              )
            })}
          </tbody>
        </table>
      </div>
      <div className="flex flex-col justify-center gap-5 bg-muted/50 p-5 sm:p-7">
        <div role="status">
          <p className="flex items-baseline gap-2 text-muted-foreground">
            <strong className="text-4xl font-bold text-foreground tabular-nums">
              {sum}
            </strong>{" "}
            saplings counted
          </p>
          <p className="mt-3 flex items-start gap-2 text-sm leading-6">
            <Icon size={18} className="mt-0.5 shrink-0 text-primary" />
            {clean
              ? "Four unique plots match the field log."
              : !fixed && !deduped
                ? "One duplicate plot and one missing count."
                : !fixed
                  ? "West still needs its count from the field log."
                  : "The East plot still appears twice."}
          </p>
        </div>
        <fieldset className="space-y-3 border-t pt-4 text-sm">
          <legend className="sr-only">Correct the sample survey</legend>
          <label className="flex cursor-pointer items-center gap-3">
            <input
              className="size-4 shrink-0 accent-primary"
              type="checkbox"
              checked={deduped}
              onChange={(e) => setDeduped(e.target.checked)}
            />
            Remove the second T-02
          </label>
          <label className="flex cursor-pointer items-center gap-3">
            <input
              className="size-4 shrink-0 accent-primary"
              type="checkbox"
              checked={fixed}
              onChange={(e) => setFixed(e.target.checked)}
            />
            Restore 5 from the West field log
          </label>
        </fieldset>
        <button
          type="button"
          className="flex w-fit cursor-pointer items-center gap-2 text-sm font-medium text-primary hover:underline"
          onClick={() => {
            setFixed(false)
            setDeduped(false)
          }}
        >
          <RotateCcw size={14} />
          Replay import
        </button>
      </div>
    </div>
  )
}
