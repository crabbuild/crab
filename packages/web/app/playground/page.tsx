import { FieldClassifier } from "@/app/diagrams/field-classifier"
import { MergeHistory } from "@/app/diagrams/merge-history"
import {
  ProductComparison,
  ProductDetails,
} from "@/components/marketing/product-comparison"
import { WorkflowExample } from "@/components/marketing/workflow-example"
import { TechnicalSection } from "@/components/marketing/technical-section"
import { ArrowRight, Boxes, Database, GitPullRequest } from "lucide-react"
import { PlaygroundSurvey } from "@/app/diagrams/playground-survey"
import { CTASection } from "@/components/marketing/cta-section"
import { HeroSection } from "@/components/marketing/hero-section"
import { PlaygroundCommand } from "@/components/marketing/playground-start"
import { ProductNav } from "@/components/marketing/product-nav"
import {
  ProductHighlights,
  ProductPage,
  ProductQuestions,
  ProductStory,
} from "@/components/marketing/product-page"
import { productMetadata, productPages } from "@/lib/product-pages"

export const metadata = productMetadata("playground")

export default function PlaygroundPage() {
  return (
    <ProductPage product="playground">
      <HeroSection
        label="Crab Playground · Local demo"
        headline={productPages.playground.headline}
        subheadline="Run Crab Server with one Docker Compose command. Explore four sample repositories, query a survey and merge a change in your browser. No cloud account required."
        primaryCTA={{
          label: "Start Playground",
          href: "#start",
          icon: ArrowRight,
        }}
        secondaryCTA={{
          label: "See the walkthrough",
          href: "/docs/server/quickstart",
        }}
        diagram={<PlaygroundSurvey />}
      />
      <ProductNav
        links={[
          ["start", "Setup"],
          ["samples", "Sample projects"],
          ["review", "First merge"],
          ["classifier", "Classifier"],
        ]}
      />
      <ProductStory
        id="start"
        label="Docker Compose · v5.8.1+"
        heading="Start with a local repository."
        href="/docs/server/quickstart#start-the-demo"
        action="Check setup and port options"
        example={
          <div>
            <PlaygroundCommand />
            <p className="text-sm leading-6 text-muted-foreground">
              Once the service is ready, open{" "}
              <a
                href="http://127.0.0.1:8788/"
                className="font-semibold text-primary underline underline-offset-4"
              >
                127.0.0.1:8788
              </a>{" "}
              on the machine running Docker. The dashboard shows your
              walkthrough.
            </p>
          </div>
        }
      >
        <p>
          Set Docker to Linux containers on AMD64 or ARM64. Run the command in
          an empty directory. Compose starts the server, sample projects and
          local RustFS storage.
        </p>
        <p>
          <strong className="text-foreground">Use local test data only.</strong>{" "}
          Playground trusts local requests. Keep it private and use a team
          deployment for shared work.
        </p>
      </ProductStory>
      <ProductHighlights
        label="Playground walkthroughs"
        features={[
          {
            icon: GitPullRequest,
            title: "Git · 5 minutes",
            text: "Turn an observation into an issue. Review the sample CSV, merge the pull request and publish a README in a repository of your own.",
            href: "/docs/server/quickstart#follow-the-git-walkthrough",
          },
          {
            icon: Database,
            title: "Data · 10 minutes",
            text: "Trace a chart back to the survey. Compare morning readings with the full day to explain why the same site shows two different counts.",
            href: "/blog/reading-a-survey-in-git",
          },
          {
            icon: Boxes,
            title: "AI · 15 minutes",
            text: "Test a rule, inspect the weights and compare predictions on 1,000 cases. Check which model got more cases right on the same inputs.",
            href: "/models#example",
          },
        ]}
      />
      <div className="site-width py-6 text-sm leading-6 text-muted-foreground">
        The Blue Planet data and AI paths need alpha.4 or newer with fresh
        samples. Check your version in <strong>Playground settings</strong>. On
        alpha.3, use the Git walkthrough.
      </div>
      <ProductComparison
        id="samples"
        heading="Four sample projects to explore."
        columns={["Repository", "Open", "What to look for"]}
        rows={[
          [
            "crab/hello",
            "observations.csv on the sample branch",
            "The morning count that the original file missed.",
          ],
          [
            "crab/datasets",
            "survey.parquet in Data Studio",
            "Two readings per site. Group them to recover the daily totals.",
          ],
          [
            "crab/gallery",
            "Both versions of sightings.svg",
            "The chart grows when evening sightings enter the picture.",
          ],
          [
            "crab/models",
            "classifier.safetensors and evaluate.py",
            "A second experiment with shell and claw measurements from the expedition dataset.",
          ],
        ]}
        href="/docs/server/quickstart#choose-a-path"
        action="Choose a walkthrough"
      />
      <WorkflowExample
        heading="Which site had the most sightings?"
        setup="Choose Open survey on the dashboard. Run this query in Data Studio, then record the busiest site in a new issue. Include the query so a reviewer can check your result."
        title="survey.parquet · SQL"
        code={
          "SELECT site, SUM(sightings) AS total\nFROM data\nGROUP BY site\nORDER BY total DESC"
        }
        check="Harbour leads with 20 sightings, followed by Reef with 18 and Lagoon with 10. Counting rows would give a three-way tie."
        href="/docs/server/datasets/sql"
        action="Explore the SQL workbench"
      />
      <div className="border-y bg-muted/30">
        <ProductStory
          reverse
          id="review"
          label="First pull request"
          heading="Why does the patch say four?"
          href="/docs/server/quickstart#follow-the-git-walkthrough"
          action="Follow the merge walkthrough"
          example={<MergeHistory />}
        >
          <p>
            Choose <strong>Compare sample</strong> in the walkthrough. The added
            row, <code>Lagoon,4</code>, covers the morning. The evening accounts
            for the other six.
          </p>
          <p>
            Try the different merge methods in this example history. Then open
            and merge the real sample pull request in Playground. Choose{" "}
            <strong>See merged CSV</strong> to verify the row on main.
          </p>
        </ProductStory>
      </div>
      <TechnicalSection
        heading="Make a change of your own."
        description="Choose Start with README, name your project and create the repository. Edit the README on a new branch, propose the change and merge it. Refresh main to see the new text and check the dashboard for your Contributor badge."
        href="/docs/server/quickstart#publish-your-first-commit"
        action="Publish a first commit"
      />
      <div className="border-y bg-muted/30">
        <ProductStory
          label="Data path · Expedition"
          heading="Find the missing temperatures."
          href="/datasets"
          action="Explore dataset quality"
          example={
            <ProductDetails
              items={[
                [
                  "Train",
                  "80 missing out of 8,000 readings. Check temperature_c for nulls in the training split.",
                ],
                [
                  "Validation",
                  "10 missing out of 1,000. The count is smaller, but the share is still 1%.",
                ],
                [
                  "Test",
                  "10 missing out of 1,000. The classifier uses shell and claw measurements, so every test case still has both inputs.",
                ],
              ]}
            />
          }
        >
          <p>
            Switch to the expedition configuration in crab/datasets. Its 10,000
            records include an empty temperature every hundredth row. Compare
            the share of missing values across splits before deciding whether to
            drop a row.
          </p>
        </ProductStory>
      </div>
      <ProductStory
        reverse
        id="classifier"
        label="AI path · Live prediction"
        heading="Where do the two models disagree?"
        href="/models"
        action="Review a checkpoint"
        example={<FieldClassifier />}
      >
        <p>
          Move the measurements into the shaded band. At a 40 mm shell and a 25
          mm claw, the baseline predicts shore and the revised weights predict
          fiddler. Each line marks a model’s decision boundary.
        </p>
        <p>
          Test both against the same 1,000 labeled cases. The Playground
          evaluation records{" "}
          <strong className="text-foreground">
            718 correct for the baseline and 950 for the revision.
          </strong>{" "}
          Run <code>python3 evaluate.py</code> in a clone of crab/models with
          both LFS files downloaded to verify it.
        </p>
      </ProductStory>
      <div className="border-t bg-muted/30">
        <TechnicalSection
          heading="Try the reviewer’s side."
          description="Stop the single-user demo first. With ports 8788 and 18080 free, start the local team setup. Use one of its four test accounts to open a pull request and a second to review it. This setup has its own storage."
          href="/docs/server/quickstart#try-team-sign-in"
          action="Set up local accounts"
        />
      </div>
      <ProductQuestions
        heading="Save your work or start again."
        href="/docs/server/quickstart#stop-the-demo"
        action="Stop or replay Playground"
        questions={[
          [
            "Where does my progress live?",
            "Your browser keeps partial answers and badges. Back to Playground resumes the walkthrough. Retry this path clears its answers after confirmation and leaves your repositories and other badges in place.",
          ],
          [
            "Can I pause the demo?",
            "Yes. Use the stop command in Playground settings. The default Compose project keeps repository and issue data in its volumes. Run the launch command again to resume.",
          ],
          [
            "Can I repeat a merge I already finished?",
            "Use the replay command in Playground settings. Each replay adds four repositories under a new owner with a fresh checklist, so the projects you already edited stay available.",
          ],
          [
            "What if port 8788 is busy?",
            "Set CRAB_SERVER_PORT to a free local port before starting the single-user demo. Open the dashboard on that port at 127.0.0.1.",
          ],
        ]}
      />
      <CTASection
        headline="Repeat the review with your team."
        description="Choose a storage provider, configure sign-in and test a protected branch with a second reviewer."
        primaryCTA={{ label: "Explore Crab Server", href: "/server" }}
        secondaryCTA={{
          label: "Try team sign-in",
          href: "/docs/server/quickstart#try-team-sign-in",
        }}
      />
    </ProductPage>
  )
}
