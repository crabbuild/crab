import { ArrowRight, Terminal } from "lucide-react"
import Link from "next/link"

import { DocsCodeBlock } from "@/components/docs/docs-code-block"

export function PlaygroundCommand() {
  return (
    <DocsCodeBlock title="Docker Compose v5.8.1+" icon={<Terminal />}>
      <pre className="px-4 leading-6 [overflow-wrap:anywhere] whitespace-pre-wrap">
        <code>
          docker compose -f oci://ghcr.io/crabbuild/crab-server:playground up -d
          --wait --yes
        </code>
      </pre>
    </DocsCodeBlock>
  )
}

export function PlaygroundStart() {
  return (
    <section className="mt-3 max-w-2xl" aria-labelledby="playground">
      <h2
        id="playground"
        className="text-3xl font-bold tracking-tight sm:text-4xl"
      >
        Try Crab Playground
      </h2>
      <p className="mt-4 leading-7 text-muted-foreground">
        Run this in an empty directory to explore four sample repositories. No
        checkout or cloud account required. Use local test data only.
      </p>
      <PlaygroundCommand />
      <div className="flex flex-wrap items-center gap-x-5 gap-y-3 text-sm">
        <Link
          prefetch={false}
          href="/docs/server/quickstart"
          className="inline-flex items-center gap-2 rounded-lg bg-foreground px-4 py-2.5 font-semibold text-background hover:bg-primary hover:text-primary-foreground"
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
