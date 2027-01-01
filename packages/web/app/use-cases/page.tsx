import Link from "next/link"
import {
  ArrowRight,
  ArrowDownRight,
  BrainCircuit,
  Database,
  Film,
  GitBranch,
  ShieldCheck,
  Workflow,
} from "lucide-react"
import { HeroSurface } from "@/components/marketing/hero-surface"
import { CTASection } from "@/components/marketing/cta-section"
import { StructuredData } from "@/components/structured-data"
import { createPageMetadata, SITE_URL } from "@/lib/metadata"
import { scenarios, scenarioKeys, type Scenario } from "@/lib/use-cases"
import { ModelReview } from "./model-review"
import { SurveyAudit } from "./survey-audit"
import { SceneWorkspace } from "./scene-workspace"
import { CiManifest } from "./ci-manifest"
import { AccessPicker } from "./access-picker"

export const metadata = createPageMetadata({
  title: "Git use cases for machine learning, data, media and CI",
  description:
    "Try five Crab workflows in your browser. Evaluate a classifier, audit a dataset, assemble a 3D shot, build a CI manifest and choose how teams access Git.",
  path: "/use-cases",
})

const icons = {
  "ml-ai": BrainCircuit,
  "data-research": Database,
  "creative-assets": Film,
  "ci-release": Workflow,
  "platform-security": ShieldCheck,
}
function Walkthrough({
  scenario,
  children,
}: {
  scenario: Scenario
  children: string
}) {
  return (
    <Link
      prefetch={false}
      className="inline-flex items-center gap-2 font-semibold text-primary hover:underline"
      href={`/use-cases/${scenario}`}
    >
      {children}
      <ArrowRight size={17} className="shrink-0" />
    </Link>
  )
}

export default function UseCasesPage() {
  return (
    <>
      <StructuredData
        data={{
          "@context": "https://schema.org",
          "@type": "ItemList",
          name: "Crab use cases",
          itemListElement: scenarioKeys.map((key, i) => ({
            "@type": "ListItem",
            position: i + 1,
            name: scenarios[key].name,
            url: `${SITE_URL}/use-cases/${key}`,
          })),
        }}
      />
      <HeroSurface variant="split">
        <div className="site-width grid items-center gap-9 pt-12 md:pb-14 lg:grid-cols-[.9fr_1.1fr] lg:gap-16 lg:py-16">
          <div>
            <p className="release-label">Use cases</p>
            <h1 className="site-title text-balance">
              What’s in your next commit?
            </h1>
            <p className="site-intro">
              Review a field survey with your team on Crab Server. Use Crab CLI
              to fetch just the files for a build or a film shot. Try five
              workflows with sample data.
            </p>
            <p className="mt-6 text-sm font-medium text-primary">
              Runs in your browser. No account required.
            </p>
          </div>
          <nav
            id="find-your-fit"
            aria-label="Use case navigation"
            className="night-panel min-w-0 overflow-hidden rounded-2xl border bg-card text-foreground shadow-xl shadow-sky-950/15"
          >
            <p className="flex items-center gap-2 border-b bg-white/5 px-5 py-4 font-mono text-xs text-primary sm:px-6">
              <GitBranch size={16} /> Choose a project
            </p>
            <div className="divide-y">
              {scenarioKeys.map((key) => {
                const { name, label, file } = scenarios[key]
                const Icon = icons[key]
                return (
                  <a
                    key={key}
                    href={`#${key}`}
                    className="group flex items-center gap-4 px-5 py-3.5 hover:bg-muted focus-visible:-outline-offset-4! sm:px-6"
                  >
                    <Icon size={21} className="shrink-0 text-primary" />
                    <span>
                      <span className="block text-xs text-muted-foreground">
                        {label}
                      </span>
                      <strong className="mt-0.5 block text-sm font-semibold sm:text-base">
                        {name}
                      </strong>
                    </span>
                    <span className="ml-auto hidden font-mono text-xs text-muted-foreground sm:block lg:max-xl:hidden">
                      {file}
                    </span>
                    <ArrowDownRight
                      size={18}
                      className="ml-auto shrink-0 text-primary motion-safe:transition-transform motion-safe:group-hover:translate-y-0.5 sm:ml-0 lg:max-xl:ml-auto"
                    />
                  </a>
                )
              })}
            </div>
          </nav>
        </div>
      </HeroSurface>

      <section
        id="ml-ai"
        className="site-width grid items-center gap-8 py-12 lg:grid-cols-[1.2fr_1fr] lg:gap-16 lg:py-20"
      >
        <div className="lg:order-last">
          <p className="section-kicker">ML & AI · Payment risk</p>
          <h2 className="section-heading">
            Catch more fraud or flag fewer shoppers?
          </h2>
          <p className="my-5 leading-7 text-muted-foreground">
            A payments team can review eight purchases per batch. Move the score
            threshold to find the most fraud within that limit. Each ring marks
            a mistake.
          </p>
          <p className="mb-6 text-sm leading-6 text-muted-foreground">
            <strong className="text-foreground">Precision</strong> tells you how
            many flagged purchases were fraud.{" "}
            <strong className="text-foreground">Recall</strong> tells you how
            much of the fraud you caught.
          </p>
          <Walkthrough scenario="ml-ai">Review a threshold change</Walkthrough>
        </div>
        <ModelReview />
      </section>

      <section id="data-research" className="border-y bg-muted/30">
        <div className="site-width py-12 lg:py-20">
          <div className="mb-7 grid items-end gap-4 lg:grid-cols-2 lg:gap-14">
            <div>
              <p className="section-kicker">Data & research · Reforestation</p>
              <h2 className="section-heading">
                Did the forest gain two trees overnight?
              </h2>
            </div>
            <p className="leading-7 text-muted-foreground">
              The field team logged 36 saplings across four plots. Monday’s data
              import reports 38. Repair the duplicate and the missing value to
              see how the errors mask each other.
            </p>
          </div>
          <SurveyAudit />
          <div className="mt-6 flex flex-wrap justify-between gap-3">
            <p className="text-sm leading-6 text-muted-foreground">
              Compare the corrected split with a trusted report before accepting
              the new data.
            </p>
            <Walkthrough scenario="data-research">
              Review a dataset in Crab Server
            </Walkthrough>
          </div>
        </div>
      </section>

      <section id="creative-assets" className="site-width py-12 lg:py-20">
        <div className="mx-auto mb-8 max-w-2xl text-center">
          <p className="section-kicker">Media & games · Visual effects</p>
          <h2 className="section-heading">
            One shot from a 260 GiB production.
          </h2>
          <p className="mt-4 leading-7 text-muted-foreground">
            A lighting artist needs a mountain pass for the opening shot. Toggle
            the layers to see which files belong on the workstation and which
            can stay in storage.
          </p>
        </div>
        <SceneWorkspace />
        <div className="mt-6 text-center">
          <Walkthrough scenario="creative-assets">
            Set up a selective checkout
          </Walkthrough>
        </div>
      </section>

      <section id="ci-release" className="border-y bg-primary-muted/50">
        <div className="site-width grid items-center gap-9 py-12 lg:grid-cols-[1.65fr_1fr] lg:gap-12 lg:py-20">
          <div className="lg:col-start-2">
            <p className="section-kicker">CI & release · Video editor</p>
            <h2 className="section-heading">
              Skip the export fixtures on a playback fix.
            </h2>
            <p className="my-5 leading-7 text-muted-foreground">
              A clean runner starts with 40 GiB of possible test inputs. Choose
              the checks for this job and download a manifest containing just
              the paths they use.
            </p>
            <Walkthrough scenario="ci-release">
              Wire the manifest into CI
            </Walkthrough>
          </div>
          <div className="min-w-0 lg:col-start-1 lg:row-start-1">
            <CiManifest />
          </div>
        </div>
      </section>

      <section id="platform-security" className="site-width py-12 lg:py-20">
        <p className="section-kicker">Platform & security · Team onboarding</p>
        <h2 className="section-heading">Who should reach the bucket?</h2>
        <p className="mt-4 mb-7 max-w-3xl leading-7 text-muted-foreground">
          An external lab needs to clone a private project. A build runner needs
          the same files. Set the storage requirements to compare three ways to
          connect them.
        </p>
        <AccessPicker />
        <div className="mt-6">
          <Walkthrough scenario="platform-security">
            Compare the three access paths
          </Walkthrough>
        </div>
      </section>

      <CTASection
        headline="Bring your own files."
        description="Start with a local Crab Server project or set up a direct Git remote in your bucket."
        primaryCTA={{ label: "Try Crab Playground", href: "/playground" }}
        secondaryCTA={{
          label: "Set up Crab CLI",
          href: "/docs/cli/getting-started",
        }}
      />
    </>
  )
}
