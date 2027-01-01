"use client"

import { useState, type ReactNode } from "react"
import { useSearchParams } from "next/navigation"
import { Search } from "lucide-react"

import {
  LIBRARY_PATHS,
  LIBRARY_LEVELS,
  filterByCategory,
  filterByLevel,
  filterByPath,
  filterByTag,
  searchPosts,
  type LibraryGuideMeta,
} from "@/lib/library"

export function LibraryGuideFilter({
  posts,
  children,
}: {
  posts: LibraryGuideMeta[]
  children: (filteredPosts: LibraryGuideMeta[]) => ReactNode
}) {
  const params = useSearchParams()
  const [query, setQuery] = useState("")
  const path = params.get("path") || "All"
  const level = params.get("level") || "All"
  const category = params.get("category") || "All"
  const tag = params.get("tag") || ""
  const tags = Array.from(
    new Set(posts.flatMap((p) => [...p.tags, ...p.concepts]))
  ).sort()
  const categories = Array.from(new Set(posts.map((p) => p.category))).sort()
  const matches = searchPosts(
    query,
    filterByTag(
      tag,
      filterByCategory(
        category,
        filterByLevel(level, filterByPath(path, posts))
      )
    )
  )

  function update(key?: string, value?: string) {
    const next = new URLSearchParams(key ? params.toString() : "")
    if (key) {
      if (value && value !== "All") next.set(key, value)
      else next.delete(key)
    } else setQuery("")
    window.history.replaceState(
      null,
      "",
      `/library${next.size ? "?" + next : ""}#all-guides`
    )
  }
  return (
    <>
      <div className="grid grid-cols-2 gap-3 lg:grid-cols-[minmax(12rem,2fr)_repeat(4,minmax(0,1fr))]">
        <label className="relative col-span-2 lg:col-span-1">
          <Search
            size={17}
            className="absolute top-1/2 left-4 -translate-y-1/2 text-muted-foreground"
          />
          <input
            type="search"
            aria-label="Search library guides"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder="Search guides and concepts"
            className="min-h-12 w-full rounded-lg border bg-card pr-3 pl-11 text-sm"
          />
        </label>
        {[
          {
            key: "path",
            label: "All paths",
            value: path,
            options: LIBRARY_PATHS.map((p) => p.key),
          },
          {
            key: "level",
            label: "Any depth",
            value: level,
            options: LIBRARY_LEVELS,
          },
          {
            key: "category",
            label: "Categories",
            value: category,
            options: categories,
          },
          { key: "tag", label: "All topics", value: tag, options: tags },
        ].map(({ key, label, value, options }) => (
          <select
            key={key}
            aria-label={"Filter by " + key}
            value={value}
            onChange={(e) => update(key, e.target.value)}
            className="min-h-12 w-full min-w-0 cursor-pointer truncate rounded-lg border bg-card px-3 text-sm"
          >
            <option value={key === "tag" ? "" : "All"}>{label}</option>
            {options.map((option) => (
              <option key={option} value={option}>
                {key === "path"
                  ? LIBRARY_PATHS.find((p) => p.key === option)?.label
                  : option}
              </option>
            ))}
          </select>
        ))}
      </div>
      <div className="mt-3 flex min-h-9 items-center justify-between gap-2 text-sm text-muted-foreground">
        <span role="status">
          Showing {matches.length} of {posts.length} guides
        </span>
        {(query || params.size > 0) && (
          <button
            type="button"
            className="cursor-pointer py-2 font-semibold text-primary hover:underline"
            onClick={() => update()}
          >
            Clear filters
          </button>
        )}
      </div>
      {matches.length ? (
        children(matches)
      ) : (
        <p className="py-12 text-center text-muted-foreground">
          No guides match. Clear a filter or try a different search.
        </p>
      )}
    </>
  )
}
