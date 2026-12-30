import type { Trace } from "@/app/diagrams/path-trace"

export const productKeys = ["models", "datasets", "tables", "packages"] as const
export type Product = (typeof productKeys)[number]

type ProductPage = {
  name: string
  headline: string
  description: string
  trace: Trace
  use: string
  limit: string
  guide: string
  reference: string
  referenceLabel: string
}

export const products: Record<Product, ProductPage> = {
  models: {
    name: "Models",
    headline: "Give every checkpoint a Git history.",
    description:
      "Review weights, configuration and training code together. Fetch the revision that produced a result, even after the branch moves.",
    trace: {
      title: "From training to evaluation",
      view: "history",
      steps: [
        [
          "File",
          "Checkpoint",
          "Track the weights with Git LFS and commit the tracking rule alongside the model configuration.",
        ],
        [
          "GitBranch",
          "Revision",
          "Push the training branch and open a pull request. Record the dataset commit and evaluation settings in the model card.",
        ],
        [
          "FileCheck",
          "Evaluation",
          "Check out the reviewed commit. With the Hub listener enabled, hf can also download that exact revision.",
        ],
      ],
    },
    use: "Use Git LFS for a team that already pushes over HTTPS. For Hugging Face clients, point the client at the operator’s Hub endpoint. Native Xet transfers can reuse chunks already present.",
    limit:
      "The Hub listener is optional. Check your server’s endpoint and repository grants before uploading. Existing Git LFS paths keep their LFS format.",
    guide: "Download model weights",
    reference: "huggingface.md#know-how-files-map",
    referenceLabel: "File formats and transfers",
  },
  datasets: {
    name: "Datasets",
    headline: "Put a commit behind every result.",
    description:
      "Group Parquet files into splits, explore them in Data Studio and share the query alongside the Git revision.",
    trace: {
      title: "From shards to a result",
      steps: [
        [
          "Layers",
          "Files",
          "Commit Parquet shards. A root crab-datasets.json manifest can group files into named splits such as train and test.",
        ],
        [
          "Database",
          "Data Studio",
          "Choose a split or file at a revision. The SQL workbench exposes the selected Parquet data as a table named data.",
        ],
        [
          "ChartColumn",
          "Result",
          "Send the commit link and SQL together. Readers with access can inspect the same inputs after a new upload.",
        ],
      ],
    },
    use: "Start with a single file. When the dataset grows, name the train and test splits so the next experiment can select the same rows. A pinned Hub snapshot can also be the starting point.",
    limit:
      "Use the commit link for reproducible queries. Managed Lance snapshots are a separate preview for disposable private repositories, with production qualification still pending.",
    guide: "Query a dataset",
    reference: "browser.md#data-studio",
    referenceLabel: "Data Studio reference",
  },
  tables: {
    name: "Tables",
    headline: "Follow a table through time.",
    description:
      "Inspect Apache Iceberg schema changes, compare retained snapshots and run SQL at a pinned Git revision.",
    trace: {
      title: "How a table read resolves",
      view: "records",
      steps: [
        [
          "GitBranch",
          "Git revision",
          "Select a commit to fix the catalog view. The same branch name can point to a different commit tomorrow.",
        ],
        [
          "Layers",
          "Snapshot",
          "Choose a retained Iceberg snapshot in History. Inspect its schema and recorded file statistics before scanning.",
        ],
        [
          "Table",
          "Rows",
          "Compare matching keys across versions or run SQL. The selected snapshot determines which rows are visible.",
        ],
      ],
    },
    use: "For a schema review, compare field IDs. To inspect changed records, select a unique, non-null key. Keep the two commit IDs and snapshot IDs with the comparison.",
    limit:
      "Server SQL is a preview for administrators and members with compute access. A result limit bounds returned rows. The scan can still read the full input.",
    guide: "Inspect an Iceberg table",
    reference: "browser.md#iceberg-sql-workbench",
    referenceLabel: "SQL and comparison limits",
  },
  packages: {
    name: "Packages",
    headline: "Give builds a place to publish.",
    description:
      "Create an organization registry for each package ecosystem. Publish with the tools your team uses and verify the artifact by digest.",
    trace: {
      title: "From a build to an install",
      view: "network",
      steps: [
        [
          "Box",
          "Build",
          "Choose the ecosystem and registry. Record the source commit in your build so you can trace the artifact back to the review.",
        ],
        [
          "Package",
          "Registry",
          "Publish a version with a write token. Crab rejects different bytes at the same file coordinate.",
        ],
        [
          "FileCheck",
          "Verify",
          "Inspect the file digest, then download with read access. Check the downloaded bytes against the original artifact.",
        ],
      ],
    },
    use: "Choose one ecosystem per registry. The organization’s Packages tab lists published versions. CLI & CI Setup gives each client its registry endpoint.",
    limit:
      "Registries require team sign-in and a canonical HTTPS origin. Package routes are unavailable with managed billing. Registry versions have their own identity, separate from Git commits.",
    guide: "Publish a package",
    reference: "packages.md#choose-a-client",
    referenceLabel: "Registry client reference",
  },
}
