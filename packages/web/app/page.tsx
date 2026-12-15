import {
  ArrowRight,
  BookOpen,
  Database,
  GitBranch,
  GitPullRequest,
  Server,
  Terminal,
} from "lucide-react"
import Link from "next/link"

import { MarketingLayout } from "@/components/marketing-layout"
import { CrabServerDiagram } from "./diagrams/crab-server"

const workflows = [
  {
    icon: GitBranch,
    title: "Push code and models",
    description:
      "Clone over HTTPS with Git. Track checkpoints and large binaries with Git LFS using the same repository permissions.",
    href: "/docs/server/git",
    link: "Connect with Git",
  },
  {
    icon: GitPullRequest,
    title: "Review changes",
    description:
      "Open issues, review pull requests and merge changes from the browser or the GitHub CLI (gh).",
    href: "/docs/server/github-cli",
    link: "Set up gh",
  },
  {
    icon: Database,
    title: "Explore datasets",
    description:
      "Transfer models and datasets with the Hugging Face CLI (hf) on enabled servers. Query a specific commit with SQL in Data Studio.",
    href: "/docs/server/datasets",
    link: "Work with datasets",
  },
]

export default function HomePage() {
  return (
    <MarketingLayout>
      <section className="mx-auto grid max-w-7xl items-center gap-6 px-6 pt-12 pb-10 lg:grid-cols-2 lg:px-8 lg:py-24">
        <div>
          <p className="flex items-center gap-2 font-semibold text-sky-700 dark:text-sky-400">
            <Server size={20} /> Crab Server
          </p>
          <h1 className="mt-5 text-[clamp(2.1rem,10.75vw,3.8rem)] leading-[1.04] font-bold tracking-[-.055em] text-balance lg:text-[clamp(2.65rem,5.35vw,4.4rem)]">
            Git hosting on
            <br />
            your own storage.
          </h1>
          <p className="mt-6 max-w-lg text-lg leading-relaxed text-muted-foreground">
            Give your team one place to version code, models and datasets.
            Developers use Git, Git LFS and GitHub CLI. Crab Server manages
            access and keeps bucket credentials off their machines.
          </p>
          <div className="mt-8 flex flex-wrap gap-3 text-sm font-semibold max-[355px]:[&>a]:w-full max-[355px]:[&>a]:justify-center max-sm:[&>a]:px-3">
            <Link
              href="/docs/server/quickstart"
              className="inline-flex items-center gap-2 rounded-lg bg-sky-700 px-5 py-3 text-white hover:bg-sky-800 dark:bg-sky-400 dark:text-slate-950 dark:hover:bg-sky-300"
            >
              Try Crab Server <ArrowRight size={16} />
            </Link>
            <Link
              href="/docs/server"
              className="inline-flex items-center gap-2 rounded-lg border bg-background px-5 py-3 hover:bg-muted"
            >
              <BookOpen size={16} /> Server docs
            </Link>
          </div>
          <p className="mt-6 text-sm text-muted-foreground">
            Prefer serverless Git?{" "}
            <Link
              href="/cli"
              className="font-medium text-foreground underline underline-offset-4 hover:text-sky-600"
            >
              Explore Crab CLI
            </Link>
          </p>
        </div>
        <div className="mx-auto w-full max-w-xl">
          <CrabServerDiagram />
        </div>
      </section>

      <section className="border-y bg-muted/30">
        <div className="mx-auto max-w-7xl px-6 py-16 lg:px-8 lg:py-20">
          <h2 className="text-3xl font-semibold tracking-tight sm:text-4xl">
            Work with tools you already use
          </h2>
          <div className="mt-10 grid gap-10 md:grid-cols-3">
            {workflows.map(({ icon: Icon, title, description, href, link }) => (
              <div key={href} className="flex flex-col items-start">
                <Icon className="text-sky-700 dark:text-sky-400" />
                <h3 className="mt-4 text-xl font-semibold tracking-tight">
                  {title}
                </h3>
                <p className="mt-2 mb-5 leading-7 text-muted-foreground">
                  {description}
                </p>
                <Link
                  href={href}
                  className="mt-auto inline-flex items-center gap-2 text-sm font-semibold text-sky-700 hover:underline dark:text-sky-400"
                >
                  {link} <ArrowRight size={16} />
                </Link>
              </div>
            ))}
          </div>
        </div>
      </section>

      <section className="mx-auto max-w-7xl px-6 py-16 lg:px-8 lg:py-24">
        <div className="grid gap-6 lg:grid-cols-2">
          <h2 className="max-w-md text-3xl font-semibold tracking-tight text-balance sm:text-4xl">
            Run Git for an enterprise team or a managed service
          </h2>
          <div>
            <p className="leading-7 text-muted-foreground">
              Connect Crab Server to Amazon S3, Google Cloud Storage or Azure
              Blob Storage. Use your identity provider for sign-in, grant access
              by team and set review rules for protected branches. One Rust
              binary serves the web interface, Git traffic and APIs.
            </p>
            <Link
              href="/docs/server/deployment"
              className="mt-5 inline-flex items-center gap-2 font-semibold text-sky-700 hover:underline dark:text-sky-400"
            >
              Plan a deployment <ArrowRight size={16} />
            </Link>
          </div>
        </div>
        <div className="mt-16 grid items-center gap-6 rounded-2xl bg-slate-950 p-7 text-white sm:p-10 lg:grid-cols-2 dark:border">
          <div>
            <h2 className="flex items-center gap-3 text-2xl font-semibold tracking-tight">
              <Terminal /> Serverless Git with Crab CLI
            </h2>
            <p className="mt-3 max-w-md leading-7 text-slate-300">
              Already have bucket access? Install the standalone Git remote
              helper to push and pull directly from object storage without
              running a server.
            </p>
            <Link
              href="/docs/cli/getting-started"
              className="mt-5 inline-flex items-center gap-2 font-semibold text-sky-300 hover:underline"
            >
              Get started with Crab CLI <ArrowRight size={16} />
            </Link>
          </div>
          <pre className="overflow-x-auto text-sm leading-8 sm:text-base">
            <code>
              <span className="text-sky-300">crab</span> configure
              s3://my-bucket/models{"\n"}
              <span className="text-sky-300">crab</span> ship . -m &quot;Initial
              commit&quot;
            </code>
          </pre>
        </div>
      </section>
    </MarketingLayout>
  )
}
