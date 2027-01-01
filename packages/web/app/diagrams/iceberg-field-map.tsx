"use client"

import { useState } from "react"

const source = [
  [1, "order_id"],
  [2, "depot"],
  [3, "units"],
] as const

export function IcebergFieldMap() {
  const [replaced, setReplaced] = useState(false)
  const target = [
    source[0],
    source[2],
    replaced ? ([4, "depot"] as const) : ([2, "hub"] as const),
  ]
  return (
    <figure
      id="practice"
      className="not-prose my-6 rounded-xl border p-4 text-sm sm:p-6"
    >
      <figcaption className="mb-3 font-semibold">
        Which change can preserve the old report?
      </figcaption>
      <div className="inline-flex flex-wrap gap-1 rounded-lg bg-muted p-1">
        {["Rename + move", "Drop + recreate"].map((label, i) => (
          <button
            key={label}
            type="button"
            aria-pressed={replaced === (i === 1)}
            onClick={() => setReplaced(i === 1)}
            className="min-h-10 cursor-pointer rounded-md px-3 text-xs font-medium aria-pressed:bg-card aria-pressed:text-primary aria-pressed:shadow-sm sm:text-sm"
          >
            {label}
          </button>
        ))}
      </div>
      <svg
        className="mt-4 w-full font-mono"
        viewBox="0 0 400 170"
        role="img"
        aria-label={
          replaced
            ? "ID 2 is missing. The new depot has ID 4."
            : "ID 2 moved from depot to hub. Other fields keep their IDs."
        }
      >
        {source.map(([id], i) => {
          const dest = target.findIndex(([key]) => key === id)
          const y = 51 + 44 * i
          return (
            <path
              key={id}
              d={
                dest === -1
                  ? `M146 ${y}h33m42 44h33`
                  : `M146 ${y}C208 ${y} 192 ${51 + 44 * dest} 254 ${51 + 44 * dest}`
              }
              stroke={
                dest === -1
                  ? "var(--color-orange-500)"
                  : id === 2
                    ? "var(--primary)"
                    : "var(--muted-foreground)"
              }
              strokeWidth={id === 2 ? 2.5 : 1.25}
              strokeDasharray={dest === -1 ? "4 3" : undefined}
              fill="none"
            />
          )
        })}
        {[source, target].map((fields, side) => (
          <g key={side} transform={`translate(${side * 252 + 2},0)`}>
            <text y="17" fill="var(--muted-foreground)" fontSize="13">
              {side ? "Proposed" : "Original"}
            </text>
            {fields.map(([id, name], i) => (
              <g key={id} transform={`translate(0,${33 + 44 * i})`}>
                <rect
                  width="144"
                  height="36"
                  rx="7"
                  fill={
                    id === 2 || id === 4
                      ? "var(--primary-muted)"
                      : "var(--muted)"
                  }
                  stroke={
                    replaced && (id === 2 || id === 4)
                      ? "var(--color-orange-500)"
                      : "var(--border)"
                  }
                />
                <text y="23" x="9" fontSize="15" fill="var(--primary)">
                  #{id}
                </text>
                <text y="23" x="43" fontSize="15" fill="var(--foreground)">
                  {name}
                </text>
              </g>
            ))}
          </g>
        ))}
      </svg>
      <div role="status" className="border-l-2 border-primary pl-4 leading-6">
        {replaced ? (
          <>
            <strong>Needs review.</strong> ID 2 disappeared. Reusing the name
            depot for ID 4 cannot restore its original identity.
          </>
        ) : (
          <>
            <strong>All three IDs survive.</strong> The report can keep its
            column names with this projection.
            <code className="mt-2 block font-mono text-xs text-primary sm:text-sm">
              SELECT order_id, hub AS depot, units FROM shipments
            </code>
          </>
        )}
      </div>
    </figure>
  )
}
