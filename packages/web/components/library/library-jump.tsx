"use client"

import { useEffect } from "react"
import { ArrowRight, Play, Search } from "lucide-react"

const jumps = {
  "all-guides": { label: "Browse all guides", icon: Search },
  practice: { label: "Try the example", icon: Play },
  walkthrough: { label: "Read the guide", icon: ArrowRight },
}

export function LibraryJump({ target }: { target: keyof typeof jumps }) {
  useEffect(() => {
    // A deep link can arrive while the static page still hides its article.
    // Only restore the fragment if the reader hasn't already scrolled.
    if (window.location.hash && window.scrollY === 0) {
      document.querySelector("main :target")?.scrollIntoView()
    }
  }, [])
  const { label, icon: Icon } = jumps[target]
  return (
    <a
      href={"#" + target}
      className={
        target === "all-guides"
          ? "text-primary"
          : "inline-flex min-h-11 items-center gap-2 rounded-lg bg-foreground px-4 font-semibold text-background hover:opacity-90"
      }
    >
      <Icon size={16} />
      {label}
    </a>
  )
}
