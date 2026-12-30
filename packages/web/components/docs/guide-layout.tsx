import type * as PageTree from "fumadocs-core/page-tree"
import { DocsLayout } from "fumadocs-ui/layouts/docs"
import { SidebarTrigger } from "fumadocs-ui/layouts/docs/slots/sidebar"
import { PanelLeft } from "lucide-react"

export function GuideLayout({
  tree,
  title,
  children,
}: {
  tree: PageTree.Root
  title: string
  children: React.ReactNode
}) {
  return (
    <main>
      <DocsLayout
        tree={tree}
        sidebar={{ prefetch: false, "aria-label": title }}
        searchToggle={{ enabled: false }}
        themeSwitch={{ enabled: false }}
        nav={{
          title,
          url: "/docs",
          component: (
            <SidebarTrigger
              aria-label="Browse guides"
              className="flex h-11 items-center gap-2 border-b px-5 text-sm font-semibold [grid-area:header] md:hidden"
            >
              <PanelLeft size={16} /> Browse guides
            </SidebarTrigger>
          ),
        }}
      >
        {children}
      </DocsLayout>
    </main>
  )
}
