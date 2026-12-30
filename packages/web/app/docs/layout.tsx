import { SiteHeader } from "@/components/site-header"
import "./docs.css"

export default function DocsLayout({
  children,
}: {
  children: React.ReactNode
}) {
  return (
    <div className="docs-site">
      <SiteHeader docs />
      {children}
    </div>
  )
}
