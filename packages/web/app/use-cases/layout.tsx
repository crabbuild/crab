import type { ReactNode } from "react"
import { MarketingLayout } from "@/components/marketing-layout"

export default function UseCasesLayout({ children }: { children: ReactNode }) {
  return (
    <MarketingLayout>
      {/* The static export normally relies on JavaScript to replace its loading screen. */}
      <noscript>
        <style>{`
     @layer base { body > [hidden]:has(#main-content) { display: contents !important } }
     body > [role="status"][aria-busy="true"] { display: none }
   `}</style>
        <p className="site-width py-3 text-sm text-muted-foreground">
          Enable JavaScript to change the examples. All walkthroughs are
          available below.
        </p>
      </noscript>
      {children}
    </MarketingLayout>
  )
}
