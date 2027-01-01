"use client"

import { useState } from "react"
import { Download, FileText } from "lucide-react"
import { buildManifest, jobs } from "./examples"

export function CiManifest() {
  const [enabled, setEnabled] = useState([true, false, false])
  const { paths, size } = buildManifest(enabled)
  return (
    <div className="grid overflow-hidden rounded-2xl border bg-card shadow-lg shadow-sky-950/5 md:grid-cols-2">
      <div className="p-5 sm:p-8">
        <fieldset>
          <legend className="font-semibold">Checks on this runner</legend>
          <div className="mt-4 flex flex-wrap gap-2">
            {jobs.map((job, i) => (
              <label
                key={job.name}
                className="flex cursor-pointer items-center gap-2 rounded-lg border px-3 py-2 text-sm font-medium has-checked:border-primary has-checked:bg-primary-muted"
              >
                <input
                  type="checkbox"
                  className="size-4 accent-primary"
                  checked={enabled[i]}
                  onChange={() =>
                    setEnabled(
                      enabled.map((v, index) => (index === i ? !v : v))
                    )
                  }
                />
                {job.name}
              </label>
            ))}
          </div>
        </fieldset>
        <div role="status" className="mt-7">
          <p className="flex flex-wrap items-baseline justify-between gap-2 text-sm text-muted-foreground">
            <strong className="text-3xl font-bold text-foreground">
              {size} GiB
            </strong>
            {40 - size} GiB skipped
          </p>
          <div
            className="my-3 flex h-4 gap-0.5"
            role="img"
            aria-label={`${size} of 40 GiB of fixtures selected`}
          >
            {Array.from({ length: 40 }, (_, i) => (
              <span
                key={i}
                className="flex-1 rounded-sm bg-muted data-[active=true]:bg-primary motion-safe:transition-colors"
                data-active={i < size}
              />
            ))}
          </div>
          <p className="text-sm leading-6 text-muted-foreground">
            {size
              ? "Shared fixtures appear once. Sizes assume an empty cache and count file contents only."
              : "Choose a check to create a manifest."}
          </p>
        </div>
      </div>
      <div className="night-panel flex min-w-0 flex-col bg-card p-5 text-foreground sm:p-8">
        <p className="flex items-center gap-2 border-b pb-4 font-mono text-xs text-muted-foreground sm:text-sm">
          <FileText size={16} /> .crab/manifests/ci.txt
        </p>
        <pre className="my-5 min-h-20 font-mono text-sm leading-7 break-all whitespace-pre-wrap">
          <code>{paths.join("\n") || "# No checks selected"}</code>
        </pre>
        {size > 0 && (
          <a
            download="ci.txt"
            href={`data:text/plain;charset=utf-8,${encodeURIComponent(paths.join("\n") + "\n")}`}
            className="mt-auto flex w-fit items-center gap-2 font-semibold text-primary hover:underline"
          >
            <Download size={17} /> Download manifest
          </a>
        )}
      </div>
    </div>
  )
}
