import { MailIcon } from "lucide-react"

import { MarketingLayout } from "@/components/marketing-layout"
import { HeroSection } from "@/components/marketing/hero-section"
import { Reveal } from "@/components/marketing/reveal"
import { CTASection } from "@/components/marketing/cta-section"
import { IntegrationGrid } from "@/components/integrations/integration-grid"
import { integrations } from "@/lib/integrations"
import { createPageMetadata } from "@/lib/metadata"

export const metadata = createPageMetadata({
  title: "Integrations",
  description:
    "Explore tools and platforms that integrate with Crab — cloud providers, CI/CD, ML frameworks, and more.",
  path: "/integrations",
})

export default function IntegrationsPage() {
  return (
    <MarketingLayout>
      <HeroSection
        headline="Integrations"
        subheadline="Connect to Crab Server with Git, Git LFS or GitHub CLI. For serverless workflows, use Crab CLI with your cloud provider and CI pipelines."
        primaryCTA={{ label: "Crab Server clients", href: "/docs/server" }}
        secondaryCTA={{ label: "Crab CLI guides", href: "/docs/cli/guides" }}
      />

      <section className="mx-auto max-w-6xl px-6 pb-24">
        <Reveal>
          <IntegrationGrid integrations={integrations} />
        </Reveal>
      </section>

      <CTASection
        headline="Don't see your tool?"
        description="Crab works with any Git-compatible workflow. Check the docs or open an issue to request an integration guide."
        primaryCTA={{ label: "Read the Docs", href: "/docs" }}
        secondaryCTA={{ label: "Contact Us", href: "https://docs.google.com/forms/d/e/1FAIpQLScK1w9hzDAZwOaMl7YxJY4tq-izcP0O7tfSncqac1VBzcv3Cw/viewform?usp=dialog", icon: MailIcon }}
      />
    </MarketingLayout>
  )
}
