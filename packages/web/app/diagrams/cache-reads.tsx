"use client"

import { useState } from "react"

export function CacheReads() {
  const [workers, setWorkers] = useState(6)
  const [warm, setWarm] = useState(false)
  const misses = warm ? 0 : 1
  const saved = (workers - misses) * 2
  return (
    <figure className="rounded-2xl border bg-card p-5 sm:p-7">
      <figcaption className="flex flex-wrap items-center justify-between gap-2 text-sm font-semibold">
        <label htmlFor="workers">CI workers</label>
        <span className="font-mono">{workers} × 2 GiB</span>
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
            Origin · {misses * 2} GiB
          </span>
          <span>
            <span className="mr-2 inline-block size-2 rounded-full bg-primary" />
            Cache · {saved} GiB
          </span>
        </div>
        <p className="mt-3 border-t pt-4 font-semibold">
          {saved} GiB less traffic from origin out of {workers * 2} GiB
          requested.
        </p>
      </div>
    </figure>
  )
}
