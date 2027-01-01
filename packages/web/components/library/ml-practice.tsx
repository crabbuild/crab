"use client"

import { useState } from "react"
import { cn } from "@/lib/utils"

const stages = [
  { name: "Ingest", minutes: 8, output: "raw.csv" },
  { name: "Features", minutes: 16, output: "features.csv" },
  { name: "Train", minutes: 120, output: "fraud-model.pkl" },
  { name: "Evaluate", minutes: 6, output: "metrics + plot" },
]

export function TrainingPlan() {
  const [target, setTarget] = useState(3)
  const total = stages
    .slice(0, target + 1)
    .reduce((sum, s) => sum + s.minutes, 0)
  return (
    <figure
      id="practice"
      className="not-prose my-7 rounded-xl border p-4 text-sm sm:p-6"
    >
      <figcaption className="mb-4 font-semibold">
        Choose the output the payments team needs today.
      </figcaption>
      <div className="grid gap-2 sm:grid-cols-2">
        {stages.map(({ name, minutes, output }, i) => (
          <button
            type="button"
            key={name}
            aria-pressed={i === target}
            onClick={() => setTarget(i)}
            className="flex cursor-pointer items-center justify-between gap-2 rounded-lg border p-3 text-left hover:border-primary aria-pressed:border-primary aria-pressed:bg-primary-muted"
          >
            <span>
              <span className="block font-semibold">{name}</span>
              <span className="font-mono text-xs text-muted-foreground">
                {output}
              </span>
            </span>
            <span className="text-xs">{minutes} min</span>
          </button>
        ))}
      </div>
      <div role="status" className="mt-5">
        <div aria-hidden="true" className="flex h-4 overflow-hidden rounded">
          {stages.map(({ minutes, name }, i) => (
            <div
              key={name}
              className={cn(
                "border-r border-card",
                i === target
                  ? "bg-teal-600"
                  : i < target
                    ? "bg-sky-600"
                    : "bg-muted"
              )}
              style={{ flex: minutes }}
            />
          ))}
        </div>
        <p className="mt-2">
          <strong>{total} minutes</strong> ·{" "}
          {stages
            .slice(0, target + 1)
            .map((s) => s.name)
            .join(" → ")}
        </p>
      </div>
      <p className="mt-2 text-xs leading-5 text-muted-foreground">
        Illustrative cold run with serial dependencies and no cache. Each stage
        consumes the previous output.
      </p>
    </figure>
  )
}

export function RetrievalPlan() {
  const [pinned, setPinned] = useState(true)
  const [occupied, setOccupied] = useState(true)
  const destination = occupied
    ? "validation/fraud-model.pkl"
    : "validation/review-2.pkl"
  return (
    <figure
      id="practice"
      className="not-prose my-7 overflow-hidden rounded-xl border bg-card text-sm"
    >
      <figcaption className="p-5 font-semibold">
        Replay last week’s model review after production moves from v2 to v3.
      </figcaption>
      <fieldset className="space-y-3 px-5 pb-5">
        <legend className="sr-only">Retrieval plan</legend>
        <label className="flex items-start gap-2">
          <input
            className="mt-0.5 size-4 shrink-0 accent-primary"
            type="checkbox"
            checked={pinned}
            onChange={(e) => setPinned(e.target.checked)}
          />
          Pin the version ID from the review
        </label>
        <label className="flex items-start gap-2">
          <input
            className="mt-0.5 size-4 shrink-0 accent-primary"
            type="checkbox"
            checked={!occupied}
            onChange={(e) => setOccupied(!e.target.checked)}
          />
          Choose a fresh output path
        </label>
      </fieldset>
      <div role="status" className="bg-[#0d2439] p-5 text-white">
        <div className="font-mono text-xs break-all text-cyan-200">
          {pinned ? "v2 · reviewed" : "v3 · production"} → {destination}
        </div>
        <p className="mt-3 leading-6">
          {occupied
            ? "Destination exists. Retrieval stops before overwriting the existing file."
            : pinned
              ? "Ready to retrieve v2. Use the full recorded version ID in the command below."
              : "This would retrieve v3. Pin the original version to reproduce last week’s evaluation."}
        </p>
      </div>
    </figure>
  )
}
