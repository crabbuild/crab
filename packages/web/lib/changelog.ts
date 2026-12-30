export interface ChangelogRelease {
  version: string
  date: string
  githubUrl?: string
  sourceNote?: string
  changes: {
    added?: string[]
    changed?: string[]
    fixed?: string[]
    removed?: string[]
  }
}

/**
 * Sorts changelog entries in reverse chronological order (newest first).
 */
export function sortChangelog(entries: ChangelogRelease[]): ChangelogRelease[] {
  return [...entries].sort(
    (a, b) => new Date(b.date).getTime() - new Date(a.date).getTime()
  )
}

/**
 * Formats an ISO 8601 date string as "MMMM D, YYYY" (e.g. "June 15, 2025").
 */
export function formatChangelogDate(isoDate: string): string {
  const date = new Date(isoDate)
  const month = date.toLocaleString("en-US", {
    month: "long",
    timeZone: "UTC",
  })
  const day = date.getUTCDate()
  const year = date.getUTCFullYear()
  return `${month} ${day}, ${year}`
}

/**
 * Public changelog data for Crab releases.
 *
 * Keep entries tied to published release notes, source tags, or the repository
 * changelog. Do not add aspirational roadmap items here.
 */
export const changelogData: ChangelogRelease[] = [
  {
    version: "2.0.0-alpha.4",
    date: "2026-12-26",
    githubUrl: "https://github.com/crabbuild/crab/releases/tag/v2.0.0-alpha.4",
    sourceNote:
      "Prerelease. Use local test data in Playground. Existing projects can load fresh examples from Playground settings.",
    changes: {
      added: [
        "Explore four connected Blue Planet repositories through Git, Data and AI walkthroughs.",
        "Resume answers in the same browser and inspect the merged survey at its exact commit.",
      ],
      changed: [
        "Review pull requests file by file and check what blocks a merge.",
      ],
    },
  },
  {
    version: "1.2.4",
    date: "2026-09-14",
    githubUrl: "https://github.com/crabbuild/crab/releases/tag/v1.2.4",
    sourceNote:
      "Stable release. The default CLI installers follow the stable channel.",
    changes: {
      added: [
        "The S3 gateway supports conditional updates and configurable Git blob thresholds.",
      ],
      changed: ["S3 list requests accept an empty delimiter."],
    },
  },
  {
    version: "1.0.6",
    date: "2026-07-06",
    githubUrl: "https://github.com/crabbuild/crab-release/releases/tag/v1.0.6",
    sourceNote:
      "Verified from the public v1.0.6 release notes and source tag v1.0.6 at commit 3e947d15.",
    changes: {
      changed: [
        "Improved `crab optimize` and `crab mount` workflows.",
        "The release notes list the source tag, source commit, six CLI archives, and checksum file.",
      ],
      fixed: [
        "Stabilized release gates before publishing v1.0.6.",
        "Updated release target directory coverage in the release test path.",
      ],
    },
  },
  {
    version: "1.0.5",
    date: "2026-07-04",
    githubUrl: "https://github.com/crabbuild/crab-release/releases/tag/v1.0.5",
    sourceNote:
      "Verified from the public v1.0.5 release notes and local tag v1.0.5 at commit 95454849.",
    changes: {
      added: [
        "Expanded Git LFS compatibility coverage for repositories that still use LFS pointers.",
      ],
      changed: [
        "Updated `crab mount` in the release range.",
        "Added release publishing guidance for Crab CLI artifacts.",
      ],
      fixed: ["Made the release script honor the configured target directory."],
    },
  },
  {
    version: "1.0.4",
    date: "2026-07-03",
    githubUrl: "https://github.com/crabbuild/crab-release/releases/tag/v1.0.4",
    sourceNote:
      "Verified from the public v1.0.4 release page and local tag v1.0.4 at commit ad0c0808.",
    changes: {
      changed: [
        "Published Crab CLI release artifacts for macOS, Linux, and Windows on ARM64 and x86_64.",
        "Updated Linux ARM release builds to install OpenSSL headers.",
      ],
    },
  },
]
