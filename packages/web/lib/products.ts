export const productKeys = ["models", "datasets", "tables", "packages"] as const
export type Product = (typeof productKeys)[number]

type ProductPage = {
  name: string
  headline: string
  description: string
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
    use: "Choose one ecosystem per registry. The organization’s Packages tab lists published versions. CLI & CI Setup gives each client its registry endpoint.",
    limit:
      "Registries require team sign-in and a canonical HTTPS origin. Package routes are unavailable with managed billing. Registry versions have their own identity, separate from Git commits.",
    guide: "Publish a package",
    reference: "packages.md#choose-a-client",
    referenceLabel: "Registry client reference",
  },
}
