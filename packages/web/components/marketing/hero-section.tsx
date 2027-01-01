import { HeroSurface } from "@/components/marketing/hero-surface"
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
    <HeroSurface variant={diagram ? "split" : "page"}>
      <section
        className={cn(
          "site-hero site-width py-10 sm:py-14 lg:py-16",
          diagram && "grid items-center gap-10 lg:grid-cols-2"
        )}
      >
        <div className="max-w-2xl md:max-lg:max-w-[65vw]">
          <p className="release-label">{label}</p>
          <h1 className="site-title text-balance">{headline}</h1>
          <p className="site-intro max-w-xl">{subheadline}</p>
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
    </HeroSurface>
  )
}
