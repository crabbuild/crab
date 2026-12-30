"use client"

import {
  Predictions,
  SchemaHistory,
  RegistryRoute,
} from "@/app/diagrams/product-evidence"
import { useState } from "react"
import { GitCommitHorizontal } from "lucide-react"
import type { Product } from "@/lib/products"

const registries = [
  ["OCI", "Docker, Helm or ORAS", "Pull by digest or tag"],
  ["npm", "npm publish", "npm install"],
  ["PyPI", "Twine", "pip or uv"],
  ["Cargo", "cargo publish", "Cargo sparse index"],
  ["Maven", "Maven deploy or browser", "Maven or Gradle"],
  ["NuGet", "dotnet nuget push", "NuGet V3 source"],
  ["RubyGems", "gem push", "Bundler or gem install"],
  ["Generic", "HTTP PUT or browser", "HTTP GET"],
]

const examples = {
  models: {
    title: "Compare two checkpoints",
    options: ["Baseline", "Fine-tuned"],
  },
  datasets: {
    title: "Ask the survey a question",
    options: ["Sightings", "Readings"],
  },
  tables: {
    title: "Inspect the schema",
    options: ["Snapshot 41", "Snapshot 42"],
  },
  packages: {
    title: "Find your package client",
    options: registries.map(([name]) => name),
  },
}

export function ProductLab({ product }: { product: Product }) {
  const [index, setIndex] = useState(0)
  const { title, options } = examples[product]
  const [format, publish, install] = registries[index]
  return (
    <figure className="schematic not-prose rounded-2xl border bg-card p-4 text-foreground sm:p-6">
      <figcaption className="flex flex-wrap items-center justify-between gap-2">
        <span className="text-xl font-bold">{title}</span>
        <span className="font-mono text-xs text-muted-foreground">
          {product === "packages" ? "8 ecosystems" : "Example"}
        </span>
      </figcaption>
      <div
        className="my-5 flex flex-wrap gap-1.5"
        role="group"
        aria-label={title}
      >
        {options.map((option, i) => (
          <button
            type="button"
            key={option}
            aria-pressed={i === index}
            onClick={() => setIndex(i)}
            className="rounded-md border px-3 py-2 text-sm font-medium hover:border-primary aria-pressed:border-primary aria-pressed:bg-primary aria-pressed:text-primary-foreground"
          >
            {option}
          </button>
        ))}
      </div>
      <div aria-live="polite" className="border-t pt-5">
        {product === "packages" && (
          <>
            <RegistryRoute format={format} />
            <div className="sr-only">
              <span className="size-2 bg-current" />
              {format} registry
            </div>
            <dl className="mt-5 grid gap-4 sm:grid-cols-2">
              <div>
                <dt className="text-sm text-muted-foreground">Publish with</dt>
                <dd className="mt-1 font-semibold">{publish}</dd>
              </div>
              <div>
                <dt className="text-sm text-muted-foreground">Consume with</dt>
                <dd className="mt-1 font-semibold">{install}</dd>
              </div>
            </dl>
          </>
        )}
        {product === "models" && (
          <>
            <div className="flex items-center gap-2 font-mono text-sm">
              <GitCommitHorizontal size={19} className="text-primary" />
              {index ? "a341bc9" : "12e056a"} · reef-classifier
            </div>
            <Predictions correct={index ? 932 : 908} />
            <dl className="mt-3 divide-y text-sm">
              {[
                [
                  "Weights",
                  index ? "reef-v2.safetensors" : "reef-v1.safetensors",
                ],
                ["Evaluation set", "reef-test / 1,000 cases"],
                ["Correct predictions", index ? "932 / 1,000" : "908 / 1,000"],
              ].map(([key, value]) => (
                <div
                  key={key}
                  className="flex flex-wrap justify-between gap-2 py-3"
                >
                  <dt className="text-muted-foreground">{key}</dt>
                  <dd className="font-mono">{value}</dd>
                </div>
              ))}
            </dl>
            <p className="mt-2 text-sm font-medium text-primary">
              {index
                ? "24 more correct predictions on the same test set."
                : "Keep the test set fixed when comparing weights."}
            </p>
          </>
        )}
        {product === "datasets" && (
          <>
            <pre className="mb-4 font-mono text-xs leading-6 text-pretty whitespace-pre-wrap sm:text-sm">
              SELECT site, {index ? "COUNT(*)" : "SUM(sightings)"} AS total
              {"\n"}FROM data GROUP BY site ORDER BY site
            </pre>
            {["Harbour", "Lagoon", "Reef"].map((name, i) => {
              const value = index ? 2 : [20, 10, 18][i]
              return (
                <div
                  key={name}
                  className="mt-3 grid grid-cols-[4.5rem_1fr_1.5rem] items-center gap-3 text-sm"
                >
                  {name}
                  <span className="rounded-sm bg-muted">
                    <span
                      className="block h-3 rounded-sm bg-primary motion-safe:transition-[width]"
                      style={{ width: value * 5 + "%" }}
                    />
                  </span>
                  <b>{value}</b>
                </div>
              )
            })}
            <p className="mt-5 text-sm text-muted-foreground">
              {index
                ? "Two readings at each site. COUNT counts rows."
                : "48 sightings across three sites. SUM adds the values."}
            </p>
          </>
        )}
        {product === "tables" && (
          <>
            <p className="font-mono text-sm text-primary">
              ocean.survey · schema {index + 1}
            </p>
            <div className="mt-4 mb-2 flex justify-between text-xs text-muted-foreground">
              <span>Original fields</span>
              <span>Selected snapshot</span>
            </div>
            <SchemaHistory updated={index === 1} />
            <table className="mt-3 w-full text-left text-sm">
              <thead className="text-muted-foreground">
                <tr>
                  <th className="py-2">ID</th>
                  <th>Field</th>
                  <th>Type</th>
                </tr>
              </thead>
              <tbody className="font-mono">
                <tr className="border-t">
                  <td className="py-2">1</td>
                  <td>site</td>
                  <td>string</td>
                </tr>
                <tr className="border-t">
                  <td className="py-2">2</td>
                  <td>{index ? "sightings" : "count"}</td>
                  <td>int</td>
                </tr>
                {index === 1 && (
                  <tr className="border-t text-primary">
                    <td className="py-2">3</td>
                    <td>tide</td>
                    <td>string</td>
                  </tr>
                )}
              </tbody>
            </table>
            <p className="mt-4 text-sm text-muted-foreground">
              {index
                ? "Field 2 kept its ID through a rename. Field 3 is new."
                : "Start with two fields. Select the next snapshot to compare by field ID."}
            </p>
          </>
        )}
      </div>
    </figure>
  )
}
