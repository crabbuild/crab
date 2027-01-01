"use client"

import { useId, useState } from "react"
import {
  CircleCheck,
  CircleX,
  GitMerge,
  GitPullRequest,
  RotateCcw,
  Undo2,
} from "lucide-react"

type Stage = "blocked" | "fixed" | "merged"

const stages = {
  blocked: {
    status: "Merge blocked",
    detail: "5 of 6 readings. The evening row is missing.",
    action: "Restore Lagoon row",
    icon: Undo2,
    next: "fixed",
  },
  fixed: {
    status: "Check passed",
    detail: "All 6 readings are present. Only Reef changed.",
    action: "Merge example",
    icon: GitMerge,
    next: "merged",
  },
  merged: {
    status: "Merged into main",
    detail: "51 sightings. The original 48 are still in Git history.",
    action: "Replay review",
    icon: RotateCcw,
    next: "blocked",
  },
} as const

function BranchGraph({ stage }: { stage: Stage }) {
  const grid = useId()
  const fixed = stage !== "blocked"
  const merged = stage === "merged"
  return (
    <svg
      viewBox="0 0 478 86"
      role="img"
      aria-label={
        merged
          ? "The corrected branch merges into main."
          : fixed
            ? "A second commit passes the required check."
            : "The survey branch fails its first check. Main is unchanged."
      }
      className="w-full font-mono text-[19px] sm:text-[14px]"
    >
      <defs>
        <pattern id={grid} width="14" height="14" patternUnits="userSpaceOnUse">
          <circle
            cx="1"
            cy="1"
            r=".85"
            fill="var(--muted-foreground)"
            opacity=".35"
          />
        </pattern>
      </defs>
      <rect width="478" height="86" fill={`url(#${grid})`} />
      <g fill="none" strokeWidth="2.5" strokeLinecap="round">
        <path stroke="var(--sky)" d="M15 25H102" />
        <path stroke="var(--sky)" opacity={merged ? 1 : 0.42} d="M102 25H463" />
        <path stroke="var(--sky)" d="M102 25C140 25 132 64 170 64H218" />
        <path
          stroke={fixed ? "var(--pass)" : "var(--sky)"}
          opacity={fixed ? 1 : 0.38}
          strokeDasharray={fixed ? undefined : "4 6"}
          d="M218 64H310"
        />
        <path
          stroke={merged ? "var(--pass)" : "var(--sky)"}
          opacity={merged ? 1 : 0.38}
          strokeDasharray={merged ? undefined : "4 6"}
          d="M310 64H330C368 64 360 25 398 25"
        />
      </g>
      <g fill="var(--panel)" stroke="var(--sky)" strokeWidth="2.5">
        <circle cx="40" cy="25" r="4" />
        <circle cx="102" cy="25" r="6" />
        <circle cx="218" cy="64" r="8" stroke="var(--fail)" />
        <path
          d="M215 61l6 6m-6 0 6-6"
          strokeWidth="1.75"
          stroke="var(--fail)"
        />
        {fixed && (
          <g stroke="var(--pass)">
            <circle cx="310" cy="64" r="8" />
            <path strokeWidth="1.75" d="M306 64l3 3 5-6" />
          </g>
        )}
        {merged && <circle cx="398" cy="25" r="7" stroke="var(--pass)" />}
      </g>
      <circle
        cx={merged ? 398 : fixed ? 310 : 218}
        cy={merged ? 25 : 64}
        r="15"
        fill={fixed ? "var(--pass)" : "var(--fail)"}
        opacity=".16"
      />
      <text x="15" y="69" fill="var(--sky)">
        survey-fix
      </text>
      <text x="417" y="17" fill="var(--sky)">
        main
      </text>
    </svg>
  )
}

export function SurveyReview({
  showChanges = false,
}: {
  showChanges?: boolean
}) {
  const [stage, setStage] = useState<Stage>("blocked")
  const { status, detail, action, icon: Icon, next } = stages[stage]
  const blocked = stage === "blocked"
  const StatusIcon = blocked
    ? CircleX
    : stage === "fixed"
      ? CircleCheck
      : GitMerge
  const rows = [
    ["Harbour", 20, 20],
    ["Lagoon", 10, blocked ? 4 : 10],
    ["Reef", 18, 21],
  ] as const
  return (
    <figure className="overflow-hidden rounded-2xl border border-white/15 bg-(--panel) text-white shadow-[0_18px_50px_-25px_#0b223d99] [--fail:#ffb27c] [--panel:#0b223d] [--pass:#67e8b8] [--sky:#76e5f8]">
      <figcaption className="flex flex-wrap items-center justify-between gap-2 border-b border-white/15 bg-white/5 px-4 py-3.5 text-sm sm:px-7">
        <span className="flex items-center gap-2 font-semibold">
          <GitPullRequest size={17} className="text-(--sky)" />
          coast / survey{" "}
          <span className="font-mono font-normal text-white/70">#42</span>
        </span>
        <span className="font-mono text-xs text-white/75">Example PR</span>
      </figcaption>
      <div className="px-4 pt-2 pb-4 sm:px-7 sm:pb-6">
        <BranchGraph stage={stage} />
        <table className="w-full text-right text-sm tabular-nums sm:text-base">
          <caption className="sr-only">
            Daily sightings by site before and after the proposed change
          </caption>
          <thead className="text-xs text-white/75 sm:text-sm">
            <tr>
              <th className="py-2.5 text-left font-normal">Site</th>
              <th className="font-normal">Before</th>
              <th className="font-normal">
                {stage === "merged" ? "Merged" : "Proposed"}
              </th>
              <th className="font-normal">Change</th>
            </tr>
          </thead>
          <tbody>
            {rows.map(([site, before, after]) => {
              const change = after - before
              return (
                <tr key={site} className="border-t border-white/15">
                  <th scope="row" className="py-2.5 text-left font-medium">
                    {site}
                  </th>
                  <td className="font-mono text-white/75">{before}</td>
                  <td className="font-mono">{after}</td>
                  <td
                    className="font-mono"
                    style={{
                      color:
                        change < 0
                          ? "var(--fail)"
                          : change > 0
                            ? "var(--pass)"
                            : "inherit",
                    }}
                  >
                    {change > 0 ? "+" : ""}
                    {change || "–"}
                  </td>
                </tr>
              )
            })}
          </tbody>
        </table>
        {showChanges && (
          <details className="group border-t border-white/15 text-sm">
            <summary className="cursor-pointer pt-3 text-(--sky) hover:underline">
              Inspect changed rows
            </summary>
            <div
              className="mt-3 overflow-hidden rounded-lg border border-white/15 font-mono text-xs sm:text-sm"
              aria-live="polite"
            >
              <p className="bg-white/5 px-3 py-2 text-white/70">
                site,period,sightings
              </p>
              {blocked && (
                <p className="bg-orange-400/10 px-3 py-1.5 text-(--fail)">
                  − Lagoon,evening,6
                </p>
              )}
              <p className="bg-orange-400/10 px-3 py-1.5 text-(--fail)">
                − Reef,evening,11
              </p>
              <p className="bg-emerald-400/10 px-3 py-1.5 text-(--pass)">
                + Reef,evening,14
              </p>
            </div>
            <p className="mt-2 text-xs leading-5 text-white/75">
              {blocked
                ? "The Reef correction also deletes a Lagoon reading."
                : "The Lagoon reading is unchanged. Only Reef’s evening count differs."}
            </p>
          </details>
        )}
        <div className="mt-3 flex flex-wrap items-center justify-between gap-4 border-t border-white/20 pt-5">
          <div role="status" aria-atomic="true" className="min-w-44 flex-1">
            <p
              className="flex items-center gap-2 text-sm font-semibold"
              style={{ color: blocked ? "var(--fail)" : "var(--pass)" }}
            >
              <StatusIcon size={17} />
              {status}
            </p>
            <p className="mt-1.5 text-sm text-white/80">{detail}</p>
          </div>
          <button
            type="button"
            className="inline-flex min-h-11 cursor-pointer items-center justify-center gap-2 rounded-lg bg-(--sky) px-4 text-sm font-semibold text-(--panel) hover:bg-white focus-visible:outline-2 focus-visible:outline-offset-4 focus-visible:outline-white max-sm:w-full"
            onClick={() => setStage(next)}
          >
            <Icon size={16} />
            {action}
          </button>
        </div>
      </div>
    </figure>
  )
}
