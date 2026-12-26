import { ArrowRight, Terminal } from "lucide-react"
import Link from "next/link"

import { DocsCodeBlock } from "@/components/docs/docs-code-block"

export function PlaygroundCommand() {
  return (
    <DocsCodeBlock title="Docker Compose v5.8.1+" icon={<Terminal />}>
      <pre className="px-4 leading-6 whitespace-pre-wrap [overflow-wrap:anywhere]">
        <code>
          docker compose -f oci://ghcr.io/crabbuild/crab-server:playground up -d --wait --yes
        </code>
      </pre>
    </DocsCodeBlock>
  )
}

export function PlaygroundStart() {
  return (
    <section className="mt-7 max-w-2xl" aria-labelledby="playground">
      <h2 id="playground" className="text-xl font-semibold tracking-tight">
        Try Crab Playground
      </h2>
      <p className="mt-2 text-sm leading-6 text-muted-foreground">
        Run this in an empty directory to explore four sample repositories.
        No checkout or cloud account required. Use local test data only.
      </p>
      <PlaygroundCommand />
      <div className="flex flex-wrap items-center gap-x-5 gap-y-3 text-sm">
        <Link
          href="/docs/server/quickstart"
          className="inline-flex items-center gap-2 rounded-lg bg-sky-700 px-4 py-2.5 font-semibold text-white hover:bg-sky-800 dark:bg-sky-400 dark:text-slate-950 dark:hover:bg-sky-300"
        >
          Follow the walkthrough <ArrowRight size={16} />
        </Link>
        <span>
          After startup, open{" "}
          <a
            href="http://127.0.0.1:8788/"
            className="font-medium underline underline-offset-4"
          >
            127.0.0.1:8788
          </a>
        </span>
      </div>
    </section>
  )
}
