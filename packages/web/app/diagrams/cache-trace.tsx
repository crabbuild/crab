"use client"

import { useState } from "react"
import { CloudDownload, HardDrive, RotateCcw } from "lucide-react"

export function CacheTrace() {
  const [online, setOnline] = useState(true)
  const [reads, setReads] = useState(["Miss"])
  const hits = reads.filter((read) => read === "Hit").length
  const next = online ? "Hit" : "Off"
  return (
    <figure className="rounded-2xl border bg-card p-5 shadow-sm sm:p-7">
      <figcaption className="flex flex-wrap items-center justify-between gap-3">
        <span className="font-mono text-sm font-semibold">
          checkpoint.bin · 2 GiB
        </span>
        <button
          className="flex cursor-pointer items-center gap-1 text-sm font-medium text-primary hover:underline"
          type="button"
          onClick={() => {
            setReads(["Miss"])
            setOnline(true)
          }}
        >
          <RotateCcw size={15} />
          Reset
        </button>
      </figcaption>
      <div className="mt-5 grid grid-cols-2 divide-x border-y py-4">
        {(
          [
            ["Origin", reads.length - hits, CloudDownload],
            ["Cache", hits, HardDrive],
          ] as const
        ).map(([name, count, Icon]) => (
          <div key={name} className="last:pl-5">
            <span className="flex items-center gap-2 text-sm text-muted-foreground">
              <Icon size={17} />
              {name}
            </span>
            <p className="mt-1 text-2xl font-bold tabular-nums">
              {count * 2} GiB
            </p>
          </div>
        ))}
      </div>
      <ol
        className="my-4 grid grid-cols-6 gap-1.5"
        aria-label="Six sequential reads"
      >
        {Array.from({ length: 6 }, (_, index) => (
          <li key={index} className="text-center">
            <span className="mb-1 block font-mono text-xs text-muted-foreground">
              {index + 1}
            </span>
            <span
              className="flex h-10 items-center justify-center rounded-md bg-muted text-xs font-semibold data-[hit=false]:bg-orange-100 data-[hit=false]:text-orange-950 data-[hit=true]:bg-primary data-[hit=true]:text-primary-foreground motion-safe:transition-colors"
              data-hit={
                reads[index] === undefined ? undefined : reads[index] === "Hit"
              }
            >
              {reads[index] || "–"}
            </span>
          </li>
        ))}
      </ol>
      <p
        role="status"
        className="min-h-14 text-sm leading-6 text-muted-foreground"
      >
        {reads.at(-1) === "Miss"
          ? "The first read fills the shared cache. Try the same file on another runner."
          : reads.at(-1) === "Hit"
            ? "A cache hit. The next runner received 2 GiB without another download from storage."
            : "The cache was offline. The runner used its own credentials to read from storage."}
      </p>
      <div className="mt-3 flex flex-wrap items-center justify-between gap-4">
        <label className="flex cursor-pointer items-center gap-2 text-sm">
          <input
            className="size-4 accent-primary"
            type="checkbox"
            checked={online}
            disabled={reads.length === 6}
            onChange={(e) => setOnline(e.target.checked)}
          />{" "}
          Cache online
        </label>
        <button
          disabled={reads.length === 6}
          type="button"
          onClick={() => setReads([...reads, next])}
          className="site-action cursor-pointer disabled:cursor-default disabled:opacity-65"
        >
          {reads.length === 6 ? "Six reads complete" : "Read on next runner"}
        </button>
      </div>
    </figure>
  )
}
