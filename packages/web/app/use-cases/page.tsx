import { GuideChoices } from "@/components/marketing/guide-choices"
import { TechnicalSection } from "@/components/marketing/technical-section"
import { traces } from "@/lib/traces"
import type { LucideIcon } from "lucide-react"
import {
  ArrowRight,
  BookOpen,
  BrainCircuit,
  Database,
  Film,
  MailIcon,
  ShieldCheck,
  Terminal,
  Workflow,
} from "lucide-react"
import Link from "next/link"

import {
  CiProfileVisual,
  CloudBoundaryVisual,
  CreativeWorkspaceVisual,
  DataSnapshotVisual,
  ModelLineageVisual,
  UseCasesOverviewVisual,
} from "@/app/diagrams/use-case-visuals"
import { MarketingLayout } from "@/components/marketing-layout"
import { CTASection } from "@/components/marketing/cta-section"
import { Reveal } from "@/components/marketing/reveal"
import { HeroSection } from "@/components/marketing/hero-section"
import { cn } from "@/lib/utils"
import { createPageMetadata, CONTACT_URL } from "@/lib/metadata"

export const metadata = createPageMetadata({
  title: "Use Cases",
  description:
    "See how ML, data, creative, CI, and platform teams version large files with Git while Crab stores deduplicated content in their object storage.",
  path: "/use-cases",
})

interface UseCase {
  id: string
  navLabel: string
  eyebrow: string
  icon: LucideIcon
  title: string
  description: string
  workflow: string
  command: string
  commandLabel: string
  docsHref: string
  docsLabel: string
  visual: React.ReactNode
}

const useCases: UseCase[] = [
  {
    id: "ml-ai",
    navLabel: "ML & AI",
    eyebrow: "Models and experiments",
    icon: BrainCircuit,
    title: "Keep the checkpoint with the code that produced it.",
    description:
      "Model weights often live under a bucket name that stays the same as the file changes. The next experiment needs the original weights.",
    workflow:
      "Track the checkpoint beside the training code. Define an eval profile in crab.toml so teammates can fetch just the files they need to repeat the run.",
    command: "crab hydrate --profile=eval",
    commandLabel: "Materialize the evaluation set",
    docsHref: "/docs/cli/reference/crab-hydrate",
    docsLabel: "Explore hydration",
    visual: <ModelLineageVisual />,
  },
  {
    id: "data-research",
    navLabel: "Data & research",
    eyebrow: "Datasets and analysis",
    icon: Database,
    title: "Make the dataset snapshot part of the result.",
    description:
      "A notebook can outlive the data behind a result. Commit the input files alongside it to keep the analysis reproducible.",
    workflow:
      "Check out the commit and download only the validation split. Crab verifies the reconstructed files before you rerun the notebook.",
    command: "crab hydrate 'datasets/validation/**'",
    commandLabel: "Pull one research slice",
    docsHref: "/docs/cli/daily-workflow/hydrating-files",
    docsLabel: "Select files to hydrate",
    visual: <DataSnapshotVisual />,
  },
  {
    id: "creative-assets",
    navLabel: "Media & games",
    eyebrow: "Production asset libraries",
    icon: Film,
    title: "Open the project without downloading the archive.",
    description:
      "A scene may need three textures from a library that fills a workstation. Start with a lazy checkout and choose the assets for this edit.",
    workflow:
      "Hydrate the active scene or mount the repository for on-demand reads. When the edit is finished, return clean files to pointers to reclaim space.",
    command: "crab hydrate 'assets/scene-01/**'",
    commandLabel: "Load one scene",
    docsHref: "/docs/cli/virtual-filesystem",
    docsLabel: "Explore virtual filesystems",
    visual: <CreativeWorkspaceVisual />,
  },
  {
    id: "ci-release",
    navLabel: "CI & release",
    eyebrow: "Automation and build inputs",
    icon: Workflow,
    title: "Give each job exactly the artifacts it needs.",
    description:
      "Ephemeral runners can spend more time downloading fixtures than testing the change. Keep the file list for each job in the repository.",
    workflow:
      "Review a manifest with the build script. Hydrate the listed paths on the runner and use a shared cache when several jobs read the same files.",
    command: "crab hydrate --manifest .crab/manifests/ci.txt",
    commandLabel: "Hydrate a reviewed CI manifest",
    docsHref: "/docs/cli/automation",
    docsLabel: "Build an automation flow",
    visual: <CiProfileVisual />,
  },
  {
    id: "platform-security",
    navLabel: "Platform & security",
    eyebrow: "Direct object storage",
    icon: ShieldCheck,
    title: "Use the cloud boundary you already operate.",
    description:
      "Your organization already controls access to its buckets. Use those policies for direct repositories.",
    workflow:
      "Give each machine storage credentials for its work. Check the configured prefix and run a health check before moving a project.",
    command: "crab doctor",
    commandLabel: "Verify auth, storage, and local setup",
    docsHref: "/docs/cli/authentication/configuration",
    docsLabel: "Review authentication",
    visual: <CloudBoundaryVisual />,
  },
]

function ScenarioNav() {
  return (
    <nav
      aria-label="Use case navigation"
      className="sticky top-[4.375rem] z-30 border-y border-border bg-background/80 backdrop-blur-xl supports-backdrop-filter:bg-background/70"
    >
      <div className="mx-auto flex max-w-6xl items-center gap-2 overflow-x-auto px-6 py-3">
        <span className="mr-2 hidden shrink-0 text-xs font-semibold tracking-[0.16em] text-muted-foreground uppercase lg:inline">
          Jump to
        </span>
        {useCases.map((useCase) => (
          <a
            key={useCase.id}
            href={"#" + useCase.id}
            className={cn(
              "shrink-0 rounded-full border border-transparent px-3 py-1.5 text-sm font-medium text-muted-foreground",
              "transition-colors hover:border-border hover:bg-muted hover:text-foreground",
              "focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
            )}
          >
            {useCase.navLabel}
          </a>
        ))}
      </div>
    </nav>
  )
}

function UseCaseSection({
  useCase,
  index,
}: {
  useCase: UseCase
  index: number
}) {
  const Icon = useCase.icon
  const visualFirst = index % 2 === 1

  return (
    <section
      id={useCase.id}
      aria-labelledby={useCase.id + "-heading"}
      className={cn(
        "scroll-mt-36! overflow-hidden border-b border-border py-14 md:py-20",
        index % 2 === 1 ? "bg-muted/30" : "bg-background"
      )}
    >
      <div className="site-width grid items-center gap-10 lg:grid-cols-[0.92fr_1.08fr] lg:gap-16">
        <Reveal className={cn(visualFirst && "lg:order-2")}>
          <div className="flex items-center gap-3 text-primary">
            <span className="flex size-10 items-center justify-center rounded-xl border border-primary/20 bg-primary/10 shadow-sm">
              <Icon aria-hidden="true" size={20} />
            </span>
            <span className="text-xs font-semibold tracking-[0.16em] uppercase">
              {String(index + 1).padStart(2, "0")} · {useCase.eyebrow}
            </span>
          </div>

          <h2
            id={useCase.id + "-heading"}
            className="mt-6 text-3xl font-bold tracking-tight text-foreground md:text-4xl"
          >
            {useCase.title}
          </h2>
          <p className="mt-4 text-lg leading-8 text-muted-foreground">
            {useCase.description}
          </p>

          <p className="mt-5 border-l-2 border-primary pl-4 leading-7">
            {useCase.workflow}
          </p>

          <Link
            href={useCase.docsHref}
            className="group mt-8 inline-flex items-center gap-2 text-sm font-semibold text-primary hover:text-primary-hover"
          >
            {useCase.docsLabel}
            <ArrowRight
              aria-hidden="true"
              size={16}
              className="transition-transform group-hover:translate-x-1"
            />
          </Link>
        </Reveal>

        <Reveal className={cn(!visualFirst && "lg:order-2")}>
          <div className="relative">
            <div
              aria-hidden="true"
              className="absolute -inset-8 -z-10 rounded-full bg-primary/8 blur-3xl"
            />
            {useCase.visual}
            <div className="night-panel mx-3 flex flex-col gap-2 rounded-b-xl bg-card px-4 py-4">
              <div className="flex items-center gap-2 text-xs text-muted-foreground">
                <Terminal
                  aria-hidden="true"
                  size={14}
                  className="text-primary"
                />
                <span>{useCase.commandLabel}</span>
              </div>
              <code className="text-sm break-all text-primary">
                {useCase.command}
              </code>
            </div>
          </div>
        </Reveal>
      </div>
    </section>
  )
}

export default function UseCasesPage() {
  return (
    <MarketingLayout>
      <HeroSection
        label="Use cases"
        headline="Work with large files in Git."
        subheadline="Share code and data on Crab Server. Explore how teams use the standalone CLI for direct bucket access and selective downloads."
        primaryCTA={{
          label: "Explore Crab Server",
          href: "/server",
          icon: BookOpen,
        }}
        secondaryCTA={{
          label: "Start with Crab CLI",
          href: "/docs/cli/getting-started",
          icon: ArrowRight,
        }}
        diagram={<UseCasesOverviewVisual />}
      />

      <GuideChoices
        heading="How teams use Crab Server"
        choices={[
          {
            title: "Train a model",
            detail:
              "Record the training dataset and publish weights so another engineer can repeat the run.",
            href: "/models",
          },
          {
            title: "Investigate a data change",
            detail:
              "Compare a query at two revisions before sharing a changed count with your team.",
            href: "/datasets",
          },
          {
            title: "Ship a build",
            detail:
              "Set up a private registry for your organization. Install the release with the client your team uses.",
            href: "/packages",
          },
        ]}
      />
      <TechnicalSection
        heading="Can a teammate repeat your run?"
        description="Use a model evaluation as a test. Keep the code, the exact inputs and the metrics connected so another person can explain a change in accuracy."
        trace={traces.experiment}
        href="/library/ml-model-evaluation"
        action="Walk through an evaluation"
      />
      <ScenarioNav />

      <div id="find-your-fit" className="site-width pt-12">
        <p className="section-kicker">Direct storage · Crab CLI</p>
      </div>
      {useCases.map((useCase, index) => (
        <UseCaseSection key={useCase.id} useCase={useCase} index={index} />
      ))}

      <CTASection
        headline="Bring the next large file into the commit."
        description="Configure a repository against your bucket, track the paths that matter, and ship code and content together."
        primaryCTA={{
          label: "Read the quickstart",
          href: "/docs/cli/getting-started",
          icon: BookOpen,
        }}
        secondaryCTA={{
          label: "Talk to us",
          href: CONTACT_URL,
          icon: MailIcon,
        }}
      />
    </MarketingLayout>
  )
}
