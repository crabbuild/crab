import Link from "next/link"
import { ArrowRight } from "lucide-react"

export function TechnicalSection({
  heading,
  description,
  href,
  action,
}: {
  heading: string
  description: string
  href: string
  action: string
}) {
  return (
    <section className="site-width grid gap-4 py-10 lg:grid-cols-2 lg:gap-16 lg:py-12">
      <h2 className="text-3xl font-bold text-balance sm:text-4xl">{heading}</h2>
      <div>
        <p className="max-w-xl leading-7 text-muted-foreground">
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
    </section>
  )
}
