import { Tabs, TabsList, TabsContent, TabsTrigger } from "@/components/ui/tabs"
import { HeroSurface } from "@/components/marketing/hero-surface"
import { ArrowRight, Braces, GitBranch, Server, Terminal } from "lucide-react"
import Link from "next/link"

import { SiteFooter } from "@/components/site-footer"
import { BluePlanet } from "@/app/diagrams/blue-planet"
import { createPageMetadata } from "@/lib/metadata"

export const metadata = createPageMetadata({
  title: "Documentation",
  description:
    "Get started with Crab Server, use Crab CLI for serverless Git or build with the Rust SDK.",
  path: "/docs",
})

const setups = [
  {
    icon: GitBranch,
    name: "Connect to a team server",
    description: "Clone a repository over HTTPS with Git and Git LFS.",
    href: "/docs/server/git",
  },
  {
    icon: Server,
    name: "Plan a team deployment",
    description: "Choose storage, sign-in and permissions for Crab Server.",
    href: "/docs/server/deployment",
  },
  {
    icon: Terminal,
    name: "Use a bucket directly",
    description: "Set up a serverless Git remote with Crab CLI.",
    href: "/docs/cli/getting-started",
  },
  {
    icon: Braces,
    name: "Build with the Rust SDK",
    description: "Pin a repository snapshot in your application.",
    href: "/docs/sdk/getting-started",
  },
]

const tasks = [
  {
    product: "Crab Server",
    links: [
      ["Create a repository", "server/repositories/create"],
      ["Import Git history", "server/repositories/import"],
      ["Triage issues", "server/collaboration/issues"],
      ["Plan a project", "server/collaboration/projects"],
      ["Open a pull request", "server/collaboration/pull-requests"],
      ["Protect a branch", "server/access/branch-protection"],
      ["Check team access", "server/access/teams"],
      ["Connect CI", "server/automation/pipelines"],
      ["Understand Git LFS, Xet and Cellar", "server/architecture"],
      ["Fetch a model at a revision", "server/models"],
      ["Query a dataset in Data Studio", "server/datasets/sql"],
      ["Review an Iceberg snapshot", "server/tables/snapshots"],
      ["Publish to a package registry", "server/packages"],
      ["Diagnose a rejected push", "server/troubleshooting/pushes"],
    ],
  },
  {
    product: "CLI",
    links: [
      ["Configure a bucket", "cli/getting-started/first-repository"],
      ["Choose storage credentials", "cli/authentication/enterprise-auth"],
      ["Download a single file", "cli/daily-workflow/hydrating-files"],
      ["Mount a remote repository", "cli/virtual-filesystem/fuse-mount"],
      ["Share a cache across CI jobs", "cli/cache-service/quickstart"],
      ["Diagnose a checkout", "cli/diagnostics/health-check"],
    ],
  },
  {
    product: "Rust SDK",
    links: [
      ["Pin the SDK in Cargo", "sdk/getting-started"],
      ["Read a file at a commit", "sdk/remote-repositories"],
      ["Open a managed repository", "sdk/managed-repositories"],
      ["Use local Git and Crab tools", "sdk/local-workflows"],
      ["Handle a failed operation", "sdk/recovery"],
      ["Explore the Rust API", "sdk/api-reference"],
    ],
  },
]

export default function DocsHome() {
  return (
    <>
      <main id="main-content" className="site-page pb-16">
        <HeroSurface variant="split">
          <div className="site-width">
            <section className="grid items-center gap-9 py-9 sm:py-14 lg:grid-cols-[1fr_1.07fr] lg:pt-16">
              <div>
                <p className="flex items-center gap-2.5 text-sm font-semibold">
                  <Server size={18} /> Crab Server
                  <span className="release-label">v2 alpha</span>
                </p>
                <h1 className="site-title">
                  Git on your own
                  <br />
                  object storage.
                </h1>
                <p className="site-intro">
                  Host code, models and datasets for your team. Run a survey
                  locally and merge your first change in Playground.
                </p>
                <div className="site-actions">
                  <Link
                    href="/docs/server/quickstart"
                    prefetch={false}
                    className="site-action"
                  >
                    Try Playground <ArrowRight size={19} />
                  </Link>
                  <Link href="/docs/server/git" prefetch={false}>
                    Connect with Git
                  </Link>
                </div>
              </div>
              <BluePlanet />
            </section>
          </div>
        </HeroSurface>
        <div className="site-width">
          <div className="grid gap-10 pt-12 lg:grid-cols-[1.85fr_1fr] lg:gap-[9%]">
            <section>
              <h2 className="mb-2 text-2xl font-bold tracking-tight">
                Choose your setup
              </h2>
              {setups.map(({ icon: Icon, name, description, href }) => (
                <Link
                  key={href}
                  href={href}
                  prefetch={false}
                  className="group -mx-3 flex items-center gap-4 rounded-lg px-3 py-4 hover:bg-muted hover:text-primary focus-visible:bg-muted"
                >
                  <Icon className="size-5 shrink-0 text-primary" />
                  <div>
                    <h3 className="font-semibold">{name}</h3>
                    <p className="mt-0.5 text-[.925rem] leading-6 text-muted-foreground">
                      {description}
                    </p>
                  </div>
                  <ArrowRight className="ml-auto size-5 shrink-0 text-muted-foreground group-hover:text-primary" />
                </Link>
              ))}
            </section>
            <section className="self-start rounded-card border bg-muted p-6 text-[.925rem] leading-6">
              <h2 className="text-2xl font-bold tracking-tight">
                Release notes
              </h2>
              <h3 className="mt-6 text-base font-bold">
                What’s new in v2 alpha.4
              </h3>
              <p className="my-2.5 text-muted-foreground">
                Follow Git, Data and AI paths across four sample repositories in
                Playground.
              </p>
              <a
                className="text-primary underline underline-offset-4 hover:text-foreground"
                href="https://github.com/crabbuild/crab/releases/tag/v2.0.0-alpha.4"
              >
                Read the alpha release notes ↗
              </a>
              <h3 className="mt-6 text-base font-bold">
                Using the stable CLI?
              </h3>
              <p className="my-2.5 text-muted-foreground">
                Homebrew and the default installers follow the stable release
                channel.
              </p>
              <a
                className="text-primary underline underline-offset-4 hover:text-foreground"
                href="https://github.com/crabbuild/crab/releases/latest"
              >
                Latest stable release ↗
              </a>
            </section>
          </div>
          <section className="mt-12 border-t pt-10">
            <h2 className="text-2xl font-bold">Find a task</h2>
            <Tabs className="mt-5" defaultValue="Crab Server">
              <TabsList
                aria-label="Guide collection"
                className="group-data-horizontal/tabs:h-auto"
              >
                {tasks.map(({ product }) => (
                  <TabsTrigger
                    className="min-h-9 cursor-pointer px-3 sm:px-5 sm:text-sm"
                    key={product}
                    value={product}
                  >
                    {product}
                  </TabsTrigger>
                ))}
              </TabsList>
              {tasks.map(({ product, links }) => (
                <TabsContent
                  key={product}
                  value={product}
                  className="grid gap-x-8 text-base md:grid-cols-2"
                >
                  {links.map(([title, path]) => (
                    <Link
                      key={path}
                      href={`/docs/${path}`}
                      prefetch={false}
                      className="flex items-center justify-between gap-2 border-b py-4 font-medium hover:text-primary"
                    >
                      {title}
                      <ArrowRight className="shrink-0" size={16} />
                    </Link>
                  ))}
                </TabsContent>
              ))}
            </Tabs>
          </section>
        </div>
      </main>
      <SiteFooter docs />
    </>
  )
}
