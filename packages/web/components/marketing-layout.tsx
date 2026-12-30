import { SiteFooter } from "./site-footer"
import { SiteHeader } from "./site-header"

export function MarketingLayout({ children }: { children: React.ReactNode }) {
  return (
    <div className="flex min-h-svh flex-col">
      <SiteHeader />
      <main id="main-content" className="site-page flex-1">
        {children}
      </main>
      <SiteFooter />
    </div>
  )
}
