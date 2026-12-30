import Link from "next/link"
import {
  ArrowRight,
  GitPullRequest,
  Layers,
  CircleCheck,
  Workflow,
  GitBranch,
  Database,
  FileBox,
  GitMerge,
  Check,
  ChartColumn,
} from "lucide-react"
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs"

const workflows = [
  {
    label: "Git & LFS",
    icon: GitBranch,
    title: "Keep the model with the code.",
    detail:
      "Push a checkpoint with Git LFS. The commit records a pointer to the file, so anyone checking out that revision can fetch the matching weights.",
    link: "Push your first model",
    href: "/docs/server/git",
    example: (
      <div className="space-y-5">
        <div className="flex items-center gap-2 font-mono text-sm">
          <GitBranch size={16} /> add-checkpoint
        </div>
        <div className="divide-y rounded-lg border bg-background px-2 sm:px-4">
          {[".gitattributes", "README.md", "model.safetensors"].map((file) => (
            <div
              key={file}
              className="flex items-center gap-2 py-3 font-mono text-xs sm:text-sm"
            >
              <FileBox size={16} className="text-muted-foreground" />
              {file}
              {file.endsWith(".safetensors") && (
                <span className="ml-auto font-semibold text-primary">LFS</span>
              )}
            </div>
          ))}
        </div>
      </div>
    ),
  },
  {
    label: "Review",
    icon: GitPullRequest,
    title: "Review a change together.",
    detail:
      "Open a pull request from a feature branch. Check the diff, leave a review and merge in the browser or from GitHub CLI.",
    link: "Connect GitHub CLI",
    href: "/docs/server/github-cli",
    example: (
      <div className="space-y-5">
        <div className="flex items-center gap-2 font-semibold">
          <GitMerge size={18} className="text-primary" />
          Update model card
        </div>
        <div className="overflow-hidden rounded-lg border bg-background font-mono text-xs sm:text-sm">
          <p className="p-3">README.md</p>
          <p className="bg-rose-500/10 px-3 py-2">− Survey model</p>
          <p className="bg-emerald-500/10 px-3 py-2">
            + Survey model, trained on six observations
          </p>
        </div>
        <p className="flex items-center gap-2 text-sm">
          <Check size={17} /> Merged into main
        </p>
      </div>
    ),
  },
  {
    label: "Data Studio",
    icon: Database,
    title: "Query a dataset at a commit.",
    detail:
      "Run SQL against a Parquet snapshot. Share the query and the commit link so a teammate can check the same numbers even after the branch moves on.",
    link: "Explore datasets",
    href: "/docs/server/datasets",
    example: (
      <div className="space-y-5">
        <div className="flex items-center gap-2 font-semibold">
          <ChartColumn size={18} />
          Sightings by site
        </div>
        <pre className="font-mono text-xs leading-relaxed whitespace-pre-wrap sm:text-sm">
          SELECT site, SUM(sightings) AS total{"\n"}FROM data GROUP BY site
          ORDER BY site
        </pre>
        {(
          [
            ["Harbour", 20],
            ["Lagoon", 10],
            ["Reef", 18],
          ] as const
        ).map(([label, value]) => (
          <div
            key={label}
            className="grid grid-cols-[4.5rem_1fr_1.5rem] items-center gap-3 text-sm"
          >
            {label}
            <span
              className="h-3 rounded-sm bg-primary"
              style={{ width: `${value * 5}%` }}
            />
            <b>{value}</b>
          </div>
        ))}
      </div>
    ),
  },
  {
    label: "Checks",
    icon: Workflow,
    title: "Require a passing build before merging.",
    detail:
      "Connect your CI pipeline and require its result on a protected branch. Reviewers can see which commit passed and which checks are still missing.",
    link: "Configure required checks",
    href: "https://github.com/crabbuild/crab/blob/main/crates/crab-server/docs/checks.md#evaluate-required-checks",
    example: (
      <div className="space-y-4">
        <p className="flex items-center gap-2 font-mono text-sm">
          <GitBranch size={16} />
          survey-fix
        </p>
        {[
          "Validate the six survey rows",
          "Test the training code",
          "Build the model package",
        ].map((label) => (
          <p
            key={label}
            className="flex items-center gap-3 border-t pt-3 text-sm"
          >
            <CircleCheck className="size-4 shrink-0 text-emerald-700 dark:text-emerald-300" />
            {label}
          </p>
        ))}
        <p className="text-sm font-semibold text-primary">
          3 required checks passed
        </p>
      </div>
    ),
  },
  {
    label: "Registry",
    icon: Layers,
    title: "Give builds a version teammates can install.",
    detail:
      "Publish a client library to a private registry. Pin that version in a downstream project and verify its digest to confirm you received the same artifact.",
    link: "Set up a registry",
    href: "/docs/server/packages",
    example: (
      <div className="space-y-4">
        <div className="flex items-center gap-2 font-mono text-sm">
          <Layers size={16} /> @coast/survey
        </div>
        <p className="text-sm text-muted-foreground">
          After configuring npm for the team registry
        </p>
        <pre className="overflow-x-auto rounded-lg border bg-background p-4 font-mono text-xs whitespace-pre-wrap sm:text-sm">
          npm install @coast/survey@1.2.0
        </pre>
        <p className="flex items-center gap-2 text-sm">
          <Check size={17} /> Version 1.2.0 installed
        </p>
      </div>
    ),
  },
]

export function TeamWorkflows() {
  return (
    <section id="workflows" className="site-width py-14 lg:py-20">
      <p className="section-kicker mb-3">Team workflows</p>
      <Tabs defaultValue="Git & LFS" className="gap-8">
        <div className="flex flex-wrap items-center justify-between gap-6">
          <h2 className="text-3xl font-bold sm:text-4xl lg:text-[2.6rem]">
            From a push to a release
          </h2>
          <TabsList
            aria-label="Crab Server workflows"
            className="h-auto! max-w-full flex-wrap bg-muted p-1"
          >
            {workflows.map(({ label, icon: Icon }) => (
              <TabsTrigger
                key={label}
                value={label}
                className="h-10 cursor-pointer px-2 text-sm sm:px-4 data-active:shadow-sm"
              >
                <Icon className="hidden size-4 sm:block" />
                {label}
              </TabsTrigger>
            ))}
          </TabsList>
        </div>
        {workflows.map(({ label, title, detail, href, link, example }) => (
          <TabsContent value={label} key={label}>
            <div className="grid items-center gap-8 rounded-2xl border bg-muted/45 p-5 sm:p-9 md:grid-cols-2 lg:gap-16 lg:p-12">
              <div>
                <h3 className="text-2xl font-semibold text-balance sm:text-3xl">
                  {title}
                </h3>
                <p className="mt-4 max-w-md text-base leading-7 text-muted-foreground">
                  {detail}
                </p>
                <Link
                  prefetch={false}
                  href={href}
                  className="mt-6 inline-flex items-center gap-2 text-base font-semibold text-primary hover:underline"
                >
                  {link}
                  <ArrowRight size={17} />
                </Link>
              </div>
              <figure className="min-w-0 rounded-xl border bg-card p-4 shadow-sm sm:p-7 md:min-h-74">
                <figcaption className="mb-5 border-b pb-3 font-mono text-xs text-muted-foreground">
                  Example / {label}
                </figcaption>
                {example}
              </figure>
            </div>
          </TabsContent>
        ))}
      </Tabs>
    </section>
  )
}
