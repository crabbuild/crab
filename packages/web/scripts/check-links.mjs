import assert from "node:assert/strict"
import { readFile } from "node:fs/promises"
import { unstable_dev } from "wrangler"

const server = await unstable_dev("worker.ts", {
  ip: "127.0.0.1",
  port: Number(process.env.CRAB_WEB_LINK_CHECK_PORT ?? 3210),
  local: true,
  logLevel: "warn",
  experimental: {
    disableExperimentalWarning: true,
    watch: false,
    showInteractiveDevSession: false,
  },
})
const origin = `http://${server.address}:${server.port}`

const published = new Set()
const pages = new Map()
const queued = new Set(["/"])
const queue = ["/"]
const fragments = []
const failures = []

const productPages = new Set([
  "/server",
  "/playground",
  "/auth",
  "/cli",
  "/models",
  "/datasets",
  "/tables",
  "/packages",
  "/cache",
  "/integrations",
])

// Check the demos where readers can change a graph or sample. Requiring a
// button and an SVG on every page encouraged redundant selectors in prose.
const demoPages = new Set([
  ...productPages,
  "/",
  "/remote-services",
  "/docs",
  "/docs/server/architecture",
  "/docs/server/collaboration/merging",
  "/docs/server/tables/compare",
  "/blog/reading-a-survey-in-git",
  "/blog/git-for-large-files-at-any-scale",
])

try {
  await checkWorker()
  const sitemap = await (await fetch(origin + "/sitemap.xml")).text()
  assert.match(sitemap, /<urlset/)
  for (const [, url] of sitemap.matchAll(/<loc>([^<]+)<\/loc>/g)) {
    const path = new URL(url).pathname
    published.add(path)
    enqueue(path)
  }
  for (let cursor = 0; cursor < queue.length; ) {
    const batch = queue.slice(cursor, cursor + 12)
    cursor += batch.length
    await Promise.all(batch.map(checkPage))
  }
  for (const { source, target, fragment } of fragments) {
    const ids = pages.get(target)
    if (ids && !ids.has(fragment)) {
      failures.push(`${source} links to missing fragment ${target}#${fragment}`)
    }
  }
  if (failures.length > 0) {
    failures.sort()
    throw new Error(`documentation link check failed:\n${failures.join("\n")}`)
  }
  console.log(
    `ok: checked ${pages.size} HTML pages and ${fragments.length} fragments`
  )
} finally {
  await server.stop()
}

function enqueue(path) {
  if (queued.has(path)) return
  queued.add(path)
  queue.push(path)
}

async function checkWorker() {
  // Wrangler uses the first custom domain as its local origin. The apex must
  // serve the homepage even though the docs subdomain redirects its root.
  const home = await fetch(origin, { redirect: "manual" })
  assert.equal(home.status, 200, "homepage")
  const canonical = (await home.text()).match(
    /<link rel="canonical" href="([^"]+)"/
  )
  assert.equal(canonical?.[1], "https://crab.build")
  const redirects = await readFile("public/_redirects", "utf8")
  for (const line of redirects.trim().split("\n")) {
    const [source, destination, status] = line.split(/\s+/)
    const response = await fetch(origin + source + "?ref=test", {
      redirect: "manual",
    })
    assert.equal(response.status, Number(status), source)
    assert.equal(
      new URL(response.headers.get("location"), origin).href,
      origin + destination + "?ref=test",
      source
    )
    enqueue(destination)
  }

  for (const [path, file] of [
    ["/install.sh", "install.sh"],
    ["/install.ps1", "install.ps1"],
    ["/api/install", "install.sh"],
    ["/api/install-ps1", "install.ps1"],
    ["/spec/v1", null],
  ]) {
    const response = await fetch(origin + path)
    assert.equal(response.status, 200, path)
    assert.match(response.headers.get("content-type"), /^text\/plain/, path)
    assert.equal(
      response.headers.get("x-content-type-options"),
      "nosniff",
      path
    )
    const body = await response.text()
    if (file) assert.equal(body, await readFile("public/" + file, "utf8"), path)
    else assert.match(body, /version https:\/\/crab\.build\/spec\/v1/)
  }
  for (const [query, page] of [
    ["playground", "/docs/server/quickstart"],
    ["git lfs", "/docs/server/git"],
    ["branch protection", "/docs/server/access/branch-protection"],
    ["issues", "/docs/server/collaboration/issues"],
    ["pull requests", "/docs/server/collaboration/pull-requests"],
    ["stacked pull requests", "/docs/server/collaboration/pull-requests/stacks"],
    ["projects", "/docs/server/collaboration/projects"],
    ["datasets", "/docs/server/datasets"],
    ["data studio", "/docs/server/datasets/data-studio"],
    ["tables", "/docs/server/tables"],
    ["packages", "/docs/server/packages"],
    ["merge queues", "/docs/server/collaboration/queue"],
    ["repository webhooks", "/docs/server/automation/webhooks"],
    ["SDK", "/docs/sdk/getting-started"],
    ["installation", "/docs/cli/getting-started/installation"],
  ]) {
    const results = await (
      await fetch(origin + "/api/search?query=" + encodeURIComponent(query))
    ).json()
    assert.equal(results[0]?.url, page, query)
  }
  assert.deepEqual(await (await fetch(origin + "/api/search")).json(), [])
  for (const path of ["/opengraph-image", "/twitter-image"]) {
    const image = await fetch(origin + path)
    assert.equal(image.headers.get("content-type"), "image/png", path)
    assert.equal(
      Buffer.from(await image.arrayBuffer()).toString("ascii", 1, 4),
      "PNG",
      path
    )
  }
  assert.equal((await fetch(origin + "/docs/unknown-guide")).status, 404)
}

async function checkPage(path) {
  let response
  try {
    response = await fetch(`${origin}${path}`, {
      redirect: "follow",
      signal: AbortSignal.timeout(10_000),
    })
  } catch (error) {
    failures.push(`${path} could not be fetched: ${error.message}`)
    return
  }
  if (!response.ok) {
    failures.push(`${path} returned HTTP ${response.status}`)
    return
  }
  const contentType = response.headers.get("content-type") ?? ""
  if (!contentType.startsWith("text/html")) return

  const html = await response.text()
  if (published.has(path)) {
    const main = html.match(/<main\b[^>]*>([\s\S]*?)<\/main>/)?.[1] ?? ""
    if (!/<h1\b/.test(main)) failures.push(`${path} is missing its title`)
    if (
      path.startsWith("/docs/") &&
      !/<article\b[\s\S]*?<h1\b[\s\S]*?<p\b[\s\S]*?<h2\b/.test(main)
    ) {
      failures.push(`${path} is missing its guide content`)
    }
    if (
      /<figcaption[^>]*>Review this guide|Select a step ·|<svg [^>]*aria-label="[^"]+ selected in [^"]+"/.test(
        main
      )
    ) {
      failures.push(`${path} includes a redundant step selector`)
    }
    if (
      path.startsWith("/library/") &&
      !/role="radiogroup"[\s\S]*?<input type="radio"/.test(main)
    ) {
      failures.push(`${path} is missing its knowledge check`)
    }
    if (
      path.startsWith("/docs/cli/reference") &&
      !/<pre\b[^>]*>crab[^<]* --help<\/pre>/.test(main)
    ) {
      failures.push(`${path} is missing its CLI help example`)
    }
    if (path === "/pricing" && !main.includes('id="calc-repo-size"')) {
      failures.push(`${path} is missing the cost calculator`)
    }
    if (productPages.has(path)) {
      // Count the surrounding section once, even when a demo has its own sections.
      let depth = 0
      let sections = 0
      for (const [, closing] of main.matchAll(/<(\/?)section\b/g)) {
        if (!closing && depth === 0) sections++
        depth += closing ? -1 : 1
      }
      if (sections < 10) {
        failures.push(`${path} has only ${sections} top-level product sections`)
      }
    }
    if (demoPages.has(path)) {
      if (!/<svg [^>]*role="img"[^>]*aria-label="[^"]+"/.test(main)) {
        failures.push(`${path} is missing a labelled diagram`)
      }
      if (
        !/<button [^>]*aria-(pressed|selected)=|<input [^>]*type="range"|role="status"[\s\S]*?<button /.test(
          main
        )
      ) {
        failures.push(`${path} is missing its demo controls`)
      }
    }
  }
  pages.set(path, attributes(html, "id"))
  for (const href of attributes(html, "href")) {
    const decoded = decodeAttribute(href)
    if (/^(?:data|javascript|mailto|tel):/i.test(decoded)) continue
    let target
    try {
      target = new URL(decoded, `${origin}${path}`)
    } catch {
      failures.push(`${path} contains an invalid href: ${decoded}`)
      continue
    }
    if (target.origin !== origin) continue
    const targetPath = `${target.pathname}${target.search}`
    enqueue(targetPath)
    if (target.hash.length > 1) {
      fragments.push({
        source: path,
        target: targetPath,
        fragment: decodeURIComponent(target.hash.slice(1)),
      })
    }
  }
}

function attributes(html, name) {
  const values = new Set()
  const expression = new RegExp(`\\b${name}=(?:"([^"]*)"|'([^']*)')`, "gi")
  for (const match of html.matchAll(expression)) {
    values.add(match[1] ?? match[2])
  }
  return values
}

function decodeAttribute(value) {
  return value
    .replaceAll("&amp;", "&")
    .replaceAll("&quot;", '"')
    .replaceAll("&#39;", "'")
    .replaceAll("&#x27;", "'")
}
