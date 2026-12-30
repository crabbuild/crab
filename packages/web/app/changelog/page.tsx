import { GuidePicker } from "@/components/marketing/guide-picker"
import { PathTrace } from "@/app/diagrams/path-trace"
import { traces } from "@/lib/traces"
import { MarketingLayout } from "@/components/marketing-layout"
import { HeroSection } from "@/components/marketing/hero-section"
import { ChangelogEntry } from "@/components/changelog/changelog-entry"
import { sortChangelog, changelogData } from "@/lib/changelog"
import { createPageMetadata } from "@/lib/metadata"

export const metadata = createPageMetadata({
  title: "Changelog",
  description:
    "Track verified product updates, fixes, and release artifacts across Crab releases.",
  path: "/changelog",
})

export default function ChangelogPage() {
  const entries = sortChangelog(changelogData)

  return (
    <MarketingLayout>
      <HeroSection
        label="Release notes"
        headline="Changelog"
        diagram={<PathTrace {...traces.releases} />}
        subheadline="Try the v2 alpha in Playground or use the stable CLI for direct storage. Each entry links to its release notes."
        primaryCTA={{
          label: "Try Playground",
          href: "/docs/server/quickstart",
        }}
        secondaryCTA={{
          label: "Install the CLI",
          href: "/docs/cli/getting-started/installation",
        }}
      />
      <section
        className="site-width grid items-start gap-10 py-12 lg:grid-cols-[1fr_20rem] lg:gap-16"
        aria-label="Releases"
      >
        <aside className="rounded-xl border bg-muted/40 p-5 lg:sticky lg:top-24 lg:col-start-2 lg:row-start-1">
          <GuidePicker
            heading="Release channels"
            options={[
              {
                label: "v2 alpha",
                title: "Evaluate Crab Server",
                detail:
                  "Use test data in Playground. Check the version in settings before following a walkthrough.",
                href: "/docs/server/quickstart",
                action: "Start the demo",
              },
              {
                label: "Stable CLI",
                title: "Use direct storage",
                detail:
                  "The default installers follow the stable channel. Run crab version before checking command options.",
                href: "/docs/cli/diagnostics/version-info",
                action: "Check the installed version",
              },
            ]}
          />
        </aside>
        <div className="max-w-3xl lg:col-start-1 lg:row-start-1">
          {entries.map((entry, idx) => (
            <ChangelogEntry
              key={entry.version}
              {...entry}
              isLast={idx === entries.length - 1}
            />
          ))}
        </div>
      </section>
    </MarketingLayout>
  )
}
