import { PathTrace } from "@/app/diagrams/path-trace"
import { traces } from "@/lib/traces"
import { GuideChoices } from "@/components/marketing/guide-choices"
import { PULL_NORMALIZATION } from "@/lib/pricing-calculator"
import { HeroSection } from "@/components/marketing/hero-section"
import { MarketingLayout } from "@/components/marketing-layout"
import { CTASection } from "@/components/marketing/cta-section"
import { ResponsiveTableWrapper } from "@/components/marketing/responsive-table-wrapper"
import { CostCalculator } from "@/components/pricing/cost-calculator"
import { Badge } from "@/components/ui/badge"
import {
  Table,
  TableHeader,
  TableBody,
  TableRow,
  TableHead,
  TableCell,
} from "@/components/ui/table"
import { pricingData } from "@/lib/pricing-data"
import { createPageMetadata, CONTACT_URL } from "@/lib/metadata"

export const metadata = createPageMetadata({
  title: "Pricing",
  description:
    "Run Crab Server on your infrastructure or use the free serverless Crab CLI. Estimate costs for object storage.",
  path: "/pricing",
})

function StorageReferenceTable({
  providerId,
  title,
  recommendedTier,
}: {
  providerId: string
  title: string
  recommendedTier: string
}) {
  const provider = pricingData.providers.find((p) => p.id === providerId)
  if (!provider) return null
  const region = provider.regions[0]
  if (!region) return null

  return (
    <div className="mb-8">
      <h3 className="mb-3 text-base font-semibold text-foreground">
        {title} — {region.name}
      </h3>
      <ResponsiveTableWrapper>
        <Table>
          <TableHeader>
            <TableRow className="border-border">
              <TableHead>Class</TableHead>
              <TableHead>Storage/GB/mo</TableHead>
              <TableHead>PUT/1K ops</TableHead>
              <TableHead>GET/1K ops</TableHead>
              <TableHead>Egress/GB</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {region.storageClasses.map((cls, idx) => {
              const isRecommended = cls.name === recommendedTier
              return (
                <TableRow
                  key={cls.id}
                  className={
                    isRecommended
                      ? "bg-primary/10 font-medium"
                      : idx % 2 === 1
                        ? "bg-muted/50"
                        : ""
                  }
                >
                  <TableCell className="font-medium">
                    <span className="flex items-center gap-2">
                      {cls.name}
                      {isRecommended && (
                        <Badge variant="default" className="text-xs">
                          default
                        </Badge>
                      )}
                    </span>
                  </TableCell>
                  <TableCell className="text-muted-foreground">
                    ${cls.storageCostPerGbMonth.toFixed(4)}
                  </TableCell>
                  <TableCell className="text-muted-foreground">
                    ${cls.putCostPer1kOps.toFixed(3)}
                  </TableCell>
                  <TableCell className="text-muted-foreground">
                    ${cls.getCostPer1kOps.toFixed(4)}
                  </TableCell>
                  <TableCell className="text-muted-foreground">
                    ${cls.egressCostPerGb.toFixed(3)}
                  </TableCell>
                </TableRow>
              )
            })}
          </TableBody>
        </Table>
      </ResponsiveTableWrapper>
    </div>
  )
}

/* ─── Feature cell renderer ─── */

export default function PricingPage() {
  return (
    <MarketingLayout>
      <HeroSection
        label="Pricing"
        headline="Run Crab on your infrastructure."
        subheadline="Your provider bills you for storage, requests and data transfer. The standalone CLI is free. Managed enterprise hosting is planned."
        primaryCTA={{ label: "Estimate storage costs", href: "#estimate" }}
        secondaryCTA={{
          label: "Install the CLI",
          href: "/docs/cli/getting-started/installation",
        }}
        diagram={<PathTrace {...traces.cost} />}
      />

      <GuideChoices
        heading="Choose how you run Crab"
        choices={[
          {
            title: "Crab Server · v2 alpha",
            detail:
              "Try Playground locally with sample data. For a shared service, budget for compute, storage, traffic and operations.",
            href: "/docs/server/deployment",
          },
          {
            title: "Crab CLI · Free",
            detail:
              "Work directly with a bucket. The CLI is open source. Your provider charges for the resources you use.",
            href: "/cli",
          },
          {
            title: "Managed hosting · Planned",
            detail:
              "Tell us about your team, storage region and access needs. Contact the team for updates on availability.",
            href: CONTACT_URL,
          },
        ]}
      />
      <section id="estimate" className="site-width py-14 lg:py-20">
        <p className="section-kicker">Storage calculator</p>
        <h2 className="section-heading">Estimate a month of usage.</h2>
        <p className="mt-4 mb-8 max-w-3xl leading-7 text-muted-foreground">
          Compare storage, request and transfer costs with example rates from{" "}
          {pricingData.version}. Your provider’s current rates and your actual
          traffic determine the bill.
        </p>
        <CostCalculator />
        <details className="mt-6 border-b pb-4">
          <summary className="cursor-pointer font-semibold">
            How does the calculator work?
          </summary>
          <p className="mt-3 max-w-3xl leading-7 text-muted-foreground">
            The estimate uses one PUT per push, one GET per pull and{" "}
            {100 / PULL_NORMALIZATION}% of the repository size transferred per
            pull. Real pushes and pulls can involve many objects. It excludes
            compute, retries, retrieval fees and discounts.
          </p>
        </details>
      </section>
      <section className="site-width pb-14">
        <h2 className="text-2xl font-bold">Example rates by storage class</h2>
        <p className="mt-2 mb-8 text-muted-foreground">
          USD list prices in the first listed region for each provider.
          Highlighted rows show the default storage class.
        </p>
        <StorageReferenceTable
          providerId="aws-s3"
          title="AWS S3"
          recommendedTier="Standard"
        />
        <StorageReferenceTable
          providerId="gcs"
          title="Google Cloud Storage"
          recommendedTier="Standard"
        />
        <StorageReferenceTable
          providerId="azure-blob"
          title="Azure Blob Storage"
          recommendedTier="Hot"
        />
      </section>
      <CTASection
        headline="Start locally with Playground."
        description="Try a sample repository with Docker Compose before provisioning cloud resources."
        primaryCTA={{
          label: "Playground quickstart",
          href: "/docs/server/quickstart",
        }}
        secondaryCTA={{ label: "Talk to us", href: CONTACT_URL }}
      />
    </MarketingLayout>
  )
}
