import Link from "next/link"
import { ArrowRight } from "lucide-react"
import { PathTrace, type Trace } from "@/app/diagrams/path-trace"

export function TechnicalSection({
  heading,
  description,
  trace,
  href,
  action,
}: {
  heading: string
  description: string
  trace: Trace
  href: string
  action: string
}) {
  return (
    <section className="site-width grid items-center gap-7 py-12 lg:grid-cols-[.9fr_1.1fr] lg:gap-16 lg:py-16">
      <div>
        <h2 className="text-3xl font-bold text-balance sm:text-4xl">
          {heading}
        </h2>
        <p className="mt-4 max-w-xl leading-7 text-muted-foreground">
          {description}
        </p>
        <Link
          href={href}
          prefetch={false}
          className="mt-5 inline-flex items-center gap-2 font-semibold text-primary hover:underline"
        >
          {action} <ArrowRight size={16} />
        </Link>
      </div>
      <PathTrace {...trace} />
    </section>
  )
}
