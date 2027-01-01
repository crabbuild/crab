"use client"

import { useState } from "react"
import {
  Check,
  CircleDashed,
  GitCommitHorizontal,
  GitPullRequest,
  Play,
  RotateCcw,
  X,
} from "lucide-react"
import { cn } from "@/lib/utils"

const reports = [
  {
    status: "Missing",
    run: "Missing",
    action: "Run on current commit",
    finding: "The green result belongs to the previous commit.",
  },
  {
    status: "Passed",
    run: "Failed",
    action: "Rerun failed check",
    finding:
      "The status passed, but the check run timed out. Both report ci/test.",
  },
  {
    status: "Passed",
    run: "Passed",
    action: "Replay example",
    finding:
      "Both reports now pass on the current commit. This requirement is satisfied.",
  },
] as const

export function CheckHistory() {
  const [step, setStep] = useState(0)
  const report = reports[step]
  const passed = report.status === "Passed" && report.run === "Passed"
  const Action = passed ? RotateCcw : Play
  return (
    <figure
      id="practice"
      className="not-prose scroll-mt-24 overflow-hidden rounded-2xl border border-slate-700 bg-[#0d2439] text-sm text-white shadow-xl shadow-sky-950/10"
    >
      <figcaption className="flex flex-wrap items-center justify-between gap-2 border-b border-white/15 bg-white/5 px-5 py-4">
        <span className="inline-flex items-center gap-2 font-semibold">
          <GitPullRequest size={17} className="text-cyan-300" /> Update fare
          rules{" "}
          <span className="font-mono font-normal text-slate-300">#84</span>
        </span>
        <span className="text-xs text-slate-300">Practice PR</span>
      </figcaption>
      <div className="p-4 sm:p-6">
        <div className="grid grid-cols-[minmax(0,1fr)_auto_auto] items-center gap-x-3 gap-y-5 sm:gap-x-7">
          <span className="font-mono text-xs text-cyan-200">ci/test</span>
          <span className="text-xs text-slate-300">Status</span>
          <span className="text-xs text-slate-300">Check run</span>
          {["a21f77e", "e84b39c"].map((sha, i) => (
            <div key={sha} className="contents">
              <div className="relative flex items-center gap-2">
                {i === 0 && (
                  <span
                    aria-hidden
                    className="absolute top-1/2 left-[9px] h-[calc(100%+1.25rem)] w-px bg-slate-500"
                  />
                )}
                <GitCommitHorizontal
                  size={19}
                  className={cn(
                    "relative shrink-0 bg-[#0d2439]",
                    i ? "text-cyan-300" : "text-slate-400"
                  )}
                />
                <div>
                  <div className="font-mono text-xs sm:text-sm">{sha}</div>
                  <div className="text-xs text-slate-300">
                    {i ? "Current" : "Previous"}
                  </div>
                </div>
              </div>
              {[i ? report.status : "Passed", i ? report.run : "Passed"].map(
                (value, j) => {
                  const Icon =
                    value === "Passed"
                      ? Check
                      : value === "Failed"
                        ? X
                        : CircleDashed
                  return (
                    <span
                      key={j}
                      className={cn(
                        "flex items-center gap-1 text-xs sm:gap-2 sm:text-sm",
                        value === "Passed"
                          ? "text-emerald-300"
                          : value === "Failed"
                            ? "text-orange-300"
                            : "text-slate-300"
                      )}
                    >
                      <Icon size={15} />
                      {value}
                    </span>
                  )
                }
              )}
            </div>
          ))}
        </div>
        <div className="mt-5 border-t border-white/15 pt-4" role="status">
          <p
            className={cn(
              "font-semibold",
              passed ? "text-emerald-300" : "text-orange-300"
            )}
          >
            {passed ? "ci/test passed" : "Merge blocked"}
          </p>
          <p className="mt-1 min-h-11 leading-relaxed text-slate-200">
            {report.finding}
          </p>
        </div>
        <button
          type="button"
          onClick={() => setStep((step + 1) % reports.length)}
          className="mt-3 inline-flex min-h-11 cursor-pointer items-center justify-center gap-2 rounded-lg bg-cyan-200 px-4 font-semibold text-slate-950 transition hover:bg-cyan-100 focus-visible:outline-2 focus-visible:outline-offset-4"
        >
          <Action size={15} />
          {report.action}
        </button>
      </div>
    </figure>
  )
}
