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
export type Trace = {
  view?: "network" | "history" | "records"
  title: string
  steps: [Stage, Stage, Stage]
}

export function PathTrace({ title, steps, view }: Trace) {
  const id = useId()
  const [active, setActive] = useState(0)
  if (view === "records") {
    const [icon, label, detail] = steps[active]
    const Glyph = symbols[icon]
    return (
      <figure className="not-prose schematic @container my-5 rounded-xl border bg-card text-foreground">
        <figcaption className="border-b px-4 py-3 text-sm font-semibold">
          {title}
        </figcaption>
        <div className="grid items-stretch @min-[28rem]:grid-cols-[2fr_3fr]">
          <div
            className="flex flex-wrap gap-1 p-2 @min-[28rem]:flex-col"
            role="group"
            aria-label={title}
          >
            {steps.map(([name, text], i) => {
              const Icon = symbols[name]
              return (
                <button
                  key={text}
                  type="button"
                  aria-controls={id}
                  aria-pressed={i === active}
                  onClick={() => setActive(i)}
                  className="flex items-center gap-2 rounded-md px-2 py-2.5 text-left text-sm font-medium text-muted-foreground hover:bg-muted aria-pressed:bg-primary-muted aria-pressed:text-primary @min-[28rem]:grow"
                >
                  <Icon size={17} className="shrink-0" />
                  {text}
                </button>
              )
            })}
          </div>
          <div
            id={id}
            aria-live="polite"
            className="rounded-b-xl bg-muted p-4 text-sm leading-6 @min-[28rem]:rounded-bl-none"
          >
            <div className="mb-2 flex items-center gap-3">
              <svg
                role="img"
                viewBox="0 0 72 42"
                className="w-[4.5rem] shrink-0"
                aria-label={label + " selected in " + title}
              >
                {steps.map(([, text], i) => (
                  <g
                    key={text}
                    stroke={active === i ? "var(--primary)" : "var(--wire)"}
                    strokeWidth="1.6"
                  >
                    <path
                      d={`M6 ${7 + i * 14}h10C25 ${7 + i * 14} 24 21 35 21H50`}
                      fill="none"
                      opacity={active === i ? 1 : 0.45}
                    />
                    <circle
                      cx="5"
                      cy={7 + i * 14}
                      r="3"
                      fill={active === i ? "var(--primary)" : "var(--card)"}
                    />
                  </g>
                ))}
                <rect
                  x="38"
                  y="5"
                  width="32"
                  height="32"
                  rx="7"
                  fill="var(--card)"
                  stroke="var(--primary)"
                />
                <Glyph
                  x={45}
                  y={12}
                  width="18"
                  height="18"
                  color="var(--primary)"
                />
              </svg>
              <strong>{label}</strong>
            </div>
            <p className="text-muted-foreground">{detail}</p>
          </div>
        </div>
      </figure>
    )
  }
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
          aria-label={
            steps.map((step) => step[1]).join(" → ") +
            ". Selected " +
            steps[active][1]
          }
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
          {view ? (
            <>
              {view === "history" ? (
                <g fill="none" strokeWidth="2.5">
                  <path d="M22 41H458" stroke="var(--wire)" />
                  <path
                    d="M80 41C150 41 128 92 202 92H280C350 92 335 41 400 41"
                    stroke="var(--primary)"
                    strokeDasharray={active === 2 ? undefined : "6 4"}
                  />
                  {[30, 185, 296, 455].map((x) => (
                    <circle
                      key={x}
                      cx={x}
                      cy={41}
                      r="5"
                      stroke="var(--wire)"
                      fill="var(--card)"
                    />
                  ))}
                </g>
              ) : (
                <g fill="none" stroke="var(--wire)" strokeWidth="1.7">
                  {[34, 68, 102].map((y) => (
                    <path
                      key={y}
                      d={`M80 68 C150 68 155 ${y} 206 ${y} H274 C325 ${y} 330 68 400 68`}
                      strokeDasharray={y === 68 ? "6 4" : undefined}
                      className={y === 68 ? "flow-pulse" : undefined}
                      stroke={y === 68 ? "var(--primary)" : undefined}
                    />
                  ))}
                  <path
                    d="M134 63l6 5-6 5m211-10 6 5-6 5"
                    stroke="var(--primary)"
                  />
                </g>
              )}
              {steps.map(([icon, label], index) => {
                const Glyph = symbols[icon]
                const ink =
                  active === index
                    ? "var(--primary)"
                    : "var(--muted-foreground)"
                const y = view === "history" ? (index === 1 ? 92 : 41) : 68
                return (
                  <g
                    key={label}
                    transform={`translate(${80 + 160 * index} ${y})`}
                    stroke={ink}
                    strokeWidth="1.5"
                  >
                    {active === index && (
                      <circle
                        r="35"
                        fill="var(--primary)"
                        fillOpacity=".12"
                        strokeDasharray="3 4"
                      />
                    )}
                    {view === "network" && icon === "Server" ? (
                      <g>
                        {[-1, 0, 1].map((n) => (
                          <g key={n}>
                            <rect
                              x="-32"
                              y={n * 20 - 9}
                              width="64"
                              height="18"
                              rx="4"
                              fill="var(--card)"
                            />
                            <path d={`M-22 ${n * 20}h20`} />
                            <circle
                              cx="21"
                              cy={n * 20}
                              r="2"
                              fill="var(--signal)"
                              stroke="none"
                            />
                          </g>
                        ))}
                      </g>
                    ) : (
                      <>
                        <circle r="26" fill="var(--card)" />
                        <Glyph
                          x={-13}
                          y={-13}
                          width="26"
                          height="26"
                          color={ink}
                        />
                      </>
                    )}
                  </g>
                )
              })}
            </>
          ) : (
            steps.map(([icon, label], index) => {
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
            })
          )}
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
