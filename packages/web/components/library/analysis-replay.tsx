"use client"

import { useState } from "react"
import { replaySurvey } from "./exercises"
import { cn } from "@/lib/utils"

export function AnalysisReplay() {
  const [morning, setMorning] = useState(true)
  const [descending, setDescending] = useState(false)
  const { rows, reference, total, sql, matches } = replaySurvey(
    morning,
    descending
  )
  return (
    <figure
      id="practice"
      className="not-prose my-7 overflow-hidden rounded-xl border bg-card text-sm"
    >
      <figcaption className="flex flex-wrap items-center justify-between gap-3 border-b px-5 py-4 font-semibold">
        Survey replay
        <span className="font-mono text-xs font-normal text-muted-foreground">
          6 readings · same revision
        </span>
      </figcaption>
      <div className="grid grid-cols-2 gap-4 px-4 py-6 sm:gap-10 sm:px-7">
        {[
          { label: "Report", rows: reference.rows, total: reference.total },
          { label: "Your result", rows, total },
        ].map(({ label, rows, total }, side) => (
          <div key={label}>
            <div className="text-xs font-medium text-muted-foreground">
              {label}
            </div>
            <div className="mt-1 text-3xl font-semibold tabular-nums">
              {total}
              <span className="ml-1 text-xs font-normal text-muted-foreground">
                sightings
              </span>
            </div>
            <dl>
              {rows.map((row) => (
                <div key={row.site} className="mt-4">
                  <div className="flex justify-between gap-1 text-xs sm:text-sm">
                    <dt>{row.site}</dt>
                    <dd className="font-mono">{row.total}</dd>
                  </div>
                  <div className="mt-1 h-2 rounded-full bg-muted">
                    <div
                      className={cn(
                        "h-full rounded-full motion-safe:transition-[width]",
                        side
                          ? "bg-teal-600 dark:bg-teal-400"
                          : "bg-sky-600 dark:bg-sky-400"
                      )}
                      style={{ width: row.total * 5 + "%" }}
                    />
                  </div>
                </div>
              ))}
            </dl>
          </div>
        ))}
      </div>
      <div className="flex flex-wrap gap-x-6 gap-y-2 px-5 pb-4">
        <label className="flex min-h-9 cursor-pointer items-center gap-2">
          <input
            type="checkbox"
            checked={morning}
            onChange={(e) => setMorning(e.target.checked)}
            className="size-4 accent-primary"
          />
          Morning only
        </label>
        <label className="flex min-h-9 cursor-pointer items-center gap-2">
          <input
            type="checkbox"
            checked={descending}
            onChange={(e) => setDescending(e.target.checked)}
            className="size-4 accent-primary"
          />
          Reverse site order
        </label>
      </div>
      <pre className="overflow-auto bg-[#0d2439] px-5 py-4 text-xs leading-6 whitespace-pre-wrap text-sky-100 sm:text-sm">
        <code>{sql}</code>
      </pre>
      <p role="status" className="bg-primary-muted px-5 py-4 font-medium">
        {matches
          ? "Match. Every site and count is in the same position."
          : total === reference.total
            ? "Same total, different order. Compare the first site in each result."
            : `${reference.total - total} sightings missing. The evening readings are outside your filter.`}
      </p>
    </figure>
  )
}
