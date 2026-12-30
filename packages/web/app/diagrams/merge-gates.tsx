"use client"

import { useState } from "react"
import { Check, GitPullRequest, GitMerge, CircleDashed } from "lucide-react"
import { cn } from "@/lib/utils"

const rules = {
  protection: [
    ["Eligible approval", "Request a review from a writer."],
    ["Required CI passed", "Wait for ci/test on this head."],
    ["Up to date", "Update the branch and recheck the new head."],
  ],
  checks: [
    ["Commit status passed", "The newest ci/test status must pass."],
    [
      "Check run passed",
      "The latest run also needs to pass when both reports exist.",
    ],
    [
      "Both on this head",
      "Reports on an older commit cannot clear this requirement.",
    ],
  ],
  reviews: [
    ["Current head", "Request a fresh approval after a push."],
    [
      "Write access",
      "A reader’s approval is visible but does not meet this rule.",
    ],
    [
      "Code owner",
      "The example requires an owner of the changed path to approve.",
    ],
  ],
}

export function MergeGates({ example }: { example: keyof typeof rules }) {
  const [passed, update] = useState([true, false, true])
  const items = rules[example]
  const missing = items.filter((_, i) => !passed[i])
  const ready = !missing.length
  const State = ready ? GitMerge : GitPullRequest
  const result =
    example === "checks"
      ? "Named check satisfied"
      : example === "reviews"
        ? "Owner approval counts"
        : "Ready to merge"
  return (
    <figure className="not-prose schematic @container my-7 overflow-hidden rounded-xl border bg-card text-sm">
      <figcaption className="flex flex-wrap items-center gap-x-3 gap-y-1 border-b bg-muted px-4 py-3 font-mono text-xs text-muted-foreground">
        <State size={17} className="text-primary" />
        Example PR #42<span className="ml-auto">topic → main</span>
      </figcaption>
      <div className="grid gap-4 p-4 @min-[32rem]:grid-cols-[1fr_0.9fr]">
        <div
          role="group"
          aria-label="Change example conditions"
          className="divide-y"
        >
          {items.map(([title], i) => {
            const Icon = passed[i] ? Check : CircleDashed
            return (
              <button
                type="button"
                aria-pressed={passed[i]}
                key={title}
                onClick={() => update(passed.map((v, j) => (i === j ? !v : v)))}
                className="flex w-full items-center gap-2.5 py-3 text-left font-medium hover:text-primary"
              >
                <Icon
                  size={19}
                  className={cn(
                    "shrink-0",
                    passed[i] ? "text-primary" : "text-muted-foreground"
                  )}
                />
                {title}
                <span className="ml-auto text-xs text-muted-foreground">
                  {passed[i] ? "Yes" : "No"}
                </span>
              </button>
            )
          })}
        </div>
        <div className="rounded-lg bg-muted px-4 py-3" aria-live="polite">
          <svg
            viewBox="0 0 220 20"
            role="img"
            className="mb-3 h-5 w-full"
            aria-label={3 - missing.length + " of 3 requirements met"}
          >
            {passed.map((ok, i) => (
              <g key={i}>
                <rect
                  x={i * 75}
                  width="68"
                  y="6"
                  height="8"
                  rx="4"
                  fill={ok ? "var(--primary)" : "none"}
                  stroke={ok ? "var(--primary)" : "var(--muted-foreground)"}
                  strokeDasharray={ok ? undefined : "3 3"}
                />
              </g>
            ))}
          </svg>
          <strong className="text-base">
            {ready ? result : missing.length + " of 3 missing"}
          </strong>
          <p className="mt-1 leading-5 text-muted-foreground">
            {ready
              ? "All the requirements in this example pass."
              : missing[0][1]}
          </p>
        </div>
      </div>
    </figure>
  )
}
