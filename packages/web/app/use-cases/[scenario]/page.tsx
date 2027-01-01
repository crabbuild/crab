import { ArrowLeft, ArrowRight, Terminal } from "lucide-react"
import Link from "next/link"
import { notFound } from "next/navigation"
import { DocsCodeBlock } from "@/components/docs/docs-code-block"
import { HeroSurface } from "@/components/marketing/hero-surface"
import { StructuredData } from "@/components/structured-data"
import { createBreadcrumbStructuredData } from "@/lib/structured-data"
import {
  scenarioKeys,
  scenarioMetadata,
  scenarios,
  type Scenario,
} from "@/lib/use-cases"
import { AccessPicker } from "../access-picker"
import { CiManifest } from "../ci-manifest"
import { SceneWorkspace } from "../scene-workspace"
import { ModelReview } from "../model-review"
import { SurveyAudit } from "../survey-audit"

export const dynamicParams = false
export function generateStaticParams() {
  return scenarioKeys.map((scenario) => ({ scenario }))
}
type Props = { params: Promise<{ scenario: Scenario }> }
export async function generateMetadata({ params }: Props) {
  const { scenario } = await params
  if (!scenarioKeys.includes(scenario)) notFound()
  return scenarioMetadata(scenario)
}

function ExampleCode({ title, code }: { title: string; code: string }) {
  return (
    <DocsCodeBlock
      title={title}
      icon={<Terminal />}
      className="night-panel text-foreground [&_button]:text-muted-foreground [&>div]:text-muted-foreground"
    >
      <pre className="px-4 leading-6 [overflow-wrap:anywhere] whitespace-pre-wrap text-foreground">
        <code>{code}</code>
      </pre>
    </DocsCodeBlock>
  )
}

function ModelWalkthrough() {
  return (
    <>
      <HeroSurface variant="page">
        <div className="site-width pt-10 md:pb-14">
          <p className="section-kicker">ML & AI · Model evaluation</p>
          <h1 className="site-title max-w-4xl text-balance">
            Nine fraud cases. Eight review slots.
          </h1>
          <p className="site-intro max-w-2xl">
            A payments team wants to catch more suspicious purchases without
            overwhelming reviewers. Try two cutoffs on a fixed set of labeled
            scores before promoting a change.
          </p>
        </div>
      </HeroSurface>
      <section className="site-width grid items-center gap-9 py-12 lg:grid-cols-[1.25fr_1fr] lg:gap-16 lg:py-16">
        <ModelReview />
        <div>
          <h2 className="section-heading">Start at 60. Then try 50.</h2>
          <p className="mt-4 leading-7 text-muted-foreground">
            At 60 the team reviews seven purchases and catches six fraud cases.
            Lowering the threshold to 50 catches one more, but creates a queue
            of ten.
          </p>
          <p className="mt-4 leading-7 text-muted-foreground">
            Precision is the share of flagged purchases that were fraudulent.
            Recall is the share of all fraud that was flagged. The rings show
            false alarms and missed fraud.
          </p>
          <details className="mt-6 border-y py-4">
            <summary className="cursor-pointer font-semibold text-primary">
              Which cutoff fits the queue?
            </summary>
            <p className="mt-3 leading-7">
              Try 59. It adds one legitimate purchase to the queue. The next
              fraud case scores 56 and would require a ninth slot. On these 20
              examples, keeping 60 catches just as many with fewer reviews.
            </p>
          </details>
        </div>
      </section>
      <section className="border-y bg-muted/40">
        <div className="site-width grid gap-6 py-12 md:grid-cols-2 lg:gap-16">
          <div>
            <p className="section-kicker">Crab CLI · Review evidence</p>
            <h2 className="section-heading">
              Keep the cutoff with the results.
            </h2>
            <p className="mt-4 leading-7 text-muted-foreground">
              In a Crab CLI project, declare the threshold in your parameters,
              save the measured scores as metrics and record the
              precision–recall curve. Run the evaluation on each branch against
              the same labeled data before comparing.
            </p>
          </div>
          <div className="min-w-0">
            <ExampleCode
              title="Crab CLI · Compare runs"
              code={
                "crab params diff origin/main HEAD --json\ncrab metrics diff origin/main HEAD --json\ncrab plots diff origin/main HEAD --format html --output plot-diff.html"
              }
            />
            <p className="text-sm leading-6 text-muted-foreground">
              Confirm that the data revision stayed fixed and the threshold
              changed. These commands compare recorded outputs. Evaluation code
              or CI enforces the queue limit.
            </p>
          </div>
        </div>
      </section>
    </>
  )
}

function DataWalkthrough() {
  return (
    <article className="site-width pt-10 pb-14">
      <header className="grid items-end gap-7 lg:grid-cols-[1.5fr_1fr] lg:gap-16">
        <div>
          <p className="section-kicker">Data & research · Field notes</p>
          <h1 className="site-title text-balance">
            Why did the sapling count change?
          </h1>
        </div>
        <p className="site-intro">
          Four research plots, one reading each. The team expects 36 saplings.
          Its new Parquet file reports 38. Trace the difference before updating
          the published chart.
        </p>
      </header>
      <div className="my-9">
        <SurveyAudit />
      </div>
      <div className="grid gap-8 border-t pt-10 md:grid-cols-[.75fr_1.4fr] md:gap-14">
        <aside className="self-start border-l-2 border-primary pl-6">
          <p className="section-kicker">Field log · Four plots</p>
          <p className="mt-4 text-3xl font-bold tabular-nums">
            38 − 7 + 5 = 36
          </p>
          <p className="mt-3 leading-7 text-muted-foreground">
            East was counted twice. West was blank. Adding two to the total
            would hide both problems.
          </p>
        </aside>
        <div className="min-w-0 space-y-5 leading-7 text-muted-foreground">
          <h2 className="text-2xl font-bold text-foreground">
            Start from a known revision.
          </h2>
          <p>
            In Crab Server, open the trusted split under Datasets and download
            its quality report. On the candidate commit, check missing values
            and duplicate plot IDs against the same split. For surveys with
            repeated visits, include the visit date in the key.
          </p>
          <ExampleCode
            title="Data Studio · Sample columns"
            code={
              "SELECT plot_id, COUNT(*) AS visits,\n       COUNT(saplings) AS recorded\nFROM data\nGROUP BY plot_id\nHAVING COUNT(*) <> 1 OR COUNT(saplings) <> 1"
            }
          />
          <p>
            For the original import, T-02 has two visits. T-04 has one visit and
            no recorded count. Check that your scan covers the entire split. An
            absent plot needs a separate comparison against the expected plot
            list.
          </p>
          <h2 className="pt-3 text-2xl font-bold text-foreground">
            Make the correction repeatable.
          </h2>
          <p>
            Correct the import, commit the regenerated data and rerun the query.
            Expect no flagged IDs, four distinct plots and 36 saplings. Share
            the commit, query and report in the pull request.
          </p>
          <p>
            For a merge requirement, configure a{" "}
            <Link
              className="font-semibold text-primary hover:underline"
              href="/docs/server/automation/quality"
            >
              dataset quality check
            </Link>{" "}
            with an approved runner. A browser report alone does not block a
            merge.
          </p>
        </div>
      </div>
    </article>
  )
}

function CreativeWalkthrough() {
  return (
    <>
      <div className="site-width pt-8 pb-12">
        <div className="mb-8 flex flex-wrap items-end justify-between gap-4">
          <div>
            <p className="section-kicker">Media & games · Shot 024</p>
            <h1 className="site-title">Light the ridge.</h1>
          </div>
          <p className="max-w-lg leading-7 text-muted-foreground">
            The film archive weighs 260 GiB. A lighting pass needs 22 GiB. Drop
            the textures to preview the terrain and light with just 8 GiB of
            large files.
          </p>
        </div>
        <SceneWorkspace />
        <p className="mt-4 text-sm text-muted-foreground">
          Illustrative scene and sizes. The preview changes in memory and never
          downloads the production assets.
        </p>
      </div>
      <section className="border-y bg-muted/40">
        <div className="site-width grid gap-8 py-12 lg:grid-cols-3 lg:gap-12">
          <div>
            <h2 className="text-xl font-bold">Open the right revision</h2>
            <p className="mt-3 leading-7 text-muted-foreground">
              Start in a lazy Crab CLI checkout. Match the commit to the shot
              brief before loading assets. Other large files can stay as small
              pointers.
            </p>
            <ExampleCode title="Check the revision" code="git rev-parse HEAD" />
          </div>
          <div className="min-w-0">
            <h2 className="text-xl font-bold">Load the dependencies</h2>
            <p className="mt-3 leading-7 text-muted-foreground">
              Use your own tracked paths. Open the shot in the editor and
              inspect linked textures. Include any shared assets outside the
              shot directory.
            </p>
            <ExampleCode
              title="All assets for this shot"
              code={"crab hydrate 'shots/ridge/**'"}
            />
          </div>
          <div className="min-w-0">
            <h2 className="text-xl font-bold">Hand off clean files</h2>
            <p className="mt-3 leading-7 text-muted-foreground">
              Save and commit the lighting edit before reclaiming space.
              Dehydration skips modified files. Check the summary and inspect
              any skipped paths.
            </p>
            <ExampleCode
              title="Return clean files to pointers"
              code={"crab dehydrate 'shots/ridge/**'"}
            />
          </div>
        </div>
      </section>
    </>
  )
}

function CiWalkthrough() {
  return (
    <article className="site-width py-10 lg:pb-16">
      <p className="section-kicker">CI & release · Video editor</p>
      <h1 className="site-title max-w-4xl text-balance">
        Run playback tests with 8 GiB of fixtures.
      </h1>
      <p className="site-intro max-w-3xl">
        The full suite uses 40 GiB. Choose which checks to run and build a file
        manifest for a clean Crab CLI runner.
      </p>
      <div className="mt-9 grid items-start gap-9 lg:grid-cols-[1.3fr_1fr] lg:gap-12">
        <div className="min-w-0 lg:sticky lg:top-24">
          <CiManifest />
          <p className="mt-5 text-sm leading-6 text-muted-foreground">
            The smoke fixture is shared by all checks. Playback and export also
            share the codecs. Try selecting both and inspect the three paths in
            the download.
          </p>
        </div>
        <ol className="min-w-0 space-y-9 border-l pl-6 leading-7 text-muted-foreground">
          <li>
            <h2 className="text-xl font-bold text-foreground">
              1. Review the paths
            </h2>
            <p className="mt-3">
              Save the sample as{" "}
              <code className="break-all">.crab/manifests/ci.txt</code>. Replace
              the sample paths with repository-relative paths or globs, one per
              line. Commit the manifest alongside the test script.
            </p>
          </li>
          <li>
            <h2 className="text-xl font-bold text-foreground">
              2. Hydrate from the tested commit
            </h2>
            <p className="mt-3">
              Start with a lazy Crab CLI checkout on a runner with read access.
              Read the committed manifest from the revision under test.
            </p>
            <ExampleCode
              title="Crab CLI · Clean runner"
              code={
                "git rev-parse HEAD\ncrab hydrate --manifest-ref HEAD:.crab/manifests/ci.txt"
              }
            />
            <p>
              Check that each fixture opens in the test process. A successful
              command alone cannot tell you that every expected input was
              listed.
            </p>
          </li>
          <li>
            <h2 className="text-xl font-bold text-foreground">
              3. Separate tests from publishing
            </h2>
            <p className="mt-3">
              Keep publishing credentials in the release job. Record the tested
              commit and verify the resulting package from a clean consumer. If
              multiple runners fetch the same data, measure the effect of a{" "}
              <Link
                className="font-semibold text-primary hover:underline"
                href="/cache#measure"
              >
                shared cache
              </Link>
              .
            </p>
          </li>
        </ol>
      </div>
    </article>
  )
}

function PlatformWalkthrough() {
  return (
    <>
      <HeroSurface variant="guide">
        <div className="site-width pt-10 md:pb-14">
          <p className="section-kicker">Platform & security · Partner access</p>
          <h1 className="site-title max-w-4xl text-balance">
            Share a project with a partner lab.
          </h1>
          <p className="site-intro max-w-2xl">
            A visiting researcher needs Git access for one project. An overnight
            build needs a read-only checkout. Start by deciding which clients
            should talk to storage.
          </p>
        </div>
      </HeroSurface>
      <div className="site-width py-12">
        <AccessPicker />
        <h2 className="section-heading mt-14!">
          Where do the credentials live?
        </h2>
        <div className="mt-6 divide-y border-y">
          {[
            [
              "Crab Server",
              "The service holds storage access. The researcher uses a repository token over HTTPS. The runner uses an expiring deploy token for fetch and Git LFS downloads.",
              "/docs/server/access/credentials",
            ],
            [
              "Direct cloud IAM",
              "Each Crab CLI client has a cloud identity. The provider’s roles determine access to the repository prefix. Verify each role separately.",
              "/docs/cli/authentication/configuration",
            ],
            [
              "Crab Auth",
              "Direct clients present their identity to a policy service. The service evaluates the repository and operation. Protected pushes use staging and server-side verification.",
              "/docs/cli/authentication/authorization",
            ],
          ].map(([name, detail, href]) => (
            <div
              key={name}
              className="grid gap-2 py-6 md:grid-cols-[1fr_2fr] md:gap-12"
            >
              <Link
                href={href}
                className="flex items-center gap-2 self-start font-semibold text-primary hover:underline"
              >
                {name}
                <ArrowRight size={16} />
              </Link>
              <p className="max-w-2xl leading-7 text-muted-foreground">
                {detail}
              </p>
            </div>
          ))}
        </div>
        <div className="mt-10 grid items-center gap-7 lg:grid-cols-2 lg:gap-14">
          <div>
            <h2 className="text-2xl font-bold">
              Check the partner’s read access.
            </h2>
            <p className="mt-3 leading-7 text-muted-foreground">
              For Crab Server, replace the example URL with the private
              repository’s HTTPS clone URL. Use the credential prompt. A
              returned commit ID confirms read access only.
            </p>
          </div>
          <div className="min-w-0">
            <ExampleCode
              title="Git · Crab Server"
              code="git ls-remote https://git.example.com/git/team/field-notes.git HEAD"
            />
          </div>
        </div>
      </div>
    </>
  )
}

const walkthroughs = {
  "ml-ai": {
    Page: ModelWalkthrough,
    guide: "Review model evidence",
    href: "/library/ml-model-evaluation",
    product: "Models",
    url: "/models",
  },
  "data-research": {
    Page: DataWalkthrough,
    guide: "Check duplicates and missing values",
    href: "/docs/server/datasets/quality",
    product: "Datasets",
    url: "/datasets",
  },
  "creative-assets": {
    Page: CreativeWalkthrough,
    guide: "Hydrate selected files",
    href: "/docs/cli/daily-workflow/hydrating-files",
    product: "Crab CLI",
    url: "/cli",
  },
  "ci-release": {
    Page: CiWalkthrough,
    guide: "Configure a CI runner",
    href: "/docs/cli/guides/ci-cd-integration",
    product: "Packages",
    url: "/packages",
  },
  "platform-security": {
    Page: PlatformWalkthrough,
    guide: "Compare authorization options",
    href: "/docs/cli/authentication/authorization",
    product: "Crab Auth",
    url: "/auth",
  },
}

export default async function WalkthroughPage({ params }: Props) {
  const { scenario } = await params
  if (!scenarioKeys.includes(scenario)) notFound()
  const { Page, guide, href, product, url } = walkthroughs[scenario]
  const next =
    scenarioKeys[(scenarioKeys.indexOf(scenario) + 1) % scenarioKeys.length]
  return (
    <>
      <StructuredData
        data={createBreadcrumbStructuredData([
          { name: "Crab", path: "/" },
          { name: "Use cases", path: "/use-cases" },
          { name: scenarios[scenario].name },
        ])}
      />
      <nav
        aria-label="Breadcrumb"
        className="site-width flex items-center gap-3 py-4 text-sm font-medium"
      >
        <Link
          className="inline-flex items-center gap-2 text-primary hover:underline"
          href={`/use-cases#${scenario}`}
        >
          <ArrowLeft size={16} /> Use cases
        </Link>
        <span className="text-muted-foreground">/</span>
        {scenarios[scenario].label}
      </nav>
      <Page />
      <nav aria-label="Related resources" className="border-t">
        <div className="site-width flex flex-wrap items-center gap-x-8 gap-y-5 py-10">
          <Link className="site-action" href={href}>
            {guide}
            <ArrowRight className="shrink-0" size={17} />
          </Link>
          <Link
            className="font-semibold text-primary hover:underline"
            href={url}
          >
            Explore {product}
          </Link>
          <Link
            className="flex items-center gap-2 text-sm font-medium hover:underline md:ml-auto"
            href={`/use-cases/${next}`}
          >
            Next · {scenarios[next].label}
            <ArrowRight size={16} />
          </Link>
        </div>
      </nav>
    </>
  )
}
