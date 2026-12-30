import { CoastalHero } from "@/components/marketing/coastal-hero"
import { TechnicalSection } from "@/components/marketing/technical-section"
import { traces } from "@/lib/traces"
import {
  ArrowUpRight,
  MailIcon,
  GitBranch,
  Terminal,
  Database,
  SquareTerminal,
} from "lucide-react"
import Link from "next/link"
import { CrabServerDiagram } from "@/app/diagrams/crab-server"
import { MarketingLayout } from "@/components/marketing-layout"
import { CTASection } from "@/components/marketing/cta-section"
import { IntegrationGrid } from "@/components/integrations/integration-grid"
import { integrations } from "@/lib/integrations"
import { createPageMetadata, CONTACT_URL } from "@/lib/metadata"

export const metadata = createPageMetadata({
  title: "Integrations",
  description:
    "Connect Git, Git LFS, GitHub CLI and Hugging Face CLI to Crab Server. Find storage, CI and ML tools for your workflow.",
  path: "/integrations",
})

const clients = [
  {
    icon: GitBranch,
    title: "Git and Git LFS",
    detail: "Clone and push",
    href: "/docs/server/git",
  },
  {
    icon: Terminal,
    title: "GitHub CLI",
    detail: "Issues and pull requests",
    href: "/docs/server/github-cli",
  },
  {
    icon: SquareTerminal,
    title: "Hugging Face CLI",
    detail: "Optional Hub listener",
    href: "/docs/server/datasets",
  },
  {
    icon: Database,
    title: "Data Studio",
    detail: "SQL in the browser",
    href: "/docs/server/datasets#query-a-commit",
  },
]

export default function IntegrationsPage() {
  return (
    <MarketingLayout>
      <CoastalHero>
        <section className="site-width grid items-center gap-8 py-10 lg:grid-cols-[1.2fr_1fr] lg:gap-16 lg:py-14">
          <div>
            <p className="release-label">Integrations</p>
            <h1 className="site-title">Connect your tools.</h1>
            <p className="site-intro">
              Start with a Crab Server repository. Choose a client to see how to
              sign in and verify your first operation.
            </p>
            <div className="mt-8 grid gap-x-6 sm:grid-cols-2">
              {clients.map(({ title, detail, href, icon: Icon }) => (
                <Link
                  key={href}
                  href={href}
                  prefetch={false}
                  className="group flex items-center gap-3 border-t py-5"
                >
                  <Icon size={21} className="shrink-0 text-primary" />
                  <div>
                    <h2 className="font-semibold group-hover:text-primary">
                      {title}
                    </h2>
                    <p className="mt-1 text-sm text-muted-foreground">
                      {detail}
                    </p>
                  </div>
                  <ArrowUpRight
                    className="ml-auto shrink-0 text-muted-foreground group-hover:text-primary"
                    size={16}
                  />
                </Link>
              ))}
            </div>
          </div>
          <CrabServerDiagram />
        </section>
      </CoastalHero>
      <section className="site-width pb-16">
        <div className="mb-7 flex flex-wrap items-end justify-between gap-4 border-t pt-10">
          <h2 className="text-3xl font-bold">Storage and developer tools</h2>
          <Link
            href="/docs/cli/guides"
            prefetch={false}
            className="inline-flex items-center gap-2 text-sm font-semibold text-primary hover:underline"
          >
            Crab CLI guides <ArrowUpRight size={16} />
          </Link>
        </div>
        <IntegrationGrid integrations={integrations} />
      </section>
      <TechnicalSection
        heading="Connect automation to the right endpoint"
        description="Use the team server URL for Git and a repository token for transport. GitHub CLI uses a personal access token. The optional Hub listener can have its own address."
        trace={traces.team}
        href="/docs/server/github-cli"
        action="Set up GitHub CLI"
      />
      <CTASection
        headline="Missing an integration?"
        description="Check the client guides or contact the team to request an integration."
        primaryCTA={{ label: "Read the docs", href: "/docs/server" }}
        secondaryCTA={{
          label: "Contact us",
          href: CONTACT_URL,
          icon: MailIcon,
        }}
      />
    </MarketingLayout>
  )
}
