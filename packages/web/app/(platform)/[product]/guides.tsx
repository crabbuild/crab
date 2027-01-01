import { ModelRevision } from "@/app/diagrams/model-revision"
import { SplitQuality } from "@/app/diagrams/split-quality"
import { Compaction } from "@/app/diagrams/compaction"
import { RegistryQuota } from "@/app/diagrams/registry-quota"
import { ProductStory } from "@/components/marketing/product-page"
import {
  ProductComparison,
  ProductDetails,
} from "@/components/marketing/product-comparison"
import { TechnicalSection } from "@/components/marketing/technical-section"
import { WorkflowExample } from "@/components/marketing/workflow-example"

function ModelGuide() {
  return (
    <>
      <ProductStory
        reverse
        id="pin"
        label="Deployment · Example"
        heading="What will tomorrow’s job download?"
        href="/docs/server/models#record-a-reproducible-checkpoint"
        action="Record the inputs"
        example={<ModelRevision />}
      >
        <p>
          The team approved the weights at <code>a341bc9</code>. Another
          training run just landed on main. Try pinning the reviewed model and
          moving the branch again.
        </p>
        <p>
          The diagram shortens IDs for readability. In the job, use the full
          commit ID for the model and record the dataset commit separately. They
          belong to different repositories.
        </p>
      </ProductStory>
      <ProductComparison
        id="clients"
        heading="Choose how to fetch the checkpoint."
        columns={["Workflow", "Client", "What to verify"]}
        rows={[
          [
            "Review the whole change",
            "Clone with Git and Git LFS over the repository’s HTTPS URL.",
            "Check out the review commit. Fetch the weights and open the training code beside the model card.",
          ],
          [
            "Prepare a model directory",
            "Use hf download with a revision on the optional Hub listener.",
            "Choose an empty directory for each version. Compare the returned file list with the approved commit.",
          ],
          [
            "Refresh related weights",
            "Use a compatible Xet client with native Xet content on the Hub listener.",
            "Check the stored format first. The client can reuse matching chunks. Existing LFS files keep their format.",
          ],
        ]}
        href="/docs/server/integrations/hugging-face"
        action="Set up the Hub listener"
      />
      <WorkflowExample
        heading="Fetch the weights for inference."
        setup="Use the Hub address from the Code menu and substitute your repository and full commit ID. For private access, supply HF_TOKEN with repo scope in a dedicated shell."
        title="Hugging Face CLI"
        code={
          "export HF_ENDPOINT=https://hf.crab.example.com\nhf download team/model --revision COMMIT_SHA --local-dir checkpoint"
        }
        check="Open checkpoint and verify the model card, configuration and weights. Run inference in your own environment. The listener handles file transfers."
        href="/docs/server/models#download-through-the-hub-listener"
        action="Check a Hub download"
      />
      <div className="border-y bg-muted/30">
        <ProductStory
          id="shards"
          label="Sharded weights"
          heading="Catch a missing shard before loading the model."
          href="/docs/server/integrations/downloads"
          action="Check the downloaded bytes"
          example={
            <ProductDetails
              items={[
                [
                  "Index",
                  "Read the weight map at the approved revision. List each distinct shard path, including subdirectories.",
                ],
                [
                  "Files",
                  "Match every path in a clean directory. For LFS files, compare the size and SHA-256 digest with the committed pointer.",
                ],
                [
                  "Loader",
                  "Open the model with that revision’s configuration. Repeat the evaluation command on the recorded split.",
                ],
              ]}
            />
          }
        >
          <p>
            A successful transfer of the first shard can hide a missing second
            file. An old shard left in a reused directory can be even harder to
            spot. Check the complete set before reserving a training worker.
          </p>
        </ProductStory>
      </div>
      <TechnicalSection
        heading="Release the checkpoint your team verified."
        description="Record the evaluation command, parameters and results in the model card. Publish a release at the approved commit and put that commit ID in the deployment configuration. Keep the previous ID so a rollback can retrieve its own weights and settings."
        href="/docs/server/repositories/releases"
        action="Publish a Git release"
      />
    </>
  )
}

function DatasetGuide() {
  return (
    <>
      <ProductStory
        id="splits"
        label="Playground · Expedition"
        heading="Give training and evaluation their own inputs."
        href="/docs/server/datasets/splits"
        action="Map a split to its files"
        example={
          <ProductDetails
            items={[
              [
                "Train",
                "expedition/train.parquet holds 8,000 rows with IDs 1 through 8,000.",
              ],
              [
                "Validation",
                "expedition/validation.parquet holds the next 1,000 records for comparing candidate settings.",
              ],
              [
                "Test",
                "expedition/test.parquet holds IDs 9,001 through 10,000. The sample classifier evaluates those same rows.",
              ],
            ]}
          />
        }
      >
        <p>
          In <code>crab/datasets</code>, open the expedition configuration. The
          committed <code>crab-datasets.json</code> maps each split to a file. A
          reviewer can check the boundaries before training starts.
        </p>
        <p>
          A version 1 split can group up to 128 files of one format and
          compression. For larger Parquet collections, use a version 2
          inventory.
        </p>
      </ProductStory>
      <div className="border-y bg-muted/30">
        <ProductStory
          reverse
          id="quality"
          label="Quality report · Example"
          heading="How many missing values are acceptable?"
          href="/docs/server/datasets/quality"
          action="Compare quality reports"
          example={<SplitQuality />}
        >
          <p>
            The sample training split has 80 missing temperatures out of 8,000
            rows. Try a proposed import with twice as many gaps, then change the
            allowed percentage. The report flags a rate only when it exceeds the
            limit.
          </p>
          <p>
            Check profile coverage before drawing conclusions. The browser
            report helps reviewers investigate. To block a merge, configure a
            required quality check.
          </p>
        </ProductStory>
      </div>
      <TechnicalSection
        heading="Test a Python idea on a small sample."
        description="The browser workbench starts with up to 100 rows. Try print(len(rows)) to see how many you have. For a full training run, use Copy Python for the pinned split, then compare its commit and row count with Dataset overview."
        href="/docs/server/datasets/python"
        action="Open the Python guide"
      />
      <ProductComparison
        id="exports"
        heading="Export the rows you actually analyzed."
        columns={["Scope", "What you receive", "Before sharing"]}
        rows={[
          [
            "This page",
            "The rows already on screen, with no extra requests.",
            "Check the visible range. Use Columns to read to restrict fields. Hiding a column only changes the layout.",
          ],
          [
            "All matches",
            "A local export starting from the first match. It stops at 1,000 rows, ten requests or 8 MiB of JSON Lines, whichever comes first.",
            "Verify completeness and narrow the filter if needed. Choose JSONL to preserve exact integers and nested values.",
          ],
          [
            "Background job",
            "An administrator can queue JSONL, CSV or Parquet with the pinned filters and sort.",
            "For a partitioned export, check the manifest and digests. Treat private filter values in the manifest as sensitive.",
          ],
        ]}
        href="/docs/server/datasets/exports"
        action="Choose an export format"
      />
      <TechnicalSection
        heading="Separate an insertion from a rewrite."
        description="Insert record 11 before records 17 and 23. Now both row positions differ, even though the original records stayed the same. In a dataset pull request for an eligible single-file split, compare by a unique, non-null key to see one addition."
        href="/docs/server/datasets/revisions"
        action="Review changes by ID"
      />
    </>
  )
}

function TableGuide() {
  return (
    <>
      <ProductStory
        id="schema"
        label="Schema review · Development builds"
        heading="Will the old query still work?"
        href="/docs/server/tables/writes"
        action="Preview a schema change"
        example={
          <ProductDetails
            items={[
              [
                "Rename",
                "Field 2 keeps its ID when count becomes sightings. Update SQL statements that still refer to count.",
              ],
              [
                "Drop and add",
                "A new column called count gets a new ID. Its values belong to a different field, even if the name looks familiar.",
              ],
              [
                "Restore data",
                "Restoring a retained snapshot updates the branch data and keeps the current schema. Verify the new commit and read the rows.",
              ],
            ]}
          />
        }
      >
        <p>
          Open Table actions on a test branch and inspect the proposed field
          IDs. Review the whole branch in a data pull request before changing
          what downstream queries see.
        </p>
        <p>
          These editing controls require a development build beyond the alpha.4
          walkthrough.
        </p>
      </ProductStory>
      <ProductComparison
        id="sharing"
        heading="Share a result someone else can rerun."
        columns={["Where to save", "What it keeps", "When to use it"]}
        rows={[
          [
            "Save SQL",
            "A named query in this browser for your account and table.",
            "Keep a draft while you investigate a change.",
          ],
          [
            "Query history",
            "A private receipt and optionally the SQL. Background results expire after 24 hours.",
            "Find the original request after a lost response before launching a second scan.",
          ],
          [
            "Team library",
            "SQL or a dashboard committed to the repository. Refresh runs a query per panel.",
            "Review SQL literals for private data before publishing. Share the Git link so teammates can run the dashboard with their own permissions.",
          ],
        ]}
        href="/docs/server/tables/history"
        action="Publish a dashboard"
      />
      <ProductStory
        id="maintenance"
        reverse
        label="Compaction estimate"
        heading="How many reads could compaction save?"
        href="/docs/server/tables/maintenance"
        action="Inspect a maintenance run"
        example={<Compaction />}
      >
        <p>
          Consider a full scan of 100 small Parquet files before and after a
          rewrite into two files. Change the monthly scan count to estimate the
          difference at one GET per data file.
        </p>
        <p>
          Check the manifest histogram and query profile before scheduling
          compaction. Pruning, ranges, cache hits and rewrite traffic change the
          real cost. Retained snapshots may still need the old files.
        </p>
      </ProductStory>
      <div className="border-t bg-muted/30">
        <TechnicalSection
          heading="Retest the rule after a rename."
          description="Scheduled quality checks follow column names. As an administrator, choose the target branch, set the minimum row count and null threshold, then use Test rule. Verify the displayed commit before saving and check the first scheduled result."
          href="/docs/server/tables/quality"
          action="Monitor a table"
        />
      </div>
    </>
  )
}

function PackageGuide() {
  return (
    <>
      <TechnicalSection
        heading="Pin the image your team tested."
        description="After a Docker push, copy the full manifest digest from the image inspector. In a separate environment, pull the same repository by digest and compare it with the release record. A tag can move between testing and deployment."
        href="/docs/server/packages/oci"
        action="Pull an OCI image by digest"
      />
      <ProductComparison
        id="tokens"
        heading="Give each job its own registry token."
        columns={["Job", "Scope", "How to check it"]}
        rows={[
          [
            "Install",
            "Read access to the target registry.",
            "Fetch a pinned version from a clean environment. Verify the digest before rotating the old token.",
          ],
          [
            "Publish",
            "Write access for new artifacts and supported tag updates.",
            "Publish an unused version. With short-lived writers enabled, the registry token must have been issued for at most one hour.",
          ],
          [
            "Remove",
            "Admin access for protocols that support deletion.",
            "Keep this credential out of normal builds and review the recovery policy before deleting a version.",
          ],
        ]}
        href="/docs/server/packages/access"
        action="Configure release jobs"
      />
      <ProductStory
        id="quota"
        reverse
        label="Payload quota · Example"
        heading="Will the next release fit?"
        href="/docs/server/packages/retention"
        action="Check registry usage"
        example={<RegistryQuota />}
      >
        <p>
          The new version has a 60 MiB tool and a 160 MiB archive. Reuse the
          archive from the previous release and the registry counts its digest
          once. Rebuild the archive with different bytes and both copies count.
        </p>
        <p>
          Lowering the quota leaves existing content in place. This example uses
          generic files. OCI manifest bodies count separately per image and
          digest.
        </p>
      </ProductStory>
      <div className="border-t bg-muted/30">
        <ProductStory
          label="Release recovery"
          heading="Keep consumers running while you investigate."
          href="/docs/server/packages/retention#recover-a-version"
          action="Review recovery limits"
          example={
            <ProductDetails
              items={[
                [
                  "Contain",
                  "Pause content writes and let in-flight requests settle. Pull a known digest. Rotate compromised credentials before reopening writes.",
                ],
                [
                  "Restore",
                  "With writes enabled, an owner can use Recently deleted for up to 30 days if all referenced content is still available.",
                ],
                [
                  "Verify",
                  "Check the restored digest. Reassign tags explicitly or adjust retention within the 24-hour protection window.",
                ],
              ]}
            />
          }
        >
          <p>
            A paused registry blocks publication and tag changes while clients
            can still pull known builds. A deleted version needs a separate
            recovery step because deletion detaches its tags.
          </p>
        </ProductStory>
      </div>
    </>
  )
}

export const guides = {
  models: {
    Guide: ModelGuide,
    links: [
      ["example", "Model card"],
      ["try", "Git LFS"],
      ["pin", "Revisions"],
      ["shards", "Shards"],
    ],
  },
  datasets: {
    Guide: DatasetGuide,
    links: [
      ["example", "SQL"],
      ["splits", "Splits"],
      ["quality", "Quality"],
      ["exports", "Exports"],
    ],
  },
  tables: {
    Guide: TableGuide,
    links: [
      ["example", "Compare"],
      ["limits", "Scan limits"],
      ["schema", "Schema"],
      ["maintenance", "Maintenance"],
    ],
  },
  packages: {
    Guide: PackageGuide,
    links: [
      ["clients", "Clients"],
      ["example", "Verify"],
      ["tokens", "Access"],
      ["quota", "Quota"],
    ],
  },
} as const
