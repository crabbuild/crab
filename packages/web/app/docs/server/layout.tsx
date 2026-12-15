import { DocsLayout } from "fumadocs-ui/layouts/docs"

import { CrabLogo } from "@/components/crab-logo"
import { serverSource } from "@/lib/source"

export default function ServerDocsLayout({
  children,
}: {
  children: React.ReactNode
}) {
  return (
    <DocsLayout
      tree={serverSource.pageTree}
      nav={{
        url: "/docs",
        title: (
          <span className="flex items-center gap-2">
            <CrabLogo size={20} /> Crab Server
          </span>
        ),
      }}
    >
      {children}
    </DocsLayout>
  )
}
