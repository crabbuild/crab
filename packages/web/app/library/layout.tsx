import type { ReactNode } from "react"
import { MarketingLayout } from "@/components/marketing-layout"

export default function LibraryLayout({ children }: { children: ReactNode }) {
  return (
    <MarketingLayout>
      {/* The static export normally relies on JavaScript to replace its loading screen. */}
      <noscript>
        <style>{`
        @layer base { body > [hidden]:has(#main-content) { display: contents !important } }
        body > [role="status"][aria-busy="true"] { display: none }
      `}</style>
        <p className="site-width py-3 text-sm text-muted-foreground">
          You can read all guides here. Enable JavaScript for filters, demos and
          knowledge checks.
        </p>
      </noscript>
      {children}
    </MarketingLayout>
  )
}
