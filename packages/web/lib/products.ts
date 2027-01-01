export const productKeys = ["models", "datasets", "tables", "packages"] as const
export type Product = (typeof productKeys)[number]

type ProductPage = {
  name: string
  headline: string
  description: string
  example: string
  questions: string
  guide: string
  reference: string
  referenceLabel: string
}

export const products: Record<Product, ProductPage> = {
  models: {
    name: "Models",
    headline: "Give every checkpoint a Git history.",
    description:
      "Review model weights, configuration and training code in one pull request. Download the approved checkpoint with Git LFS or the optional Hugging Face CLI endpoint.",
    example: "Browse a sample commit",
    questions: "Deliver the right weights.",
    guide: "Read the model guide",
    reference: "huggingface.md#know-how-files-map",
    referenceLabel: "File formats and transfers",
  },
  datasets: {
    name: "Datasets",
    headline: "Put a commit behind every result.",
    description:
      "Group Parquet files into named splits, explore them with DuckDB SQL in Data Studio and share the exact Git revision behind a chart.",
    example: "Try the SQL example",
    questions: "Know which rows you queried.",
    guide: "Read the dataset guide",
    reference: "browser.md#data-studio",
    referenceLabel: "Data Studio reference",
  },
  tables: {
    name: "Tables",
    headline: "Follow a table through time.",
    description:
      "Compare retained Apache Iceberg snapshots at a Git revision. Follow renamed columns by field ID and find individual records that changed.",
    example: "Compare two snapshots",
    questions: "Plan a table comparison.",
    guide: "Read the Iceberg guide",
    reference: "browser.md#iceberg-sql-workbench",
    referenceLabel: "SQL and comparison limits",
  },
  packages: {
    name: "Packages",
    headline: "Give builds a place to publish.",
    description:
      "Publish containers, libraries and archives through eight registry formats on Crab Server. Install with your usual client and verify the release by digest.",
    example: "Try a release check",
    questions: "Before your first publish.",
    guide: "Read the registry guide",
    reference: "packages.md#choose-a-client",
    referenceLabel: "Registry client reference",
  },
}
