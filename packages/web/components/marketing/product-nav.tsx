"use client"

import { useEffect } from "react"

export function ProductNav({
  links,
}: {
  links: readonly (readonly [id: string, label: string])[]
}) {
  useEffect(() => {
    // The static export can reveal a streamed section after the browser's
    // fragment scroll. Leave an existing scroll position or history restore alone.
    if (window.location.hash && window.scrollY === 0) {
      document.querySelector("main :target")?.scrollIntoView()
    }
  }, [])

  return (
    <nav
      className="product-nav z-20 border-y bg-card lg:sticky lg:top-[4.4375rem]"
      aria-label="On this page"
    >
      <div className="site-width flex flex-wrap items-center gap-x-2 py-1.5 text-sm font-medium text-muted-foreground">
        <span className="mr-auto hidden font-mono text-xs tracking-widest uppercase lg:block">
          On this page
        </span>
        {links.map(([id, label]) => (
          <a key={id} href={"#" + id} className="site-nav-link">
            {label}
          </a>
        ))}
        <a className="site-nav-link" href="#questions">
          Questions
        </a>
      </div>
    </nav>
  )
}
