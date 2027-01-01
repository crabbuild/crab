import type { ReactNode } from "react"
import Link from "next/link"
import { ArrowRight, Plus, type LucideIcon } from "lucide-react"
import { cn } from "@/lib/utils"
import { MarketingLayout } from "@/components/marketing-layout"
import { StructuredData } from "@/components/structured-data"
import { SITE_URL } from "@/lib/metadata"
import { productPages, type ProductSlug } from "@/lib/product-pages"
import { createBreadcrumbStructuredData } from "@/lib/structured-data"

export function ProductPage({
  product,
  children,
}: {
  product: ProductSlug
  children: ReactNode
}) {
  const { name, title, description } = productPages[product]
  const url = `${SITE_URL}/${product}`
  const breadcrumbs = [{ name: "Crab", path: "/" }]
  if (
    ["models", "datasets", "packages", "tables", "playground"].includes(product)
  ) {
    breadcrumbs.push({ name: "Crab Server", path: "/server" })
  } else if (product === "auth" || product === "cache") {
    breadcrumbs.push({ name: "Crab CLI", path: "/cli" })
  }
  return (
    <MarketingLayout>
      {/* The static export streams the page behind the loading placeholder.
          Without scripts, reveal it in the same layer as Tailwind’s hidden rule. */}
      <noscript>
        <style>{`
          @layer base {
            body > [hidden]:has(#main-content) { display: contents !important }
          }
          body > [role="status"][aria-busy="true"] { display: none }
        `}</style>
        <p className="site-width py-3 text-sm text-muted-foreground">
          Interactive examples require JavaScript. You can still read the guides
          and open the common questions below.
        </p>
      </noscript>
      <StructuredData
        data={{
          "@context": "https://schema.org",
          "@type": "WebPage",
          "@id": url,
          url,
          name: title,
          description,
          image: `${SITE_URL}/product-images/${product}`,
          isPartOf: { "@id": `${SITE_URL}/#website` },
          publisher: { "@id": `${SITE_URL}/#organization` },
          breadcrumb: createBreadcrumbStructuredData([
            ...breadcrumbs,
            { name },
          ]),
        }}
      />
      {children}
    </MarketingLayout>
  )
}

export function ProductHighlights({
  label,
  features,
}: {
  label: string
  features: { icon: LucideIcon; title: string; text: string; href: string }[]
}) {
  return (
    <section aria-label={label} className="border-y bg-muted/40">
      <div className="site-width grid gap-8 py-10 md:grid-cols-3 lg:gap-14 lg:py-14">
        {features.map(({ title, text, icon: Icon, href }) => (
          <Link className="group" prefetch={false} href={href} key={href}>
            <Icon className="mb-4 text-primary" size={25} aria-hidden="true" />
            <h2 className="flex items-center gap-2 text-xl font-bold group-hover:text-primary">
              {title}
              <ArrowRight
                size={17}
                className="shrink-0 text-primary motion-safe:transition-transform motion-safe:group-hover:translate-x-1"
              />
            </h2>
            <p className="mt-3 leading-7 text-muted-foreground">{text}</p>
          </Link>
        ))}
      </div>
    </section>
  )
}

export function ProductStory({
  id,
  label,
  heading,
  children,
  example,
  reverse = false,
  action,
  href,
}: {
  id?: string
  label: string
  heading: string
  children: ReactNode
  example: ReactNode
  reverse?: boolean
  action: string
  href: string
}) {
  return (
    <section
      id={id}
      className={cn(
        "site-width grid items-center gap-8 py-12 lg:gap-20 lg:py-20",
        reverse ? "lg:grid-cols-[1.1fr_.9fr]" : "lg:grid-cols-[.9fr_1.1fr]"
      )}
    >
      <div>
        <p className="section-kicker">{label}</p>
        <h2 className="section-heading">{heading}</h2>
        <div className="mt-5 max-w-xl space-y-4 leading-7 text-muted-foreground">
          {children}
        </div>
        <Link
          className="mt-6 inline-flex items-center gap-2 font-semibold text-primary hover:underline"
          prefetch={false}
          href={href}
        >
          {action} <ArrowRight size={16} />
        </Link>
      </div>
      <div className={cn("min-w-0", reverse && "lg:order-first")}>
        {example}
      </div>
    </section>
  )
}

export function ProductQuestions({
  heading,
  questions,
  href,
  action,
}: {
  heading: string
  questions: readonly (readonly [question: string, answer: string])[]
  href: string
  action: string
}) {
  return (
    <section id="questions" className="border-t">
      <div className="site-width grid gap-8 py-12 lg:grid-cols-[.8fr_1.2fr] lg:gap-16 lg:py-20">
        <div>
          <p className="section-kicker">Common questions</p>
          <h2 className="section-heading max-w-md">{heading}</h2>
          <Link
            className="mt-5 inline-flex items-center gap-2 font-semibold text-primary hover:underline"
            href={href}
            prefetch={false}
          >
            {action}
            <ArrowRight size={16} />
          </Link>
        </div>
        <div className="divide-y border-y">
          {questions.map(([question, answer]) => (
            <details key={question} className="group">
              <summary className="flex cursor-pointer list-none items-center justify-between gap-5 py-5 font-semibold hover:text-primary sm:text-lg [&::-webkit-details-marker]:hidden">
                {question}
                <Plus
                  size={19}
                  aria-hidden="true"
                  className="shrink-0 text-primary group-open:rotate-45 motion-safe:transition-transform"
                />
              </summary>
              <p className="max-w-prose pb-6 leading-7 text-muted-foreground sm:pr-6">
                {answer}
              </p>
            </details>
          ))}
        </div>
      </div>
    </section>
  )
}
