"use client"

import { useId, useState } from "react"
import {
  Box,
  Boxes,
  Braces,
  ChartColumn,
  Cloud,
  Database,
  File,
  FileCheck,
  FolderGit2,
  GitBranch,
  GitMerge,
  HardDrive,
  KeyRound,
  Layers,
  Lock,
  Package,
  Server,
  Table,
  Terminal,
  Users,
} from "lucide-react"

const symbols = {
  Box,
  Boxes,
  Braces,
  ChartColumn,
  Cloud,
  Database,
  File,
  FileCheck,
  FolderGit2,
  GitBranch,
  GitMerge,
  HardDrive,
  KeyRound,
  Layers,
  Lock,
  Package,
  Server,
  Table,
  Terminal,
  Users,
}
type Stage = [icon: keyof typeof symbols, label: string, detail: string]
export type Trace = { title: string; steps: [Stage, Stage, Stage] }

export function PathTrace({ title, steps }: Trace) {
  const id = useId()
  const [active, setActive] = useState(0)
  return (
    <figure className="schematic not-prose min-w-0 overflow-hidden rounded-2xl border bg-card text-foreground">
      <figcaption className="flex flex-wrap items-center justify-between gap-1 border-b px-4 py-3 text-sm font-semibold sm:px-5">
        {title}
        <span className="font-mono text-xs font-normal text-muted-foreground">
          Select a step · 0{active + 1} / 03
        </span>
      </figcaption>
      <div className="relative mx-auto max-w-[36rem]">
        <svg
          className="block w-full"
          viewBox="0 0 480 136"
          role="img"
          aria-label={steps.map((step) => step[1]).join(" → ")}
        >
          <defs>
            <pattern
              id={id}
              width="20"
              height="20"
              patternUnits="userSpaceOnUse"
            >
              <circle cx="3" cy="3" r="1" fill="var(--wire)" />
            </pattern>
          </defs>
          <rect width="480" height="136" fill={`url(#${id})`} opacity=".5" />
          {steps.map(([icon, label], index) => {
            const Glyph = symbols[icon]
            const current = active === index
            const ink = current ? "var(--primary)" : "var(--muted-foreground)"
            return (
              <g key={label} transform={`translate(${80 + 160 * index} 64)`}>
                {index < 2 && (
                  <g
                    stroke={index < active ? "var(--primary)" : "var(--wire)"}
                    strokeWidth="2"
                    fill="none"
                  >
                    <path
                      d="M54 8H99"
                      strokeDasharray="4 3"
                      className={index < active ? "flow-pulse" : undefined}
                    />
                    <path d="M96 4l5 4-5 4" />
                  </g>
                )}
                <path
                  d="M-54 16 0-12 54 16 0 44Z"
                  fill="var(--wire)"
                  opacity=".36"
                />
                <g
                  className="motion-safe:transition-transform"
                  style={{ transform: current ? "translateY(-5px)" : "none" }}
                >
                  <path
                    d="M-54 0v12L0 40l54-28V0"
                    fill={current ? "var(--primary)" : "var(--muted)"}
                    stroke={ink}
                    strokeLinejoin="round"
                  />
                  <path d="M0 28v12l54-28V0Z" fill={ink} opacity=".2" />
                  <path
                    d="M-54 0 0-28 54 0 0 28Z"
                    fill={current ? "var(--primary-muted)" : "var(--card)"}
                    stroke={ink}
                    strokeLinejoin="round"
                  />
                  <Glyph
                    x={-14}
                    y={-15}
                    width="28"
                    height="28"
                    strokeWidth={1.65}
                    color={ink}
                  />
                  <circle
                    cx="40"
                    cy="12"
                    r="2.7"
                    fill={current ? "var(--signal)" : ink}
                  />
                </g>
              </g>
            )
          })}
        </svg>
        <div className="grid grid-cols-3" role="group" aria-label={title}>
          {steps.map(([, label], index) => (
            <button
              key={label}
              type="button"
              aria-pressed={active === index}
              aria-controls={id + "note"}
              onClick={() => setActive(index)}
              className="trace-stage px-1 pt-1 pb-4 text-center text-xs font-semibold text-balance text-muted-foreground hover:text-primary aria-pressed:text-primary sm:text-sm"
            >
              {label}
            </button>
          ))}
        </div>
      </div>
      <div
        id={id + "note"}
        aria-live="polite"
        className="min-h-24 border-t bg-muted/40 px-4 py-4 text-sm leading-6 text-muted-foreground sm:px-5"
      >
        <strong className="mr-2 text-foreground">{steps[active][1]}</strong>
        {steps[active][2]}
      </div>
    </figure>
  )
}
