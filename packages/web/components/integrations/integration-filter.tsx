"use client"

import { useState } from "react"
import { Search } from "lucide-react"

import { cn } from "@/lib/utils"
import {
  filterIntegrations,
  categoryLabels,
  type Integration,
  type IntegrationCategory,
} from "@/lib/integrations"

interface IntegrationFilterProps {
  integrations: Integration[]
  children: (filtered: Integration[]) => React.ReactNode
}

const categories: IntegrationCategory[] = [
  "clients",
  "cloud",
  "ci-cd",
  "ml",
  "vcs",
]

export function IntegrationFilter({
  integrations,
  children,
}: IntegrationFilterProps) {
  const [active, setActive] = useState("")
  const [query, setQuery] = useState("")
  const filtered = filterIntegrations(active, integrations, query)

  return (
    <div className="space-y-5">
      <div className="flex flex-wrap items-center justify-between gap-4">
        <label className="flex w-full items-center gap-3 rounded-lg border bg-card px-4 py-3 text-sm focus-within:border-primary sm:max-w-sm">
          <Search className="text-muted-foreground" size={18} />
          <input
            type="search"
            aria-label="Search integrations"
            placeholder="Search tools and workflows…"
            className="min-w-0 flex-1 bg-transparent"
            value={query}
            onChange={(event) => setQuery(event.target.value)}
          />
        </label>
        <div
          className="flex flex-wrap items-center gap-2"
          role="group"
          aria-label="Filter integrations by category"
        >
          <button
            aria-pressed={!active}
            onClick={() => setActive("")}
            className={cn(
              "rounded-full px-4 py-1.5 text-sm font-medium transition-colors duration-(--duration-fast)",
              !active
                ? "bg-primary text-primary-foreground"
                : "bg-muted text-muted-foreground hover:bg-muted/80 hover:text-foreground"
            )}
          >
            All
          </button>
          {categories.map((cat) => (
            <button
              key={cat}
              aria-pressed={active === cat}
              onClick={() => setActive(cat)}
              className={cn(
                "rounded-full px-4 py-1.5 text-sm font-medium transition-colors duration-(--duration-fast)",
                active === cat
                  ? "bg-primary text-primary-foreground"
                  : "bg-muted text-muted-foreground hover:bg-muted/80 hover:text-foreground"
              )}
            >
              {categoryLabels[cat]}
            </button>
          ))}
        </div>
      </div>
      <div className="text-sm text-muted-foreground" role="status">
        {filtered.length} of {integrations.length} integrations
      </div>
      <div key={active || "all"} className="animate-in duration-300 fade-in">
        {filtered.length === 0 ? (
          <p className="py-12 text-center text-muted-foreground">
            No matching tools.{" "}
            <button
              type="button"
              onClick={() => {
                setQuery("")
                setActive("")
              }}
              className="cursor-pointer font-semibold text-primary hover:underline"
            >
              Clear search and filters
            </button>
          </p>
        ) : (
          children(filtered)
        )}
      </div>
    </div>
  )
}
