"use client"

import { useId, useRef, useState } from "react"
import { FileCode2, Terminal, Search } from "lucide-react"
import { CopyButton } from "./copy-button"

type Sample = [label: string, code: string, note: string]

export function GuideExample({
  title,
  kind,
  examples,
}: {
  title: string
  kind: "shell" | "query" | "request"
  examples: Sample[]
}) {
  const [selected, choose] = useState(0)
  const ref = useRef<HTMLDivElement>(null)
  const [, code, note] = examples[selected]
  const Icon = { shell: Terminal, query: Search, request: FileCode2 }[kind]
  return (
    <figure className="not-prose my-7 overflow-hidden rounded-xl border bg-card">
      <figcaption className="flex items-center gap-2 px-4 pt-4 text-base font-semibold">
        <Icon size={18} className="text-primary" />
        {title}
      </figcaption>
      <div
        className="flex flex-wrap gap-1.5 p-4"
        role="group"
        aria-label={title}
      >
        {examples.map(([name], i) => (
          <button
            type="button"
            key={name}
            aria-pressed={i === selected}
            onClick={() => choose(i)}
            className="guide-choice"
          >
            {name}
          </button>
        ))}
      </div>
      <div aria-live="polite">
        <div
          className="night-panel flex min-h-20 items-start gap-2 bg-card p-4 text-foreground"
          ref={ref}
        >
          <pre className="min-w-0 flex-1 py-1 font-mono text-[13px] leading-6 break-all whitespace-pre-wrap">
            {code}
          </pre>
          <CopyButton
            containerRef={ref}
            className="shrink-0 text-primary hover:text-foreground"
          />
        </div>
        <p className="px-4 pt-3 pb-4 text-sm leading-6 text-muted-foreground">
          {note}
        </p>
      </div>
    </figure>
  )
}

export function Diagnosis({
  cases,
}: {
  cases: [symptom: string, check: string, action: string][]
}) {
  const [selected, select] = useState(0)
  const id = useId()
  const [, check, action] = cases[selected]
  return (
    <figure className="not-prose @container my-6 rounded-xl border bg-card p-4 sm:p-5">
      <figcaption className="mb-4 font-semibold">What do you see?</figcaption>
      <div className="grid gap-4 @min-[32rem]:grid-cols-[.9fr_1.15fr]">
        <div
          role="group"
          aria-label="Select a symptom"
          className="flex flex-col gap-1"
        >
          {cases.map(([label], i) => (
            <button
              key={label}
              type="button"
              aria-pressed={selected === i}
              aria-controls={id}
              onClick={() => select(i)}
              className="flex items-center gap-3 rounded-lg border border-transparent px-3 py-2.5 text-left text-sm font-medium hover:bg-muted aria-pressed:border-primary/40 aria-pressed:bg-primary-muted aria-pressed:text-primary"
            >
              <span aria-hidden className="font-mono text-xs">
                {i === selected ? "→" : "·"}
              </span>
              {label}
            </button>
          ))}
        </div>
        <div
          id={id}
          className="rounded-lg bg-muted p-4 text-sm"
          aria-live="polite"
        >
          <strong className="text-base leading-6">{check}</strong>
          <p className="mt-2 leading-6 text-muted-foreground">{action}</p>
        </div>
      </div>
    </figure>
  )
}
