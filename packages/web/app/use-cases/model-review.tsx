"use client"

import { useState } from "react"
import { RotateCcw } from "lucide-react"
import { ScorePlot } from "@/app/diagrams/use-case-visuals"
import { evaluateModel } from "./examples"

export function ModelReview() {
  const [threshold, setThreshold] = useState(60)
  const { precision, recall, missed, falseAlarms, queued } =
    evaluateModel(threshold)
  return (
    <figure className="night-panel rounded-2xl border bg-card p-5 text-foreground shadow-lg shadow-sky-950/10 sm:p-7">
      <figcaption className="flex flex-wrap justify-between gap-2 text-sm font-semibold">
        Fraud review{" "}
        <span className="font-mono text-xs font-normal text-muted-foreground">
          20 sample purchases
        </span>
      </figcaption>
      <div className="mt-5 flex flex-wrap items-center gap-x-4 gap-y-1 text-xs text-muted-foreground">
        <span className="flex items-center gap-1.5">
          <span className="size-2 rounded-full bg-(--signal)" />
          Fraud
        </span>
        <span className="flex items-center gap-1.5">
          <span className="size-2 rounded-full bg-primary" />
          Legitimate
        </span>
        <span className="flex items-center gap-1.5">
          <span className="size-3 rounded-full border border-foreground" />
          Wrong decision
        </span>
      </div>
      <ScorePlot threshold={threshold} />
      <label className="mt-4 block text-sm font-medium">
        Review scores of{" "}
        <strong className="font-mono text-primary">{threshold}</strong> or
        higher
        <input
          type="range"
          min={0}
          max={100}
          value={threshold}
          onChange={(e) => setThreshold(e.target.valueAsNumber)}
          className="block h-10 w-full cursor-pointer accent-primary"
          aria-label="Review threshold"
        />
      </label>
      <div role="status">
        <dl className="grid grid-cols-3 border-y py-4">
          {[
            ["Queued", `${queued} / 8`],
            ["Precision", precision === null ? "—" : precision + "%"],
            ["Recall", recall + "%"],
          ].map(([name, value]) => (
            <div key={name}>
              <dt className="text-xs text-muted-foreground sm:text-sm">
                {name}
              </dt>
              <dd className="mt-1 text-2xl font-bold tabular-nums sm:text-3xl">
                {value}
              </dd>
            </div>
          ))}
        </dl>
        <div className="mt-4 flex flex-wrap items-center justify-between gap-3 text-sm">
          <span>
            <strong
              className="mb-1 block text-primary data-[over=true]:text-(--signal)"
              data-over={queued > 8}
            >
              {queued > 8
                ? `${queued - 8} over capacity`
                : queued === 8
                  ? "Review queue full"
                  : "Within review capacity"}
            </strong>
            {missed} of 9 fraud cases missed · {falseAlarms} false{" "}
            {falseAlarms === 1 ? "alarm" : "alarms"}
          </span>
          <button
            type="button"
            className="flex cursor-pointer items-center gap-1.5 text-primary hover:underline"
            onClick={() => setThreshold(60)}
          >
            <RotateCcw size={14} /> Reset
          </button>
        </div>
      </div>
    </figure>
  )
}
