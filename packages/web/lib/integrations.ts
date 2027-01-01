export type IntegrationCategory = "cloud" | "ci-cd" | "ml" | "vcs" | "clients"

export interface Integration {
  id: string
  name: string
  description: string
  category: IntegrationCategory
  icon:
    | "Bot"
    | "Cloud"
    | "Code"
    | "Container"
    | "Database"
    | "FlaskConical"
    | "GitBranch"
    | "Laptop"
    | "LineChart"
  href: string
}

export function filterIntegrations(
  category: string,
  integrations: Integration[],
  query: string
) {
  const term = query.trim().toLowerCase()
  return integrations.filter(
    (item) =>
      (!category || item.category === category) &&
      `${item.name} ${item.description}`.toLowerCase().includes(term)
  )
}

export const categoryLabels: Record<IntegrationCategory, string> = {
  clients: "Git clients",
  cloud: "Cloud storage",
  "ci-cd": "CI/CD",
  ml: "ML tools",
  vcs: "Editors",
}

export const integrations: Integration[] = [
  {
    id: "git-lfs",
    name: "Git & Git LFS",
    description:
      "Clone over HTTPS. Track weights and datasets with Git LFS and verify a push in the repository browser.",
    category: "clients",
    icon: "GitBranch",
    href: "/docs/server/git",
  },
  {
    id: "gh",
    name: "GitHub CLI",
    description:
      "Sign in to the Crab Server host with gh. Inspect the diff and review a pull request in your terminal.",
    category: "clients",
    icon: "Code",
    href: "/docs/server/github-cli",
  },
  {
    id: "aws-s3",
    name: "AWS S3",
    description:
      "Set up AWS credentials for a direct S3 remote. Preview the bucket and repository prefix before writing.",
    category: "cloud",
    icon: "Cloud",
    href: "/docs/cli/authentication/aws-credentials",
  },
  {
    id: "gcs",
    name: "Google Cloud Storage",
    description:
      "Configure a Google Cloud identity for Crab CLI and verify access to the repository’s bucket.",
    category: "cloud",
    icon: "Cloud",
    href: "/docs/cli/authentication/gcp-credentials",
  },
  {
    id: "azure-blob",
    name: "Azure Blob Storage",
    description:
      "Choose a storage account and container. Verify the Azure identity your CLI will use to read and publish files.",
    category: "cloud",
    icon: "Cloud",
    href: "/docs/cli/authentication/azure-credentials",
  },
  {
    id: "github-actions",
    name: "GitHub Actions",
    description:
      "Prepare a runner, hydrate the fixtures a job needs and verify the selected revision before the test starts.",
    category: "ci-cd",
    icon: "GitBranch",
    href: "/docs/cli/guides/ci-cd-integration",
  },
  {
    id: "gitlab-ci",
    name: "GitLab CI",
    description:
      "Run Crab CLI in a pipeline. Give checkout jobs read access and reserve publishing for the release job.",
    category: "ci-cd",
    icon: "GitBranch",
    href: "https://docs.gitlab.com/ci/quick_start/",
  },
  {
    id: "dvc",
    name: "DVC",
    description:
      "Preview a DVC pipeline migration, inspect the source inventory and review unsupported stages before cutover.",
    category: "ml",
    icon: "Database",
    href: "/docs/cli/guides/migrating-from-dvc",
  },
  {
    id: "mlflow",
    name: "MLflow",
    description:
      "Log the model commit, dataset revision and split with a run so another researcher can retrieve the same inputs.",
    category: "ml",
    icon: "FlaskConical",
    href: "https://mlflow.org/docs/latest/ml/tracking/",
  },
  {
    id: "wandb",
    name: "Weights & Biases",
    description:
      "Record the Crab commit in your run configuration. Use the pinned revision to load the evaluated checkpoint.",
    category: "ml",
    icon: "LineChart",
    href: "https://docs.wandb.ai/models/track/config",
  },
  {
    id: "huggingface",
    name: "Hugging Face",
    description:
      "Use the Hugging Face CLI to transfer models and datasets when the server has the optional Hub listener enabled.",
    category: "ml",
    icon: "Bot",
    href: "/docs/server/integrations/hugging-face",
  },
  {
    id: "vscode",
    name: "VS Code",
    description:
      "Review a Git diff in the editor and use the integrated terminal to hydrate a tracked file before opening it.",
    category: "vcs",
    icon: "Code",
    href: "https://code.visualstudio.com/docs/sourcecontrol/overview",
  },
  {
    id: "jetbrains",
    name: "JetBrains IDEs",
    description:
      "Open a local clone in IntelliJ IDEA or PyCharm. Use the IDE’s Git tools for code changes and the terminal for large files.",
    category: "vcs",
    icon: "Laptop",
    href: "https://www.jetbrains.com/help/idea/using-git-integration.html",
  },
  {
    id: "docker",
    name: "Docker",
    description:
      "Run Crab Playground locally with Docker Compose. Test a Git review with sample repositories and local storage.",
    category: "ci-cd",
    icon: "Container",
    href: "/playground",
  },
]
