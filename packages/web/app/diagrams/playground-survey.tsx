"use client"

import { Database, Sunrise, Sunset, Sun } from "lucide-react"
import { useState } from "react"
import { survey, summarizeSurvey, type Period } from "@/lib/survey-example"

const rounds = [
  ["all", "Full day", Sun],
  ["morning", "Morning", Sunrise],
  ["evening", "Evening", Sunset],
] as const

export function PlaygroundSurvey() {
  const [period, setPeriod] = useState<Period>("all")
  const { rows, total } = summarizeSurvey(period, "sightings")
  return (
    <figure className="night-panel overflow-hidden rounded-2xl border bg-card text-foreground shadow-xl shadow-sky-950/10">
      <figcaption className="flex flex-wrap items-center justify-between gap-2 border-b bg-white/5 px-5 py-4 text-sm sm:px-7">
        <span className="flex items-center gap-2 font-semibold">
          <Database size={17} className="text-primary" /> Playground survey
        </span>
        <span className="font-mono text-xs text-muted-foreground">
          {period === "all" ? 6 : 3} readings
        </span>
      </figcaption>
      <div className="px-4 pt-5 sm:px-7">
        <div
          role="group"
          aria-label="Survey period"
          className="grid grid-cols-3 gap-1 rounded-xl border bg-muted/50 p-1"
        >
          {rounds.map(([key, label, Icon]) => (
            <button
              type="button"
              key={key}
              aria-pressed={period === key}
              onClick={() => setPeriod(key)}
              className="flex cursor-pointer items-center justify-center gap-2 rounded-lg py-2.5 text-xs font-medium hover:bg-muted aria-pressed:bg-primary aria-pressed:text-primary-foreground sm:text-sm"
            >
              <Icon className="hidden sm:inline" size={16} />
              {label}
            </button>
          ))}
        </div>
        <div className="my-6 space-y-5">
          {rows.map(({ site, total: count }, i) => (
            <div
              key={site}
              className="grid grid-cols-[4rem_1fr_1.5rem] items-center gap-2 text-sm sm:grid-cols-[5rem_1fr_2rem] sm:gap-4"
            >
              {site}
              <div
                className="flex h-6 overflow-hidden rounded bg-muted"
                aria-hidden="true"
              >
                <div
                  className="bg-(--signal) motion-safe:transition-[width] motion-safe:duration-300"
                  style={{
                    width:
                      period === "evening" ? 0 : survey[i].morning * 5 + "%",
                  }}
                />
                <div
                  className="bg-primary motion-safe:transition-[width] motion-safe:duration-300"
                  style={{
                    width:
                      period === "morning" ? 0 : survey[i].evening * 5 + "%",
                  }}
                />
              </div>
              <strong className="text-right font-mono">{count}</strong>
            </div>
          ))}
        </div>
        <div className="mb-5 flex justify-center gap-5 text-xs text-muted-foreground">
          <span className="inline-flex items-center gap-2">
            <span className="size-2 rounded-sm bg-(--signal)" />
            Morning
          </span>
          <span className="inline-flex items-center gap-2">
            <span className="size-2 rounded-sm bg-primary" />
            Evening
          </span>
        </div>
        <div
          className="grid gap-2 border-t py-5 sm:grid-cols-[auto_1fr] sm:items-center sm:gap-7"
          role="status"
        >
          <span className="text-sm text-muted-foreground">
            <strong className="mr-1 text-3xl text-foreground tabular-nums">
              {total}
            </strong>{" "}
            sightings
          </span>
          <p className="text-sm leading-6">
            {period === "all" ? (
              <>
                Lagoon’s 10 sightings include{" "}
                <span className="text-(--signal)">4 in the morning</span> and{" "}
                <span className="text-primary">6 in the evening</span>.
              </>
            ) : period === "morning" ? (
              "Harbour leads Reef by 5. The pull request records Lagoon’s 4 morning sightings."
            ) : (
              "Reef leads with 11. Lagoon’s 6 evening sightings bring its daily total to 10."
            )}
          </p>
        </div>
      </div>
    </figure>
  )
}
