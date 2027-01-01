import { WorkingTree } from "@/app/diagrams/working-tree"
import {
  ProductComparison,
  ProductDetails,
} from "@/components/marketing/product-comparison"
import { WorkflowExample } from "@/components/marketing/workflow-example"
import { TechnicalSection } from "@/components/marketing/technical-section"
import { ArrowRight } from "lucide-react"
import { HydrateFiles } from "@/components/marketing/hydrate-files"
import { ProductNav } from "@/components/marketing/product-nav"
import {
  ProductPage,
  ProductQuestions,
  ProductStory,
} from "@/components/marketing/product-page"
import { HeroSection } from "@/components/marketing/hero-section"
import { GuideChoices } from "@/components/marketing/guide-choices"
import { CTASection } from "@/components/marketing/cta-section"
import Link from "next/link"
import { InstallTabs } from "@/components/marketing/install-tabs"
import { TransferLab } from "@/app/diagrams/transfer-lab"
import { InteractiveCliSandbox } from "@/components/marketing/interactive-cli-sandbox"
import { productMetadata } from "@/lib/product-pages"

export const metadata = productMetadata("cli")

export default function CliPage() {
  return (
    <ProductPage product="cli">
      <HeroSection
        label="Crab CLI"
        headline="Use object storage as a Git remote."
        subheadline="Push large files directly to Amazon S3, Google Cloud Storage or Azure Blob Storage. Crab CLI runs alongside Git on your machine, with no repository server to operate."
        primaryCTA={{
          label: "Set up a repository",
          href: "/docs/cli/getting-started/first-repository",
          icon: ArrowRight,
        }}
        secondaryCTA={{
          label: "Build a hydrate command",
          href: "#hydrate",
        }}
        diagram={<InstallTabs />}
      />
      <ProductNav
        links={[
          ["hydrate", "Downloads"],
          ["commands", "Commands"],
          ["transfer", "Transfers"],
          ["cleanup", "Disk space"],
        ]}
      />
      <div className="border-y bg-muted/40">
        <div className="site-width flex flex-wrap items-center justify-between gap-3 py-6">
          <p>
            Already have a team server? Use Git and Git LFS with your repository
            URL.
          </p>
          <Link
            href="/docs/server/git"
            prefetch={false}
            className="inline-flex items-center gap-2 text-sm font-semibold text-primary hover:underline"
          >
            Connect to Crab Server <ArrowRight size={16} />
          </Link>
        </div>
      </div>

      <ProductStory
        id="hydrate"
        label="Selective downloads · Example"
        heading="Check out the project. Load one model."
        href="/docs/cli/daily-workflow/hydrating-files"
        action="Read the hydration guide"
        example={<HydrateFiles />}
      >
        <p>
          A test job only needs <code>models/v2.bin</code>. Start with a lazy
          checkout and leave the other 36 GiB as pointers. Add a baseline to
          compare two models and watch the command change.
        </p>
        <p>
          Crab reconstructs and verifies each selected file. The estimate covers
          the working tree content, excluding Git history, pointers and local
          caches. Use paths from your own checkout when running the command.
        </p>
      </ProductStory>
      <ProductComparison
        id="checkout"
        heading="How much of the repository do you need?"
        columns={["Workload", "Choose", "What your tool sees"]}
        rows={[
          [
            "Offline training",
            "Hydrate the complete set of training inputs before going offline.",
            "Ordinary local files. Budget disk space for each expanded file and test a read before disconnecting.",
          ],
          [
            "CI evaluation",
            "Start lazy and hydrate a manifest for the job.",
            "Selected inputs hold verified bytes. Other tracked large files stay as small pointers.",
          ],
          [
            "Exploration",
            "Mount a revision read-only with a supported filesystem driver.",
            "Applications open regular paths. Reading a range can fetch just the required content and reuse the local cache.",
          ],
        ]}
        href="/docs/cli/virtual-filesystem"
        action="Check mount requirements"
      />
      <div id="commands" className="border-t">
        <InteractiveCliSandbox />
      </div>
      <div className="border-t bg-muted/30">
        <ProductStory
          reverse
          label="Concurrent edits"
          heading="Take turns on files Git can’t merge."
          href="/docs/cli/daily-workflow/file-locking"
          action="See how locks work"
          example={
            <ProductDetails
              items={[
                [
                  "Reserve",
                  "Run crab lock models/character.fbx before opening the scene in your editor.",
                ],
                [
                  "Publish",
                  "Stage the edited file, commit the pointer and push while you still hold the lock.",
                ],
                [
                  "Hand off",
                  "After the push succeeds, run crab unlock models/character.fbx. The next editor can fetch your version.",
                ],
              ]}
            />
          }
        >
          <p>
            Two artists can both edit a local scene. A shared lock tells them
            who is working on it and blocks conflicting pushes through Crab. The
            lock record lives alongside the remote data in your bucket.
          </p>
        </ProductStory>
      </div>
      <WorkflowExample
        heading="Check what you’re committing."
        setup="After tracking and adding models/checkpoint.safetensors with Crab, inspect both staging areas. Git holds the pointer. Crab holds the chunks that will back it."
        code={
          "crab staging verify\ngit show :models/checkpoint.safetensors\ngit status --short"
        }
        title="Before git commit"
        check="Look for a clean verification and a small pointer in the index. If verification fails, reset the affected paths with crab reset and stage them again before committing."
        href="/docs/cli/daily-workflow/adding-files"
        action="Inspect a staged file"
      />
      <TransferLab />
      <ProductStory
        id="cleanup"
        label="Working tree · Estimate"
        heading="Clear space after an experiment."
        href="/docs/cli/daily-workflow/dehydrating-files"
        action="Review cleanup behavior"
        example={<WorkingTree />}
      >
        <p>
          Assume three files are hydrated and already published. Toggle a local
          edit or keep a baseline in the <code>always</code> prefetch profile.
          Crab skips modified and protected files during normal cleanup.
        </p>
        <p>
          Clean files return to pointers. The estimate excludes pointer sizes
          and caches. You can hydrate the published versions again for the next
          run.
        </p>
      </ProductStory>
      <div className="border-t bg-muted/30">
        <TechnicalSection
          heading="Prove a clean machine can read the result."
          description="Clone on a second machine with the CLI and helper installed. Check out the same commit, hydrate the checkpoint and compare its digest with your original. This tests the remote copy independently of the writer’s local staging data."
          href="/docs/cli/getting-started/first-repository"
          action="Verify your first repository"
        />
      </div>
      <GuideChoices
        heading="Connect the tools around your remote"
        choices={[
          {
            title: "Storage",
            detail:
              "Choose the provider URL, check the prefix and follow a push through the Git remote helper.",
            href: "/remote-services",
          },
          {
            title: "Authentication",
            detail:
              "Choose how developers and CI jobs get the storage permissions they need.",
            href: "/auth",
          },
          {
            title: "Shared cache",
            detail:
              "Keep frequently requested objects near the workers that read them.",
            href: "/cache",
          },
        ]}
      />
      <ProductQuestions
        heading="Plan your first direct remote."
        href="/docs/cli/getting-started/installation"
        action="Install the CLI and Git helper"
        questions={[
          [
            "What does Crab add to Git?",
            "The remote helper connects Git to object storage. The filter replaces tracked large files with small pointers in Git and reconstructs the content when you need it. Install the CLI and helper on each machine that works directly with the bucket.",
          ],
          [
            "Do I need to create a bucket first?",
            "Yes. Choose an existing bucket or container and an unused repository prefix. Preview the remote with the dry run in Setup. Once configured, run crab doctor and check provider access before your first push.",
          ],
          [
            "Can two jobs download different parts of the same commit?",
            "Yes. Specify paths, globs or a manifest for each job. A training run can hydrate a whole split while an evaluation job reads just its checkpoint and fixtures. Both can record the same Git commit.",
          ],
          [
            "Should I use Crab Server instead?",
            "Choose Crab Server if your team wants pull requests, repository roles and HTTPS access without distributing bucket credentials. Use the standalone CLI when your clients should connect to storage directly.",
          ],
        ]}
      />
      <CTASection
        headline="Verify your first push."
        description="Follow a file from your working tree to the bucket, then check the bytes from another checkout."
        primaryCTA={{
          label: "Open the walkthrough",
          href: "/library/first-crab-push",
        }}
        secondaryCTA={{
          label: "Read the CLI docs",
          href: "/docs/cli/getting-started",
        }}
      />
    </ProductPage>
  )
}
