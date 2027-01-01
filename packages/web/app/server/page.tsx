import { SearchExample } from "@/app/diagrams/code-search"
import { GitAccess } from "@/app/diagrams/git-access"
import {
  ProductComparison,
  ProductDetails,
} from "@/components/marketing/product-comparison"
import { WorkflowExample } from "@/components/marketing/workflow-example"
import { SurveyReview } from "@/app/diagrams/survey-review"
import { GuideChoices } from "@/components/marketing/guide-choices"
import { CTASection } from "@/components/marketing/cta-section"
import { MergeGates } from "@/app/diagrams/merge-gates"
import {
  ArrowRight,
  Database,
  GitBranch,
  GitPullRequest,
  KeyRound,
  Server,
  Users,
} from "lucide-react"
import Link from "next/link"
import { ProductNav } from "@/components/marketing/product-nav"
import {
  ProductPage,
  ProductQuestions,
  ProductHighlights,
  ProductStory,
} from "@/components/marketing/product-page"
import { HeroSection } from "@/components/marketing/hero-section"
import { CrabServerDiagram } from "@/app/diagrams/crab-server"
import { productMetadata } from "@/lib/product-pages"

export const metadata = productMetadata("server")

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
    <ProductPage product="server">
      <HeroSection
        label="Crab Server · v2 alpha"
        headline="Host Git on your own object storage."
        subheadline="Bring code, model weights and datasets into one pull request. Developers use Git and Git LFS over HTTPS. Your team controls the bucket, sign-in and merge rules."
        primaryCTA={{
          label: "Try Playground",
          href: "/playground",
          icon: ArrowRight,
        }}
        secondaryCTA={{ label: "Plan a deployment", href: "#deployment" }}
        diagram={<SurveyReview showChanges />}
      />
      <ProductNav
        links={[
          ["review", "Review"],
          ["migration", "Migration"],
          ["permissions", "Access"],
          ["deployment", "Deployment"],
        ]}
      />
      <ProductHighlights label="Repository workflows" features={workflows} />
      <ProductStory
        id="review"
        label="Branch protection · Example"
        heading="Check the revision you’re about to merge."
        href="/docs/server/access/branch-protection"
        action="Set up branch protection"
        example={<MergeGates example="protection" />}
      >
        <p>
          Open <strong className="text-foreground">Inspect changed rows</strong>{" "}
          in the example above. A teammate fixed Reef’s count, but also removed
          six sightings at Lagoon. Restore the row to pass the check.
        </p>
        <p>
          A passing check is only one requirement. Try removing an approval or
          marking the branch out of date. Each rule protects a different part of
          the review.
        </p>
        <Link
          href="/blog/reading-a-survey-in-git"
          className="text-sm font-semibold text-primary hover:underline"
        >
          Read the survey case study →
        </Link>
      </ProductStory>
      <ProductComparison
        id="migration"
        heading="What comes with an imported repository?"
        columns={["Source", "Crab imports", "Before switching over"]}
        rows={[
          [
            "Git history",
            "Branches and tags with their reachable commits.",
            "Compare ref names and commit IDs. Plan separately for Git notes and provider pull request refs.",
          ],
          [
            "Git LFS",
            "The objects behind the pointers, with size and SHA-256 checks before publishing refs.",
            "Make sure the source credentials can also read the LFS endpoint.",
          ],
          [
            "GitHub.com",
            "An optional follow-up job brings over issues and pull requests.",
            "Review the job results, then set up team access and branch rules on Crab.",
          ],
        ]}
        href="/docs/server/repositories/import"
        action="Plan your import"
      />
      <WorkflowExample
        heading="Check both ends of the migration."
        setup="In a fresh clone of the imported repository, list the default branch and advertised refs. Compare them with the source, then check the LFS files for the current checkout."
        title="Imported repository"
        code={
          "git ls-remote --symref origin HEAD\ngit ls-remote --heads --tags origin\ngit lfs pull\ngit lfs fsck"
        }
        check="A matching branch tip verifies the Git commit. The LFS check also reads the local objects and verifies their contents."
        href="/docs/server/git"
        action="Clone with Git LFS"
      />
      <div className="border-y bg-muted/25">
        <ProductStory
          reverse
          label="Code search"
          heading="Find the implementation behind a change."
          example={<SearchExample />}
          href="/docs/server/repositories/search"
          action="See the search syntax"
        >
          <p>
            Reviewing a change to retry behavior? Search for the term across the
            repository, then narrow the results to Rust files under the source
            directory.
          </p>
          <p>
            Toggle the filters to see which matches disappear. Copy the
            resulting query to try it in your own repository.
          </p>
        </ProductStory>
      </div>
      <ProductStory
        id="permissions"
        label="Repository access"
        heading="Give a build just enough access."
        example={<GitAccess />}
        href="/docs/server/access/teams"
        action="Compare team roles"
      >
        <p>
          A developer who can push code may also run a job that only needs to
          clone it. Give the job a read-only token and keep the developer’s role
          intact.
        </p>
        <p>
          Try switching to a write token, then reducing the role to Read. The
          server checks both before it accepts a push. Protected branches add
          their own rules.
        </p>
      </ProductStory>
      <div className="border-y bg-muted/35">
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
                Connect Amazon S3, Google Cloud Storage or Azure Blob Storage
                for repository data.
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
            <strong className="text-foreground">Evaluating the alpha?</strong>{" "}
            Use only local test data in Playground. Production use still
            requires{" "}
            <a
              href="https://github.com/crabbuild/crab/blob/main/server/CELLAR.md"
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
      </div>
      <ProductStory
        label="Recovery rehearsal"
        heading="Can you restore last month’s release?"
        href="/docs/server/operations/recovery"
        action="Run an isolated restore"
        example={
          <ProductDetails
            items={[
              [
                "History",
                "Compare the restored refs with a saved inventory. Check an older release as well as the default branch.",
              ],
              [
                "Large files",
                "Fetch the old checkpoint in a clean clone. Match its size and digest against the release record.",
              ],
              [
                "Team state",
                "Open the original review, check its author and decision, then verify that a reader can fetch but cannot push.",
              ],
            ]}
          />
        }
      >
        <p>
          Keep Git objects, large file content and Cellar’s collaboration state
          at a consistent recovery point. Rehearse in isolation before a team
          relies on the service.
        </p>
      </ProductStory>
      <ProductQuestions
        heading="What changes for your team?"
        href="/docs/server/architecture"
        action="See how Git and Cellar work together"
        questions={[
          [
            "Does every developer need a cloud account?",
            "The server connects to object storage. Team members use their Crab account and repository permissions for HTTPS access. An independent Crab CLI remote is a different setup where each client reaches storage directly.",
          ],
          [
            "Which existing clients can we keep?",
            "Use Git and Git LFS for the repository. GitHub CLI supports selected issue, repository and pull request commands. For Hugging Face transfers, an operator can enable the optional Hub listener and share its endpoint.",
          ],
          [
            "Where do reviews and issues live?",
            "Crab stores Git history and file content in object storage. Cellar manages collaboration state, including issues and reviews. Include both in a recovery rehearsal so a restored repository also has its review history.",
          ],
          [
            "How should we test a rollout?",
            "Start with a private test repository. Have a reader clone it, a writer push a feature branch and a second account review the change. Test a failed check and a passing one before extending the rule to more teams.",
          ],
        ]}
      />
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
      <CTASection
        headline="Try a review on your machine."
        description="Run the local demo with sample data, then plan a team service with your own storage and identity provider."
        primaryCTA={{ href: "/playground", label: "Launch Playground" }}
        secondaryCTA={{
          href: "/docs/server/deployment",
          label: "Plan a deployment",
        }}
      />
    </ProductPage>
  )
}
