import { CoastalHero } from "@/components/marketing/coastal-hero"
import type { LucideIcon } from "lucide-react"
import Link from "next/link"
import { cn } from "@/lib/utils"

type Action = { label: string; href: string; icon?: LucideIcon }

interface HeroSectionProps {
  label: string
  headline: string
  subheadline: React.ReactNode
  primaryCTA?: Action
  secondaryCTA?: Action
  diagram?: React.ReactNode
}

export function HeroSection({
  label,
  headline,
  subheadline,
  primaryCTA,
  secondaryCTA,
  diagram,
}: HeroSectionProps) {
  return (
    <CoastalHero>
      <section
        className={cn(
          "site-width pt-10 pb-6 sm:pt-14 lg:pt-16 lg:pb-9",
          diagram && "grid items-center gap-10 lg:grid-cols-2"
        )}
      >
        <div>
          <p className="release-label">{label}</p>
          <h1 className="site-title max-w-4xl text-balance">{headline}</h1>
          <p className="site-intro max-w-2xl">{subheadline}</p>
          {primaryCTA && (
            <div className="site-actions">
              <Link
                href={primaryCTA.href}
                className="site-action"
                prefetch={false}
              >
                {primaryCTA.icon && <primaryCTA.icon size={18} />}
                {primaryCTA.label}
              </Link>
              {secondaryCTA && (
                <Link href={secondaryCTA.href} prefetch={false}>
                  {secondaryCTA.icon && <secondaryCTA.icon size={17} />}
                  {secondaryCTA.label}
                </Link>
              )}
            </div>
          )}
        </div>
        {diagram && <div className="min-w-0">{diagram}</div>}
      </section>
    </CoastalHero>
  )
}
