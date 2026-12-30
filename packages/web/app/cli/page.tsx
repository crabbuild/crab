import { TechnicalSection } from "@/components/marketing/technical-section"
import { traces } from "@/lib/traces"
import { ArrowRight } from "lucide-react"
import { MarketingLayout } from "@/components/marketing-layout"
import { HeroSection } from "@/components/marketing/hero-section"
import { GuideChoices } from "@/components/marketing/guide-choices"
import { CTASection } from "@/components/marketing/cta-section"
import Link from "next/link"
import { InstallTabs } from "@/components/marketing/install-tabs"
import { TransferLab } from "@/app/diagrams/transfer-lab"
import { InteractiveCliSandbox } from "@/components/marketing/interactive-cli-sandbox"
import { createPageMetadata } from "@/lib/metadata"

export const metadata = createPageMetadata({
  title: "Crab CLI — Serverless Git",
  description:
    "Serverless Git with a single Rust binary that acts as a Git remote helper and filter driver for cloud object storage. Push and pull large files to S3, GCS, or Azure with standard Git commands.",
  path: "/cli",
})

export default function CliPage() {
  return (
    <MarketingLayout>
      <HeroSection
        label="Crab CLI"
        headline="Turn your bucket into a Git remote."
        subheadline="Push and pull directly from Amazon S3, Google Cloud Storage or Azure Blob Storage. Crab CLI uses your provider credentials and works with Git on your machine."
        primaryCTA={{
          label: "Set up a repository",
          href: "/docs/cli/getting-started/first-repository",
          icon: ArrowRight,
        }}
        secondaryCTA={{
          label: "Installation guide",
          href: "/docs/cli/getting-started/installation",
        }}
        diagram={<InstallTabs />}
      />
      <div className="border-y bg-muted/40">
        <div className="site-width flex flex-wrap items-center justify-between gap-3 py-6">
          <p>
            Already have a team server? Use Git and Git LFS with your repository
            URL.
          </p>
          <Link
            href="/docs/server/git"
            prefetch={false}
            className="inline-flex items-center gap-2 text-sm font-semibold text-primary hover:underline"
          >
            Connect to Crab Server <ArrowRight size={16} />
          </Link>
        </div>
      </div>

      <TechnicalSection
        heading="Choose when to fetch the bytes"
        description="Inspect a repository with a lazy checkout, then hydrate just the paths your task needs. This keeps the first read small when most of the data can wait."
        trace={traces.pointer}
        href="/docs/cli/daily-workflow/hydrating-files"
        action="Read the hydration guide"
      />

      <div className="border-t">
        <InteractiveCliSandbox />
      </div>
      <TransferLab />
      <GuideChoices
        heading="Connect the tools around your remote"
        choices={[
          {
            title: "Storage",
            detail:
              "Choose the provider URL, check the prefix and follow a push through the Git remote helper.",
            href: "/remote-services",
          },
          {
            title: "Authentication",
            detail:
              "Choose how developers and CI jobs get the storage permissions they need.",
            href: "/auth",
          },
          {
            title: "Shared cache",
            detail:
              "Keep frequently requested objects near the workers that read them.",
            href: "/cache",
          },
        ]}
      />
      <CTASection
        headline="Verify your first push."
        description="Follow a file from your working tree to the bucket, then check the bytes from another checkout."
        primaryCTA={{
          label: "Open the walkthrough",
          href: "/library/first-crab-push",
        }}
        secondaryCTA={{
          label: "Read the CLI docs",
          href: "/docs/cli/getting-started",
        }}
      />
    </MarketingLayout>
  )
}
