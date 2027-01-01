import { S3Address } from "@/app/diagrams/s3-address"
import { MergeGates } from "@/app/diagrams/merge-gates"
import {
  ProductComparison,
  ProductDetails,
} from "@/components/marketing/product-comparison"
import { TechnicalSection } from "@/components/marketing/technical-section"
import { HeroSurface } from "@/components/marketing/hero-surface"
import { WorkflowExample } from "@/components/marketing/workflow-example"
import {
  ArrowUpRight,
  MailIcon,
  GitBranch,
  Terminal,
  Database,
  SquareTerminal,
} from "lucide-react"
import Link from "next/link"
import { CrabServerDiagram } from "@/app/diagrams/crab-server"
import { ProductNav } from "@/components/marketing/product-nav"
import {
  ProductPage,
  ProductStory,
  ProductQuestions,
} from "@/components/marketing/product-page"
import { CTASection } from "@/components/marketing/cta-section"
import { IntegrationGrid } from "@/components/integrations/integration-grid"
import { integrations } from "@/lib/integrations"
import { CONTACT_URL } from "@/lib/metadata"
import { productMetadata } from "@/lib/product-pages"

export const metadata = productMetadata("integrations")

const clients = [
  {
    icon: GitBranch,
    title: "Git and Git LFS",
    detail: "Clone and push",
    href: "/docs/server/git",
  },
  {
    icon: Terminal,
    title: "GitHub CLI",
    detail: "Issues and pull requests",
    href: "/docs/server/github-cli",
  },
  {
    icon: SquareTerminal,
    title: "Hugging Face CLI",
    detail: "Optional Hub listener",
    href: "/docs/server/integrations/hugging-face",
  },
  {
    icon: Database,
    title: "Data Studio",
    detail: "SQL in the browser",
    href: "/docs/server/datasets#query-a-commit",
  },
]

export default function IntegrationsPage() {
  return (
    <ProductPage product="integrations">
      <HeroSurface variant="split">
        <section className="site-width grid items-center gap-8 py-10 lg:grid-cols-[1.2fr_1fr] lg:gap-16 lg:py-14">
          <div>
            <p className="release-label">Integrations</p>
            <h1 className="site-title">Connect Git, data tools and CI.</h1>
            <p className="site-intro">
              Clone over HTTPS, review a pull request from the terminal or
              download a model by commit. Choose a Crab Server client to find
              its endpoint and sign-in method.
            </p>
            <div className="mt-8 grid gap-x-6 sm:grid-cols-2">
              {clients.map(({ title, detail, href, icon: Icon }) => (
                <Link
                  key={href}
                  href={href}
                  prefetch={false}
                  className="group flex items-center gap-3 border-t py-5"
                >
                  <Icon size={21} className="shrink-0 text-primary" />
                  <div>
                    <h2 className="font-semibold group-hover:text-primary">
                      {title}
                    </h2>
                    <p className="mt-1 text-sm text-muted-foreground">
                      {detail}
                    </p>
                  </div>
                  <ArrowUpRight
                    className="ml-auto shrink-0 text-muted-foreground group-hover:text-primary"
                    size={16}
                  />
                </Link>
              ))}
            </div>
            <Link
              prefetch={false}
              href="#directory"
              className="mt-4 inline-flex items-center gap-2 font-semibold text-primary hover:underline"
            >
              Browse all {integrations.length} integrations{" "}
              <span aria-hidden="true">↓</span>
            </Link>
          </div>
          <CrabServerDiagram />
        </section>
      </HeroSurface>
      <ProductNav
        links={[
          ["directory", "Directory"],
          ["credentials", "Credentials"],
          ["s3", "S3 keys"],
          ["checks", "CI checks"],
        ]}
      />
      <section id="directory" className="site-width pb-16">
        <div className="mb-7 flex flex-wrap items-end justify-between gap-4 pt-10">
          <div>
            <p className="section-kicker">Integration directory</p>
            <h2 className="section-heading">Storage and developer tools</h2>
            <p className="mt-4 max-w-2xl leading-7 text-muted-foreground">
              Find a client, storage provider or CI tool. Search for a task like
              “hydrate” to see which guides cover it.
            </p>
          </div>
          <Link
            href="/docs/cli/guides"
            prefetch={false}
            className="inline-flex items-center gap-2 text-sm font-semibold text-primary hover:underline"
          >
            Crab CLI guides <ArrowUpRight size={16} />
          </Link>
        </div>
        <IntegrationGrid integrations={integrations} />
      </section>
      <ProductComparison
        id="credentials"
        heading="Match each client to its credential."
        columns={["Client", "Connect to", "Use for private access"]}
        rows={[
          [
            "Git and Git LFS",
            "The repository’s HTTPS clone URL. Match credentials by path.",
            "A repository token as the password, or a read-only deploy token for a checkout job.",
          ],
          [
            "GitHub CLI",
            "The Crab Server host. Check the supported gh commands before moving scripts.",
            "A personal access token with the scopes for your tasks.",
          ],
          [
            "Hugging Face CLI",
            "The optional Hub address in the Code menu.",
            "A personal access token with repo scope in a dedicated shell.",
          ],
          [
            "S3 clients",
            "The optional catalog S3 endpoint your operator provides.",
            "A Crab S3 access key in its own client profile.",
          ],
        ]}
        href="/docs/server/access/credentials"
        action="Choose a credential"
      />
      <TechnicalSection
        heading="Move the checkout into CI."
        description="Give a clean runner an expiring deploy token for one repository. Store it in the CI secret store and use the HTTPS clone URL. Fetch the target commit and pull its LFS files before the build. Verify the checkout ID against the job input."
        href="/docs/server/git#read-only-ci"
        action="Configure a read-only job"
      />
      <div className="border-t bg-muted/30">
        <WorkflowExample
          heading="Review a pull request from your terminal."
          setup="Sign in to the Crab Server host with a personal access token for GitHub CLI. In a clone, list the open pull requests. Replace 42 with the number you want to review."
          title="GitHub CLI · Crab Server"
          code={"gh pr list\ngh pr view 42\ngh pr diff 42"}
          check="Match the target branch and changed files with the browser view. Open Files changed in the browser for line-level suggestions."
          href="/docs/server/github-cli"
          action="Connect GitHub CLI"
        />
      </div>
      <ProductStory
        id="s3"
        reverse
        label="Object clients"
        heading="Address a Git revision with an S3 key."
        href="/docs/server/integrations/s3"
        action="Configure the catalog listener"
        example={<S3Address />}
      >
        <p>
          A data tool can read a Parquet file using an owner, repository,
          revision and path. Choose a nested branch to see how the forward slash
          is encoded, or choose a commit to pin the input.
        </p>
        <p>
          Point the client at the catalog listener. The server keeps its
          underlying bucket credentials private.
        </p>
      </ProductStory>
      <div className="border-y bg-muted/30">
        <WorkflowExample
          heading="Load a dataset with hf."
          setup="In a dedicated shell, set HF_TOKEN from your secret store for a private dataset. Replace the example Hub URL, repository and commit ID before running the command."
          title="Hub listener · Dataset"
          code={
            "export HF_ENDPOINT=https://hf.crab.example.com\nhf download team/survey --repo-type dataset --revision COMMIT_SHA --local-dir survey"
          }
          check="Start with an empty destination. Compare the files with the dataset at the selected commit in Crab. Use a separate environment for the public Hub."
          href="/docs/server/integrations/hugging-face"
          action="Connect the Hub listener"
        />
      </div>
      <ProductStory
        label="Repository webhooks"
        heading="Handle a delivery twice and build once."
        href="/docs/server/automation/webhooks"
        action="Set up a receiver"
        example={
          <ProductDetails
            items={[
              [
                "Verify",
                "Check X-Hub-Signature-256 against the unmodified request body and the signing secret before processing a delivery.",
              ],
              [
                "Route",
                "Use X-Crab-Event to select the handler. For a push, queue work for the commit in the payload.",
              ],
              [
                "Deduplicate",
                "Use X-Crab-Delivery as the job’s unique key. On redelivery, check the existing job before starting more work.",
              ],
            ]}
          />
        }
      >
        <p>
          A build can start successfully even if the receiver’s response gets
          lost. Crab keeps a delivery ID across attempts. Use it to recognize a
          retry, then test the receiver with one failed delivery before
          replaying the rest.
        </p>
      </ProductStory>
      <div className="border-y bg-muted/30">
        <ProductStory
          id="checks"
          reverse
          label="Required checks"
          heading="Tie the green check to the commit."
          href="/docs/server/automation/checks"
          action="Report a CI result"
          example={<MergeGates example="checks" />}
        >
          <p>
            A new push changes the commit your CI system needs to test. Try
            changing the status and check run for the same named context. When
            both exist, the latest of each must pass.
          </p>
          <p>
            For a job that must come from a trusted reporter, require the
            specific CI connection in branch protection.
          </p>
        </ProductStory>
      </div>
      <TechnicalSection
        heading="Running directly against a bucket?"
        description="For a serverless remote, install Crab CLI and the Git helper on the runner. Supply provider credentials or federated access, then hydrate the paths the job needs. This route works independently of the Crab Server listeners."
        href="/remote-services"
        action="Compare storage connections"
      />
      <ProductQuestions
        heading="Which endpoint does my client need?"
        href="/docs/server/access/credentials"
        action="Check the credential guide"
        questions={[
          [
            "Can I use the same token for Git and gh?",
            "A repository token works for Git transport. GitHub CLI needs a personal access token with the documented scopes for your host. Crab Server implements a subset of the GitHub Enterprise API, so check command coverage before adapting scripts.",
          ],
          [
            "Why does hf use a different address?",
            "Hugging Face transfers use an optional Hub listener. Copy its endpoint from the repository’s Code menu or ask the operator. If the listener is disabled, use Git LFS for the checkpoint and its configuration.",
          ],
          [
            "What should a CI job use?",
            "For a read-only Crab Server checkout, use a repository deploy token. For a direct bucket remote, configure Crab CLI with provider access and hydrate only the declared inputs. Package installs use credentials issued by the registry.",
          ],
          [
            "Can I use a normal S3 client?",
            "Ask the operator whether the optional S3 listener is enabled and which bucket mappings it exposes. The Git HTTPS endpoint and the mapped S3 endpoint serve different protocols.",
          ],
        ]}
      />
      <CTASection
        headline="Missing an integration?"
        description="Check the client guides or contact the team to request an integration."
        primaryCTA={{ label: "Read the docs", href: "/docs/server" }}
        secondaryCTA={{
          label: "Contact us",
          href: CONTACT_URL,
          icon: MailIcon,
        }}
      />
    </ProductPage>
  )
}
