"use client"

import { useState } from "react"

export function RegistryQuota() {
  const [reuse, setReuse] = useState(true)
  const [quota, setQuota] = useState(500)
  const added = reuse ? 60 : 220
  const required = 360 + added
  const room = quota - required
  return (
    <figure className="schematic rounded-2xl border bg-card p-5 sm:p-7">
      <figcaption className="flex flex-wrap justify-between gap-2 font-semibold">
        Generic registry{" "}
        <span className="font-mono text-sm text-muted-foreground">
          360 MiB in use
        </span>
      </figcaption>
      <svg
        viewBox="0 0 360 108"
        className="my-4 w-full"
        role="img"
        aria-label={
          "New blobs need " +
          added +
          " MiB. Total " +
          required +
          " MiB against a quota of " +
          quota +
          " MiB."
        }
      >
        <rect
          x="8"
          y="39"
          width="180"
          height="30"
          rx="3"
          fill="var(--muted-foreground)"
        />
        <rect
          x="188"
          y="39"
          width={added / 2}
          height="30"
          rx="3"
          fill="var(--primary)"
        />
        {room < 0 && (
          <rect
            x={8 + quota / 2}
            y="39"
            width={-room / 2}
            height="30"
            fill="var(--signal)"
          />
        )}
        <path
          d={"M" + (8 + quota / 2) + " 26v54"}
          stroke="currentColor"
          strokeWidth="2"
          strokeDasharray="3 2"
        />
        <g fill="currentColor" fontSize="13" className="font-mono">
          <text x={8 + quota / 2} textAnchor="end" y="17">
            Quota {quota} MiB
          </text>
          <text x="8" y="95">
            Existing 360
          </text>
          <text x="188" y="95">
            New +{added} MiB
          </text>
        </g>
      </svg>
      <label className="flex items-center gap-3 text-sm">
        <input
          type="checkbox"
          checked={reuse}
          onChange={(e) => setReuse(e.target.checked)}
          className="size-4 shrink-0 accent-primary"
        />
        Reuse the 160 MiB archive by digest
      </label>
      <label className="mt-5 block text-sm">
        Payload quota · {quota} MiB
        <input
          className="mt-2 block w-full accent-primary"
          type="range"
          min={360}
          max={660}
          step={10}
          value={quota}
          onChange={(e) => setQuota(e.target.valueAsNumber)}
        />
      </label>
      <p
        className="mt-5 border-t pt-4 text-sm font-semibold"
        aria-live="polite"
      >
        {room < 0
          ? "Over quota by " + -room + " MiB."
          : room + " MiB left after publishing."}{" "}
        Total required · {required} MiB
      </p>
    </figure>
  )
}
