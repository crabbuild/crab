"use client"

import { useState } from "react"
import { MonitorCheck, Server } from "lucide-react"

const limits = [
  { label: "Physical rows", limit: 100000, example: 75000 },
  { label: "Files", limit: 64, example: 32 },
  { label: "Stored MiB", limit: 16, example: 12 },
  { label: "Expanded MiB", limit: 32, example: 24 },
]

export function ComparisonBudget() {
  const [values, setValues] = useState(
    limits.map((field) => String(field.example))
  )
  const over = limits.filter(({ limit }, i) => Number(values[i]) > limit)
  const valid = values.every(
    (v, i) =>
      v !== "" &&
      Number(v) >= 0 &&
      Number.isFinite(Number(v)) &&
      (i > 1 || Number.isInteger(Number(v)))
  )
  const remote = over.length > 0
  const Icon = remote ? Server : MonitorCheck
  return (
    <section id="limits" className="site-width pb-14 lg:pb-20">
      <div className="grid gap-8 rounded-2xl border bg-muted/40 p-5 sm:p-8 lg:grid-cols-[.85fr_1.15fr] lg:gap-16 lg:p-10">
        <div>
          <p className="section-kicker">Iceberg · Scan limits</p>
          <h2 className="mt-3 text-2xl font-bold text-balance sm:text-3xl">
            Can I compare these rows in my browser?
          </h2>
          <p className="mt-4 leading-7 text-muted-foreground">
            Enter the larger value from the two snapshots for each field. Both
            must fit every limit. Include deleted records when counting physical
            rows.
          </p>
        </div>
        <div>
          <div className="grid grid-cols-2 gap-4">
            {limits.map(({ label, limit }, i) => (
              <label key={label} className="text-sm font-semibold">
                {label}
                <input
                  type="number"
                  min={0}
                  step={i > 1 ? "any" : 1}
                  className="mt-2 w-full rounded-lg border bg-card px-3 py-2 font-mono text-base font-normal"
                  value={values[i]}
                  onChange={(event) =>
                    setValues(
                      values.map((v, j) => (i === j ? event.target.value : v))
                    )
                  }
                />
                <span className="mt-2 block h-1.5 overflow-hidden rounded-full bg-border">
                  <span
                    className="block h-full bg-primary data-[over=true]:bg-orange-500 motion-safe:transition-[width]"
                    data-over={Number(values[i]) > limit}
                    style={{
                      width:
                        Math.max(
                          0,
                          Math.min(100, (Number(values[i]) / limit) * 100)
                        ) + "%",
                    }}
                  />
                </span>
                <span className="mt-1 block text-xs font-normal text-muted-foreground">
                  Limit {limit.toLocaleString("en-US")}
                </span>
              </label>
            ))}
          </div>
          <div className="mt-5 flex gap-3 border-t pt-5" role="status">
            <Icon className="mt-0.5 shrink-0 text-primary" size={21} />
            <div>
              <p className="font-semibold">
                {!valid
                  ? "Check the inputs"
                  : remote
                    ? "Use server compute"
                    : "Within browser limits"}
              </p>
              <p className="mt-1 text-sm leading-6 text-muted-foreground">
                {!valid
                  ? "Use nonnegative values and whole numbers for rows and files."
                  : remote
                    ? `Over the limit for ${over.map((field) => field.label.toLowerCase()).join(", ")}. Server comparisons require compute access.`
                    : "A browser comparison downloads both physical snapshots to your device."}
              </p>
            </div>
          </div>
        </div>
      </div>
    </section>
  )
}
