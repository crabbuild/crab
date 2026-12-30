import { PathTrace } from "@/app/diagrams/path-trace"
import { traces } from "@/lib/traces"
import { HeroSection } from "@/components/marketing/hero-section"
import { MarketingLayout } from "@/components/marketing-layout"
import { CTASection } from "@/components/marketing/cta-section"
import { GuideChoices } from "@/components/marketing/guide-choices"
import { createPageMetadata } from "@/lib/metadata"
import { CacheReads } from "@/app/diagrams/cache-reads"

export const metadata = createPageMetadata({
  title: "Crab Cache Service",
  description:
    "Share verified reads across CI workers and developer machines that use Crab CLI.",
  path: "/cache",
})

export default function CachePage() {
  return (
    <MarketingLayout>
      <HeroSection
        label="Crab Cache Service · Crab CLI"
        headline="Fetch a checkpoint once. Share it across jobs."
        subheadline="Keep frequently read data close to your CI workers. Crab CLI can reuse verified objects through a shared cache while your bucket stays authoritative."
        primaryCTA={{
          label: "Set up a cache",
          href: "/docs/cli/cache-service/quickstart",
        }}
        secondaryCTA={{ label: "Estimate repeat reads", href: "#reads" }}
        diagram={<PathTrace {...traces.cache} />}
      />
      <section
        id="reads"
        className="site-width grid items-center gap-8 py-14 lg:grid-cols-2 lg:gap-16 lg:py-20"
      >
        <div>
          <p className="section-kicker">Interactive example</p>
          <h2 className="section-heading">What reaches the bucket?</h2>
          <p className="site-intro">
            Each worker reads the same 2 GiB of immutable objects with an empty
            local cache. Start cold and the first job fills the shared cache.
            Start warm and every job can reuse those bytes.
          </p>
          <p className="mt-5 max-w-lg text-sm leading-6 text-muted-foreground">
            This example assumes sequential reads, enough space and no eviction.
            It counts payload bytes only. Overlapping misses, metadata and
            retries can add traffic.
          </p>
        </div>
        <CacheReads />
      </section>
      <GuideChoices
        heading="Prove the cache is serving reads"
        choices={[
          {
            title: "Connect one client",
            detail:
              "Start with a reachable bucket. Configure the service URL and supply the shared secret outside the repository.",
            href: "/docs/cli/cache-service/client-configuration",
          },
          {
            title: "Repeat a read",
            detail:
              "Use another client with an empty local cache. Look for rising cache hits while origin fetches stay flat.",
            href: "/docs/cli/cache-service/monitoring",
          },
          {
            title: "Investigate a miss",
            detail:
              "Check routing and eviction. If the service is unavailable, the client can still read from the origin with its own credentials.",
            href: "/docs/cli/cache-service/troubleshooting",
          },
        ]}
      />
      <CTASection
        headline="Plan a shared cache."
        description="Compare the working set across your fleet with the capacity you can keep near the jobs."
        primaryCTA={{
          label: "Deployment guide",
          href: "/docs/cli/cache-service/deployment",
        }}
        secondaryCTA={{
          label: "Review the architecture",
          href: "/docs/cli/cache-service/architecture",
        }}
      />
    </MarketingLayout>
  )
}
