"use client"

import { useState } from "react"
import { Download, Database, Table2 } from "lucide-react"
import { DocsCodeBlock } from "@/components/docs/docs-code-block"
import { summarizeSurvey, type Period } from "@/lib/survey-example"

export function SurveyQuery() {
  const [period, setPeriod] = useState<Period>("all")
  const [metric, setMetric] = useState<"sightings" | "readings">("sightings")
  const { rows, sql, total } = summarizeSurvey(period, metric)
  const csv = [
    "site,total",
    ...rows.map((row) => `${row.site},${row.total}`),
  ].join("\r\n")
  const count = metric === "readings"
  return (
    <div className="overflow-hidden rounded-2xl border bg-card shadow-lg shadow-sky-950/5">
      <div className="flex flex-wrap items-center justify-between gap-3 border-b px-4 py-4 sm:px-7">
        <span className="flex items-center gap-2 font-mono text-sm">
          <Database className="text-primary" size={17} /> survey.parquet
        </span>
        <div className="flex flex-wrap items-center gap-3 text-sm font-medium">
          <div
            role="group"
            aria-label="Measure"
            className="flex gap-1 rounded-xl bg-muted p-1"
          >
            {(["sightings", "readings"] as const).map((value) => (
              <button
                type="button"
                key={value}
                aria-pressed={metric === value}
                className="cursor-pointer rounded-lg px-3 py-2 hover:text-primary aria-pressed:bg-card aria-pressed:text-primary aria-pressed:shadow-sm"
                onClick={() => setMetric(value)}
              >
                {value === "readings" ? "Readings" : "Sightings"}
              </button>
            ))}
          </div>
          <select
            aria-label="Time of day"
            className="cursor-pointer rounded-lg border bg-card px-3 py-2"
            value={period}
            onChange={(event) => setPeriod(event.target.value as Period)}
          >
            <option value="all">Full day</option>
            <option value="morning">Morning</option>
            <option value="evening">Evening</option>
          </select>
        </div>
      </div>
      <div className="grid sm:grid-cols-2">
        <div className="night-panel flex min-w-0 flex-col justify-between bg-card p-5 text-foreground sm:p-7">
          <DocsCodeBlock
            title="SQL · Data Studio"
            className="my-0 border-0 text-foreground [&_button]:text-muted-foreground [&>div:first-child]:pr-2 [&>div:first-child]:pl-0 [&>div:first-child]:text-muted-foreground"
          >
            <pre className="py-2 text-sm leading-7 [overflow-wrap:anywhere] whitespace-pre-wrap sm:text-base">
              <code>{sql}</code>
            </pre>
          </DocsCodeBlock>
          <p className="text-sm leading-6 text-primary">
            {count
              ? "COUNT counts rows. Each visit adds one reading."
              : "SUM adds sightings. One visit can record many animals."}
          </p>
        </div>
        <div className="p-5 sm:p-7">
          <div className="flex flex-wrap items-center justify-between gap-2 text-sm">
            <span className="flex items-center gap-2 font-semibold">
              <Table2 size={16} /> Results
            </span>
            <a
              download={`survey-${period}-${metric}.csv`}
              href={`data:text/csv;charset=utf-8,${encodeURIComponent(csv)}`}
              className="inline-flex items-center gap-2 font-medium text-primary hover:underline"
            >
              <Download size={16} />
              Download CSV
            </a>
          </div>
          <table className="my-5 w-full font-mono text-sm">
            <thead className="text-xs text-muted-foreground">
              <tr>
                <th className="pb-2 text-left font-normal">site</th>
                <th className="pb-2 text-right font-normal">total</th>
              </tr>
            </thead>
            <tbody>
              {rows.map(({ site, total }) => (
                <tr className="border-t" key={site}>
                  <th className="w-20 py-3 text-left font-normal">{site}</th>
                  <td className="text-right">
                    <div className="flex items-center gap-3">
                      <span className="flex h-3 flex-1 rounded-sm bg-muted">
                        <span
                          className="rounded-sm bg-primary motion-safe:transition-[width]"
                          style={{
                            width: (count ? total * 50 : total * 5) + "%",
                          }}
                        />
                      </span>
                      <span className="w-6">{total}</span>
                    </div>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
          <p className="text-sm text-muted-foreground" role="status">
            <strong className="text-xl text-foreground">
              {total} {metric}
            </strong>{" "}
            · {period === "all" ? "Full day" : period} · 3 sites
          </p>
        </div>
      </div>
    </div>
  )
}
