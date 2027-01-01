import Link from "next/link"
import {
  ArrowUpRight,
  Boxes,
  ChartColumn,
  GitCommitHorizontal,
  GitPullRequest,
  History,
  KeyRound,
  PackageOpen,
  ScanSearch,
  Split,
  Table2,
  Tags,
  Terminal,
} from "lucide-react"
import { RowComparison } from "@/app/diagrams/row-comparison"
import { ReleaseCheck } from "@/components/marketing/release-check"
import { ComparisonBudget } from "@/components/marketing/comparison-budget"
import { CheckpointFiles } from "@/components/marketing/checkpoint-files"
import { SurveyQuery } from "@/components/marketing/survey-query"
import { ProductStory } from "@/components/marketing/product-page"

export const highlights = {
  models: [
    {
      icon: Boxes,
      title: "Version the weights",
      text: "Track large checkpoint files with Git LFS. Commit the model card, training script and configuration on the same branch.",
      href: "/docs/server/git#push-a-large-file",
    },
    {
      icon: GitPullRequest,
      title: "Review the experiment",
      text: "Open a pull request with the evaluation settings and dataset commit. A reviewer can trace a score back to the exact inputs.",
      href: "/docs/server/collaboration/reviews",
    },
    {
      icon: Terminal,
      title: "Load a specific revision",
      text: "Check out the approved commit with Git, or pass its full ID to the Hugging Face CLI when your server offers a Hub endpoint.",
      href: "/docs/server/integrations/hugging-face",
    },
  ],
  datasets: [
    {
      icon: Split,
      title: "Organize Parquet shards",
      text: "Group files into train, validation and test splits in crab-datasets.json. A reviewer can see which files moved between splits.",
      href: "/docs/server/datasets/splits",
    },
    {
      icon: ChartColumn,
      title: "Explore in Data Studio",
      text: "Preview rows, run SQL and chart the result in your browser. Check the scan mode before treating a sample as the full dataset.",
      href: "/docs/server/datasets/data-studio",
    },
    {
      icon: GitCommitHorizontal,
      title: "Share a stable result",
      text: "Send the commit link with the query and split. Another analyst can return to that revision after the next import lands.",
      href: "/docs/server/datasets/revisions",
    },
  ],
  tables: [
    {
      icon: History,
      title: "Pin the table state",
      text: "Select a Git revision to fix the catalog view. Choose a retained Iceberg snapshot to identify the table contents you want to review.",
      href: "/docs/server/tables/snapshots",
    },
    {
      icon: Table2,
      title: "Trace a column rename",
      text: "Follow field IDs across schemas. In the example above, count becomes sightings while field 2 keeps its identity.",
      href: "/docs/server/tables/catalog",
    },
    {
      icon: ScanSearch,
      title: "Check the scan",
      text: "Use Explain before running SQL. Inspect the query profile afterward to see the input snapshots, files and row groups the worker read.",
      href: "/docs/server/tables/sql",
    },
  ],
  packages: [
    {
      icon: PackageOpen,
      title: "Set up a registry",
      text: "Give each ecosystem a registry in your organization. Copy the endpoint from CLI & CI Setup into the package manager your build already uses.",
      href: "/docs/server/packages",
    },
    {
      icon: KeyRound,
      title: "Separate CI permissions",
      text: "Issue a write token to the release job and a read token to consumers. Set an expiry so each job has access for the time it needs.",
      href: "/docs/server/packages/access",
    },
    {
      icon: Tags,
      title: "Verify the release",
      text: "Record the source commit, package version and digest together. A clean install can then confirm exactly which build reached a consumer.",
      href: "/docs/server/packages/generic",
    },
  ],
}

const clients = [
  ["OCI", "Docker, Helm, ORAS", "oci"],
  ["npm", "JavaScript", "npm"],
  ["PyPI", "Python", "pypi"],
  ["Cargo", "Rust", "cargo"],
  ["Maven", "Java, Gradle", "maven"],
  ["NuGet", ".NET", "nuget"],
  ["RubyGems", "Ruby", "rubygems"],
  ["Generic", "HTTP archives", "generic"],
]

function ModelStory() {
  return (
    <section id="example" className="site-width py-12 lg:py-20">
      <div className="mb-8 grid items-end gap-5 lg:grid-cols-2 lg:gap-14">
        <div>
          <p className="section-kicker">Model review · Example repository</p>
          <h2 className="section-heading">
            24 more correct predictions. What changed?
          </h2>
        </div>
        <p className="leading-7 text-muted-foreground">
          Open the model card to check the evaluation split. Then inspect the
          training script, configuration and weights at the same commit. Both
          runs use the same test cases.
        </p>
      </div>
      <CheckpointFiles />
      <p className="mt-5 leading-7 text-muted-foreground">
        Keep the dataset revision and evaluation command with the weights.{" "}
        <Link
          className="font-semibold text-primary hover:underline"
          href="/docs/server/models#record-a-reproducible-checkpoint"
        >
          Build a reproducible model card →
        </Link>
      </p>
    </section>
  )
}

function DatasetStory() {
  return (
    <section className="site-width py-12 lg:py-20" id="example">
      <div className="mb-8 grid gap-4 lg:grid-cols-2 lg:items-end lg:gap-14">
        <div>
          <p className="section-kicker">Data Studio · Live example</p>
          <h2 className="section-heading">6 readings. 48 sightings.</h2>
        </div>
        <p className="leading-7 text-muted-foreground">
          A field team visits each site twice. Count the visits or sum the
          sightings, then filter by time of day. The results use the six
          Playground readings in your browser.
        </p>
      </div>
      <SurveyQuery />
      <p className="mt-5 leading-7 text-muted-foreground">
        Why does Lagoon show four in the pull request and ten on the chart?{" "}
        <Link
          href="/blog/reading-a-survey-in-git"
          className="font-semibold text-primary hover:underline"
        >
          Follow the survey review →
        </Link>
      </p>
    </section>
  )
}

function TableStory() {
  return (
    <>
      <ProductStory
        id="example"
        label="Row comparison · Example"
        heading="Find the reading that changed."
        href="/docs/server/tables/compare"
        action="Compare snapshots by key"
        example={<RowComparison />}
      >
        <p>
          A survey team corrects Tuesday’s count at Harbour. Comparing on site
          alone gives two possible matches because the team also visited on
          Monday.
        </p>
        <p>
          Add the day to the key. Each reading now has one match, and the
          correction stands out. In your own table, use a unique, non-null key
          and record both snapshot IDs with the result.
        </p>
      </ProductStory>
      <ComparisonBudget />
    </>
  )
}

function PackageStory() {
  return (
    <>
      <ProductStory
        id="clients"
        label="Registry clients"
        heading="Pick a package manager. Keep your release process."
        href="/docs/server/packages/access"
        action="Configure registry access"
        example={
          <div className="grid gap-x-6 border-b sm:grid-cols-2">
            {clients.map(([name, detail, slug]) => (
              <Link
                key={slug}
                href={`/docs/server/packages/${slug}`}
                prefetch={false}
                className="group flex items-center justify-between gap-3 border-t py-4 hover:text-primary"
              >
                <span>
                  <strong className="block">{name}</strong>
                  <span className="text-sm text-muted-foreground">
                    {detail}
                  </span>
                </span>
                <ArrowUpRight
                  size={18}
                  className="text-primary motion-safe:transition-transform motion-safe:group-hover:-translate-y-0.5"
                />
              </Link>
            ))}
          </div>
        }
      >
        <p>
          A training job might need an OCI image, a Python wheel and a small
          archive of calibration data. Each can come from the same organization
          through a registry that speaks its own protocol.
        </p>
        <p>
          Choose a client to see its endpoint and publishing instructions. Start
          with an unused version and verify the download from a fresh
          environment before updating the build.
        </p>
      </ProductStory>
      <div className="border-t" id="example">
        <ReleaseCheck />
      </div>
    </>
  )
}

export const stories = {
  models: ModelStory,
  datasets: DatasetStory,
  tables: TableStory,
  packages: PackageStory,
}
