"use client"

import { useState } from "react"

export function WorkingTree() {
  const [edited, setEdited] = useState(true)
  const [keep, setKeep] = useState(false)
  const freed = 12 + (edited ? 0 : 4) + (keep ? 0 : 8)
  return (
    <figure className="rounded-2xl border bg-card p-5 sm:p-7">
      <figcaption className="font-mono text-sm">
        crab dehydrate --all
      </figcaption>
      <div
        className="mt-5 flex flex-wrap items-baseline justify-between gap-2"
        aria-live="polite"
      >
        <strong className="text-2xl tracking-tight text-primary">
          {freed} GiB reclaimed
        </strong>
        <span className="text-sm text-muted-foreground">
          {24 - freed} GiB retained
        </span>
      </div>
      <svg
        className="my-4 w-full"
        viewBox="0 0 360 60"
        role="img"
        aria-label={
          "Reclaim base.bin" +
          (keep ? "" : " and v1.bin") +
          (edited ? "" : " and v2.bin")
        }
      >
        <g fill="var(--primary)">
          <rect rx="3" width="178" height="24" />
          <rect
            x="181"
            rx="3"
            width="118"
            height="24"
            fill={keep ? "var(--muted-foreground)" : undefined}
          />
          <rect
            x="302"
            rx="3"
            width="58"
            height="24"
            fill={edited ? "var(--muted-foreground)" : undefined}
          />
        </g>
        <g fill="var(--muted-foreground)" fontSize="13" className="font-mono">
          <text y="46">base · 12 GiB</text>
          <text x="181" y="46">
            v1 · 8 GiB
          </text>
          <text x="359" y="46" textAnchor="end">
            v2 · 4 GiB
          </text>
        </g>
      </svg>
      <div className="space-y-4 text-sm">
        <label className="flex items-center gap-3">
          <input
            type="checkbox"
            className="size-4 accent-primary"
            checked={edited}
            onChange={(e) => setEdited(e.target.checked)}
          />
          Local edits to v2.bin
        </label>
        <label className="flex items-center gap-3">
          <input
            type="checkbox"
            className="size-4 accent-primary"
            checked={keep}
            onChange={(e) => setKeep(e.target.checked)}
          />
          Keep v1.bin in the always profile
        </label>
      </div>
    </figure>
  )
}
