import { docsSearch } from "@/lib/search"
import { cliSource, sdkSource, serverSource } from "@/lib/source"
import type { AdvancedIndex } from "fumadocs-core/search/server"

export const revalidate = false

const indexes: AdvancedIndex[] = [
  { source: serverSource, product: "Crab Server" },
  { source: cliSource, product: "Crab CLI" },
  { source: sdkSource, product: "Rust SDK" },
].flatMap(({ source, product }) =>
  source.getPages().map(({ data, url }) => ({
    id: url,
    url,
    title: data.title ?? "",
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
