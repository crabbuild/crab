import { readFileSync } from "node:fs"
import { createMDX } from "fumadocs-mdx/next"
import { PHASE_DEVELOPMENT_SERVER } from "next/constants.js"

// Keep the dev server on the same redirects as Workers.
async function redirects() {
  return readFileSync("public/_redirects", "utf8")
    .trim()
    .split("\n")
    .map((line) => {
      const [source, destination, status] = line.trim().split(/\s+/)
      return { source, destination, statusCode: Number(status) }
    })
}

const withMDX = createMDX()
export default function config(phase) {
  const dev = phase === PHASE_DEVELOPMENT_SERVER
  return withMDX({
    reactStrictMode: true,
    images: { unoptimized: true },
    ...(dev ? { redirects } : { output: "export" }),
  })
}
