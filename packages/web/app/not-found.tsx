import { PathTrace } from "@/app/diagrams/path-trace"
import Link from "next/link"
import { SiteHeader } from "@/components/site-header"

export default function NotFound() {
  return (
    <div className="flex min-h-svh flex-col">
      <SiteHeader />
      <main
        id="main-content"
        className="flex flex-1 flex-col items-center justify-center px-4 py-12"
      >
        <h1 className="text-4xl font-bold text-neutral-900 dark:text-neutral-100">
          Page not found
        </h1>
        <p className="mt-4 text-neutral-600 dark:text-neutral-400">
          The page you&apos;re looking for doesn&apos;t exist.
        </p>
        <div className="mt-7 w-full max-w-lg">
          <PathTrace
            title="Find a starting point"
            steps={[
              [
                "Server",
                "Server",
                "Use the server guides for team accounts, repository access and Playground.",
              ],
              [
                "Terminal",
                "CLI",
                "Use the CLI guides for installation and direct access to a storage bucket.",
              ],
              [
                "Braces",
                "Rust SDK",
                "Use the SDK guides to open a repository or read a pinned snapshot from Rust.",
              ],
            ]}
          />
        </div>
        <Link
          href="/docs"
          className="mt-6 text-sm font-medium text-blue-600 hover:text-blue-800 dark:text-blue-400 dark:hover:text-blue-300"
        >
          Back to docs
        </Link>
      </main>
    </div>
  )
}
