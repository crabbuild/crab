"use client"

import Link from "next/link"
import { ArrowRight } from "lucide-react"
import { useState, useId } from "react"
import { transferExample } from "@/lib/transfer"

export function TransferLab() {
  const [size, setSize] = useState(40)
  const [matched, setMatched] = useState(85)
  const id = useId()
  const { lfs, xet, reused } = transferExample(size, matched)
  return (
    <section id="transfer" className="border-y bg-muted/40">
      <div className="site-width grid items-center gap-10 py-14 lg:grid-cols-[1fr_1.25fr] lg:gap-20 lg:py-20">
        <div>
          <p className="section-kicker">Transfer simulator</p>
          <h2 className="section-heading">
            How much of your next checkpoint needs to move?
          </h2>
          <p className="mt-4 leading-7 text-muted-foreground">
            Imagine pushing a new checkpoint. Compare a Git LFS object missing
            from the destination with a native Xet upload that can reuse
            matching chunks.
          </p>
          <div
            role="group"
            aria-label="Checkpoint size"
            className="mt-6 flex gap-2"
          >
            {[10, 40, 200].map((n) => (
              <button
                key={n}
                type="button"
                aria-pressed={n === size}
                onClick={() => setSize(n)}
                className="cursor-pointer rounded-lg border bg-background px-3 py-2 font-mono text-sm hover:border-primary aria-pressed:border-primary aria-pressed:bg-primary aria-pressed:text-primary-foreground"
              >
                {n} GiB
              </button>
            ))}
          </div>
          <label
            htmlFor={id}
            className="mt-6 flex items-center justify-between gap-2 text-sm font-semibold"
          >
            Chunks already present{" "}
            <span className="font-mono text-primary">{matched}%</span>
          </label>
          <input
            id={id}
            className="h-9 w-full cursor-pointer accent-primary"
            type="range"
            min="0"
            max="95"
            step="5"
            value={matched}
            aria-valuetext={matched + " percent"}
            onChange={(e) => setMatched(e.currentTarget.valueAsNumber)}
          />
          <Link
            href="/pricing"
            className="mt-4 inline-flex items-center gap-2 font-semibold text-primary hover:underline"
          >
            Estimate storage costs <ArrowRight size={16} />
          </Link>
        </div>
        <figure className="schematic rounded-2xl border bg-card p-5 sm:p-8">
          <figcaption className="flex items-center justify-between gap-3 border-b pb-4">
            <span className="font-semibold">File payload</span>
            <div className="flex flex-wrap items-center gap-3 text-xs text-muted-foreground">
              <span className="inline-flex items-center gap-1.5">
                <span className="size-2 bg-(--signal)" />
                Send
              </span>
              <span className="inline-flex items-center gap-1.5">
                <span className="size-2 bg-primary" />
                Reuse
              </span>
            </div>
          </figcaption>
          {[
            ["Git LFS", lfs],
            ["Xet", xet],
          ].map(([name, value], i) => (
            <div key={name} className="mt-5">
              <div className="mb-2 flex items-center justify-between font-semibold">
                {name}
                <span className="font-mono text-sm">{value} GiB</span>
              </div>
              <svg
                viewBox="0 0 440 32"
                role="img"
                aria-label={`${name} sends ${value} GiB`}
                className="w-full"
              >
                {i === 0 ? (
                  <rect
                    x="0"
                    width="438"
                    height="32"
                    rx="4"
                    fill="var(--signal)"
                  />
                ) : (
                  Array.from({ length: 20 }, (_, n) => (
                    <rect
                      key={n}
                      x={n * 22}
                      width="19"
                      height="32"
                      rx="3"
                      className="motion-safe:transition-colors"
                      fill={
                        n * 5 < matched ? "var(--primary)" : "var(--signal)"
                      }
                    />
                  ))
                )}
              </svg>
            </div>
          ))}
          <p
            aria-live="polite"
            className="mt-6 border-t pt-5 font-semibold text-pretty"
          >
            Xet reuses {reused} GiB and sends {xet} GiB.
          </p>
          <p className="mt-2 text-sm leading-6 text-muted-foreground">
            This example uses 20 equal regions. Real chunk sizes vary.
            Compression, metadata and retries can change the transfer size.
          </p>
        </figure>
      </div>
    </section>
  )
}
