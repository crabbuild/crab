import { CacheBudget } from "@/app/diagrams/cache-budget"
import {
  ProductComparison,
  ProductDetails,
} from "@/components/marketing/product-comparison"
import { WorkflowExample } from "@/components/marketing/workflow-example"
import { TechnicalSection } from "@/components/marketing/technical-section"
import { HeroSection } from "@/components/marketing/hero-section"
import { ProductNav } from "@/components/marketing/product-nav"
import {
  ProductPage,
  ProductQuestions,
  ProductStory,
} from "@/components/marketing/product-page"
import { CTASection } from "@/components/marketing/cta-section"
import { GuideChoices } from "@/components/marketing/guide-choices"
import { productMetadata } from "@/lib/product-pages"
import { CacheTrace } from "@/app/diagrams/cache-trace"
import { CacheReads } from "@/app/diagrams/cache-reads"

export const metadata = productMetadata("cache")

export default function CachePage() {
  return (
    <ProductPage product="cache">
      <HeroSection
        label="Crab Cache Service · Crab CLI"
        headline="Reuse large downloads across CI jobs."
        subheadline="Place a shared cache near your runners and workstations. Crab CLI can reuse verified data across machines while your bucket stays the source of truth."
        primaryCTA={{
          label: "Set up a cache",
          href: "/docs/cli/cache-service/quickstart",
        }}
        secondaryCTA={{ label: "Measure cache hits", href: "#measure" }}
        diagram={<CacheReads />}
      />
      <ProductNav
        links={[
          ["measure", "Read simulator"],
          ["modes", "Modes"],
          ["connect", "Setup"],
          ["capacity", "Capacity"],
        ]}
      />
      <div className="bg-muted/30">
        <TechnicalSection
          heading="Put the cache where the jobs run."
          description="Start with runners in one network that share a trust boundary. Keep the cache close to their compute and separate from other tenants. Each runner still needs access to the bucket for current refs and direct reads."
          href="/docs/cli/cache-service/deployment"
          action="Choose a deployment"
        />
      </div>
      <ProductStory
        id="measure"
        label="Read simulator · Example"
        heading="Did the second job reach the bucket?"
        action="Read the monitoring guide"
        href="/docs/cli/cache-service/monitoring"
        example={<CacheTrace />}
      >
        <p>
          Read the same 2 GiB checkpoint from six clean runners, one at a time.
          Turn the cache off for one read. Watch which counter moves when the
          next runner asks for the file.
        </p>
        <p>
          On a real deployment, look for <code>cache_hit_total</code> to
          increase while <code>origin_fetch_bytes</code> stays flat. This
          example assumes the first read stays cached, with no retries or
          evictions.
        </p>
      </ProductStory>
      <div className="border-t bg-muted/25">
        <ProductStory
          reverse
          label="Read path"
          heading="Reuse the bytes and follow the latest branch."
          href="/docs/cli/cache-service/architecture"
          action="See which keys are cached"
          example={
            <ProductDetails
              items={[
                [
                  "Local disk",
                  "A client can satisfy a repeated read from its own verified entries without calling the shared service.",
                ],
                [
                  "Shared cache",
                  "A new runner can reuse immutable packs, shards and chunk containers. The client verifies the returned content.",
                ],
                [
                  "Origin",
                  "Mutable keys such as HEAD, branch tips and locks bypass the cache. The bucket also supplies missing objects.",
                ],
              ]}
            />
          }
        >
          <p>
            When main advances, a runner needs the new branch tip. Much of the
            data behind that commit may still match the previous run. The client
            takes a different path for each kind of read.
          </p>
        </ProductStory>
      </div>
      <ProductComparison
        id="modes"
        heading="Pick the mode for your workload."
        columns={["Service mode", "What it changes", "Good starting point"]}
        rows={[
          [
            "cache",
            "Reads immutable objects through the service. No deduplication queries or push warming.",
            "A fleet of test runners repeatedly downloads the same build inputs.",
          ],
          [
            "dedup",
            "Asks which chunks are known before upload. Reads still go directly to storage after local misses.",
            "Writers regularly publish related datasets and rarely share downloads.",
          ],
          [
            "cache+dedup",
            "Combines shared reads and chunk lookups. Optionally warms the cache after a push.",
            "Training workers publish checkpoints that evaluation jobs fetch soon afterward.",
          ],
        ]}
        href="/docs/cli/cache-service/client-configuration"
        action="Compare client settings"
      />
      <div id="connect">
        <WorkflowExample
          heading="Connect one checkout."
          setup="With the service running, replace the example host with its HTTPS address. Inject CRAB_CACHE_PSK through your environment or CI secret store. Apply these settings to a test runner first."
          title=".crab/local.toml"
          code={
            '[cache]\nservice_url = "https://crab-cache.example.com:8443"\nservice_mode = "cache+dedup"\nservice_auth = "psk"\npush_warming = true'
          }
          check="Run crab doctor, hydrate a known file and repeat on a second clean runner. Check the service counters to confirm that the second client used the cache."
          href="/docs/cli/cache-service/quickstart"
          action="Start the service"
        />
      </div>
      <div className="border-y bg-muted/30">
        <TechnicalSection
          heading="Give the first reader a head start."
          description="When evaluation follows training immediately, enable push warming. After uploading to origin, the writer can also send data to the cache. That extra transfer can save a cold read. A failed warm leaves the successful push intact."
          href="/docs/cli/cache-service/client-configuration"
          action="Configure push warming"
        />
      </div>
      <ProductStory
        reverse
        id="capacity"
        label="Cache capacity · Example"
        heading="When will the cache make room?"
        href="/docs/cli/cache-service/server-configuration"
        action="Tune eviction thresholds"
        example={<CacheBudget />}
      >
        <p>
          The default thresholds are 95% and 90%. Move usage past 190 GiB on
          this 200 GiB cache. At the next check, the service aims to bring usage
          down to 180 GiB.
        </p>
        <p>
          This estimate shows the target. Removing whole objects can free more
          space. If frequently read objects keep dropping out, compare their
          total size with the low threshold.
        </p>
      </ProductStory>
      <div className="border-t bg-muted/25">
        <ProductStory
          label="Operations"
          heading="Explain a spike in origin traffic."
          href="/docs/cli/cache-service/monitoring"
          action="Inspect the metrics"
          example={
            <ProductDetails
              items={[
                [
                  "Cold start",
                  "Rising cache_miss_total and origin_fetch_bytes together can signal that a new dataset is filling the cache.",
                ],
                [
                  "Burst of jobs",
                  "Check cache_miss_coalesced_total. Concurrent requests for one object can share an in-flight fetch.",
                ],
                [
                  "Capacity pressure",
                  "Compare cache_eviction_total with stored bytes. Repeated fills after eviction can point to a working set larger than the budget.",
                ],
              ]}
            />
          }
        >
          <p>
            Compare changes in counters over the same batch of jobs. A miss
            count alone can overstate bucket traffic, especially when several
            machines start together.
          </p>
        </ProductStory>
      </div>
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
      <ProductQuestions
        heading="Size the cache for your workload."
        href="/docs/cli/cache-service"
        action="Plan a rollout"
        questions={[
          [
            "Which workloads benefit most?",
            "Look for repeated reads of the same checkpoints, training shards or build dependencies across machines. Size the service for the frequently reused data. A single workstation with a warm local cache may see little benefit.",
          ],
          [
            "Can a cache hit give me an old branch?",
            "Branch heads, HEAD and locks stay with the origin. The shared service caches immutable objects such as data chunks and Git packs. The client verifies returned content against the requested identity.",
          ],
          [
            "What happens during a cache outage?",
            "Crab CLI can fall back to origin with its own storage access. Pushes publish to origin first. Warming the cache afterward is optional, so a warming failure does not undo a successful push.",
          ],
          [
            "Can different teams share one service?",
            "Keep a cache within a single trust domain. Run separate instances when tenants or environments must keep cached objects and deduplication information isolated.",
          ],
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
    </ProductPage>
  )
}
