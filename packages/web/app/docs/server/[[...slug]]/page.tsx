import { IssueBlockers } from "@/app/diagrams/issue-blockers"
import { RowComparison } from "@/app/diagrams/row-comparison"
import { UploadBudget } from "@/app/diagrams/upload-budget"
import { PathTrace } from "@/app/diagrams/path-trace"
import { GuideTools } from "@/components/docs/guide-tools"
import { BluePlanet } from "@/app/diagrams/blue-planet"
import { GitAccess } from "@/app/diagrams/git-access"
import { MergeGates } from "@/app/diagrams/merge-gates"
import { MergeHistory } from "@/app/diagrams/merge-history"
import { RepositoryMap } from "@/app/diagrams/repository-map"
import { SearchExample } from "@/app/diagrams/code-search"
import { ServerPaths } from "@/app/diagrams/server-paths"
import { Diagnosis, GuideExample } from "@/components/docs/guide-example"
import { ProductLab } from "@/components/marketing/product-lab"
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
        <DocsBody data-guide={page.data.meta?.contentType}>
          <MDX
            components={getMDXComponents({
              IssueBlockers,
              RowComparison,
              PathTrace,
              UploadBudget,
              BluePlanet,
              GitAccess,
              MergeGates,
              MergeHistory,
              RepositoryMap,
              SearchExample,
              ServerPaths,
              Diagnosis,
              GuideExample,
              ProductLab,
            })}
          />
        </DocsBody>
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
