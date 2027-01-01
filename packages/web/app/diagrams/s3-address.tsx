"use client"

import { useRef, useState } from "react"
import { CopyButton } from "@/components/docs/copy-button"

const revisions = [
  ["Branch", "main"],
  ["Nested branch", "feature/data"],
  ["Tag", "refs/tags/v1"],
  ["Commit", "c35da9867df0471e8d627a4fb7f62ab160c0f7ad"],
]

export function S3Address() {
  const [selected, select] = useState(1)
  const ref = useRef<HTMLDivElement>(null)
  const revision = revisions[selected][1]
  const encoded = encodeURIComponent(revision)
  return (
    <figure className="rounded-2xl border bg-card p-5 sm:p-7">
      <figcaption className="font-semibold">
        Catalog S3 · Example address
      </figcaption>
      <div className="mt-4 flex flex-wrap gap-2">
        {revisions.map(([label], index) => (
          <button
            type="button"
            className="guide-choice"
            key={label}
            aria-pressed={selected === index}
            onClick={() => select(index)}
          >
            {label}
          </button>
        ))}
      </div>
      <div aria-live="polite">
        <p className="mt-6 font-mono text-sm break-all">{revision}</p>
        <div
          ref={ref}
          className="night-panel my-3 flex items-center gap-4 rounded-xl bg-card p-4 text-foreground"
        >
          <pre className="min-w-0 flex-1 text-sm leading-6 break-all whitespace-pre-wrap">
            <code>
              s3://acme/datasets/<span className="text-primary">{encoded}</span>
              /train/part-0001.parquet
            </code>
          </pre>
          <CopyButton
            containerRef={ref}
            className="shrink-0 text-foreground hover:text-primary"
          />
        </div>
        <p className="text-sm leading-6 text-muted-foreground">
          {selected < 2
            ? "A write can create a commit if the key and branch policy allow it."
            : "This revision is read-only through the S3 listener."}
          {encoded !== revision &&
            " The encoded slash keeps the ref in a single segment."}
        </p>
      </div>
    </figure>
  )
}
