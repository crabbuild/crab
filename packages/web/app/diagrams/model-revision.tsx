"use client"

import { useState } from "react"

export function ModelRevision() {
  const [advanced, setAdvanced] = useState(true)
  const [pinned, setPinned] = useState(false)
  const mismatch = advanced && !pinned
  return (
    <figure className="night-panel rounded-2xl bg-card p-5 text-foreground sm:p-7">
      <figcaption className="flex flex-wrap items-center justify-between gap-4 font-semibold">
        reef-classifier
        <label className="flex items-center gap-2 text-sm font-medium">
          <input
            type="checkbox"
            className="size-4 accent-primary"
            checked={advanced}
            onChange={(e) => setAdvanced(e.target.checked)}
          />
          Advance main
        </label>
      </figcaption>
      <svg
        className="my-5 w-full"
        viewBox="0 0 360 122"
        role="img"
        aria-label={
          "Reviewed commit a341bc9. Main at " +
          (advanced ? "d7205ba" : "a341bc9") +
          ". Fetch selects " +
          (mismatch ? "d7205ba" : "a341bc9")
        }
      >
        <path
          d={advanced ? "M20 58H304" : "M20 58H155"}
          stroke="var(--muted-foreground)"
          strokeWidth="2"
        />
        <g stroke="var(--primary)" fill="var(--card)" strokeWidth="2.5">
          <circle cx="20" cy="58" r="4" />
          <circle cx="76" cy="58" r="4" />
          <circle cx="155" cy="58" r="7" />
          {advanced && <circle cx="304" cy="58" r="7" />}
        </g>
        <circle
          cx={mismatch ? 304 : 155}
          cy="58"
          r="14"
          fill="none"
          stroke="var(--signal)"
          strokeWidth="2"
        />
        <g
          fontSize="13"
          className="font-mono"
          fill="currentColor"
          textAnchor="middle"
        >
          <text x="155" y="90" fill="var(--primary)">
            a341bc9
          </text>
          <text x="155" y="110">
            reviewed
          </text>
          <text x={advanced ? 304 : 155} y="28">
            main
          </text>
          {advanced && (
            <text x="304" y="90">
              d7205ba
            </text>
          )}
        </g>
      </svg>
      <div
        className="flex flex-wrap gap-2"
        role="group"
        aria-label="Download revision"
      >
        {["Follow main", "Pin a341bc9"].map((label, i) => (
          <button
            className="guide-choice"
            type="button"
            key={label}
            aria-pressed={pinned === !!i}
            onClick={() => setPinned(!!i)}
          >
            {label}
          </button>
        ))}
      </div>
      <p className="mt-5 border-t pt-4 text-sm leading-6" aria-live="polite">
        {mismatch
          ? "Download selects d7205ba. This commit hasn’t been evaluated here."
          : "Download selects a341bc9, the commit behind the 93.2% result."}
      </p>
    </figure>
  )
}
