"use client"

import { useState } from "react"
import { GitBranch } from "lucide-react"

const methods = {
  "Merge commit":
    "M records both parents. The two topic commits remain in the history of main.",
  Squash:
    "S combines both changes into one new commit. Its only parent is the previous tip of main.",
  Rebase:
    "Crab replays C and D on main as two new commits. Their authors and messages stay the same.",
  "Fast-forward":
    "With no intervening commit on main, the branch pointer can move straight to D.",
}

export function MergeHistory() {
  const [method, setMethod] = useState<keyof typeof methods>("Merge commit")
  const [advanced, setAdvanced] = useState(true)
  const fast = method === "Fast-forward"
  const merge = method === "Merge commit"
  const rebase = method === "Rebase"
  const blocked = advanced && fast
  const summary = blocked
    ? "Main advanced to B. Git cannot fast-forward from B to D because B is outside the topic history."
    : methods[method]
  const tip = advanced ? 178 : 106
  const commits: [number, number, string][] = [
    [106, 46, "A"],
    [178, 117, "C"],
    [257, 117, "D"],
  ]
  if (advanced) commits.push([178, 46, "B"])
  if (!fast) commits.push([399, 46, merge ? "M" : rebase ? "D′" : "S"])
  if (rebase) commits.push([315, 46, "C′"])
  return (
    <figure className="not-prose schematic my-6 rounded-2xl border bg-card p-4 sm:p-6">
      <figcaption className="flex flex-wrap items-center justify-between gap-2 text-base font-semibold">
        <span className="flex items-center gap-2">
          <GitBranch size={17} /> Compare histories
        </span>
        <label className="flex items-center gap-2 py-1 text-sm font-medium text-muted-foreground">
          <input
            className="size-4 accent-primary"
            type="checkbox"
            checked={advanced}
            onChange={(e) => setAdvanced(e.target.checked)}
          />{" "}
          Advance main
        </label>
      </figcaption>
      <svg
        viewBox="0 0 448 162"
        className="my-3 w-full rounded-lg bg-muted font-mono text-[15px]"
        role="img"
        aria-label={method + ". " + summary}
      >
        <g strokeWidth="2.5" fill="none" strokeLinecap="round">
          <path d={`M72 46H${tip}`} stroke="var(--foreground)" />
          <path
            d="M106 46C138 46 126 117 178 117H257"
            stroke="var(--primary)"
          />
          {!fast && (
            <path
              d={`M${tip} 46H399`}
              stroke="var(--primary)"
              strokeDasharray="5 5"
            />
          )}
          {merge && (
            <path d="M257 117C355 117 331 46 399 46" stroke="var(--primary)" />
          )}
          {rebase && (
            <path
              d="M178 117Q265 126 315 46M257 117Q350 126 399 46"
              stroke="var(--wire)"
              strokeDasharray="3 5"
            />
          )}
        </g>
        <g fill="var(--foreground)">
          <text x="13" y="51">
            main
          </text>
          <text x="13" y="122">
            topic
          </text>
        </g>
        {commits.map(([x, y, label]) => (
          <g key={label}>
            <circle
              cx={x}
              cy={y}
              r="14"
              fill="var(--card)"
              stroke="var(--primary)"
              strokeWidth="2"
            />
            <text
              x={x}
              y={y + 5}
              textAnchor="middle"
              fill="var(--primary)"
              fontWeight="bold"
            >
              {label}
            </text>
          </g>
        ))}
        <g
          transform={
            fast && !blocked
              ? "translate(257 117)"
              : `translate(${blocked ? tip : 399} 46)`
          }
        >
          <circle r="19" fill="none" stroke="var(--signal)" strokeWidth="2.5" />
          <text
            y="-25"
            textAnchor="middle"
            fill="var(--foreground)"
            fontSize="14"
          >
            tip
          </text>
        </g>
      </svg>
      <div
        className="flex flex-wrap gap-1.5"
        role="group"
        aria-label="Merge method"
      >
        {(Object.keys(methods) as (keyof typeof methods)[]).map((m) => (
          <button
            type="button"
            key={m}
            onClick={() => setMethod(m)}
            aria-pressed={m === method}
            className="guide-choice"
          >
            {m}
          </button>
        ))}
      </div>
      <p
        aria-live="polite"
        className="mt-4 text-sm leading-6 text-muted-foreground"
      >
        <strong className="text-foreground">
          {blocked ? "Blocked. " : "Result. "}
        </strong>
        {summary}
      </p>
    </figure>
  )
}
