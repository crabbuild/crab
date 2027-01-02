"use client"

import Link from "next/link"
import {
  ArrowRight,
  Server,
  BookOpen,
  GitBranch,
  FlaskConical,
  Layers,
  Network,
} from "lucide-react"
import { LibraryGuideFilter } from "@/components/library/library-guide-filter"
import {
  LIBRARY_PATHS,
  getPathGuides,
  type LibraryGuideMeta,
} from "@/lib/library"

const icons = {
  "crab-server": Server,
  "start-here": BookOpen,
  "first-workflow": GitBranch,
  "ml-workflows": FlaskConical,
  "core-internals": Network,
  "advanced-operations": Layers,
}

export function GuideList({ posts }: { posts: LibraryGuideMeta[] }) {
  return (
    <div className="divide-y">
      {LIBRARY_PATHS.map((path) => {
        const guides = getPathGuides(path.key, posts)
        if (!guides.length) return null
        const Icon = icons[path.key]
        return (
          <section
            key={path.key}
            className="grid gap-x-10 gap-y-5 py-9 lg:grid-cols-[17rem_minmax(0,1fr)]"
          >
            <div>
              <h3 className="flex items-center gap-2 text-xl font-bold">
                <Icon size={20} className="text-primary" />
                {path.label}
              </h3>
              <p className="mt-2 text-sm leading-6 text-muted-foreground">
                {path.description}
              </p>
            </div>
            <ol className="divide-y rounded-xl border bg-card px-4 sm:px-6">
              {guides.map((post) => (
                <li key={post.slug}>
                  <Link
                    prefetch={false}
                    href={"/library/" + post.slug}
                    className="group grid grid-cols-[auto_1fr_auto] items-baseline gap-x-3 py-4 sm:gap-x-5"
                  >
                    <span className="font-mono text-xs text-primary">
                      {String(post.pathOrder).padStart(2, "0")}
                    </span>
                    <span>
                      <span className="block font-semibold text-balance group-hover:text-primary">
                        {post.title}
                      </span>
                      <span className="mt-1.5 block text-xs text-muted-foreground">
                        {post.level} · {post.readingTimeMinutes} min ·{" "}
                        {post.category}
                      </span>
                    </span>
                    <ArrowRight
                      className="self-center text-primary transition-transform group-hover:translate-x-1"
                      size={16}
                    />
                  </Link>
                </li>
              ))}
            </ol>
          </section>
        )
      })}
    </div>
  )
}

export function LibraryIndexContent({ posts }: { posts: LibraryGuideMeta[] }) {
  return (
    <LibraryGuideFilter posts={posts}>
      {(matches) => <GuideList posts={matches} />}
    </LibraryGuideFilter>
  )
}
