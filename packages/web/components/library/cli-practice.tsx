"use client"

import { useState } from "react"

export function TrackCheck() {
  const [pattern, setPattern] = useState(".safetensors")
  return (
    <figure
      id="practice"
      className="not-prose my-7 rounded-lg border bg-card p-4 text-sm sm:p-6"
    >
      <figcaption className="mb-4 font-semibold">
        Route model weights through Crab and leave training code in Git.
      </figcaption>
      <label className="flex flex-wrap items-center gap-2 font-mono">
        crab track
        <select
          className="h-11 cursor-pointer rounded border bg-background px-2"
          value={pattern}
          onChange={(e) => setPattern(e.target.value)}
          aria-label="Tracking pattern"
        >
          {[".safetensors", ".bin", ".py"].map((ext) => (
            <option key={ext} value={ext}>
              {`'*${ext}'`}
            </option>
          ))}
        </select>
      </label>
      <div className="mt-3 divide-y font-mono text-xs" aria-live="polite">
        {["models/v2.safetensors", "checkpoints/v1.bin", "src/train.py"].map(
          (file) => (
            <div
              key={file}
              className="flex flex-wrap justify-between gap-2 py-3"
            >
              <span>{file}</span>
              <span
                className={
                  file.endsWith(pattern)
                    ? "font-bold text-primary"
                    : "text-muted-foreground"
                }
              >
                {file.endsWith(pattern) ? "Crab pointer" : "Git blob"}
              </span>
            </div>
          )
        )}
      </div>
      <p className="mt-1 text-xs leading-5 text-muted-foreground">
        One rule in a fresh repository. Use git check-attr below to see how your
        actual rules interact.
      </p>
    </figure>
  )
}

export function CheckpointGrowth() {
  const [versions, setVersions] = useState(2)
  const [change, setChange] = useState(0.5)
  const lfs = versions * 8
  const native = 8 + (versions - 1) * change
  return (
    <figure
      id="practice"
      className="not-prose my-7 space-y-5 border-y py-6 text-sm"
    >
      <figcaption className="font-semibold">
        How much of an 8 GB checkpoint changes between runs?
      </figcaption>
      <div className="grid gap-4 sm:grid-cols-2">
        <label>
          Versions · {versions}
          <input
            type="range"
            min={2}
            max={30}
            value={versions}
            aria-label="Checkpoint versions"
            onChange={(e) => setVersions(e.target.valueAsNumber)}
            className="block h-8 w-full accent-primary"
          />
        </label>
        <label>
          New chunks · {change} GB per update
          <input
            type="range"
            min={0.5}
            max={8}
            step={0.5}
            aria-label="New chunks per update"
            value={change}
            onChange={(e) => setChange(e.target.valueAsNumber)}
            className="block h-8 w-full accent-primary"
          />
        </label>
      </div>
      <div className="space-y-3" role="status">
        {[lfs, native].map((size, i) => (
          <div key={i}>
            <div className="mb-1 flex justify-between">
              <span>{i ? "Crab chunks" : "Whole LFS objects"}</span>
              <strong>{size} GB</strong>
            </div>
            <div className="h-3 overflow-hidden rounded bg-muted">
              <div
                className={i ? "h-full bg-teal-600" : "h-full bg-sky-600"}
                style={{ width: (size / lfs) * 100 + "%" }}
              />
            </div>
          </div>
        ))}
        <p className="text-xs leading-5 text-muted-foreground">
          Each version has a different file identity. Assumes complete reuse of
          unchanged chunks and excludes metadata and compression.
        </p>
      </div>
    </figure>
  )
}
