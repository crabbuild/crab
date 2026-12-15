import {
  ArrowRight,
  BookOpen,
  Bug,
  Server,
  GitBranch,
  Database,
  GitPullRequest,
  CloudCog,
  FolderSync,
  Rocket,
  Terminal,
  Braces,
  Workflow,
} from "lucide-react"
import Link from "next/link"

import { MarketingLayout } from "@/components/marketing-layout"
import { DocsCategoryCard } from "@/components/docs/docs-category-card"
import { createPageMetadata } from "@/lib/metadata"

export const metadata = createPageMetadata({
  title: "Documentation",
  description:
    "Get started with Crab Server, use Crab CLI for serverless Git or build with the Rust SDK.",
  path: "/docs",
})

const serverCategories = [
  {
    icon: BookOpen,
    name: "Crab Server overview",
    description: "Choose a client or plan how to host your own repositories.",
    href: "/docs/server",
  },
  {
    icon: Rocket,
    name: "Local quickstart",
    description:
      "Start Crab Server with Docker Compose and push your first commit.",
    href: "/docs/server/quickstart",
  },
  {
    icon: GitBranch,
    name: "Git and Git LFS",
    description:
      "Connect to your team’s server and push large files over HTTPS.",
    href: "/docs/server/git",
  },
  {
    icon: GitPullRequest,
    name: "GitHub CLI",
    description: "Sign in with gh and manage issues and pull requests.",
    href: "/docs/server/github-cli",
  },
  {
    icon: Database,
    name: "Data Studio and Hugging Face",
    description:
      "Connect with hf and query a pinned commit with SQL in Data Studio.",
    href: "/docs/server/datasets",
  },
  {
    icon: CloudCog,
    name: "Team deployment",
    description:
      "Plan storage, sign-in and permissions for a shared Git service.",
    href: "/docs/server/deployment",
  },
]

const cliCategories = [
  {
    icon: Rocket,
    name: "Getting Started",
    description:
      "Install Crab CLI, create your first repository, and push to cloud storage.",
    href: "/docs/cli/getting-started",
  },
  {
    icon: FolderSync,
    name: "Daily Workflow",
    description:
      "Add, push, hydrate, dehydrate — the commands you use every day.",
    href: "/docs/cli/daily-workflow",
  },
  {
    icon: BookOpen,
    name: "Guides",
    description:
      "Migrate from LFS/DVC, CI/CD integration, and sharing repositories.",
    href: "/docs/cli/guides",
  },
  {
    icon: CloudCog,
    name: "Managed Service Preview",
    description: "Preview the planned hosted repository workflow for Crab CLI.",
    href: "/docs/cli/managed-service",
  },
  {
    icon: Workflow,
    name: "Automation",
    description: "Scripting, CI pipelines, and workflow automation with Crab.",
    href: "/docs/cli/automation",
  },
  {
    icon: Bug,
    name: "Diagnostics",
    description:
      "Health checks, troubleshooting, and debugging Crab operations.",
    href: "/docs/cli/diagnostics",
  },
]

const sdkCategories = [
  {
    icon: Rocket,
    name: "SDK quickstart",
    description: "Configure a client and read a pinned repository snapshot.",
    href: "/docs/sdk/getting-started",
  },
  {
    icon: FolderSync,
    name: "Local workflows",
    description:
      "Clone, edit, integrate, and publish from a working directory.",
    href: "/docs/sdk/local-workflows",
  },
  {
    icon: Workflow,
    name: "Recovery",
    description:
      "Persist mutation identities and reconcile uncertain outcomes.",
    href: "/docs/sdk/recovery",
  },
]

const products = [
  {
    icon: Server,
    name: "Crab Server",
    href: "/docs/server",
    categories: serverCategories,
  },
  {
    icon: Terminal,
    name: "Crab CLI",
    href: "/docs/cli/getting-started",
    categories: cliCategories,
  },
  {
    icon: Braces,
    name: "Rust SDK",
    href: "/docs/sdk/getting-started",
    categories: sdkCategories,
  },
]

export default function DocsLandingPage() {
  return (
    <MarketingLayout>
      <div className="mx-auto max-w-6xl space-y-16 px-6 py-16 md:py-24">
        <header>
          <h1 className="text-4xl font-bold tracking-tight md:text-5xl">
            Crab documentation
          </h1>
          <p className="mt-4 max-w-2xl text-lg leading-8 text-muted-foreground">
            Use Crab Server to host Git repositories for your team. Choose Crab
            CLI for serverless Git with direct bucket access, or integrate
            repository workflows with the Rust SDK.
          </p>
        </header>
        {products.map(({ name, icon: Icon, href, categories }) => (
          <section key={name}>
            <h2 className="mb-6 text-2xl font-semibold tracking-tight">
              <Link
                href={href}
                className="inline-flex items-center gap-3 hover:text-primary"
              >
                <Icon className="size-6 text-primary" />
                {name}
                <ArrowRight className="size-5" />
              </Link>
            </h2>
            <div className="grid gap-5 sm:grid-cols-2 lg:grid-cols-3">
              {categories.map((category) => (
                <DocsCategoryCard key={category.href} {...category} />
              ))}
            </div>
          </section>
        ))}
      </div>
    </MarketingLayout>
  )
}
