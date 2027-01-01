"use client"

import { useState } from "react"

export function Compaction() {
  const [scans, setScans] = useState(30)
  const before = 100 * scans
  const after = 2 * scans
  return (
    <figure className="night-panel rounded-2xl bg-card p-5 text-foreground sm:p-7">
      <figcaption className="flex justify-between gap-3 font-semibold">
        <label htmlFor="scans">Monthly full scans</label>
        <span>{scans}</span>
      </figcaption>
      <input
        id="scans"
        type="range"
        min="1"
        max="100"
        value={scans}
        onChange={(e) => setScans(e.target.valueAsNumber)}
        className="my-4 w-full accent-primary"
      />
      <svg
        className="my-4 w-full"
        viewBox="0 0 340 148"
        role="img"
        aria-label={
          "With one read per file, " +
          before +
          " GETs for 100 files and " +
          after +
          " GETs for two files."
        }
      >
        {Array.from({ length: 100 }, (_, i) => (
          <rect
            key={i}
            x={14 + (i % 10) * 10}
            y={5 + Math.floor(i / 10) * 9}
            width="8"
            height="7"
            rx="1"
            fill="var(--muted-foreground)"
          />
        ))}
        <path
          d="M135 49H198M190 41l8 8-8 8"
          fill="none"
          stroke="var(--primary)"
          strokeWidth="2"
        />
        <g fill="var(--primary)">
          <rect x="226" y="5" rx="3" width="46" height="88" />
          <rect x="278" y="5" rx="3" width="46" height="88" />
        </g>
        <g
          fill="currentColor"
          className="font-mono"
          fontSize="13"
          textAnchor="middle"
        >
          <text x="63" y="116">
            100 files
          </text>
          <text x="63" y="139">
            {before.toLocaleString("en-US")} GETs
          </text>
          <text x="275" y="116">
            2 files
          </text>
          <text x="275" y="139">
            {after} GETs
          </text>
        </g>
      </svg>
      <p className="border-t pt-4 font-semibold" aria-live="polite">
        {(before - after).toLocaleString("en-US")} fewer data file GETs per
        month
      </p>
    </figure>
  )
}
