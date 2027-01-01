import Link from "next/link"
import { CONTACT_URL } from "@/lib/metadata"
import {
  ChevronDown,
  ArrowRight,
  ArrowUpRight,
  BookOpen,
  Cloud,
  GitFork,
  KeyRound,
  Layers,
  Boxes,
  GitCommitHorizontal,
  ShieldCheck,
  Table2,
  Scale,
  Timer,
  Braces,
  GitPullRequest,
  Terminal,
} from "lucide-react"
import { MarketingLayout } from "@/components/marketing-layout"
import { PlaygroundStart } from "@/components/marketing/playground-start"
import { PostPreview } from "@/components/blog/post-preview"
import { getBlogPosts } from "@/lib/blog-posts"
import { TeamWorkflows } from "@/components/marketing/team-workflows"
import { CrabServerDiagram } from "./diagrams/crab-server"
import { SurveyReview } from "./diagrams/survey-review"
import { RepositoryWave } from "./diagrams/repository-wave"
import { RepositoryMap } from "./diagrams/repository-map"
import { TransferLab } from "./diagrams/transfer-lab"
import { ProductExplorer } from "@/components/marketing/product-explorer"
import { HeroSurface } from "@/components/marketing/hero-surface"

const tools = [
  { name: "Git & Git LFS", icon: GitFork, href: "/docs/server/git" },
  { name: "GitHub CLI", icon: Terminal, href: "/docs/server/github-cli" },
  { name: "Hugging Face", icon: Boxes, href: "/docs/server/models" },
  { name: "Apache Iceberg", icon: Table2, href: "/docs/server/tables" },
  { name: "S3", icon: Cloud, href: "/docs/server/deployment" },
  { name: "Docker", icon: Layers, href: "/docs/server/quickstart" },
]

const operations = [
  [
    "Can we try Crab with an existing repository?",
    "Start with a copy of one branch in an empty Crab Server repository. Push it with Git and Git LFS, then clone it as a second user and open a large file. Keep your original remote until you’ve verified the migration.",
    "docs/git.md",
    "Check Git and LFS support",
  ],
  [
    "Is Crab ready for production?",
    "Crab Server v2 is in alpha. Use Playground for local evaluation. Before hosting a shared service, review sign-in, storage recovery and the outstanding Cellar production checks.",
    "CELLAR.md",
    "Review the release gates",
  ],
  [
    "Can a failed build block a merge?",
    "Yes. Have CI report a commit status or check run, then require that check on the protected branch. Reviewers can see which result is still missing or failing.",
    "docs/checks.md#evaluate-required-checks",
    "Configure required checks",
  ],
  [
    "Can my team keep using S3 tools?",
    "Enable the catalog S3 listener for personal keys and repositories in Crab Server. For an explicit set of bucket mappings, configure the separate S3 gateway listener.",
    "docs/s3.md",
    "Choose an S3 listener",
  ],
  [
    "How do I use the Hugging Face CLI?",
    "Configure the optional Hub listener and point your client at its endpoint. Check the supported upload and download operations before moving a workflow.",
    "docs/huggingface.md",
    "Check Hub compatibility",
  ],
  [
    "What needs a backup?",
    "Plan for the catalog, Git history, large-file data and Cellar state. Test a restore with a real clone, a large-file checkout and a review thread.",
    "docs/git.md#git-storage-and-recovery",
    "Plan storage recovery",
  ],
]

export default function HomePage() {
  return (
    <MarketingLayout>
      <HeroSurface variant="home">
        <div className="site-width">
          <Link
            href="/changelog"
            prefetch={false}
            className="inline-flex items-center gap-2 rounded-full border border-current/15 bg-white/35 px-3 py-1.5 text-[.8125rem] font-semibold hover:bg-white/60 dark:bg-white/10 dark:hover:bg-white/20"
          >
            <span className="size-2 rounded-full bg-[#f04b23]" /> Crab Server v2
            alpha <ArrowRight size={14} />
          </Link>
          <h1 className="mt-5 text-[clamp(1.75rem,9.5vw,4.5rem)] leading-[1.02] font-bold tracking-[-.06em] min-[54rem]:text-[clamp(2.6rem,5.15vw,4.8rem)]">
            Git for code, <br />
            models and data.
          </h1>
          <p className="mx-auto mt-5 max-w-[31rem] text-[1.0625rem] leading-relaxed text-pretty text-muted-foreground min-[54rem]:mx-0 min-[54rem]:max-w-[min(44vw,31rem)] lg:text-lg xl:text-xl">
            Review a training script, its dataset and model weights in one pull
            request. Crab Server keeps them in your object storage.
          </p>
          <div className="mt-7 flex flex-wrap items-center justify-center gap-3 text-sm font-semibold sm:text-base min-[54rem]:justify-start min-[54rem]:max-lg:text-sm max-[26rem]:[&_a]:px-2.5 max-[26rem]:[&_svg]:hidden">
            <a
              href="#playground"
              className="inline-flex items-center gap-2 rounded-lg bg-[#0b223d] px-4 py-3 text-white hover:bg-[#155280] dark:bg-white dark:text-[#0b223d] dark:hover:bg-sky-100"
            >
              Try Playground <ArrowRight size={17} />
            </a>
            <a
              href="#review"
              className="inline-flex items-center gap-2 rounded-lg border border-current/20 bg-background/70 px-4 py-3 hover:border-primary hover:bg-background"
            >
              <GitPullRequest size={17} /> See a data review
            </a>
          </div>
        </div>
        <RepositoryWave />
      </HeroSurface>

      <nav className="border-b" aria-label="Supported tools and formats">
        <div className="site-width grid grid-cols-2 items-center gap-x-3 gap-y-4 py-6 sm:grid-cols-3 sm:py-7 lg:flex lg:justify-between">
          <span className="section-kicker col-span-full w-full text-center text-muted-foreground lg:w-auto">
            Works with
          </span>
          {tools.map(({ name, icon: Icon, href }) => (
            <Link
              key={name}
              href={href}
              prefetch={false}
              className="flex items-center gap-2 text-sm font-semibold text-muted-foreground hover:text-primary sm:text-base"
            >
              <Icon size={19} aria-hidden="true" />
              {name}
            </Link>
          ))}
        </div>
      </nav>

      <section
        id="review"
        className="site-width grid items-center gap-9 py-14 lg:grid-cols-[.85fr_1.15fr] lg:gap-16 lg:py-20"
      >
        <div>
          <p className="section-kicker">Interactive pull request</p>
          <h2 className="section-heading">
            Catch missing data before it reaches main.
          </h2>
          <p className="mt-5 max-w-xl text-lg leading-7 text-muted-foreground">
            A teammate updated the sightings at Reef. The new Parquet file also
            lost Lagoon’s evening reading.
          </p>
          <p className="mt-4 max-w-xl leading-7 text-muted-foreground">
            In this example, CI blocks the merge when the row count drops.
            Restore the missing row to try again.
          </p>
          <div className="mt-6 flex flex-wrap gap-x-6 gap-y-3 text-sm font-semibold">
            <a
              href="#benchmarks"
              className="inline-flex items-center gap-2 text-primary hover:underline"
            >
              See the scale tests <ArrowRight size={16} />
            </a>
            <a
              className="inline-flex items-center gap-2 hover:text-primary"
              href="https://github.com/crabbuild/crab/blob/main/server/docs/checks.md#evaluate-required-checks"
            >
              How required checks work <ArrowUpRight size={16} />
            </a>
          </div>
        </div>
        <SurveyReview />
      </section>

      <div className="border-y bg-muted/40">
        <ProductExplorer />
      </div>
      <TeamWorkflows />
      <div className="border-t">
        <RepositoryMap />
      </div>
      <TransferLab />

      <section
        id="benchmarks"
        aria-labelledby="benchmark-heading"
        className="bg-[#0b223d] text-white"
      >
        <div className="site-width grid gap-8 py-12 sm:grid-cols-2 lg:grid-cols-[.85fr_1fr_1fr] lg:gap-12 lg:py-16">
          <div className="sm:col-span-2 lg:col-span-1">
            <p className="section-kicker text-[#76e5f8]">Local benchmarks</p>
            <h2
              id="benchmark-heading"
              className="mt-3 text-3xl font-bold text-balance sm:text-4xl"
            >
              What we tested at scale
            </h2>
            <p className="mt-4 max-w-xl text-sm leading-6 text-white/75">
              These results cover specific test builds and workloads. Production
              qualification is ongoing.
            </p>
          </div>
          <div className="flex flex-col border-t border-white/20 pt-6 lg:border-t-0 lg:border-l lg:pt-0 lg:pl-10">
            <h3 className="text-xl font-semibold">
              <span className="mb-2 block font-mono text-4xl font-medium tracking-tight text-[#76e5f8]">
                100 GiB
              </span>
              of model files per version
            </h3>
            <p className="mt-3 mb-5 text-sm leading-6 text-white/80">
              In a three-version Xet test on local RustFS, every restored file
              matched the original byte for byte on the September 29 rerun.
            </p>
            <a
              className="mt-auto inline-flex items-center gap-2 text-sm font-semibold hover:underline"
              href="https://github.com/crabbuild/crab/blob/main/docs/benchmarks/capsule-v2-xet-100g-rustfs-ga.md"
            >
              Read both test runs <ArrowUpRight size={16} />
            </a>
          </div>
          <div className="flex flex-col border-t border-white/20 pt-6 lg:border-t-0 lg:border-l lg:pt-0 lg:pl-10">
            <h3 className="text-xl font-semibold">
              <span className="mb-2 block font-mono text-4xl font-medium tracking-tight text-[#76e5f8]">
                209.7M
              </span>
              rows in one Iceberg scan
            </h3>
            <p className="mt-3 mb-5 text-sm leading-6 text-white/80">
              Crab Server computed a count and sum over 400 files totaling
              102.45 GiB. All 16 server instances ran on one Mac.
            </p>
            <a
              className="mt-auto inline-flex items-center gap-2 text-sm font-semibold hover:underline"
              href="https://github.com/crabbuild/crab/blob/main/docs/architecture/iceberg-scale-qualification.md#wide-shuffle-and-physical-scan-qualification"
            >
              Inspect the SQL trial <ArrowUpRight size={16} />
            </a>
          </div>
        </div>
      </section>

      <section
        id="deployment"
        className="site-width grid items-center gap-9 py-14 lg:grid-cols-2 lg:gap-16 lg:py-20"
      >
        <div className="lg:order-last">
          <p className="section-kicker">Self-hosted Git for teams</p>
          <h2 className="section-heading">
            Your team gets Git access. You keep the bucket keys.
          </h2>
          <p className="mt-4 leading-7 text-muted-foreground">
            One Rust binary serves Git, the web interface and the API. Connect
            Amazon S3, Google Cloud Storage or Azure Blob Storage, then manage
            access in Crab Server.
          </p>
          <ul className="mt-6 grid gap-4 text-sm leading-6 sm:text-base">
            {[
              {
                Icon: KeyRound,
                title: "Team sign-in",
                detail: "Connect OIDC or GitHub OAuth.",
              },
              {
                Icon: ShieldCheck,
                title: "Repository policy",
                detail: "Set team permissions and protect branches.",
              },
              {
                Icon: Scale,
                title: "Open source",
                detail: "Inspect the code under Apache 2.0.",
              },
            ].map(({ Icon, title, detail }) => (
              <li key={title} className="flex items-start gap-3">
                <Icon className="mt-0.5 size-5 shrink-0 text-primary" />
                <span>
                  <strong className="mr-2 font-semibold">{title}</strong>
                  {detail}
                </span>
              </li>
            ))}
          </ul>
          <div className="mt-7 flex flex-wrap gap-x-6 gap-y-4 text-sm font-semibold">
            <Link
              href="/docs/server/deployment"
              prefetch={false}
              className="inline-flex items-center gap-2 text-primary hover:underline"
            >
              Plan your deployment <ArrowRight size={16} />
            </Link>
            <a
              href="https://github.com/crabbuild/crab"
              className="inline-flex items-center gap-2 hover:text-primary"
            >
              View source <ArrowUpRight size={16} />
            </a>
          </div>
        </div>
        <CrabServerDiagram />
      </section>
      <section className="site-width grid gap-10 border-t py-12 md:grid-cols-2 lg:gap-24 lg:py-16">
        <Link prefetch={false} href="/cli" className="group">
          <h2 className="flex items-center gap-3 text-2xl font-semibold group-hover:text-primary">
            <Terminal />
            Serverless Git with Crab CLI <ArrowUpRight size={19} />
          </h2>
          <p className="mt-3 leading-7 text-muted-foreground">
            Already have bucket credentials? Push and pull directly from S3,
            Google Cloud Storage or Azure Blob Storage.
          </p>
        </Link>
        <Link
          href="/docs/sdk/getting-started"
          prefetch={false}
          className="group"
        >
          <h2 className="flex items-center gap-3 text-2xl font-semibold group-hover:text-primary">
            <Braces />
            Build with the Rust SDK <ArrowUpRight size={19} />
          </h2>
          <p className="mt-3 leading-7 text-muted-foreground">
            Read a file at a specific revision or browse a repository snapshot
            from your own Rust application.
          </p>
        </Link>
      </section>
      <section className="site-width grid items-start gap-8 border-t py-12 lg:grid-cols-[.72fr_1.28fr] lg:gap-14 lg:py-16">
        <div>
          <p className="section-kicker">Running Crab Server</p>
          <h2 className="section-heading">Before you invite the team</h2>
        </div>
        <div className="divide-y border-y">
          {operations.map(([question, answer, guide, action]) => (
            <details key={question} className="group">
              <summary className="flex cursor-pointer list-none items-center justify-between gap-4 py-5 font-semibold hover:text-primary sm:text-lg">
                {question}
                <ChevronDown
                  size={19}
                  className="shrink-0 group-open:rotate-180 motion-safe:transition-transform"
                />
              </summary>
              <p className="max-w-xl leading-7 text-muted-foreground">
                {answer}
              </p>
              <a
                className="my-5 inline-flex items-center gap-2 text-sm font-semibold text-primary hover:underline"
                href={`https://github.com/crabbuild/crab/blob/main/server/${guide}`}
              >
                {action}
                <ArrowUpRight size={16} />
              </a>
            </details>
          ))}
        </div>
      </section>
      <section className="site-width pb-16" aria-label="Latest blog posts">
        <div className="flex items-center justify-between gap-5 border-t pt-12 pb-7">
          <h2 className="text-3xl font-bold">From the blog</h2>
          <Link
            href="/blog"
            prefetch={false}
            className="flex items-center gap-2 text-sm font-semibold text-primary hover:underline"
          >
            All posts <ArrowRight size={16} />
          </Link>
        </div>
        <div className="grid gap-8 md:grid-cols-3">
          {getBlogPosts()
            .slice(0, 3)
            .map((post) => (
              <PostPreview key={post.slug} post={post} />
            ))}
        </div>
      </section>

      <section id="next" className="border-t">
        <div className="site-width grid items-start gap-7 py-14 lg:grid-cols-[.8fr_1.2fr] lg:gap-16 lg:py-20">
          <div>
            <p className="section-kicker">Development on main</p>
            <h2 className="section-heading">What’s next for Crab</h2>
            <p className="mt-4 max-w-md leading-7 text-muted-foreground">
              These previews are in the source tree. Check the release notes for
              what’s included in your server version.
            </p>
            <Link
              href="/changelog"
              prefetch={false}
              className="mt-5 inline-flex items-center gap-2 font-semibold text-primary hover:underline"
            >
              See the changelog <ArrowRight size={16} />
            </Link>
          </div>
          <div className="divide-y">
            {[
              {
                name: "Data pull requests",
                description:
                  "Preview an Iceberg schema edit, review table changes on a branch and restore a retained snapshot in a new commit.",
                path: "packages/ui/docs/browsing.md#review-table-writes",
              },
              {
                name: "Dataset quality checks",
                description:
                  "Turn a trusted dataset profile into a required workflow that catches missing fields and unexpected drops in row count.",
                path: "server/docs/checks.md#require-a-dataset-quality-check",
              },
              {
                name: "Managed Lance snapshots",
                description:
                  "Evaluate versioned Lance data in a disposable private repository while production qualification continues.",
                path: "server/docs/managed-lance.md",
              },
            ].map(({ name, description, path }) => (
              <a
                key={name}
                href={`https://github.com/crabbuild/crab/blob/main/${path}`}
                className="group block py-5 first:pt-0 last:pb-0"
              >
                <h3 className="flex items-center gap-2 text-xl font-semibold group-hover:text-primary">
                  <GitCommitHorizontal className="size-5 shrink-0 text-primary" />
                  {name}
                  <ArrowUpRight className="ml-auto size-5 shrink-0" />
                </h3>
                <p className="mt-2 pl-7 text-sm leading-6 text-muted-foreground sm:text-base">
                  {description}
                </p>
              </a>
            ))}
          </div>
        </div>
      </section>

      <div className="border-t bg-primary-muted">
        <div className="site-width grid items-center gap-9 py-14 lg:grid-cols-[1.05fr_.95fr] lg:gap-x-20 lg:gap-y-12 lg:py-20">
          <div>
            <Link
              href="/server"
              prefetch={false}
              className="inline-flex items-center gap-2 font-semibold text-primary hover:underline"
            >
              Crab Server <ArrowRight size={16} />
            </Link>
            <PlaygroundStart />
          </div>
          <section
            aria-labelledby="playground-paths"
            className="rounded-2xl border border-white/10 bg-[#0b223d] px-5 py-6 text-white sm:p-8"
          >
            <h3
              id="playground-paths"
              className="flex items-center gap-2 text-lg font-semibold"
            >
              <Timer className="size-5 text-[#76e5f8]" />
              Choose a Playground path
            </h3>
            <ol className="mt-4 divide-y divide-white/15">
              {[
                ["5 min", "Git", "Merge your first change."],
                ["10 min", "Data", "Find the missing readings with SQL."],
                ["15 min", "AI", "Compare two models on 1,000 cases."],
              ].map(([time, name, goal]) => (
                <li
                  key={time}
                  className="flex items-baseline gap-4 py-3.5 text-sm"
                >
                  <span className="w-14 shrink-0 font-mono text-[#76e5f8]">
                    {time}
                  </span>
                  <span className="text-white/85">
                    <strong className="mr-2 font-semibold text-white">
                      {name}
                    </strong>
                    {goal}
                  </span>
                </li>
              ))}
            </ol>
            <Link
              href="/docs/server/quickstart#choose-a-path"
              prefetch={false}
              className="mt-3 inline-flex items-center gap-2 text-sm font-semibold text-[#76e5f8] hover:underline"
            >
              See sample requirements <ArrowRight size={15} />
            </Link>
          </section>
          <div className="flex flex-wrap items-center justify-between gap-5 border-t border-current/15 pt-7 lg:col-span-2">
            <h2 className="text-xl font-semibold sm:text-2xl">
              Evaluating Crab for your team?
            </h2>
            <div className="flex flex-wrap items-center gap-6 text-sm font-semibold">
              <Link
                href="/docs"
                prefetch={false}
                className="inline-flex items-center gap-2 hover:text-primary"
              >
                <BookOpen size={16} />
                Read the docs
              </Link>
              <a
                href={CONTACT_URL}
                className="inline-flex items-center gap-2 rounded-lg bg-primary px-4 py-3 text-primary-foreground hover:underline"
              >
                Talk to the team <ArrowUpRight size={16} />
              </a>
            </div>
          </div>
        </div>
      </div>
    </MarketingLayout>
  )
}
