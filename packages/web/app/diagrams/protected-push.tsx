"use client"

import { useState } from "react"

export function ProtectedPush() {
  const [extra, setExtra] = useState(true)
  const [rewrite, setRewrite] = useState(false)
  const allowed = !extra && !rewrite
  return (
    <figure className="schematic rounded-2xl border bg-card p-5 sm:p-7">
      <figcaption className="flex flex-wrap justify-between gap-2 text-sm font-semibold">
        Proposed update <code>refs/heads/train</code>
      </figcaption>
      <svg
        className="my-5 w-full"
        viewBox="0 0 354 116"
        role="img"
        aria-label={
          rewrite
            ? "Proposed commit forks before the current branch tip"
            : "Proposed commit extends the current branch tip"
        }
      >
        <path d="M24 47H165" strokeWidth="3" stroke="var(--muted-foreground)" />
        <path
          d={rewrite ? "M80 47C148 47 144 87 210 87H319" : "M165 47H319"}
          stroke="var(--primary)"
          strokeWidth="3"
          strokeDasharray={allowed ? undefined : "5 5"}
          fill="none"
        />
        <g strokeWidth="3" fill="var(--card)" stroke="var(--muted-foreground)">
          {[24, 80, 165].map((x) => (
            <circle key={x} cx={x} cy="47" r="6" />
          ))}
          <circle
            cx="319"
            cy={rewrite ? 87 : 47}
            r="8"
            stroke="var(--primary)"
            fill={allowed ? "var(--primary)" : "var(--card)"}
          />
        </g>
        <g fill="currentColor" fontSize="13" className="font-mono">
          <text x="165" y="24" textAnchor="middle">
            current
          </text>
          <text x="346" y={rewrite ? 64 : 24} textAnchor="end">
            proposed
          </text>
          <text x="14" y="109" fill="var(--muted-foreground)">
            {rewrite ? "History diverges" : "Fast-forward"}
          </text>
        </g>
      </svg>
      <p className="mb-3 border-y py-3 font-mono text-sm">+ models/reef.bin</p>
      <div className="space-y-3 text-sm">
        <label className="flex items-center gap-3">
          <input
            type="checkbox"
            className="size-4 accent-primary"
            checked={extra}
            onChange={(e) => setExtra(e.target.checked)}
          />
          Include data/train.csv
        </label>
        <label className="flex items-center gap-3">
          <input
            type="checkbox"
            className="size-4 accent-primary"
            checked={rewrite}
            onChange={(e) => setRewrite(e.target.checked)}
          />
          Rewrite branch history
        </label>
      </div>
      <p
        className="mt-5 rounded-lg bg-muted p-4 text-sm leading-6"
        aria-live="polite"
      >
        <strong>{allowed ? "Checks pass." : "Branch unchanged."}</strong>{" "}
        {extra && "The data file is outside the allowed directory. "}
        {rewrite && "The update would discard a commit."}
        {allowed &&
          "The new commit extends the branch and only changes the allowed path."}
      </p>
    </figure>
  )
}
