import { createPageMetadata } from "./metadata"

export const productPages = {
  server: {
    name: "Crab Server",
    title: "Crab Server | Self-hosted Git and Git LFS on object storage",
    description:
      "Host Git on S3, Google Cloud Storage or Azure. Review code, model weights and datasets in one pull request with team permissions and required checks.",
    headline: "Self-hosted Git for code and large files.",
  },
  playground: {
    name: "Crab Playground",
    title: "Crab Playground | Run a local Git server with Docker",
    description:
      "Try Crab Server locally with Docker Compose. Query sample data, merge a pull request and explore model weights in four repositories without a cloud account.",
    headline: "Your first data review, running locally.",
  },
  cli: {
    name: "Crab CLI",
    title: "Crab CLI | Serverless Git remotes for S3, GCS and Azure",
    description:
      "Use a bucket as a Git remote with Crab CLI. Push large files, clone with lightweight pointers and download only the paths your build needs.",
    headline: "A Git remote in your own bucket.",
  },
  models: {
    name: "Models",
    title: "Model version control with Git LFS and Hugging Face | Crab",
    description:
      "Version model weights, code and configuration in Git. Review a checkpoint and retrieve its exact commit with Git LFS or the optional Hugging Face endpoint.",
    headline: "Version every model checkpoint in Git.",
  },
  datasets: {
    name: "Datasets",
    title: "Dataset version control and Parquet SQL queries | Crab",
    description:
      "Version Parquet datasets in Git, group shards into named splits and run DuckDB SQL in Data Studio. Share the query and commit behind a result.",
    headline: "Query a dataset at any Git commit.",
  },
  tables: {
    name: "Tables",
    title: "Apache Iceberg table history and snapshot comparison | Crab",
    description:
      "Compare Apache Iceberg snapshots at a Git revision. Trace column renames by field ID, compare rows by key and share the table version behind a query.",
    headline: "See what changed in an Iceberg table.",
  },
  packages: {
    name: "Packages",
    title: "Private package registries for OCI, npm, PyPI and more | Crab",
    description:
      "Publish and install packages in organization registries on Crab Server. Connect eight ecosystems, scope CI access and verify each release by digest.",
    headline: "A private registry for every build.",
  },
  auth: {
    name: "Crab Auth Service",
    title: "Crab Auth Service | OIDC access for direct Git remotes",
    description:
      "Connect your identity provider to Crab CLI. Grant temporary storage access by group, repository and operation, and review protected pushes before publication.",
    headline: "Access to storage, scoped to the task.",
  },
  cache: {
    name: "Crab Cache Service",
    title: "Crab Cache Service | Shared object cache for CI and ML",
    description:
      "Reuse immutable objects across Crab CLI workstations and CI runners. Estimate repeat downloads, plan cache capacity and verify reads against origin traffic.",
    headline: "Reuse large downloads across CI jobs.",
  },
  integrations: {
    name: "Integrations",
    title: "Git, Hugging Face, storage and CI integrations | Crab",
    description:
      "Connect Git LFS, GitHub CLI and Hugging Face to Crab Server. Find setup guides for cloud storage, CI runners and machine learning tools with Crab CLI.",
    headline: "Bring the tools your team already uses.",
  },
}

export type ProductSlug = keyof typeof productPages

export function productMetadata(slug: ProductSlug) {
  const { title, description, name, headline } = productPages[slug]
  const image = `/product-images/${slug}`
  return createPageMetadata({
    title,
    absoluteTitle: true,
    description,
    path: `/${slug}`,
    image: { openGraph: image, twitter: image, alt: `${name} — ${headline}` },
  })
}
