"use client"

import { useState } from "react"

const readings = [
  ["Harbour", "Mon", 12, 12],
  ["Harbour", "Tue", 8, 10],
  ["Lagoon", "Mon", 10, 10],
] as const

export function RowComparison() {
  const [paired, setPaired] = useState(false)
  const result = paired
    ? "One changed row. Tuesday’s Harbour count rose from 8 to 10."
    : "Duplicate key. Two Harbour rows share a site. Add day to identify each reading."
  return (
    <figure className="not-prose schematic my-6 rounded-xl border bg-card p-4 sm:p-5">
      <figcaption className="font-semibold">
        Which columns identify a reading?
      </figcaption>
      <div
        role="group"
        aria-label="Row key"
        className="my-4 flex flex-wrap gap-2"
      >
        {["site", "site + day"].map((label, i) => (
          <button
            key={label}
            type="button"
            aria-pressed={paired === (i === 1)}
            onClick={() => setPaired(i === 1)}
            className="guide-choice rounded-lg border px-3 py-2 font-mono text-sm font-medium hover:border-primary aria-pressed:bg-primary aria-pressed:text-primary-foreground"
          >
            {label}
          </button>
        ))}
      </div>
      <svg
        viewBox="0 0 340 132"
        className="mx-auto w-full max-w-md font-mono text-xs"
        role="img"
        aria-label={`Snapshot 41 compared with 42. ${result}`}
      >
        {[0, 1].map((side) => (
          <g key={side} transform={`translate(${side * 206} 0)`}>
            <text x="4" y="14" fill="var(--muted-foreground)">
              Snapshot {41 + side}
            </text>
            {readings.map(([site, day, from, to], i) => (
              <g key={site + day} transform={`translate(1 ${24 + i * 36})`}>
                <rect
                  width="132"
                  height="29"
                  rx="5"
                  fill={
                    i === 1 && paired ? "var(--primary-muted)" : "var(--muted)"
                  }
                />
                <text x="5" y="19" fill="var(--foreground)">
                  {site}
                  {paired && " " + day}
                </text>
                <text
                  x="126"
                  y="19"
                  textAnchor="end"
                  fill="var(--primary)"
                  fontWeight="bold"
                >
                  {side ? to : from}
                </text>
              </g>
            ))}
          </g>
        ))}
        <g fill="none" stroke="var(--primary)" strokeWidth="1.8">
          <path d="M134 39H206M134 75H206M134 111H206" />
          {!paired && (
            <path
              d="M134 39C170 39 170 75 206 75M134 75C170 75 170 39 206 39"
              strokeDasharray="4 3"
            />
          )}
        </g>
        {paired && (
          <g>
            <rect
              x="155"
              y="64"
              width="30"
              height="22"
              rx="5"
              fill="var(--primary)"
            />
            <text
              x="170"
              y="79"
              textAnchor="middle"
              fill="var(--primary-foreground)"
            >
              +2
            </text>
          </g>
        )}
      </svg>
      <p aria-live="polite" className="mt-3 text-sm leading-6">
        {result}
      </p>
    </figure>
  )
}
