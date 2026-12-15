import Link from "next/link"
import { ArrowRight, Cloud, GitBranch, ShieldCheck } from "lucide-react"

import { LegalPage, LegalSection } from "@/components/marketing/legal-page"
import { Button } from "@/components/ui/button"
import { createPageMetadata } from "@/lib/metadata"

export const metadata = createPageMetadata({
  title: "About Us",
  description:
    "Learn about Beyondnote Technology Inc, the team behind Crab Server and the serverless Crab CLI.",
  path: "/about-us",
})

const sectionLinks = [
  { id: "who-we-are", label: "Who we are" },
  { id: "why-crab-exists", label: "Why Crab exists" },
  { id: "how-we-build", label: "How we build" },
  { id: "trust-boundary", label: "Trust boundary" },
]

const summaryItems = [
  {
    icon: GitBranch,
    title: "Git first",
    description:
      "Use Git and Git LFS to push code and models. Review changes in the browser or with GitHub CLI.",
  },
  {
    icon: Cloud,
    title: "Cloud native",
    description:
      "Repository data is stored in customer-controlled object storage such as S3, Google Cloud Storage, Azure Blob Storage, or compatible endpoints.",
  },
  {
    icon: ShieldCheck,
    title: "Team access",
    description:
      "Crab Server manages repository access so developers can work without bucket credentials.",
  },
]

export default function AboutUsPage() {
  return (
    <LegalPage
      eyebrow="About Crab"
      title="Git hosting for code, models and datasets."
      intro="We build Crab for teams that want to collaborate on Git repositories while keeping their data in their own object storage."
      summaryItems={summaryItems}
      sectionLinks={sectionLinks}
    >
      <LegalSection id="who-we-are" title="Who we are">
        <p>
          Beyondnote Technology Inc builds Crab. Our flagship product,{" "}
          <Link href="/">Crab Server</Link>, gives enterprise teams and managed
          Git services a shared place to host repositories, review changes and
          explore datasets.
        </p>
        <p>
          We also build <Link href="/cli">Crab CLI</Link>, a serverless Git
          remote helper for people who work directly with their cloud bucket.
        </p>
      </LegalSection>

      <LegalSection id="why-crab-exists" title="Why Crab exists">
        <p>
          A model checkpoint is easier to reproduce when you can find the code
          and training data that produced it. With Crab Server, teams can review
          those changes together and query a dataset at the exact commit used
          for an experiment.
        </p>
      </LegalSection>

      <LegalSection id="how-we-build" title="How we build">
        <p>
          One Rust binary serves Git traffic, the web interface and APIs. Teams
          can use familiar clients without installing Crab CLI. We release the
          server and CLI independently.
        </p>
      </LegalSection>

      <LegalSection id="trust-boundary" title="Trust boundary">
        <p>
          With Crab Server, operators configure storage and sign-in. Developers
          receive repository access through their accounts and teams. With Crab
          CLI, each machine connects to storage directly using cloud credentials
          and the bucket’s access policies.
        </p>
      </LegalSection>

      <div className="flex flex-wrap gap-3">
        <Button size="lg" render={<Link href="/docs/server/quickstart" />}>
          Try Crab Server <ArrowRight />
        </Button>
        <Button
          variant="outline"
          size="lg"
          render={<Link href="/docs/cli/getting-started" />}
        >
          Read the CLI docs
        </Button>
      </div>
    </LegalPage>
  )
}
