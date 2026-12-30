import { ArrowRight, type LucideIcon } from "lucide-react"
import Link from "next/link"

type Action = { label: string; href: string; icon?: LucideIcon }

export function CTASection({
  headline,
  description,
  primaryCTA,
  secondaryCTA,
}: {
  headline: string
  description: string
  primaryCTA: Action
  secondaryCTA?: Action
}) {
  const Icon = primaryCTA.icon ?? ArrowRight
  return (
    <section className="night-panel bg-card text-foreground">
      <div className="site-width flex flex-wrap items-center justify-between gap-6 py-12 lg:py-16">
        <div className="max-w-xl">
          <h2 className="text-3xl font-bold text-balance sm:text-4xl">
            {headline}
          </h2>
          <p className="mt-3 leading-7 text-muted-foreground">{description}</p>
        </div>
        <div className="site-actions mt-0">
          <Link className="site-action" href={primaryCTA.href} prefetch={false}>
            {primaryCTA.label}
            <Icon size={17} />
          </Link>
          {secondaryCTA && (
            <Link href={secondaryCTA.href} prefetch={false}>
              {secondaryCTA.label}
              {secondaryCTA.icon && <secondaryCTA.icon size={17} />}
            </Link>
          )}
        </div>
      </div>
    </section>
  )
}
