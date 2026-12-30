import type { Trace } from "@/app/diagrams/path-trace"

// Only the current three steps cross the server/client boundary.
export const traces = {
  team: {
    view: "network",
    title: "One team push",
    steps: [
      [
        "Users",
        "Account",
        "A developer signs in through the configured identity provider. Team membership contributes to repository access.",
      ],
      [
        "Server",
        "Crab Server",
        "The server checks write access and branch rules before accepting an update. Authors can propose a branch for review.",
      ],
      [
        "Cloud",
        "Storage",
        "The operator supplies storage credentials. A successful push makes the new revision visible to readers.",
      ],
    ],
  },
  review: {
    view: "history",
    title: "The life of a pull request",
    steps: [
      [
        "GitBranch",
        "Propose",
        "Push a branch, open a pull request and choose a base branch. Its diff gives reviewers the starting point.",
      ],
      [
        "Users",
        "Review",
        "Check comments and required checks. Cellar keeps the repository’s discussion and review state.",
      ],
      [
        "GitMerge",
        "Merge",
        "Crab checks the branch rules and publishes the result. Open the target branch to verify the new history.",
      ],
    ],
  },
  direct: {
    view: "network",
    title: "A direct Git push",
    steps: [
      [
        "Terminal",
        "Git push",
        "Git recognizes a crab:// remote and starts the installed git-remote-crab helper.",
      ],
      [
        "Boxes",
        "Crab CLI",
        "The helper prepares the Git objects and publishes staged large-file data using the machine’s storage credentials.",
      ],
      [
        "Cloud",
        "Bucket",
        "The branch advances only after the referenced content is available. A second machine can now fetch the revision.",
      ],
    ],
  },
  pointer: {
    title: "A file’s round trip",
    steps: [
      [
        "File",
        "Original",
        "Add a tracked binary to the staging area. The filter reads the file and prepares content for storage.",
      ],
      [
        "GitBranch",
        "Pointer",
        "The commit holds a compact identifier. Two paths can refer to the same content without embedding it twice in Git.",
      ],
      [
        "FileCheck",
        "Hydrate",
        "On a later checkout, Crab resolves the pointer and reconstructs the original bytes. A lazy checkout can defer this read.",
      ],
    ],
  },
  cache: {
    view: "network",
    title: "Read one immutable object",
    steps: [
      [
        "HardDrive",
        "Local cache",
        "A client checks its own cache. A hit avoids a network request for that object.",
      ],
      [
        "Server",
        "Shared cache",
        "On a local miss, a configured shared cache can supply an immutable object another machine has already requested.",
      ],
      [
        "Cloud",
        "Origin",
        "A cold miss reaches the object store. The origin remains authoritative and the client verifies the reconstructed data.",
      ],
    ],
  },
  auth: {
    view: "network",
    title: "Temporary access to storage",
    steps: [
      [
        "Users",
        "Identity",
        "In a managed direct-storage setup, the developer signs in with the organization’s configured identity provider.",
      ],
      [
        "KeyRound",
        "Grant",
        "The authentication service evaluates policy and issues a time-limited grant. Check its scope and expiry before a long job.",
      ],
      [
        "Cloud",
        "Storage",
        "The client uses the grant for authorized storage operations. A repository token for Git over HTTPS has a different purpose.",
      ],
    ],
  },
  cost: {
    view: "records",
    title: "What drives a storage bill?",
    steps: [
      [
        "Layers",
        "Retention",
        "Estimate the physical bytes kept across versions, including objects still referenced by older commits.",
      ],
      [
        "Database",
        "Requests",
        "Count reads, writes and listings. A small read repeated by many workers can produce a large request count.",
      ],
      [
        "Cloud",
        "Transfer",
        "Compare the storage region with the readers’ locations. Reusing a local copy changes what crosses that boundary.",
      ],
    ],
  },
  releases: {
    view: "records",
    title: "Choose a release channel",
    steps: [
      [
        "Server",
        "Server alpha",
        "Use the published Playground image with local test data. Its rolling tag follows the latest tested server alpha.",
      ],
      [
        "Terminal",
        "Stable CLI",
        "The default CLI installers follow the stable release. Check the installed version before following a command reference.",
      ],
      [
        "FileCheck",
        "Verify",
        "Match the version shown in Playground settings or crab version to the release notes. Server and CLI versions advance independently.",
      ],
    ],
  },
  experiment: {
    view: "records",
    title: "Reproduce an experiment",
    steps: [
      [
        "Database",
        "Inputs",
        "Choose a specific dataset revision and split. Record the commit ID so the next run reads the same files.",
      ],
      [
        "Braces",
        "Run",
        "Keep the parameters, code and environment description with the run. Change one input at a time when comparing results.",
      ],
      [
        "ChartColumn",
        "Compare",
        "Check metrics on the same evaluation set. A new checkpoint can then be reviewed alongside the evidence for the change.",
      ],
    ],
  },
  sdk: {
    view: "network",
    title: "A repeatable Rust read",
    steps: [
      [
        "Braces",
        "Client",
        "Enable the SDK features for the task. Build a client with the storage or managed access configuration for the repository.",
      ],
      [
        "FolderGit2",
        "Repository",
        "Open the repository through a locator. Resolve the intended revision before reading more than one file.",
      ],
      [
        "FileCheck",
        "Snapshot",
        "Read paths from the same pinned snapshot. A concurrent branch update then leaves this set of reads consistent.",
      ],
    ],
  },
  restore: {
    view: "records",
    title: "Resolve a missing file",
    steps: [
      [
        "File",
        "Identify",
        "Check the path, revision and tracking rule. A lazy pointer can be a valid working copy awaiting hydration.",
      ],
      [
        "KeyRound",
        "Check access",
        "Confirm the remote and provider identity for this checkout. Save the first error before trying a repair.",
      ],
      [
        "FileCheck",
        "Verify",
        "Hydrate a known path and compare the bytes to a trusted copy. Stop on verification errors and keep the original data.",
      ],
    ],
  },
  mount: {
    view: "network",
    title: "Follow a mounted read",
    steps: [
      [
        "FolderGit2",
        "Directory",
        "The mount exposes repository paths to an application. Browsing paths and reading their contents are separate operations.",
      ],
      [
        "File",
        "Read",
        "The application requests part of a file. The filesystem resolves the file identity and the content needed for that read.",
      ],
      [
        "HardDrive",
        "Cache",
        "Available local data can satisfy repeat reads. A miss can require storage access and a larger transfer than the requested range.",
      ],
    ],
  },
  inspect: {
    view: "records",
    title: "Inspect a working copy",
    steps: [
      [
        "GitBranch",
        "Revision",
        "Check the branch and commit first. Two machines may have different versions of a path with the same name.",
      ],
      [
        "File",
        "Tracking",
        "Check whether the path is tracked by Crab and whether the working copy holds a pointer or full contents.",
      ],
      [
        "HardDrive",
        "Local bytes",
        "Compare logical file size with disk usage. A large tracked file can still occupy very little local space before hydration.",
      ],
    ],
  },
  storage: {
    view: "records",
    title: "What keeps bytes reachable?",
    steps: [
      [
        "GitBranch",
        "History",
        "Retained branches, tags and historical revisions can keep content reachable after a file disappears from the current tree.",
      ],
      [
        "Layers",
        "Mappings",
        "A native pointer leads to reconstruction metadata. A single packed object may contain chunks used by several files.",
      ],
      [
        "Lock",
        "Retention",
        "Use the documented maintenance workflow to check reachability and grace periods. Deleting objects by hand can break older checkouts.",
      ],
    ],
  },
  architecture: {
    title: "The two sides of a review",
    steps: [
      [
        "FolderGit2",
        "Catalog",
        "Crab resolves an owner and repository name to a stable ID, storage location and access policy.",
      ],
      [
        "GitBranch",
        "Git content",
        "The diff reads Git trees at the chosen commits. LFS and native pointers locate large-file content in storage.",
      ],
      [
        "Database",
        "Cellar",
        "An issue or review goes to the Cell for the repository ID. Renaming the repository preserves that identity.",
      ],
    ],
  },
  survey: {
    title: "Check the Lagoon result",
    steps: [
      [
        "Table",
        "Row",
        "The morning row contains four sightings. This value describes one observation period.",
      ],
      [
        "Database",
        "Group",
        "Group the morning and evening rows by site. Lagoon now has two readings, with values of four and six.",
      ],
      [
        "ChartColumn",
        "Total",
        "SUM returns ten sightings. COUNT returns two readings. Check which quantity the reviewer asked for.",
      ],
    ],
  },
} satisfies Record<string, Trace>
