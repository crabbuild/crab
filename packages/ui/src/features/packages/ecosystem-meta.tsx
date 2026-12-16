import type { PackageEcosystem, RegistryVisibility, TokenScope } from "./api";

export interface EcosystemProfile {
  id: PackageEcosystem;
  name: string;
  shortLabel: string;
  protocolBadge: string;
  itemLabel: string;
  itemLabelPlural: string;
  versionLabelPlural: string;
  assetLabelPlural: string;
  highlights: string[];
  tokenPlaceholder: string;
  tokenScopes: Record<TokenScope, string>;
  visibilityDetails: Record<RegistryVisibility, string>;
  supportsBrowserUpload: boolean;
  accentBadgeClass: string;
  accentTileClass: string;
}

export const ECOSYSTEM_PROFILES: Record<PackageEcosystem, EcosystemProfile> = {
  oci: {
    id: "oci",
    name: "OCI / Docker Containers",
    shortLabel: "OCI",
    protocolBadge: "OCI Distribution v1.1",
    itemLabel: "Image",
    itemLabelPlural: "Images",
    versionLabelPlural: "Manifests",
    assetLabelPlural: "Tags",
    highlights: [
      "Multi-arch Image Index & OCI 1.1 referrers (SBOMs / signatures)",
      "Xet CDC chunk deduplication on layers ≥ 16 MiB",
      "CAS tag promotion & ordered layer / Dockerfile inspection",
    ],
    tokenPlaceholder: "e.g. eks-prod-pull or gha-docker-push",
    tokenScopes: {
      read: "Pull images, read blobs & inspect manifests",
      write: "Pull, push layers/manifests & update image tags",
      admin: "Full OCI push/pull, tag rollback & manifest deletion",
    },
    visibilityDetails: {
      private: "Only scoped tokens and organization members can pull images.",
      internal:
        "All organization members can docker pull; pushes require write scope.",
      public: "Anonymous read-only docker pull allowed; pushes require auth.",
    },
    supportsBrowserUpload: false,
    accentBadgeClass:
      "border-sky-500/25 bg-sky-500/10 text-sky-700 dark:text-sky-300",
    accentTileClass: "border-sky-500/20 bg-sky-500/5",
  },
  pypi: {
    id: "pypi",
    name: "Python / PyPI",
    shortLabel: "PyPI",
    protocolBadge: "PEP 503 / PEP 691",
    itemLabel: "Package",
    itemLabelPlural: "Packages",
    versionLabelPlural: "Releases",
    assetLabelPlural: "Dist Files",
    highlights: [
      "Simple API HTML (PEP 503) & JSON (PEP 691) with requires-python",
      "Twine & uv publish multipart upload with SHA-256 / MD5 checks",
      "Per-release yank / unyank and wheel + sdist inspection",
    ],
    tokenPlaceholder: "e.g. github-actions-pypi or uv-publish",
    tokenScopes: {
      read: "Install wheels/sdists via pip or uv",
      write: "Publish new releases with twine / uv publish",
      admin: "Publish, yank/unyank releases & restore deleted versions",
    },
    visibilityDetails: {
      private:
        "Only scoped tokens and organization members can pip/uv install.",
      internal:
        "All organization members can read the Simple index; uploads require write.",
      public:
        "Anonymous pip/uv install allowed from Simple API; uploads require auth.",
    },
    supportsBrowserUpload: false,
    accentBadgeClass:
      "border-amber-500/25 bg-amber-500/10 text-amber-800 dark:text-amber-300",
    accentTileClass: "border-amber-500/20 bg-amber-500/5",
  },
  npm: {
    id: "npm",
    name: "JavaScript / npm",
    shortLabel: "npm",
    protocolBadge: "npm Packument + SRI",
    itemLabel: "Package",
    itemLabelPlural: "Packages",
    versionLabelPlural: "Versions",
    assetLabelPlural: "Tarballs",
    highlights: [
      "Scoped @org/pkg and unscoped packages with SHA-512 SRI integrity",
      "CAS dist-tags (latest, next, canary) with full audit trail",
      "Install-abbreviated & full metadata packuments for npm / pnpm",
    ],
    tokenPlaceholder: "e.g. npm-ci-release or vercel-build-read",
    tokenScopes: {
      read: "Install packages & read npm packuments",
      write: "Publish tarballs & manage dist-tags via npm CLI",
      admin: "Publish, rollback dist-tags & soft-delete versions",
    },
    visibilityDetails: {
      private:
        "Only scoped tokens and organization members can install packages.",
      internal:
        "All organization members can npm install; publish requires write scope.",
      public:
        "Anonymous npm/pnpm install allowed; publish & tag edits require auth.",
    },
    supportsBrowserUpload: false,
    accentBadgeClass:
      "border-rose-500/25 bg-rose-500/10 text-rose-700 dark:text-rose-300",
    accentTileClass: "border-rose-500/20 bg-rose-500/5",
  },
  cargo: {
    id: "cargo",
    name: "Rust / Cargo",
    shortLabel: "Cargo",
    protocolBadge: "Sparse Index v2",
    itemLabel: "Crate",
    itemLabelPlural: "Crates",
    versionLabelPlural: "Versions",
    assetLabelPlural: "Crate Archives",
    highlights: [
      "HTTP Sparse Index (index/config.json & NDJSON crate metadata)",
      "Binary-framed cargo publish upload with Xet dedup for large crates",
      "Full cargo yank / --undo support synced immediately to sparse index",
    ],
    tokenPlaceholder: "e.g. cargo-release-ci or workspace-builder",
    tokenScopes: {
      read: "Resolve sparse index & download .crate archives",
      write: "Publish crates & toggle yank state via cargo CLI",
      admin: "Full crate publish, yank control & version deletion",
    },
    visibilityDetails: {
      private: "Only scoped tokens and org members can read the sparse index.",
      internal:
        "All organization members can resolve crates; cargo publish needs write.",
      public:
        "Anonymous sparse index & crate downloads; publish/yank require auth.",
    },
    supportsBrowserUpload: false,
    accentBadgeClass:
      "border-orange-500/25 bg-orange-500/10 text-orange-800 dark:text-orange-300",
    accentTileClass: "border-orange-500/20 bg-orange-500/5",
  },
  maven: {
    id: "maven",
    name: "Java / Maven & Gradle",
    shortLabel: "Maven",
    protocolBadge: "Maven 2 Repository",
    itemLabel: "Artifact",
    itemLabelPlural: "Artifacts",
    versionLabelPlural: "Versions",
    assetLabelPlural: "JAR / POM Files",
    highlights: [
      "Coordinates groupId:artifactId with dynamic maven-metadata.xml",
      "Auto-generated .sha1, .sha256, and .md5 sidecar verification files",
      "Drop-in support for Gradle Kotlin/Groovy DSL & mvn deploy",
    ],
    tokenPlaceholder: "e.g. gradle-deploy or maven-release-ci",
    tokenScopes: {
      read: "Resolve JAR/POM files & maven-metadata.xml in builds",
      write: "Deploy artifacts, POMs & snapshots via Maven or Gradle",
      admin: "Full artifact deploy, promotion & version management",
    },
    visibilityDetails: {
      private:
        "Only scoped tokens and org members can resolve Maven coordinates.",
      internal:
        "All organization members can download artifacts; deploys require write.",
      public:
        "Anonymous Maven/Gradle artifact downloads; uploads require auth.",
    },
    supportsBrowserUpload: true,
    accentBadgeClass:
      "border-violet-500/25 bg-violet-500/10 text-violet-700 dark:text-violet-300",
    accentTileClass: "border-violet-500/20 bg-violet-500/5",
  },
  nuget: {
    id: "nuget",
    name: ".NET / NuGet",
    shortLabel: "NuGet",
    protocolBadge: "NuGet V3",
    itemLabel: "Package",
    itemLabelPlural: "Packages",
    versionLabelPlural: "Versions",
    assetLabelPlural: ".nupkg Files",
    highlights: [
      "V3 service index, package content & registrations for dotnet restore",
      "dotnet nuget push with the token as API key; one .nupkg per version",
      "dotnet nuget delete unlists a version; restore of pinned versions continues",
    ],
    tokenPlaceholder: "e.g. nuget-release-ci or restore-readonly",
    tokenScopes: {
      read: "Restore packages & search the feed with dotnet or Visual Studio",
      write: "Push packages and unlist or relist versions",
      admin: "Full package push, unlisting & version management",
    },
    visibilityDetails: {
      private: "Only scoped tokens and org members can restore packages.",
      internal:
        "All organization members can restore packages; pushes need write.",
      public: "Anonymous restore & search; push and unlist require auth.",
    },
    supportsBrowserUpload: false,
    accentBadgeClass:
      "border-blue-500/25 bg-blue-500/10 text-blue-700 dark:text-blue-300",
    accentTileClass: "border-blue-500/20 bg-blue-500/5",
  },
  rubygems: {
    id: "rubygems",
    name: "Ruby / RubyGems",
    shortLabel: "RubyGems",
    protocolBadge: "Compact Index",
    itemLabel: "Gem",
    itemLabelPlural: "Gems",
    versionLabelPlural: "Versions",
    assetLabelPlural: "Gem Files",
    highlights: [
      "Bundler compact index (versions, info & names) with SHA-256 checksums",
      "gem push with the token as API key; platform gems publish side by side",
      "gem yank withdraws a version from every index and download",
    ],
    tokenPlaceholder: "e.g. gem-release-ci or bundler-readonly",
    tokenScopes: {
      read: "Resolve the compact index & install gems with Bundler",
      write: "Push new gem versions & yank releases via the gem CLI",
      admin: "Full gem push, yank & version management",
    },
    visibilityDetails: {
      private: "Only scoped tokens and org members can resolve gems.",
      internal:
        "All organization members can install gems; gem push needs write.",
      public:
        "Anonymous compact index & gem downloads; push/yank require auth.",
    },
    supportsBrowserUpload: false,
    accentBadgeClass:
      "border-red-500/25 bg-red-500/10 text-red-700 dark:text-red-300",
    accentTileClass: "border-red-500/20 bg-red-500/5",
  },
  generic: {
    id: "generic",
    name: "Generic Artifacts",
    shortLabel: "Generic",
    protocolBadge: "HTTP + Range Resume",
    itemLabel: "Artifact",
    itemLabelPlural: "Artifacts",
    versionLabelPlural: "Versions",
    assetLabelPlural: "Files",
    highlights: [
      "Direct browser upload (up to 64 MiB) & CLI HTTP PUT (up to 256 MiB)",
      "Xet chunk deduplication automatically enabled for files ≥ 16 MiB",
      "RFC 9110 Range downloads, SHA-256/512/MD5 hashes & mutable tags",
    ],
    tokenPlaceholder: "e.g. release-uploader or cdn-fetch",
    tokenScopes: {
      read: "Download binary artifacts with HTTP Range resume",
      write: "Upload release bundles & move mutable artifact tags",
      admin: "Full artifact upload, tag assignment & version deletion",
    },
    visibilityDetails: {
      private:
        "Only scoped tokens and org members can upload or download files.",
      internal:
        "All organization members can download files; uploads require write.",
      public:
        "Anonymous HTTP GET/HEAD downloads allowed; uploads require auth.",
    },
    supportsBrowserUpload: true,
    accentBadgeClass:
      "border-emerald-500/25 bg-emerald-500/10 text-emerald-800 dark:text-emerald-300",
    accentTileClass: "border-emerald-500/20 bg-emerald-500/5",
  },
};

export function ecosystemProfile(ecosystem: string): EcosystemProfile {
  if (ecosystem in ECOSYSTEM_PROFILES) {
    return ECOSYSTEM_PROFILES[ecosystem as PackageEcosystem];
  }
  return ECOSYSTEM_PROFILES.generic;
}

export function EcosystemIcon({
  ecosystem,
  className = "size-4",
}: {
  ecosystem: string;
  className?: string;
}) {
  switch (ecosystem) {
    case "oci":
      return (
        <svg viewBox="0 0 24 24" aria-hidden="true" className={className}>
          {/* Stacked containers */}
          <rect x="4.5" y="9" width="3" height="2.6" rx="0.4" fill="#0DB7ED" />
          <rect x="8.2" y="9" width="3" height="2.6" rx="0.4" fill="#2496ED" />
          <rect x="11.9" y="9" width="3" height="2.6" rx="0.4" fill="#0DB7ED" />
          <rect
            x="8.2"
            y="5.8"
            width="3"
            height="2.6"
            rx="0.4"
            fill="#0DB7ED"
          />
          <rect
            x="11.9"
            y="5.8"
            width="3"
            height="2.6"
            rx="0.4"
            fill="#2496ED"
          />
          <rect
            x="11.9"
            y="2.6"
            width="3"
            height="2.6"
            rx="0.4"
            fill="#0DB7ED"
          />
          {/* Docker whale body & tail fluke */}
          <path
            d="M22.2 12.2c-.8-.6-2-.8-3-.5-.2-1.1-.8-2-1.7-2.6l-.4-.3-.3.4c-.5.8-.7 1.8-.4 2.7.2.5.4.8.7 1.1H2.3c-.2 0-.3.1-.3.3 0 3.7 2.2 7.2 6.8 7.2 5.4 0 9.6-2.5 11.5-7.1 1 .1 2-.1 2.5-.8l.2-.3-.8-1.1Z"
            fill="#2496ED"
          />
          <circle cx="7.4" cy="15.8" r="0.85" fill="#FFFFFF" />
        </svg>
      );
    case "pypi":
      return (
        <svg viewBox="0 0 24 24" aria-hidden="true" className={className}>
          {/* Upper Python snake (blue) */}
          <path
            d="M11.9 2.5c-2.5 0-4.3 1-4.3 3.1v2.2h4.4v0.8H6.1C4 8.6 2.5 10 2.5 12.5c0 2.4 1.3 3.9 3.6 3.9h1.4v-2c0-1.9 1.6-3.5 3.6-3.5h4.2c1.4 0 2.4-1 2.4-2.4V5.6c0-2-1.7-3.1-5.8-3.1Z"
            fill="#3776AB"
          />
          <circle cx="9.6" cy="5.5" r="0.95" fill="#FFFFFF" />
          {/* Lower Python snake (gold) */}
          <path
            d="M12.1 21.5c2.5 0 4.3-1 4.3-3.1v-2.2H12v-0.8h5.9c2.1 0 3.6-1.4 3.6-3.9 0-2.4-1.3-3.9-3.6-3.9h-1.4v2c0 1.9-1.6 3.5-3.6 3.5H8.7c-1.4 0-2.4 1-2.4 2.4v2.9c0 2 1.7 3.1 5.8 3.1Z"
            fill="#F5B82E"
          />
          <circle cx="14.4" cy="18.5" r="0.95" fill="#FFFFFF" />
        </svg>
      );
    case "npm":
      return (
        <svg viewBox="0 0 24 24" aria-hidden="true" className={className}>
          <rect x="3" y="3" width="18" height="18" rx="2.5" fill="#CB3837" />
          <path d="M6.5 6.5h11v11h-2.8V9.3h-2.7v8.2H6.5v-11Z" fill="#FFFFFF" />
        </svg>
      );
    case "cargo":
      return (
        <svg viewBox="0 0 24 24" aria-hidden="true" className={className}>
          {/* Top lid */}
          <path d="M12 2.5 3.5 7.2 12 12l8.5-4.8L12 2.5Z" fill="#FDBA74" />
          {/* Left face */}
          <path d="M3.5 7.2v9.6L12 21.5V12L3.5 7.2Z" fill="#EA580C" />
          {/* Right face */}
          <path d="M20.5 7.2v9.6L12 21.5V12l8.5-4.8Z" fill="#C2410C" />
          {/* Crate plank & diagonal bracing details */}
          <path
            d="M3.5 7.2 12 12l8.5-4.8M12 12v9.5M6.2 8.7v8.8M17.8 8.7v8.8M7.8 4.8l8.4 4.8"
            stroke="#7C2D12"
            strokeWidth="1.05"
            strokeLinecap="round"
            fill="none"
          />
        </svg>
      );
    case "maven":
      return (
        <svg viewBox="0 0 24 24" aria-hidden="true" className={className}>
          {/* Left wing (Maven crimson) */}
          <path
            d="M3 19.5V5.2l4.2 3.4 4.4 6.1-2.3 3.2L6.6 13v6.5H3Z"
            fill="#C71A36"
          />
          {/* Right sweep (Maven plum/violet) */}
          <path
            d="M21 19.5V5.2l-5.6 6.2-3.8 5.2 2.4 2.9 3.4-4.7v4.7H21Z"
            fill="#7C3AED"
          />
          {/* Feather apex highlight */}
          <path
            d="m7.2 8.6 4.8-3.8 4.8 3.8-4.8 6.4-4.8-6.4Z"
            fill="#E11D48"
            opacity="0.88"
          />
        </svg>
      );
    case "nuget":
      return (
        <svg viewBox="0 0 24 24" aria-hidden="true" className={className}>
          {/* Package lid and body */}
          <rect x="2.5" y="4" width="19" height="5" rx="1.5" fill="#60A5FA" />
          <rect
            x="3.5"
            y="8.5"
            width="17"
            height="12.5"
            rx="2"
            fill="#2563EB"
          />
          {/* Restore arrow */}
          <path
            d="M12 11v6.2m-3.2-3.1 3.2 3.2 3.2-3.2"
            stroke="#DBEAFE"
            strokeWidth="1.5"
            strokeLinecap="round"
            strokeLinejoin="round"
            fill="none"
          />
        </svg>
      );
    case "rubygems":
      return (
        <svg viewBox="0 0 24 24" aria-hidden="true" className={className}>
          {/* Faceted gem: crown above, pavilion below */}
          <path d="M7 3.5h10l4 5H3l4-5Z" fill="#F43F5E" />
          <path d="M3 8.5h18L12 21 3 8.5Z" fill="#BE123C" />
          <path
            d="M7 3.5 9.5 8.5 12 3.5l2.5 5L17 3.5M9.5 8.5 12 21l2.5-12.5"
            stroke="#FFE4E6"
            strokeWidth="0.9"
            strokeLinejoin="round"
            fill="none"
            opacity="0.85"
          />
        </svg>
      );
    default:
      return (
        <svg viewBox="0 0 24 24" aria-hidden="true" className={className}>
          <path d="M12 2.5 3.5 7.2 12 12l8.5-4.8L12 2.5Z" fill="#34D399" />
          <path d="M3.5 7.2v9.6L12 21.5V12L3.5 7.2Z" fill="#10B981" />
          <path d="M20.5 7.2v9.6L12 21.5V12l8.5-4.8Z" fill="#059669" />
          {/* Tape seal + artifact stripes */}
          <path
            d="m8 4.9 8.5 4.8v3.1l-2.3 1.3V11l-8.5-4.8L8 4.9Z"
            fill="#ECFDF5"
            opacity="0.9"
          />
        </svg>
      );
  }
}
