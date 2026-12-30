import { docsSearch } from "@/lib/search"
import { cliSource, sdkSource, serverSource } from "@/lib/source"
import type { AdvancedIndex } from "fumadocs-core/search/server"

export const revalidate = false

// A section's sidebar label can differ from its opening article. Index the
// label as the page title so a section search leads to its overview.
const sectionTitles = new Map<string, string>()
for (const section of serverSource.pageTree.children) {
  if (section.type !== "folder" || typeof section.name !== "string") continue
  const first = section.index ?? section.children[0]
  if (
    first?.type === "page" &&
    serverSource.getNodePage(first)?.path.endsWith("/index.mdx")
  ) {
    sectionTitles.set(first.url, section.name)
  }
}

const indexes: AdvancedIndex[] = [
  { source: serverSource, product: "Crab Server" },
  { source: cliSource, product: "Crab CLI" },
  { source: sdkSource, product: "Rust SDK" },
].flatMap(({ source, product }) =>
  source.getPages().map(({ data, url }) => ({
    id: url,
    url,
    title: sectionTitles.get(url) ?? data.title ?? "",
    description: data.description,
    breadcrumbs: [product],
    structuredData: data.structuredData,
  }))
)

// Next serves queries during development. The export becomes a private Worker
// input so a search never downloads the full collection into the browser.
export const GET =
  process.env.NODE_ENV === "development"
    ? docsSearch(indexes)
    : () => Response.json(indexes)
