"use client"

import { useState } from "react"

export function CacheReads() {
  const [workers, setWorkers] = useState(6)
  const [size, setSize] = useState(2)
  const [warm, setWarm] = useState(false)
  const misses = warm ? 0 : 1
  const saved = (workers - misses) * size
  return (
    <figure
      id="reads"
      className="night-panel rounded-2xl border bg-card p-5 text-foreground shadow-xl shadow-sky-950/10 sm:p-7"
    >
      <figcaption className="flex flex-wrap items-center justify-between gap-2 text-sm font-semibold">
        <label htmlFor="workers">CI workers</label>
        <span className="font-mono">
          {workers} × {size} GiB
        </span>
      </figcaption>
      <input
        id="workers"
        type="range"
        min={1}
        max={12}
        value={workers}
        onChange={(event) => setWorkers(event.currentTarget.valueAsNumber)}
        className="mt-3 w-full cursor-pointer accent-primary"
      />
      <label className="mt-3 flex items-center justify-between gap-2 text-sm font-semibold">
        File size
        <select
          value={size}
          onChange={(e) => setSize(Number(e.target.value))}
          className="cursor-pointer rounded-lg border bg-muted px-3 py-2 font-mono text-sm"
        >
          {[1, 2, 4, 10, 40].map((value) => (
            <option key={value} value={value}>
              {value} GiB
            </option>
          ))}
        </select>
      </label>
      <label className="mt-3 flex cursor-pointer items-center gap-2 text-sm">
        <input
          type="checkbox"
          checked={warm}
          onChange={(event) => setWarm(event.currentTarget.checked)}
          className="size-4 accent-primary"
        />
        Start with a warm cache
      </label>
      <svg
        viewBox="0 0 360 64"
        className="my-5 block w-full"
        role="img"
        aria-label={`${misses} origin reads and ${workers - misses} shared cache hits`}
      >
        {Array.from({ length: 12 }, (_, i) => (
          <g
            key={i}
            transform={`translate(${i * 30} 0)`}
            fill={
              i < misses
                ? "var(--color-orange-500)"
                : i < workers
                  ? "var(--primary)"
                  : "var(--border)"
            }
          >
            <path d="M11 7h4v40h-4z" />
            <rect width="26" y="1" height="23" rx="5" />
            <rect width="26" y="32" height="7" rx="3" />
            {i < workers && (
              <path
                d="M5 10h16m-16 5h9"
                stroke="var(--background)"
                strokeWidth="2"
              />
            )}
          </g>
        ))}
        <rect
          y="47"
          width="356"
          height="14"
          rx="5"
          fill="var(--muted)"
          stroke="var(--border)"
        />
        <rect
          y="47"
          width={workers * 30 - 4}
          height="14"
          rx="5"
          fill="var(--primary)"
        />
        {misses > 0 && (
          <rect
            y="47"
            width="26"
            height="14"
            rx="5"
            fill="var(--color-orange-500)"
          />
        )}
      </svg>
      <div aria-live="polite" className="text-sm leading-6">
        <div className="flex flex-wrap gap-x-5">
          <span>
            <span className="mr-2 inline-block size-2 rounded-full bg-orange-500" />
            Origin · {misses * size} GiB
          </span>
          <span>
            <span className="mr-2 inline-block size-2 rounded-full bg-primary" />
            Cache · {saved} GiB
          </span>
        </div>
        <p className="mt-4 flex flex-wrap items-baseline gap-x-2 border-t pt-4">
          <strong className="text-3xl font-bold tracking-tight">
            {saved} GiB
          </strong>
          <span>saved at origin · {workers * size} GiB requested</span>
        </p>
      </div>
      <p className="mt-3 text-xs leading-5 text-muted-foreground">
        Example with sequential reads, empty local caches and no eviction.
        Counts payload bytes only.
      </p>
    </figure>
  )
}
