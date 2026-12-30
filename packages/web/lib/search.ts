import {
  createSearchAPI,
  type AdvancedIndex,
} from "fumadocs-core/search/server"

export function docsSearch(indexes: AdvancedIndex[]) {
  // Build once on first use. Asset misses must not initialize the search engine.
  let api: ReturnType<typeof createSearchAPI> | undefined
  return (request: Request) => {
    api ??= createSearchAPI("advanced", {
      indexes,
      search: {
        threshold: 0,
        // Rank pages before incidental mentions. Break cross-page ties consistently
        // across Node and workerd while retaining section order within each page.
        sortBy: ([, scoreA, a], [, scoreB, b]) =>
          Number(b.type === "page") - Number(a.type === "page") ||
          scoreB - scoreA ||
          (a.page_id < b.page_id ? -1 : a.page_id > b.page_id ? 1 : 0),
      },
    })
    return api.GET(request)
  }
}
