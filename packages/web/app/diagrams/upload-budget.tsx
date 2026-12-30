"use client"

import { useState } from "react"
import { inlineBudget } from "@/lib/inline-budget"

const sizes = [128, 512, 900, 1024]
export function UploadBudget() {
  const [kib, setSize] = useState(512)
  const [count, change] = useState(6)
  const { total, limit, reason } = inlineBudget(kib, count)
  return (
    <figure className="not-prose schematic my-6 rounded-xl border bg-card p-4 sm:p-5">
      <figcaption className="font-semibold">
        How many files fit in a commit?
      </figcaption>
      <p className="mt-1 text-sm text-muted-foreground">
        Try equal-size inline files. The JSON envelope and path lengths are
        separate limits.
      </p>
      <div
        className="mt-4 flex flex-wrap gap-2"
        role="group"
        aria-label="Size per file"
      >
        {sizes.map((size) => (
          <button
            type="button"
            key={size}
            aria-pressed={kib === size}
            className="guide-choice"
            onClick={() => setSize(size)}
          >
            {size === 1024 ? "1 MiB" : size + " KiB"}
          </button>
        ))}
      </div>
      <label className="my-4 flex items-center gap-3 text-sm font-medium">
        <span className="w-16 shrink-0">
          {count} {count === 1 ? "file" : "files"}
        </span>
        <input
          type="range"
          min={1}
          max={12}
          step={1}
          className="w-full min-w-0 accent-primary"
          aria-label="Number of files"
          value={count}
          onChange={(e) => change(e.target.valueAsNumber)}
        />
      </label>
      <svg
        viewBox="0 0 484 64"
        className="w-full font-mono text-[14px]"
        role="img"
        aria-label={total + " KiB of 4096 KiB decoded budget"}
      >
        <rect y="8" width="480" height="25" rx="4" fill="var(--muted)" />
        {Array.from({ length: count }, (_, i) => {
          const width = (480 * kib) / Math.max(4096, total)
          return (
            <rect
              key={i}
              x={width * i}
              width={width - 2}
              y="8"
              height={25}
              rx="3"
              fill={i >= limit ? "var(--signal)" : "var(--primary)"}
            />
          )
        })}
        <g transform={`translate(${(480 * 4096) / Math.max(4096, total)} 0)`}>
          <path d="M1 1v39" stroke="var(--foreground)" strokeWidth="2" />
          <text textAnchor="end" y="56" fill="var(--foreground)">
            4 MiB
          </text>
        </g>
      </svg>
      <div aria-live="polite" className="mt-2 text-sm leading-6">
        <strong>
          {total.toLocaleString("en-US")} KiB · {reason}
        </strong>
        <p className="text-muted-foreground">
          {limit === 0
            ? "Stage large objects before publishing the commit."
            : `At ${kib} KiB per file, the decoded budget allows up to ${limit} files.`}
        </p>
      </div>
    </figure>
  )
}
