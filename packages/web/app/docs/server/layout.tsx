import { GuideLayout } from "@/components/docs/guide-layout"
import { serverSource } from "@/lib/source"

export default function ServerDocsLayout({
  children,
}: {
  children: React.ReactNode
}) {
  return (
    <GuideLayout tree={serverSource.pageTree} title="Crab Server">
      {children}
    </GuideLayout>
  )
}
