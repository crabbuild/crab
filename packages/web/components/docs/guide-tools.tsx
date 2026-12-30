import Link from "next/link"
import { PageLink } from "@/components/page-link"

const editions = { server: "Crab Server", cli: "Crab CLI", sdk: "Rust SDK" }

export function GuideTools({
  product,
  kind,
}: {
  product: keyof typeof editions
  kind?: string
}) {
  return (
    <div className="flex flex-wrap items-center justify-between gap-x-4 border-b pb-2">
      <div className="flex items-center gap-2 text-sm">
        <Link
          className="text-muted-foreground hover:text-primary"
          prefetch={false}
          href="/docs"
        >
          Docs
        </Link>
        <span aria-hidden="true" className="text-muted-foreground">
          /
        </span>
        <span className="section-kicker">
          {editions[product]}
          {kind && kind !== "Landing" && (
            <span className="ml-2 hidden font-medium tracking-normal text-muted-foreground normal-case sm:inline">
              · {kind}
            </span>
          )}
        </span>
      </div>
      <PageLink />
    </div>
  )
}
