import indexes from "./.next/search-index.json"
import { docsSearch } from "./lib/search"

const search = docsSearch(indexes)

const worker = {
  async fetch(
    request: Request,
    env: { ASSETS: { fetch(request: Request): Promise<Response> } }
  ) {
    const url = new URL(request.url)
    // Both domains share one export. Only the docs hostname opens on the hub.
    if (url.hostname === "docs.crab.build" && url.pathname === "/") {
      url.pathname = "/docs"
      return Response.redirect(url, 302)
    }
    if (url.pathname !== "/api/search") {
      return env.ASSETS.fetch(request)
    }

    if (request.method === "GET") return search(request)
    if (request.method === "HEAD") {
      return new Response(null, {
        headers: { "Content-Type": "application/json" },
      })
    }
    return new Response(null, {
      status: request.method === "OPTIONS" ? 204 : 405,
      headers: { Allow: "GET, HEAD, OPTIONS" },
    })
  },
}

export default worker
