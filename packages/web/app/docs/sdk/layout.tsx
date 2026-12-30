import { GuideLayout } from "@/components/docs/guide-layout"
import { sdkSource } from "@/lib/source"

export default function SdkDocsLayout({
  children,
}: {
  children: React.ReactNode
}) {
  return (
    <GuideLayout tree={sdkSource.pageTree} title="Rust SDK">
      {children}
    </GuideLayout>
  )
}
