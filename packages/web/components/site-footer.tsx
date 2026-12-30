import Link from "next/link"
import { CONTACT_URL, SITE_URL } from "@/lib/metadata"
import { ArrowUpRight } from "lucide-react"

import { CrabLogo } from "./crab-logo"

const footerGroups = [
  {
    title: "Product",
    links: [
      { label: "Crab Server", href: "/server" },
      { label: "Crab Playground", href: "/docs/server/quickstart" },
      { label: "Crab CLI", href: "/cli" },
      { label: "Models", href: "/models" },
      { label: "Datasets", href: "/datasets" },
      { label: "Tables", href: "/tables" },
      { label: "Packages", href: "/packages" },
      { label: "Crab Auth Service", href: "/auth" },
      { label: "Crab Cache Service", href: "/cache" },
    ],
  },
  {
    title: "Resources",
    links: [
      { label: "Server docs", href: "/docs/server" },
      { label: "CLI docs", href: "/docs/cli/getting-started" },
      { label: "Rust SDK", href: "/docs/sdk/getting-started" },
      { label: "Library", href: "/library" },
      { label: "Blog", href: "/blog" },
      { label: "Changelog", href: "/changelog" },
    ],
  },
  {
    title: "Explore",
    links: [
      { label: "Use cases", href: "/use-cases" },
      { label: "Integrations", href: "/integrations" },
      { label: "Git remote helper", href: "/remote-services" },
      { label: "Pricing", href: "/pricing" },
    ],
  },
  {
    title: "Company",
    links: [
      { label: "About us", href: "/about-us" },
      {
        label: "GitHub",
        href: "https://github.com/crabbuild/crab",
        external: true,
      },
      {
        label: "Contact",
        href: CONTACT_URL,
        external: true,
      },

      { label: "Privacy", href: "/privacy" },
      { label: "Terms of service", href: "/terms-of-service" },
    ],
  },
]

function SiteFooter({ docs = false }: { docs?: boolean }) {
  return (
    <footer className="site-footer border-t bg-muted">
      <div className="site-width py-12 md:py-14">
        <div className="grid gap-10 lg:grid-cols-[minmax(16rem,1.35fr)_2fr]">
          <div className="max-w-sm">
            <Link
              href={docs ? SITE_URL : "/"}
              aria-label="Crab home"
              prefetch={false}
              className="inline-flex items-center gap-2 text-xl font-bold tracking-tight text-foreground"
            >
              <CrabLogo size={34} />
              Crab
            </Link>
            <p className="mt-4 text-sm leading-6 text-muted-foreground">
              Host Git repositories on your object storage with Crab Server, or
              connect directly with the serverless Crab CLI.
            </p>
          </div>

          <nav
            aria-label="Footer"
            className="grid grid-cols-2 gap-8 sm:grid-cols-4"
          >
            {footerGroups.map((group) => (
              <div key={group.title}>
                <h2 className="text-sm font-bold text-foreground">
                  {group.title}
                </h2>
                <ul className="mt-4 space-y-3">
                  {group.links.map((link) => (
                    <li key={link.href}>
                      <FooterLink link={link} />
                    </li>
                  ))}
                </ul>
              </div>
            ))}
          </nav>
        </div>

        <div className="mt-10 flex flex-col gap-3 border-t pt-6 text-sm text-muted-foreground sm:flex-row sm:items-center sm:justify-between">
          <p>&copy; {new Date().getFullYear()} Beyondnote Technology Inc</p>
          <p>Repository content stays in customer-controlled storage.</p>
        </div>
      </div>
    </footer>
  )
}

function FooterLink({
  link,
}: {
  link: { label: string; href: string; external?: boolean }
}) {
  const className =
    "inline-flex items-center gap-1.5 text-sm text-muted-foreground transition-colors hover:text-foreground focus-visible:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring/30"

  if (link.external) {
    return (
      <a
        href={link.href}
        target="_blank"
        rel="noopener noreferrer"
        className={className}
      >
        {link.label}
        <ArrowUpRight className="size-3.5" aria-hidden="true" />
      </a>
    )
  }

  return (
    <Link href={link.href} prefetch={false} className={className}>
      {link.label}
    </Link>
  )
}

export { SiteFooter }
