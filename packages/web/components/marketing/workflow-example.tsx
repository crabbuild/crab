import { ArrowRight, Terminal } from "lucide-react"
import Link from "next/link"
import { DocsCodeBlock } from "@/components/docs/docs-code-block"

export function WorkflowExample({
  heading,
  setup,
  title,
  code,
  check,
  href,
  action,
}: {
  heading: string
  setup: string
  title: string
  code: string
  check: string
  href: string
  action: string
}) {
  return (
    <section className="site-width grid items-center gap-6 py-12 lg:grid-cols-[.85fr_1.15fr] lg:gap-16 lg:py-20">
      <div>
        <p className="section-kicker">Try it yourself</p>
        <h2 className="section-heading">{heading}</h2>
        <p className="mt-5 leading-7 text-muted-foreground">{setup}</p>
        <Link
          className="mt-5 inline-flex items-center gap-2 font-semibold text-primary hover:underline"
          href={href}
          prefetch={false}
        >
          {action}
          <ArrowRight size={16} />
        </Link>
      </div>
      <div className="min-w-0">
        <DocsCodeBlock
          title={title}
          icon={<Terminal />}
          className="night-panel mt-0 text-foreground [--fd-muted-foreground:var(--muted-foreground)] [&_button]:text-muted-foreground [&_button:hover]:text-primary [&>div]:text-muted-foreground"
        >
          <pre className="px-4 leading-6 [overflow-wrap:anywhere] whitespace-pre-wrap text-foreground">
            <code>{code}</code>
          </pre>
        </DocsCodeBlock>
        <p className="border-l-2 border-primary pl-4 text-sm leading-6 text-muted-foreground">
          {check}
        </p>
      </div>
    </section>
  )
}
