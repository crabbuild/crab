import { PathTrace } from "@/app/diagrams/path-trace"
import { GuideTools } from "@/components/docs/guide-tools"
import { GuideTrace } from "@/components/docs/guide-trace"
import type { Metadata } from "next"
import { notFound } from "next/navigation"
import { DocsBody, DocsPage } from "fumadocs-ui/page"

import { StructuredData } from "@/components/structured-data"
import { createPageMetadata } from "@/lib/metadata"
import { serverSource } from "@/lib/source"
import { createBreadcrumbStructuredData } from "@/lib/structured-data"
import { getMDXComponents } from "@/mdx-components"

export default async function ServerDocPage({
  params,
}: {
  params: Promise<{ slug?: string[] }>
}) {
  const { slug } = await params
  const page = serverSource.getPage(slug ?? [])
  if (!page) notFound()
  const MDX = page.data.body
  const structuredData = createBreadcrumbStructuredData([
    { name: "Documentation", path: "/docs" },
    ...(page.slugs.length
      ? [{ name: "Crab Server", path: "/docs/server" }]
      : []),
    { name: page.data.title ?? "Crab Server" },
  ])

  return (
    <>
      <StructuredData data={structuredData} />
      <DocsPage toc={page.data.toc} id="main-content">
        <GuideTools product="server" kind={page.data.meta?.contentType} />
        <DocsBody>
          <MDX components={getMDXComponents({ PathTrace })} />
        </DocsBody>
        <GuideTrace
          product="server"
          slugs={page.slugs}
          title={page.data.title}
          description={page.data.description}
        />
      </DocsPage>
    </>
  )
}

export function generateStaticParams() {
  return serverSource.generateParams()
}

export async function generateMetadata({
  params,
}: {
  params: Promise<{ slug?: string[] }>
}): Promise<Metadata> {
  const { slug } = await params
  const page = serverSource.getPage(slug ?? [])
  if (!page) return {}

  return createPageMetadata({
    title: page.data.title ?? "Crab Server",
    description: page.data.description ?? "Crab Server documentation.",
    path: page.url,
  })
}
