import { GuideLayout } from "@/components/docs/guide-layout"
import { cliSource } from "@/lib/source"

export default function CliDocsLayout({
  children,
}: {
  children: React.ReactNode
}) {
  return (
    <GuideLayout tree={cliSource.pageTree} title="Crab CLI">
      {children}
    </GuideLayout>
  )
}
