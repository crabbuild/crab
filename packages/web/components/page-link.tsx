"use client"

import { Check, Link2, TriangleAlert } from "lucide-react"
import { useEffect, useState } from "react"

export function PageLink() {
  const [state, setState] = useState<"ready" | "copied" | "failed">("ready")
  useEffect(() => {
    if (state === "ready") return
    const timer = window.setTimeout(() => setState("ready"), 3000)
    return () => window.clearTimeout(timer)
  }, [state])

  async function copyLink() {
    try {
      await navigator.clipboard.writeText(
        window.location.origin + window.location.pathname
      )
      setState("copied")
    } catch {
      setState("failed")
    }
  }

  const Icon =
    state === "ready" ? Link2 : state === "copied" ? Check : TriangleAlert
  return (
    <button
      type="button"
      onClick={copyLink}
      className="inline-flex min-h-9 cursor-pointer items-center gap-1.5 text-sm font-medium text-primary hover:underline"
      aria-live="polite"
    >
      <Icon size={15} />
      {state === "ready"
        ? "Copy page link"
        : state === "copied"
          ? "Link copied"
          : "Copy failed"}
    </button>
  )
}
