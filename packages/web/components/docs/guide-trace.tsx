import { PathTrace, type Trace } from "@/app/diagrams/path-trace"
import { traces } from "@/lib/traces"
import { products } from "@/lib/products"

const server: Record<string, Trace> = {
  "": traces.team,
  quickstart: traces.survey,
  git: {
    title: "Publish a Git LFS checkpoint",
    steps: [
      [
        "File",
        "Track",
        "Commit the tracking rule in .gitattributes so the next checkout knows which paths use Git LFS.",
      ],
      [
        "Cloud",
        "Upload",
        "The pre-push hook checks which objects the server needs and uploads missing bytes before publishing the branch.",
      ],
      [
        "GitBranch",
        "Verify",
        "Open the branch and confirm the commit. A fresh checkout with Git LFS can now fetch the matching weights.",
      ],
    ],
  },
  "github-cli": traces.review,
  architecture: traces.architecture,
  deployment: traces.team,
  models: products.models.trace,
  datasets: products.datasets.trace,
  tables: products.tables.trace,
  packages: products.packages.trace,
}

const sdk: Record<string, Trace> = {
  "getting-started": traces.sdk,
  "api-reference": traces.sdk,
  "remote-repositories": {
    title: "Two ways to read a path",
    steps: [
      [
        "GitBranch",
        "Resolve",
        "Create the snapshot once. Both reads below then observe the same revision.",
      ],
      [
        "Braces",
        "read_blob",
        "Read the literal Git blob. For a large tracked path, this can be a pointer rather than the original payload.",
      ],
      [
        "FileCheck",
        "open_file",
        "With the files feature, consume the reconstructed stream through successful EOF for full-file verification.",
      ],
    ],
  },
  "managed-repositories": {
    title: "Resolve a managed locator",
    steps: [
      [
        "FolderGit2",
        "Locator",
        "Start from a managed host, organization and repository name.",
      ],
      [
        "KeyRound",
        "Read grant",
        "The managed client uses the installed profile and token cache to obtain scoped access for reads.",
      ],
      [
        "Lock",
        "Protected push",
        "A protected local push uses its own authorized session. A read grant alone cannot publish the change.",
      ],
    ],
  },
  "local-workflows": {
    title: "A local SDK operation",
    steps: [
      [
        "Terminal",
        "Tools",
        "Enable local support and provide absolute paths to the Git and Crab executables.",
      ],
      [
        "FileCheck",
        "Validation",
        "The SDK checks tool capabilities and versions before changing the repository.",
      ],
      [
        "FolderGit2",
        "Worktree",
        "Open the configured local path to work with files in a checkout. Remote snapshot reads can skip the checkout.",
      ],
    ],
  },
  recovery: {
    title: "A missing reply",
    steps: [
      [
        "File",
        "Save token",
        "Persist the prepared operation’s recovery token before executing the request.",
      ],
      [
        "Server",
        "Reconcile",
        "If the reply is lost, ask the client for durable evidence using that token. Reconciliation does not republish.",
      ],
      [
        "FileCheck",
        "Decide",
        "Match the returned outcome to the recovery table above before attempting a resume.",
      ],
    ],
  },
}

const cli: Record<string, Trace> = {
  "getting-started": traces.direct,
  "daily-workflow": traces.pointer,
  guides: traces.direct,
  authentication: traces.auth,
  "cache-service": traces.cache,
  automation: traces.experiment,
  workflow: traces.experiment,
  "virtual-filesystem": traces.mount,
  "file-inspection": traces.inspect,
  storage: traces.storage,
  diagnostics: traces.restore,
}

export function GuideTrace({
  product,
  slugs,
  title,
  description,
}: {
  product: "server" | "sdk" | "cli"
  slugs: string[]
  title?: string
  description?: string
}) {
  const [section = "", command] = slugs
  let trace = { server, sdk, cli }[product][section]
  if (product === "cli" && section === "reference") {
    const help =
      command?.startsWith("crab-") && title?.startsWith("crab ")
        ? title
        : "crab"
    trace = {
      title: title ?? "Command reference",
      steps: [
        [
          "Terminal",
          "Version",
          "Run crab version on the machine that will execute the command. Two workstations can have different option sets.",
        ],
        [
          "Braces",
          "Purpose",
          description ??
            "Choose the operation that matches your task, then inspect the supported arguments.",
        ],
        [
          "FileCheck",
          "Check syntax",
          `Inspect ${help} --help before using the examples. Confirm the arguments and defaults against that installation.`,
        ],
      ],
    }
  }
  if (!trace) return null
  return (
    <aside className="mt-8" aria-label="Explore the workflow">
      <PathTrace {...trace} />
    </aside>
  )
}
