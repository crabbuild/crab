import Image from "next/image"
import Link from "next/link"
import { ArrowRight } from "lucide-react"
import { MarketingLayout } from "@/components/marketing-layout"
import { HeroSection } from "@/components/marketing/hero-section"
import { TechnicalSection } from "@/components/marketing/technical-section"
import { GuideChoices } from "@/components/marketing/guide-choices"
import { CTASection } from "@/components/marketing/cta-section"
import { CONTACT_URL, createPageMetadata } from "@/lib/metadata"
import { traces } from "@/lib/traces"

export const metadata = createPageMetadata({
  title: "About Crab",
  description:
    "Learn about Beyondnote Technology Inc, the team behind Crab Server and the independent Crab CLI.",
  path: "/about-us",
})

export default function AboutUsPage() {
  return (
    <MarketingLayout>
      <div id="who-we-are">
        <HeroSection
          label="About Crab"
          headline="We’re building Git for large files at any scale."
          subheadline="We’re Beyondnote Technology Inc, the team behind Crab. We build Crab Server for teams that want to review code, models and datasets together while keeping their files in their own storage."
          primaryCTA={{
            label: "Explore Crab Server",
            href: "/server",
            icon: ArrowRight,
          }}
          secondaryCTA={{ label: "Talk to us", href: CONTACT_URL }}
          diagram={
            <Image
              src="/coast/cargo.webp"
              width={1120}
              height={590}
              alt=""
              loading="eager"
              className="w-full rounded-2xl"
            />
          }
        />
      </div>
      <section
        id="why-crab-exists"
        className="site-width grid gap-6 pt-14 lg:grid-cols-2 lg:gap-16 lg:pt-20"
      >
        <div>
          <p className="section-kicker">Why Crab exists</p>
          <h2 className="section-heading">
            Which checkpoint produced that result?
          </h2>
        </div>
        <div className="space-y-4 leading-7 text-muted-foreground">
          <p>
            A pull request explains a change to the training script. The
            checkpoint lives in a bucket, the evaluation data arrived last week,
            and the link in the review now points to a newer file.
          </p>
          <p>
            We want the answer to fit in a Git commit. A reviewer can open that
            revision, inspect the weights and query the data the author used.
          </p>
          <Link
            className="inline-flex items-center gap-2 font-semibold text-primary hover:underline"
            href="/blog/reading-a-survey-in-git"
          >
            Read a sample review <ArrowRight size={16} />
          </Link>
        </div>
      </section>
      <div id="how-we-build">
        <TechnicalSection
          heading="How we build Crab"
          description="Git gives files a history. Git LFS and Xet handle large content. Cellar keeps conversations and decisions with the repository. One Rust binary serves the browser, Git clients and APIs."
          trace={traces.architecture}
          href="/docs/server/architecture"
          action="Explore the architecture"
        />
      </div>
      <div id="trust-boundary">
        <GuideChoices
          heading="Who controls the data?"
          choices={[
            {
              title: "Server operators",
              detail:
                "Configure object storage and sign-in. Set the rules for how people join teams and access repositories.",
              href: "/docs/server/deployment",
            },
            {
              title: "Developers",
              detail:
                "Sign in to the server and use Git and Git LFS with repository access. Storage credentials stay on the server.",
              href: "/docs/server/git",
            },
            {
              title: "Direct storage users",
              detail:
                "The independent Crab CLI connects a machine directly to a bucket with its own cloud credentials.",
              href: "/cli",
            },
          ]}
        />
      </div>
      <CTASection
        headline="See what we’re building."
        description="Follow the work on GitHub or try a review in Playground using local test data."
        primaryCTA={{
          label: "Try Playground",
          href: "/docs/server/quickstart",
        }}
        secondaryCTA={{
          label: "Crab on GitHub",
          href: "https://github.com/crabbuild/crab",
        }}
      />
    </MarketingLayout>
  )
}
