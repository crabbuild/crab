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
      className="product-nav z-20 border-y bg-background lg:sticky lg:top-[4.4375rem]"
      aria-label="On this page"
    >
      <div className="site-width flex flex-wrap items-center gap-x-5 py-2 text-sm font-semibold text-muted-foreground sm:gap-x-8">
        <span className="mr-auto hidden font-mono text-xs tracking-widest uppercase lg:block">
          On this page
        </span>
        {links.map(([id, label]) => (
          <a key={id} href={"#" + id} className="py-2 hover:text-primary">
            {label}
          </a>
        ))}
        <a className="py-2 hover:text-primary" href="#questions">
          Questions
        </a>
      </div>
    </nav>
  )
}
