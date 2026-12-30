"use client"

import { useState } from "react"

const blockers = ["#41 · Verify data", "#42 · Review schema"]

export function IssueBlockers() {
  const [closed, setClosed] = useState([false, false])
  const remaining = closed.filter((value) => !value).length
  const status = remaining ? "Blocked" : "Ready"
  return (
    <figure className="not-prose schematic my-6 rounded-xl border bg-card p-4 sm:p-5">
      <figcaption className="font-semibold">
        What unblocks the release?
      </figcaption>
      <svg
        viewBox="0 0 326 117"
        className="mx-auto my-3 w-full max-w-md font-mono text-[13px]"
        role="img"
        aria-label={`Release issue 43 depends on 41 and 42. ${remaining} open.`}
      >
        {blockers.map((name, i) => (
          <g key={name} transform={`translate(1 ${i * 61 + 8})`}>
            <path
              d={`M116 20 C155 20 151 ${i ? -10 : 51} 188 ${i ? -10 : 51}`}
              fill="none"
              stroke={closed[i] ? "var(--wire)" : "var(--primary)"}
              strokeWidth="2"
              strokeDasharray={closed[i] ? "4 3" : undefined}
            />
            <rect width="116" height="40" rx="7" fill="var(--muted)" />
            <text x="58" y="25" textAnchor="middle" fill="var(--foreground)">
              #{41 + i} {closed[i] ? "Closed" : "Open"}
            </text>
          </g>
        ))}
        <path
          d="M182 53l7 6-7 6"
          stroke="var(--primary)"
          fill="none"
          strokeWidth="2"
        />
        <rect
          x="193"
          y="28"
          width="132"
          height="62"
          rx="8"
          fill="var(--primary-muted)"
          stroke="var(--primary)"
        />
        <text x="259" y="52" textAnchor="middle" fill="var(--foreground)">
          #43 Release
        </text>
        <text
          x="259"
          y="72"
          textAnchor="middle"
          fill="var(--primary)"
          fontWeight="bold"
        >
          {status}
        </text>
      </svg>
      <div
        role="group"
        aria-label="Mark blockers as closed"
        className="flex flex-wrap gap-2"
      >
        {blockers.map((name, i) => (
          <button
            key={name}
            type="button"
            className="guide-choice"
            aria-pressed={closed[i]}
            onClick={() =>
              setClosed(closed.map((value, j) => (i === j ? !value : value)))
            }
          >
            {name}
          </button>
        ))}
      </div>
      <p aria-live="polite" className="mt-3 text-sm leading-6">
        {remaining === 2
          ? "Select an issue to close it in this example."
          : remaining
            ? "One blocker is still open. Close it to make #43 ready."
            : "Both blockers are closed. #43 is ready for work and remains open."}
      </p>
    </figure>
  )
}
