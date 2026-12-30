# Changelog

All notable Crab changes that affect public SDK, Python, agent, or data
integration surfaces should be recorded here before release.

## Unreleased

- Repositories with up to about 230,000 commits, such as Kubernetes, get the index that
  folder pages, file histories and blames on Crab Server answer from. Its commit graph
  may now take 256 MiB instead of 128 MiB. A server with the complete Kubernetes takes up
  to 3.1 GB of memory while it checks that index after a start. See
  [the limit](crates/crab-metadata/docs/browse.md#limit-the-size-of-a-graph).
- Crab Server uses Cellule 0.5.0 (formerly Cellar) at `f104f9385`, including changes to
  replication and checkpoints. A push to a busy repository no longer waits for
  seconds while Cellar uploads the repository's whole Cell database.
  Cellar merges replication files in the background to shorten restores of
  busy Cells and removes superseded files after checking ownership.
  `crab-server cells runtime` reports `0.5.0+f104f9385`. The peer protocol and
  follower state checksum changed. Use a fresh fleet and review the
  [runtime and upgrade notes](crates/crab-server/CELLAR.md#dependency-pins)
  before changing an existing installation.
- Clones of the same commit share one pack on Crab Server whatever client makes
  them. Until now only clients that request `sideband-all`, such as stock Git,
  shared it.
- Clones and fetches start sooner on Crab Server. Those of the same moment share
  their access checks and the proof of the node that owns the repository, and
  every node answers a client's first request itself. Packs of up to 4 MiB go out
  from memory.
  Making a repository private takes half a second longer to report success, so
  that no later fetch can still use the public access.
- Pushes to Crab Server no longer wait for webhook checks of earlier pushes, and
  preparing one no longer takes longer with every push since the last checkpoint.
  Checkpoints of a busy repository run less often, but before large pushes add up
  to more than the server can open.
- Hundreds of clients can use one repository of Crab Server at the same moment.
  Fetches that arrived together were sometimes refused with status 503. Pushes to
  many different branches waited for seconds, because the server stored too few
  branches at a time.
- Pushes to a repository with more than 64 branches stay fast when they bring
  files that another branch already has. Each one used to read what every branch
  of the repository reaches. Fetches by clients that still have a deleted branch
  did the same.
- Pushes to Crab Server keep the deltas that their clients send. A small edit writes
  about a quarter of the bytes to object storage, and waits for no read of a
  checkpoint that the node has read before.
- New branches and tags at older commits no longer make Crab Server list the whole
  history, and up to 1,024 refs can go through the push log at once.
- Clones start while Crab Server still writes their pack. The first clone after a push
  no longer compresses the repository again, and one of an old branch is as small as
  the stored packs.
- A client that is more than 1,024 commits behind no longer waits for native Git on
  Crab Server.
- Each node of Crab Server keeps copies of checkpoints and packs on its local disk. They
  take up to an eighth of the staging volume. Give that volume at least
  [four times the packed size](crates/crab-server/docs/limits.md#disk-and-shutdown) of
  your largest repository.
- The push log of Crab Server has a new format that earlier versions cannot read.
  [Upgrade all nodes at once](crates/crab-server/DESIGN.md#upgrade-all-nodes-at-once).
- Blame, file history and the last commit of each file open much faster on Crab
  Server the first time. They used to read the browse index and the versions of a
  file from object storage one after the other. A server now keeps a bounded copy
  of the index on its disk and reads many versions together. The copies are only a
  cache, and a restart begins without them.
- A reader who knows the ID of a removed commit can no longer get it from Crab
  Server while an Actions run retains it. A fetch with local history, a Crab file
  download or an Iceberg query used to return it.

## 2.0.0-alpha.4 - 2026-12-26

### Explore Blue Planet in Crab Playground

Once the container checks pass, start Crab Server from an empty directory
with Docker Compose v5.8.1 or newer. Keep the demo on loopback and use test data.

```sh
docker compose -f oci://ghcr.io/crabbuild/crab-server:playground up -d --wait --yes
```

Open the [dashboard](http://127.0.0.1:8788/) and run the survey query.
New volumes include four connected repositories. On an existing volume, use
**Playground settings** to replay with fresh examples and keep your work.

- Follow Git, Data and AI paths. Merge a field note, check missing readings
  and compare two Git LFS checkpoints on 1,000 test cases.
- Return to the guide from a sample, resume unfinished answers and see the
  merged CSV at the exact commit. Progress stays in the current browser.
- Review pull requests file by file, see blocking checks, preview merge
  methods and navigate stacked changes.

After publication, pin this version with `:playground-2.0.0-alpha.4`.
See the [walkthrough](https://crab.build/docs/server/quickstart) for the
separate team Playground and instructions to stop the stack.

## 2.0.0-alpha.3 - 2026-12-24

### Try Crab Server locally

Crab Playground starts Crab Server, its web UI, local RustFS and a
sample repository. After the container workflow finishes, run this in an empty
directory with Docker Compose v5.8.1 or newer.

```sh
docker compose -f oci://ghcr.io/crabbuild/crab-server:playground up -d --wait --yes
```

The rolling tag follows the latest tested alpha. To stay on this release,
use `:playground-2.0.0-alpha.3`.

Open [crab/hello](http://127.0.0.1:8788/crab/hello) and compare `sample`
with `main`. This loopback demo trusts the local operator. Use disposable data.
See the [quickstart](https://github.com/crabbuild/crab/blob/v2.0.0-alpha.3/crates/crab-server/deploy/README.md#try-a-published-image)
for recovery and the separate Keycloak test stack.

- The local dashboard guides you through Git, LFS, issues and pull requests.
  **View file** opens the correct revision, including the parent for deleted files.
- Git access offers write tokens to authorized writers and handles the delay
  while the server records a new sign-in.
- The CLI container includes Git LFS. The server evaluation image reports the
  release version.
- Crab Server now uses Cellar 0.4.0 and records branch and tag pushes in the
  repository Cell. Drain and upgrade all nodes together. Review the
  [runtime and upgrade notes](https://github.com/crabbuild/crab/blob/v2.0.0-alpha.3/crates/crab-server/CELLAR.md)
  before changing an existing installation. Production qualification is pending.

## 2.0.0-alpha.2 - 2026-12-23

The second Crab v2 alpha. Download the CLI archive from the GitHub prerelease,
or use the new container images. Stable updates and Homebrew remain on the
current stable release.

This alpha has no desktop installers. The alpha.1 installers remain available,
but they cannot read a repository after the format upgrade below.

### Before You Upgrade

- Repositories written by 2.0.0-alpha.1 remain readable, but pushing to them
  needs a one-time offline upgrade to root format 2. Stop every writer, back up
  the storage root, then follow the
  [offline format upgrade](https://github.com/crabbuild/crab/blob/v2.0.0-alpha.2/crab/docs/guides/repository-recovery.md#offline-storage-format-upgrade).
  Older tools cannot read an upgraded repository.
- `crab auth`, `crab status` and the new `repo`, `issue`, `pr` and related
  commands now work with Crab Server. Direct-storage commands moved under
  `crab storage` and `crab data`. Update scripts with the
  [command table](https://github.com/crabbuild/crab/blob/v2.0.0-alpha.2/crates/crab-cli/README.md#upgrade-serverless-commands).
- Rust SDK Cargo features were renamed: `write` is now `publish`, `content` is
  `files`, and `managed` is `service`.
- Source deployments of Crab Server must reconnect managed integrations,
  replace organization runner credentials and start from fresh organization
  state.

### Container Images

- `ghcr.io/crabbuild/crab:2.0.0-alpha.2` holds the CLI and `git-remote-crab`
  with Git and FUSE.
- `ghcr.io/crabbuild/crab-server:2.0.0-alpha.2` holds Crab Server and its web
  UI, for evaluation while native Cellar qualification is pending. Try it with
  the
  [quickstart stack](https://github.com/crabbuild/crab/blob/v2.0.0-alpha.2/crates/crab-server/deploy/README.md#try-a-published-image).
- Both support `linux/amd64` and `linux/arm64`.

### Crab Server

- GitHub-compatible API and personal access tokens for `gh`.
- Organizations with nested teams, SCIM provisioning, an audit log and
  offboarding.
- Branch merge queue, code scanning, code search and symbol definitions.
- Package registries for OCI and Helm, PyPI, npm, Cargo, Maven, NuGet,
  RubyGems and generic files.
- A Hugging Face Hub API and the S3 gateway in the same binary.
- Data Studio with Iceberg server SQL and indexing for large Parquet datasets.
- Git imports, read-only pull mirrors, webhooks, CI integrations and managed
  usage billing.

### CLI

- Sign in to Crab Server and work with repositories, issues, pull requests,
  projects and releases from the terminal. `clone`, `pull`, `push` and `ship`
  follow the selected Git remote.
- New repositories use linked root format 2, with faster pushes and fetches.
- Fixed Git filter setup when the path to `crab` needs shell quoting.
- Fixed `git stash` sometimes stalling for two minutes and then failing with
  `CRAB-E0081`. The filter now releases the staging lock while Git is idle. The
  fix does not cover Windows yet.
- Fixed experiment pulls skipping a retained workspace snapshot.
- Fixed `.` selecting nothing in `crab add`, `ship`, `hydrate`, `dehydrate`,
  `reset`, `adopt` and `unadopt`, including `crab ship` with no patterns. As in
  Git, `.` means the current directory.
- Fixed `crab add` and `crab dehydrate` hiding a same-size edit to another file
  from `git status`.
- Linux release binaries require glibc 2.39 (Ubuntu 24.04).

### Desktop

These changes ship as source in this alpha.

- Replaced Electron with a native shell on the system WebView, with a Ghostty
  terminal and a smaller packaged runtime. Saved SSH hosts and preferences
  carry over.
- Agent teams, agent worktree review and integration, ACP chat, and Workflow
  Studio with local execution.
- Fixed file menus falling off screen, extra worktrees resetting the open
  repository session, cleanup of language servers and terminals at shutdown,
  file preview replacement on Windows, unclear notebook kernel launch errors
  and Results plot selections.

## 2.0.0-alpha.1 - 2026-11-02

This is the first Crab v2 alpha. Download the platform CLI archive or desktop
installer from the GitHub prerelease. Stable updates and Homebrew remain on
the current stable release.

### Desktop

- Fixed daemon connections and default terminal startup on Windows. Live file
  descriptor handoff is Unix-only.
- Fixed Windows repository opening and dashboard activity hanging on Git
  subprocesses.
- Desktop shutdown closes local terminals and waits for the native sidecar
  to release storage sessions. Durable daemon terminals remain available
  after restarting the app.
- Show folder names for local repositories and workspaces opened on Windows.
- Fixed Linux terminal handoff closing idle sessions before they could reattach.
- Fixed Linux shutdown retaining browser files and connections in the persistent
  terminal daemon.
- Fixed unsigned installer packaging and worktree metadata persistence across
  Windows path spellings and filesystem aliases.
- Removed the desktop Kanban board, tracker integrations, and board automation.
  Agent tasks and workflows remain available; existing task history is retained.
- Added the Electron desktop app with the matching v2 CLI and native SDK sidecar,
  separate local and remote workspaces, and saved S3-compatible, GCS, and Azure
  storage connections with built-in connection testing.
- Added macOS Apple silicon and Intel installers, Windows x64 NSIS, and Linux
  x64 AppImage and DEB downloads, with a larger monochrome Crab app icon.
- Alpha desktop installers are unsigned. On macOS, use Privacy & Security to
  allow the app after the first launch attempt; macOS automatic updates are
  unavailable for this unsigned alpha. Windows may show a publisher warning.
  Download later alphas manually from the release page.
- Platform manifests and checksum files accompany the downloadable artifacts.


### CLI

- Linux release binaries target Ubuntu 24.04 compatible systems (glibc 2.39).
- Reset native Capsule storage schemas to version 1, retaining the latest
  authenticated layouts and resource bounds. Removed experimental-format readers,
  version-dependent geometry and `doctor --migrate-chunk-index`. Republish
  experimental repositories into a fresh bucket with a matching client; a fresh
  repository prefix alone does not isolate bucket-global hints. Historical
  qualification remains tied to its original binaries. Git/Xet/LFS dependency
  formats and the protocol-v2 namespace keep their independent contracts.
- Replaced per-page global chunk-hint rewrites with verified packed runs,
  size-tiered compaction, and authenticated negative filters.

- Restored Capsule push progress for `crab push` and the Git remote helper,
  including live phases, verified transfer totals, and JSONL progress events.
- Added colored transfer bars for Xet xorbs, shards, and capsules, individual
  activity rows for concurrent uploads, elapsed time, throughput, and estimated
  time remaining. Short terminals summarize additional workers; redirected
  output retains plain phase updates.

### Cell Runtime

- Consolidated SQLite replication on the canonical `CellRuntime`/`CellReplica`
  path and hard-removed the standalone `crab-ltx` epoch-head, paged database,
  and compaction-scheduler APIs. Objects written by the tagged standalone
  layout are not read as Cell roots; migrate them with an explicit offline
  export/import procedure before upgrading.

## 1.2.4 - 2026-09-14

### S3 Gateway

- Completed conditional mutation support and accepted empty list delimiters for
  broader S3 client compatibility.
- Added configurable Git blob thresholds, bounded sustained request
  amplification, and expanded ecosystem and large-repository qualification.

### Git And Durability

- Preserved Git visibility while restoring flat incremental-push latency and
  reducing object-store requests.
- Rebuilt missing Git object-locator sidecars and made concurrent prepared-xorb
  publication converge safely on the winning durable result.
- Recovered native pushes from durable receipts after interrupted HTTP receive
  operations.

### Hosting And Repository Experience

- Added durable multi-cloud deployment support, a one-command Compose stack,
  and readiness protection during server drain.
- Added richer blame and discussion views, format-aware file previews, and an
  interactive data workbench for repository content.

### SQLite Replication

- Added the `crab-ltx` crate for checksum-verified SQLite WAL capture,
  replication, sparse storage, recovery, and compaction.

## 1.2.3 - 2026-09-11

### S3 And Reliability

- Hardened S3-compatible streaming, burst-load handling, and large-object
  clone paths.
- Added bounded response-stream idle handling and expanded gateway metrics,
  deployment, and qualification coverage.

### Git And Performance

- Reduced clone latency by overlapping catalog scans with pack transfer.
- Kept incremental push latency flat during owner maintenance by caching
  immutable ref transactions and reusing unchanged repository snapshots.

### Rust SDK

- Unified the public repository API and aligned executable capability versions.
- Completed workflow and recovery qualification and replaced SDK README
  snippets with compilable examples.

## 1.2.2 - 2026-09-09

### Git And Progress

- Added live progress reporting for clone and large-push operations, including
  Git pack counts, transferred bytes, and transfer rates.
- Improved interactive and JSONL output so long-running Git operations expose
  their current phase instead of appearing stalled.
- Documented clone and push progress events and their structured fields.

## 1.2.1 - 2026-09-09

### SDK And S3

- Delivered the complete Rust SDK for local and remote repository workflows,
  including clone, fetch, push, recovery, and qualification coverage.
- Added the S3 gateway service with streaming and multipart object operations.
- Expanded S3-compatible read and write paths with selective range handling and
  foreground-write scheduling.

### Git And Performance

- Accelerated large-repository clones and kept incremental push latency bounded.
- Improved first-time push guidance when a repository has no initialized
  remote.

## 1.2.0 - 2026-09-08

### Git And Large Files

- Hardened resumable uploads, bounded push publication, native Git
  compatibility, and mirror reconciliation.
- Reduced add and edited-push latency with larger classification batches,
  cached preparation, paged deduplication, and batched staging retirement.
- Batched previsibility index publication and tightened data integrity,
  cleanup, and diagnostic contracts across shared crates.

### Hosting And Cache

- Added authenticated Git hosting and repository collaboration.
- Consolidated canonical reads and hardened local cache behavior.
- Hardened the macOS NFS mount lifecycle.

### Documentation

- Standardized repository object-store layout documentation, moved the
  pointer specification to crab.build, and refreshed embedded agent skills.
- Published the Kubernetes RustFS benchmark and Rust SDK design plan.

## 1.0.1 - 2026-08-31

### Push And Large Files

- Published large-file indexes before refs so newly pushed file versions are
  visible to readers only after their index data is available.
- Bounded metadata shard replay and isolated reconstruction cancellation to
  prevent large repositories or one failed file from exhausting a push or
  hydrate operation.

## 1.0.0 - 2026-08-31

### Open Source Launch

- Established `crabbuild/crab` as the canonical open-source repository and
  reset the public release line to 1.0.0. Pre-launch development snapshots are
  recorded below by date only.
- Shipped the serverless Git remote helper, direct object-storage large-file
  workflow, partial-clone support, protected publication, and safe repository
  maintenance as the open-source launch baseline.
- Published native ARM64 and x86_64 archives for macOS, Linux, and Windows with
  checksums, build-provenance attestations, public installers, self-update
  support, and the `crabbuild/tap/crab` Homebrew formula.

## 2026-08-27

### Git And Large Files

- Made Crab LFS a direct object-storage workflow with bounded transfers,
  publication coordination, lock ownership, and fail-closed push behavior.
- Hardened partial clone, fetch, push, and remote-pack maintenance for large
  repositories, including generation-aware visibility and bounded locator work.
- Added safer mixed LFS/Xet conversion and filtering, with expanded regression
  coverage across checkout, fetch, transfer-agent, and concurrent publication
  paths.

### Storage And Performance

- Hardened repository and bucket garbage collection so referenced content and
  grace-period objects remain protected while remote collections scale.
- Added geometric remote-pack compaction and reduced lock, listing, and
  publication amplification on hot repositories.
- Moved xorb maintenance under `crab optimize` and expanded RustFS performance
  qualification for repository creation and large-repository workflows.

### Release And Distribution

- Consolidated release publishing into the open-source repository's tag-driven
  GitHub Actions workflow; local tooling can build but cannot publish or replace
  release assets.
- Added native ARM64 and x86_64 archives for macOS, Linux, and Windows,
  checksums, packaged-binary smoke tests, and GitHub build-provenance
  attestations.
- Made the installer, self-updater, release badge, and Homebrew formula consume
  releases from `crabbuild/crab`.

### Documentation And Website

- Launched the learning library and file-backed blog with improved navigation,
  structured SEO data, and responsive architecture and workflow diagrams.
- Added direct-storage Crab LFS onboarding and expanded large-file, GC,
  optimization, and Continuity architecture guidance.

## 2026-08-22

### Release Automation

- Build the macOS, Linux, and Windows release archives natively on x86_64 and
  ARM64 GitHub-hosted runners, execute each packaged CLI before publishing,
  and attach build-provenance attestations to all six archives.

### CLI Add And Push

- Unified native and remote-helper push on one fail-closed dependency pipeline
  with exact per-ref outcomes, generation-pinned Git/file acceleration, and a
  manifest-CAS commit receipt.
- Made large-file add record one versioned CDC recipe and unique local payloads
  without an eager second full-xorb write. Push packs only origin-missing unique
  chunks through a bounded, backpressured pack/upload pipeline.
- Added batch/path recipe leases, immutable push snapshots, legacy staging
  quarantine, cache-to-origin repair, pre-CAS GC-root union, registry repair,
  and manifest-scoped metadata/Git membership rebuild diagnostics.

### Rust SDK

- Documented the `crab-sdk` package boundary, pre-1.0 compatibility policy,
  public API inventory, deferred methods, and adoption roadmap in
  `crab/docs/guides/sdk-platform.md`.
- Clarified that the SDK is the read-first programmatic surface. Repository
  mutation, push locking, GC, and protected publishing remain CLI/Git remote
  helper responsibilities.
- Added URL-opened `CrabRepository::log` support through the SDK-managed remote
  pack cache.
- Added URL-opened `CrabRepository::diff` support through the SDK-managed
  remote pack cache and shared metadata resolver.
- Added structured SDK errors for invalid caller input and intentionally
  unsupported modes, replacing generic internal errors for malformed globs,
  inverted byte ranges, and URL-opened prefetch-profile loading.
- Added public Rust SDK examples for URL opens, snapshot reads, traversal,
  range streaming, diff, prefetch progress, auth status, and health.

### Python Data Access

- Documented the Python package boundary for stable SDK read wrappers,
  structured exceptions, file-like readers, async APIs, and optional
  integration extras.
- Recorded that dataframe, fsspec-style, ML, and notebook dependencies should
  stay optional rather than becoming base package requirements.

### Agent And Data Integrations

- Documented the planned read-only agent/tool package boundary, including
  bounded reads, policy controls, audit events, and evidence bundles.
- Documented the initial ETL/data-platform integration direction: pinned input
  resolution, prefetch, lineage manifests, table-format coexistence, catalog
  export, and candidate-branch publish flows.
