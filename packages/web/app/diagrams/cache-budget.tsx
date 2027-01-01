"use client"

import { useState } from "react"

export function CacheBudget() {
  const [usage, setUsage] = useState(194)
  // The background evictor skips a store exactly at the high-water mark.
  const reclaim = usage > 190 ? usage - 180 : 0
  return (
    <figure className="night-panel rounded-2xl bg-card p-6 text-foreground sm:p-8">
      <figcaption className="flex flex-wrap justify-between gap-2 font-semibold">
        <label htmlFor="cache-use">Cache usage</label>
        <span className="font-mono text-sm">{usage} / 200 GiB</span>
      </figcaption>
      <svg
        viewBox="0 0 340 122"
        className="mt-5 w-full"
        role="img"
        aria-label={
          "Usage between 120 and 200 GiB. Target 180 GiB. Evict above 190 GiB. Currently " +
          usage +
          " GiB."
        }
      >
        <rect
          x="10"
          y="43"
          rx="4"
          width="320"
          height="34"
          fill="var(--border)"
        />
        <rect
          x="10"
          y="43"
          rx="4"
          width={(usage - 120) * 4}
          height="34"
          fill="var(--primary)"
        />
        <rect
          x="250"
          y="43"
          width={reclaim * 4}
          height="34"
          fill="var(--signal)"
        />
        <path
          d="M250 28V83M290 36V94"
          stroke="var(--foreground)"
          strokeDasharray="3 2"
        />
        <g fill="currentColor" fontSize="13" className="font-mono">
          <text x="250" y="18" textAnchor="end">
            Target · 180
          </text>
          <text x="330" y="111" textAnchor="end">
            Trigger above 190
          </text>
          <text x="10" y="111">
            120 GiB
          </text>
        </g>
      </svg>
      <input
        className="my-5 w-full accent-primary"
        id="cache-use"
        type="range"
        min="120"
        max="200"
        value={usage}
        onChange={(e) => setUsage(e.target.valueAsNumber)}
      />
      <p className="border-t pt-4 font-semibold" aria-live="polite">
        {reclaim
          ? "Aim to evict " + reclaim + " GiB at the next check."
          : "No eviction at this usage."}
      </p>
    </figure>
  )
}
