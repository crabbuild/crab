"use client"

import { useRef, useState } from "react"
import { CopyButton } from "@/components/docs/copy-button"

const files = [
  ["src/http.rs", "fn retry() { … }"],
  ["src/tests/client.rs", "fn retry_when_busy() { … }"],
  ["examples/send.rs", "client.retry();"],
  ["docs/limits.md", "When should I retry?"],
]
const filters = ["language:rust", "path:/src/**/*.rs"]
export function SearchExample() {
  const ref = useRef<HTMLDivElement>(null)
  const [active, choose] = useState([true, false])
  const matches = files.filter(
    ([path]) =>
      (!active[0] || path.endsWith(".rs")) &&
      (!active[1] || path.startsWith("src/"))
  )
  const query = ["content:retry", ...filters.filter((_, i) => active[i])].join(
    " "
  )
  return (
    <figure className="schematic not-prose my-6 overflow-hidden rounded-xl border bg-card">
      <figcaption className="px-4 pt-4 font-semibold">
        Narrow a sample search
      </figcaption>
      <div className="flex flex-wrap gap-2 p-4">
        {filters.map((f, i) => (
          <button
            type="button"
            key={f}
            className="guide-choice font-mono"
            aria-pressed={active[i]}
            onClick={() => choose(active.map((v, j) => (i === j ? !v : v)))}
          >
            {f}
          </button>
        ))}
      </div>
      <div aria-live="polite">
        <div
          ref={ref}
          className="night-panel flex items-center gap-3 bg-card px-4 py-3 text-primary"
        >
          <pre className="min-w-0 flex-1 font-mono text-[13px] break-all whitespace-pre-wrap">
            {query}
          </pre>
          <CopyButton
            containerRef={ref}
            className="shrink-0 text-foreground hover:text-primary"
          />
        </div>
        <div className="flex items-center gap-3 border-b bg-muted px-4 py-2 text-sm text-muted-foreground">
          <svg
            viewBox="0 0 76 18"
            className="w-20"
            role="img"
            aria-label={matches.length + " of four paths matched"}
          >
            {files.map((f, i) => (
              <rect
                key={f[0]}
                x={i * 20}
                y="3"
                width="15"
                height="12"
                rx="2"
                fill={matches.includes(f) ? "var(--primary)" : "var(--wire)"}
              />
            ))}
          </svg>
          {matches.length} of 4 files
        </div>
        <ul className="divide-y font-mono text-xs sm:text-sm">
          {matches.map(([path, line]) => (
            <li
              key={path}
              className="flex flex-wrap justify-between gap-2 px-4 py-3"
            >
              <span>{path}</span>
              <span className="text-muted-foreground">
                {line.split("retry")[0]}
                <mark className="bg-primary-muted text-primary">retry</mark>
                {line.split("retry")[1]}
              </span>
            </li>
          ))}
        </ul>
      </div>
    </figure>
  )
}
