"use client"

import { useState } from "react"

export function SplitQuality() {
  const [limit, setLimit] = useState(1)
  const [missing, setMissing] = useState(160)
  const rate = missing / 80
  const flagged = rate > limit
  return (
    <figure className="schematic rounded-2xl border bg-card p-5 sm:p-7">
      <figcaption className="flex flex-wrap items-baseline justify-between gap-2 font-semibold">
        temperature_c{" "}
        <span className="font-mono text-xs text-muted-foreground">
          8,000 rows
        </span>
      </figcaption>
      <svg
        className="my-5 w-full"
        viewBox="0 0 340 139"
        role="img"
        aria-label={
          "Missing temperatures. Baseline 1%, proposed " +
          rate +
          "%, limit " +
          limit +
          "%."
        }
      >
        <g fontSize="13" fill="currentColor">
          <text x="5" y="38">
            Baseline
          </text>
          <text x="5" y="83">
            Proposed
          </text>
          <text x="335" y="38" textAnchor="end">
            1%
          </text>
          <text x="335" y="83" textAnchor="end">
            {rate}%
          </text>
        </g>
        <g fill="var(--muted)">
          <rect x="76" y="22" width="200" height="22" rx="3" />
          <rect x="76" y="67" width="200" height="22" rx="3" />
        </g>
        <rect
          x="76"
          y="22"
          width="20"
          height="22"
          rx="3"
          fill="var(--muted-foreground)"
        />
        <rect
          x="76"
          y="67"
          width={rate * 20}
          height="22"
          rx="3"
          fill={flagged ? "var(--signal)" : "var(--primary)"}
        />
        <g transform={"translate(" + (76 + limit * 20) + " 0)"}>
          <path d="M0 6V106" stroke="currentColor" strokeDasharray="4 3" />
          <text y="126" textAnchor="middle" fill="currentColor" fontSize="13">
            Limit {limit}%
          </text>
        </g>
      </svg>
      <label className="block text-sm">
        Missing in proposed split · {missing} rows
        <input
          type="range"
          min="0"
          max="800"
          step="40"
          value={missing}
          onChange={(e) => setMissing(e.target.valueAsNumber)}
          className="mt-2 block w-full accent-primary"
        />
      </label>
      <div className="mt-4 flex flex-wrap items-center justify-between gap-3">
        <label className="flex items-center gap-3 text-sm">
          Missing limit
          <select
            className="rounded-lg border bg-background p-2"
            value={limit}
            onChange={(e) => setLimit(Number(e.target.value))}
          >
            {[0, 1, 5, 10].map((n) => (
              <option key={n} value={n}>
                {n}%
              </option>
            ))}
          </select>
        </label>
        <strong aria-live="polite" className="text-sm">
          {rate}% · {flagged ? "Flagged" : "Within limit"}
        </strong>
      </div>
    </figure>
  )
}
