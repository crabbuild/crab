import { CONTACT_URL } from "@/lib/metadata"
import { CoastalHero } from "@/components/marketing/coastal-hero"
import type { ReactNode } from "react"
import Link from "next/link"
import type { LucideIcon } from "lucide-react"
import { ArrowRight } from "lucide-react"

import { MarketingLayout } from "@/components/marketing-layout"
import { PathTrace, type Trace } from "@/app/diagrams/path-trace"
import { Button } from "@/components/ui/button"

interface SummaryItem {
  icon: LucideIcon
  title: string
  description: string
}

interface SectionLink {
  id: string
  label: string
}

interface LegalPageProps {
  eyebrow: string
  title: string
  intro: string
  lastUpdated?: string
  summaryItems: SummaryItem[]
  sectionLinks: SectionLink[]
  diagram: Trace
  children: ReactNode
}

export function LegalPage({
  eyebrow,
  title,
  intro,
  lastUpdated,
  summaryItems,
  sectionLinks,
  diagram,
  children,
}: LegalPageProps) {
  return (
    <MarketingLayout>
      <CoastalHero>
        <section>
          <div className="site-width grid gap-10 py-10 sm:py-14 md:grid-cols-[minmax(0,1fr)_18rem] lg:pt-16">
            <div>
              <span className="release-label">{eyebrow}</span>
              <h1 className="site-title max-w-4xl">{title}</h1>
              <p className="site-intro max-w-3xl">{intro}</p>
              {lastUpdated && (
                <p className="mt-5 text-sm text-muted-foreground">
                  Last updated {lastUpdated}
                </p>
              )}
            </div>

            <aside className="h-fit rounded-xl border bg-muted p-5 md:sticky md:top-24">
              <p className="text-sm font-semibold text-foreground">
                On this page
              </p>
              <nav className="mt-4 flex flex-col gap-1 text-sm">
                {sectionLinks.map((link) => (
                  <a
                    key={link.id}
                    href={`#${link.id}`}
                    className="rounded-md px-2 py-1.5 text-muted-foreground transition-colors hover:bg-muted hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring/30 focus-visible:outline-none"
                  >
                    {link.label}
                  </a>
                ))}
              </nav>
            </aside>
          </div>
        </section>
      </CoastalHero>

      <section className="border-b">
        <div className="site-width grid gap-8 py-10 md:grid-cols-3">
          {summaryItems.map((item) => (
            <div key={item.title} className="min-w-0">
              <div className="flex h-10 w-10 items-center justify-center rounded-md bg-primary/10 text-primary">
                <item.icon className="h-5 w-5" aria-hidden="true" />
              </div>
              <h2 className="mt-4 text-base font-semibold text-foreground">
                {item.title}
              </h2>
              <p className="mt-2 text-sm leading-6 text-muted-foreground">
                {item.description}
              </p>
            </div>
          ))}
        </div>
      </section>

      <section className="mx-auto grid max-w-7xl gap-10 px-6 pt-16 pb-24 md:grid-cols-[minmax(0,1fr)_18rem]">
        <article className="max-w-3xl min-w-0">
          <div className="mb-10">
            <PathTrace {...diagram} />
          </div>
          {children}
        </article>
        <aside className="h-fit rounded-lg border bg-card p-5 shadow-sm md:sticky md:top-24">
          <p className="text-sm font-semibold text-foreground">Helpful links</p>
          <p className="mt-2 text-sm leading-6 text-muted-foreground">
            Jump into the operational docs or reach the team.
          </p>
          <div className="mt-4 flex flex-col gap-3">
            <Button
              variant="outline"
              size="lg"
              className="w-full justify-between"
              render={<Link href="/docs" />}
            >
              Documentation
              <ArrowRight />
            </Button>
            <Button
              variant="outline"
              size="lg"
              render={
                <a
                  href={CONTACT_URL}
                  target="_blank"
                  rel="noopener noreferrer"
                />
              }
              className="w-full justify-between"
            >
              Contact us
              <ArrowRight />
            </Button>
          </div>
        </aside>
      </section>
    </MarketingLayout>
  )
}

export function LegalSection({
  id,
  title,
  children,
}: {
  id: string
  title: string
  children: ReactNode
}) {
  return (
    <section
      id={id}
      className="scroll-mt-24 border-t py-12 first:border-t-0 first:pt-0"
    >
      <h2 className="text-2xl font-semibold tracking-tight text-foreground">
        {title}
      </h2>
      <div className="mt-5 space-y-4 text-base leading-7 text-muted-foreground [&_a]:font-medium [&_a]:text-primary [&_a]:underline-offset-4 [&_a:hover]:underline [&_li]:pl-1 [&_strong]:text-foreground">
        {children}
      </div>
    </section>
  )
}
