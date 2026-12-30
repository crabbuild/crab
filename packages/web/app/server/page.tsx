import { SurveyReview } from "@/app/diagrams/survey-review"
import { GuideChoices } from "@/components/marketing/guide-choices"
import { TechnicalSection } from "@/components/marketing/technical-section"
import { traces } from "@/lib/traces"
import {
  ArrowRight,
  Database,
  GitBranch,
  GitPullRequest,
  KeyRound,
  Server,
  Users,
} from "lucide-react"
import Image from "next/image"
import Link from "next/link"

import { MarketingLayout } from "@/components/marketing-layout"
import { HeroSection } from "@/components/marketing/hero-section"
import { CrabServerDiagram } from "@/app/diagrams/crab-server"
import { createPageMetadata } from "@/lib/metadata"

export const metadata = createPageMetadata({
  title: "Crab Server",
  description:
    "Manage team Git repositories, code review and access to object storage with Crab Server.",
  path: "/server",
})

const workflows = [
  {
    icon: GitBranch,
    title: "Push a checkpoint",
    text: "Clone over HTTPS and track model weights with Git LFS. Your repository permissions cover both code and large files.",
    href: "/docs/server/git",
  },
  {
    icon: GitPullRequest,
    title: "Review a pull request",
    text: "Compare commits and discuss changes in the browser. Use GitHub CLI to open issues, review and merge from the terminal.",
    href: "/docs/server/github-cli",
  },
  {
    icon: Database,
    title: "Query a snapshot",
    text: "Run SQL against Parquet data at a commit in Data Studio. Enable the optional Hub listener for transfers with Hugging Face CLI.",
    href: "/docs/server/datasets",
  },
]

export default function ServerPage() {
  return (
    <MarketingLayout>
      <HeroSection
        label="Crab Server · v2 alpha"
        headline="Give your team a Git server of its own."
        subheadline="Host repositories on your object storage. Your team signs in to work with code, models and datasets. Bucket credentials stay on the server."
        primaryCTA={{
          label: "Try Playground",
          href: "/docs/server/quickstart",
          icon: ArrowRight,
        }}
        secondaryCTA={{ label: "Plan a deployment", href: "#deployment" }}
        diagram={
          <Image
            src="/coast/beacon.webp"
            alt=""
            width={1120}
            height={591}
            loading="eager"
            className="aspect-[1.65] w-full rounded-2xl object-cover"
          />
        }
      />
      <section className="border-y bg-muted/40">
        <div className="site-width grid gap-9 py-12 md:grid-cols-3 lg:gap-14 lg:py-16">
          {workflows.map(({ title, text, icon: Icon, href }) => (
            <Link className="group" prefetch={false} href={href} key={href}>
              <Icon className="mb-4 text-primary" size={26} />
              <h2 className="flex items-center gap-2 text-xl font-bold group-hover:text-primary">
                {title}
                <ArrowRight size={17} className="text-primary" />
              </h2>
              <p className="mt-3 leading-7 text-muted-foreground">{text}</p>
            </Link>
          ))}
        </div>
      </section>
      <section className="site-width grid items-center gap-9 pt-14 lg:grid-cols-[.8fr_1.2fr] lg:gap-16 lg:pt-20">
        <div>
          <p className="section-kicker">Branch protection · Example</p>
          <h2 className="section-heading">
            Catch a missing row before it reaches main.
          </h2>
          <p className="site-intro">
            The survey count changed. Check the proposed rows, restore the
            missing reading and see what it takes to unblock a merge.
          </p>
          <Link
            className="mt-5 inline-flex items-center gap-2 font-semibold text-primary hover:underline"
            href="/blog/reading-a-survey-in-git"
          >
            Read the review <ArrowRight size={16} />
          </Link>
        </div>
        <SurveyReview />
      </section>
      <TechnicalSection
        heading="Keep the review with the change"
        description="Git keeps the files and their history in object storage. Cellar holds issues and reviews for each repository. Select a stage to see how they work together."
        trace={traces.review}
        href="/docs/server/architecture"
        action="See Git and Cellar together"
      />
      <section
        id="deployment"
        className="site-width grid items-center gap-8 py-12 lg:grid-cols-2 lg:gap-12 lg:py-20"
      >
        <div>
          <h2 className="text-3xl font-bold sm:text-4xl">
            Plan a shared service
          </h2>
          <p className="mt-4 leading-7 text-muted-foreground">
            For an enterprise team or a managed Git service, one Rust binary
            serves the web interface, Git traffic and APIs.
          </p>
          <ul className="my-7 grid gap-5">
            <li className="flex gap-4">
              <Server className="mt-1 shrink-0 text-primary" size={20} />
              Connect Amazon S3, Google Cloud Storage or Azure Blob Storage for
              repository data.
            </li>
            <li className="flex gap-4">
              <KeyRound className="mt-1 shrink-0 text-primary" size={20} />
              Set a public HTTPS origin and configure OIDC or GitHub OAuth for
              sign-in.
            </li>
            <li className="flex gap-4">
              <Users className="mt-1 shrink-0 text-primary" size={20} />
              Assign team roles and set review rules for protected branches.
            </li>
          </ul>
          <Link
            className="site-action"
            prefetch={false}
            href="/docs/server/deployment"
          >
            Read the deployment guide <ArrowRight size={17} />
          </Link>
        </div>
        <CrabServerDiagram />
        <p className="border-l-2 border-primary pl-5 leading-7 text-muted-foreground lg:col-span-2">
          <strong className="text-foreground">Evaluating the alpha?</strong> Use
          only local test data in Playground. Production use still requires{" "}
          <a
            href="https://github.com/crabbuild/crab/blob/main/crates/crab-server/CELLAR.md"
            className="text-primary underline underline-offset-4"
          >
            Cellar qualification
          </a>
          . For direct access to an existing bucket, see{" "}
          <Link
            href="/cli"
            className="text-primary underline underline-offset-4"
          >
            Crab CLI
          </Link>
          .
        </p>
      </section>
      <GuideChoices
        heading="Build on the same repository"
        choices={[
          {
            title: "Model evaluation",
            detail:
              "Keep a card and weights together. Fetch the reviewed checkpoint by commit.",
            href: "/models",
          },
          {
            title: "Data exploration",
            detail:
              "Compare table snapshots at a pinned revision and query a retained version.",
            href: "/tables",
          },
          {
            title: "Package delivery",
            detail:
              "Give the build an organization registry and verify the bytes after download.",
            href: "/packages",
          },
        ]}
      />
    </MarketingLayout>
  )
}
