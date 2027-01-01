"use client"

import { useState } from "react"
import { registryBudget } from "./exercises"
import { cn } from "@/lib/utils"

export function RegistryBudget() {
  const [quota, setQuota] = useState(960)
  const [rebuild, setRebuild] = useState(true)
  const [debug, setDebug] = useState(false)
  const { layers, added, used, remainingKiB, manifestKiB } = registryBudget(
    quota,
    rebuild,
    debug
  )
  const fits = remainingKiB >= 0
  const amount = Math.abs(remainingKiB)
  return (
    <figure
      id="practice"
      className="not-prose my-8 overflow-hidden rounded-2xl border text-sm"
    >
      <div className="bg-[#0d2439] p-5 text-white sm:p-6">
        <figcaption className="font-mono text-xs text-cyan-200">
          dispatch / worker · v2.4
        </figcaption>
        <div className="mt-3 flex flex-wrap items-baseline justify-between gap-2">
          <span className="text-2xl font-semibold tracking-tight">
            {added} MiB + {manifestKiB} KiB
          </span>
          <span className="text-xs text-slate-300">new payload</span>
        </div>
        <div
          className="my-4 flex h-4 overflow-hidden rounded bg-white/15"
          aria-hidden="true"
        >
          <div
            className="shrink-0 bg-sky-500"
            style={{ width: (used / quota) * 100 + "%" }}
          />
          <div
            className={cn("shrink-0", fits ? "bg-teal-300" : "bg-orange-300")}
            style={{
              width: ((added + manifestKiB / 1024) / quota) * 100 + "%",
            }}
          />
        </div>
        <div className="flex flex-wrap justify-between gap-2 text-xs text-slate-200">
          <span>{used} MiB committed</span>
          <span>{quota} MiB quota</span>
        </div>
      </div>
      <div className="grid gap-6 p-5 sm:grid-cols-2 sm:p-6">
        <div className="space-y-3">
          <label className="flex items-center gap-2">
            <input
              type="checkbox"
              checked={rebuild}
              onChange={(e) => setRebuild(e.target.checked)}
              className="size-4 accent-primary"
            />
            Rebuild runtime layer
          </label>
          <label className="flex items-center gap-2">
            <input
              type="checkbox"
              checked={debug}
              onChange={(e) => setDebug(e.target.checked)}
              className="size-4 accent-primary"
            />
            Include debug symbols
          </label>
          <label className="block pt-2 font-medium">
            Quota · {quota} MiB
            <input
              className="mt-2 block w-full cursor-pointer accent-primary"
              aria-label="Quota in MiB"
              type="range"
              min={800}
              max={1152}
              step={32}
              value={quota}
              onChange={(e) => setQuota(e.target.valueAsNumber)}
            />
          </label>
        </div>
        <dl className="space-y-2 font-mono text-xs">
          {layers.map(({ name, size, shared }) => (
            <div key={name} className="flex justify-between gap-2">
              <dt>
                {name} · {size} MiB
              </dt>
              <dd
                className={
                  shared ? "text-muted-foreground" : "font-bold text-primary"
                }
              >
                {shared ? "reused" : "new"}
              </dd>
            </div>
          ))}
          <div className="flex justify-between border-t pt-2">
            <dt>Manifest · {manifestKiB} KiB</dt>
            <dd className="font-bold text-primary">new</dd>
          </div>
        </dl>
      </div>
      <p role="status" className="border-t bg-muted/40 px-5 py-4 font-semibold">
        {fits ? "Fits" : "Over quota"} ·{" "}
        {amount >= 1024 && Math.floor(amount / 1024) + " MiB + "}
        {amount % 1024} KiB {fits ? "remaining" : "extra needed"}
      </p>
    </figure>
  )
}
