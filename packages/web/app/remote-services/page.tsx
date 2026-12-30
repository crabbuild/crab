import { PathTrace } from "@/app/diagrams/path-trace"
import { traces } from "@/lib/traces"
import { HeroSection } from "@/components/marketing/hero-section"
import { MarketingLayout } from "@/components/marketing-layout"
import { CTASection } from "@/components/marketing/cta-section"
import { GuideChoices } from "@/components/marketing/guide-choices"
import { createPageMetadata } from "@/lib/metadata"
import { GuidePicker } from "@/components/marketing/guide-picker"
import { TransferLab } from "@/app/diagrams/transfer-lab"

export const metadata = createPageMetadata({
  title: "Remote Services",
  description:
    "Connect Git to object storage with the Crab CLI remote helper. Preview a configuration and follow a push into the bucket.",
  path: "/remote-services",
})

export default function RemoteServicesPage() {
  return (
    <MarketingLayout>
      <HeroSection
        label="Remote services · Crab CLI"
        headline="A Git remote in your own bucket."
        subheadline="Use a storage account your team already manages. Git calls the Crab remote helper to exchange commits and large files directly with object storage."
        primaryCTA={{
          label: "Configure a remote",
          href: "/docs/cli/getting-started/first-repository",
        }}
        secondaryCTA={{ label: "Compare storage URLs", href: "#providers" }}
        diagram={<PathTrace {...traces.direct} />}
      />
      <section
        id="providers"
        className="site-width grid gap-8 py-14 lg:grid-cols-2 lg:gap-16 lg:py-20"
      >
        <div>
          <p className="section-kicker">Remote setup</p>
          <h2 className="section-heading">Choose an unused prefix.</h2>
          <p className="site-intro">
            Replace the example bucket or container with your own and run the
            preview in an empty directory. Check the provider and path. After
            configuration, Git sees a <code>crab://</code> remote.
          </p>
        </div>
        <GuidePicker
          heading="Preview a provider"
          options={[
            {
              label: "S3",
              title: "Amazon S3",
              detail: "crab configure s3://ml-data/models --dry-run",
              href: "/docs/cli/authentication/aws-credentials",
              action: "Set up AWS credentials",
            },
            {
              label: "GCS",
              title: "Google Cloud Storage",
              detail: "crab configure gs://ml-data/models --dry-run",
              href: "/docs/cli/authentication/gcp-credentials",
              action: "Set up Google credentials",
            },
            {
              label: "Azure",
              title: "Azure Blob Storage",
              detail: "crab configure azure://ml-data/models --dry-run",
              href: "/docs/cli/authentication/azure-credentials",
              action: "Set up Azure credentials",
            },
          ]}
        />
      </section>
      <TransferLab />
      <GuideChoices
        heading="Follow a round trip"
        choices={[
          {
            title: "Track the file",
            detail:
              "Keep a pointer in Git. The filter stages the bytes that the remote helper will need at publication time.",
            href: "/library/git-remote-helpers-filter-processes",
          },
          {
            title: "Publish a branch",
            detail:
              "Upload new content and its indexes before advancing the remote branch. Check the published commit.",
            href: "/docs/cli/daily-workflow/pushing-changes",
          },
          {
            title: "Read the result",
            detail:
              "Fetch the revision and reconstruct a selected file. The client verifies the content before use.",
            href: "/docs/cli/daily-workflow/hydrating-files",
          },
        ]}
      />
      <CTASection
        headline="Who should hold storage access?"
        description="Use direct remotes with provider credentials. For centralized access and pull requests, connect your team to Crab Server."
        primaryCTA={{
          label: "Compare the two paths",
          href: "/blog/choosing-a-git-remote",
        }}
        secondaryCTA={{ label: "Explore Crab Server", href: "/server" }}
      />
    </MarketingLayout>
  )
}
