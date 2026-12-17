# Crab Packages technical design and implementation plan

Status is proposed. Repository baseline is `48c316ed31b8` on `origin/main`.
Competitor documentation reviewed on 2026-12-05.

Crab Packages gives organizations and personal accounts a place to publish,
discover, install, promote, and restore versioned packages with standard clients.
Run the registry in `crab-server` and keep package bytes in operator-owned object
storage. Use Git to identify the source revision and Crab/Xet to reduce storage
where working-set measurements justify it. Keep one authoritative catalog for
the packages clients can install.

The first release is a private OCI image registry. Reach GitHub Packages
coverage next, then ship the additional Buildkite registry ecosystems and
management workflows. The proposed target is the union of those documented
workflows, with separate release gates for competitor previews and composite
registries. Client protocol compatibility is required. Vendor API URLs, token
formats, SaaS billing, and UI appearance are outside the compatibility contract.

## 1. Parity and release claims

| Capability | Reference behavior | Crab release proof |
| --- | --- | --- |
| Ownership and visibility | GitHub supports org and personal ownership, granular or repository-linked permissions, and anonymous public container pulls. Buildkite organizes source registries by ecosystem and team. | Create by API and UI, publish under both owner kinds, exercise private, org-only and public policies, and verify inherited and explicit grants. R1 ships private org scope. R2 completes GitHub ownership and visibility. |
| Package lifecycle | GitHub lists, deletes and restores packages and versions. Buildkite lists package metadata and supports copying in selected ecosystems. | Browse versions, assets, source, dependency metadata and checksums where available. Delete and restore through UI and API. Test copy between registries and track its destination provenance. R2 and R4. |
| Clients | GitHub documents container, npm, Maven/Gradle, NuGet and RubyGems. Buildkite adds the ecosystems in section 6. | Qualify each supported publish, install and discovery path against standard clients. R1–R3. |
| Automation and permissions | GitHub workflows receive repository-linked package access. Buildkite documents user, team, registry tokens and constrained external OIDC. | Issue, rotate and revoke package credentials. Exercise Crab workflow identity and GitHub Actions, Buildkite and CircleCI OIDC with scoped positive and denied cases. R2 and R4. |
| API, notifications and migration | GitHub offers Packages REST, selected GraphQL operations and webhooks. Buildkite offers REST, GraphQL, restricted portals, package-created webhooks and import workflows. | Document equivalent Crab operations, test cursor pagination and authorization, exercise restricted saved GraphQL operations, verify signed delivery and replay, and qualify supported imports. R2 and R4. |
| Storage and supply chain | Buildkite documents operator-supplied S3 and preview GCS, and SLSA provenance. GitHub documents build attestations and OCI publication. | Qualify per-registry storage placement, backup and recovery, digest-bound attestations and policy enforcement. R4. |
| Extended registry behavior | Buildkite documents Hugging Face model hosting as a customer preview and advertises upstream package controls. The supplied UI marks Composite Registry as coming soon. | R5 qualifies model upload/download at a pinned revision and composite routing, caching, and approvals independently. State preview status and the supported upstream protocols in release notes. |

Sources: [GitHub Packages overview](https://docs.github.com/en/packages/learn-github-packages/introduction-to-github-packages),
[permissions](https://docs.github.com/en/packages/learn-github-packages/about-permissions-for-github-packages),
[REST](https://docs.github.com/en/rest/packages/packages),
[delete and restore](https://docs.github.com/en/packages/learn-github-packages/deleting-and-restoring-a-package),
[Buildkite ecosystems](https://buildkite.com/docs/package-registries/ecosystems),
[registry management](https://buildkite.com/docs/package-registries/registries/manage),
[package API](https://buildkite.com/docs/apis/rest-api/package-registries/packages),
[private storage](https://buildkite.com/docs/package-registries/registries/private-storage-link),
[Hugging Face preview](https://buildkite.com/docs/package-registries/ecosystems/hugging-face),
and [Buildkite upstream controls](https://www.buildkite.com/platform/package-registries/).
The advertised upstream controls establish product intent. Section 8 specifies
Crab's behavior where there is no public wire contract.

## 2. Components and ownership

```mermaid
flowchart LR
    Clients["Docker, package managers, CI"] --> Adapters["crab-server protocol adapters"]
    Browser["Crab UI and API clients"] --> Management["Packages management API"]
    Adapters --> Access["Product identity and registry admission"]
    Management --> Access
    Access --> Operations["Shared registry operations"]
    Operations --> Catalog["Registry Cell and transactional event log"]
    Operations --> Payloads["Registry-scoped object storage"]
    Catalog --> Workers["Index, webhook, copy and retention workers"]
    Workers --> Payloads
    Git["Crab source repositories"] --> Access
```

| Owner | Responsibility and code entry point |
| --- | --- |
| Public HTTP | Add a registry host and protocol dispatch in `crab-server`. Use the current HTTP composition boundary for common host, identity and request policy. Give native routes their own protocol-shaped errors and upload deadlines. [Router](../../../crates/crab-server/src/server/http/mod.rs). |
| Product and storage policy | Proposed `crates/crab-server/src/packages/` owns publish, resolve, download, copy, restore, and retention. Protocol adapters translate requests into these operations. Follow the existing S3 server adapter's composition pattern. [S3 adapter](../../../crates/crab-server/src/s3/mod.rs). |
| Catalog | Add a Registry Cell keyed by immutable registry UUID. Reuse Directory and Organization identity, team and lifecycle authorities. Keep namespace routing as an owner-indexed mapping. Follow the repository catalog's name and transaction patterns for routing, and use explicit creation and retirement receipts across the mapping and the Registry Cell. [Cell addressing](../../../crates/crab-server/src/cells/address.rs), [repository catalog partitions](../../../crates/crab-server/src/cells/catalog/mod.rs), [Cellar contract](../../../crates/crab-server/CELLAR.md), [organization membership](../../../crates/crab-server/src/server/organization_membership/mod.rs). |
| Object I/O | Use `crab-storage::Store` for bounded streaming, ranged reads and qualified conditional operations. Give each registry a dedicated root and retention domain. [Store](../../../crates/crab-storage/src/store/mod.rs). |
| Events and UI | Commit events with catalog mutations. Deliver through existing webhook infrastructure and add package views to `packages/ui` beside organization and repository navigation. [Webhook service](../../../crates/crab-server/src/server/webhooks.rs), [organization route](../../../packages/ui/src/lib/organization-route.ts). |
| Workflow and source | Keep `crab artifacts` as the build-output catalog. Add an explicit publish/import operation that reads a verified output or exact Git revision and submits it through registry admission. [Artifact contract](../design/artifact-registry.md), [artifact implementation](../../../crates/crab-workflow/src/artifact.rs). |

Cellar is pinned to `cellar-main 0.1.2` at this baseline. Phase R0 qualifies the
transaction, alarms, recovery, and read-after-write paths on the pinned native
runtime. Keep object writes, network I/O, and archive parsing outside Cell
transactions. Registry streaming uses internal storage APIs. Public SDK exposure
requires its own compatibility and qualification decision.

### Extension contract

Compile one native adapter per protocol into `crab-server`. Share package
operations across adapters, the management API, and import jobs. Prove the
boundary with OCI and npm before freezing an adapter interface. Expose
capabilities from the registered adapter and active storage policy so the UI
and API use the same supported operations.

| Boundary | Contract |
| --- | --- |
| Native adapter | Own coordinate normalization and comparison, wire authentication and error shape, input parsing and media types, required content edges, and index rendering. Return bounded typed metadata and references to staged assets. OCI submits a manifest graph. npm submits a version, tarball and dist-tags. APT derives signed indexes from a committed snapshot. |
| Registry operations | Own admission and quota enforcement, upload sessions, canonical asset and version commits, mutable pointer history, disclosure, audit, and retention. Take a normalized coordinate, asset receipts, typed references and authorized mutations. Validate scope and existence of every referenced asset at commit. |
| Blob storage | Own the byte stream, digest, size, ranges, locator revisions and retention holds. Blob methods receive an authorized read or write context and remain independent of package coordinates and wire metadata. |

Persist a stable ecosystem ID and a versioned, size-bounded native metadata
record beside the shared catalog fields. Preserve native content bytes where
identity depends on them. Keep version comparison and release completeness
with the adapter. Store required content edges in shared catalog records so
copy, restore and GC can traverse them for every format. Dependency metadata
describes install requirements. It grants no access and creates no retention
edge to an unrelated package by default.

Keep the first contract internal. A new format adds a native adapter, any
versioned metadata migration it needs, and client qualification. Core format
branches require a demonstrated invariant shared across protocols. Add a
shared contract suite for publish/replay, asset identity, disclosure, delete,
and restore. Run it for OCI and npm and add protocol-specific assertions for
multi-asset versions, mutable aliases, and generated indexes as those formats
land. Gate new persisted metadata or locator versions on serving peer support.

### Namespace and persisted records

- Management lives under the Crab API, with registry UUIDs as stable resource
  keys and owner-qualified list routes. OCI uses
  `registry.example.com/v2/<owner>/<registry>/<image>/...`. Other client URLs use
  a separate packages host path `/<owner>/<registry>/<ecosystem>/...` with each
  protocol's native suffixes. Resolve routes once to an immutable owner and
  registry. Keep the registry slug and ecosystem fixed after creation and allow
  display settings to change. Reserve the slug before Cell initialization and
  activate routing only after the Cell commits initialization. On deletion,
  retire the catalog under a tombstone before releasing routes. Reconcile
  unfinished transitions using their creation or retirement receipts. Reject
  namespace collisions, ambiguous encoding, and path traversal.
- Catalog records include registry policy and storage binding, normalized package
  coordinate, immutable publication, assets and native manifests, aliases,
  access grants, upload sessions, package-to-blob links, pins, tombstones, and
  events. Every version has an ecosystem-specific key and a publication UUID.
  Store the original spelling for presentation. Scope versions by ecosystem
  rules such as architecture, classifier, filenames, or OCI digest.
- Store exact bytes under a registry UUID and storage-binding generation. Index
  each payload by SHA-256 and byte length. Keep protocol-required integrity
  values and the backend locator as distinct fields. An OCI config, layer,
  manifest or index keeps its original bytes and public digest. OCI media type
  belongs to its descriptor or manifest, independent of the storage locator.
- Immutable coordinates reject replacement with different content. Model OCI
  tags, npm dist-tags, Maven snapshots and other mutable channels explicitly.
  Native writes follow the protocol's concurrency behavior. Management
  promotion and rollback use compare-and-swap, record the previous pointer and
  actor, and leave the original version intact.
- Associate provenance with source repository UUID, exact commit, producer
  identity and build attempt when proven. A supplied source URL is display
  metadata. Linking a repository, proving commit provenance, and enabling
  permission inheritance are separately authorized operations. An optional
  export job writes digest-pinned catalog snapshots to Git by event sequence.
  Package clients always resolve through the live catalog.

## 3. Publication, reads, and reclamation

### Publish and recover

1. **Reserve.** Authenticate and bind the upload to the registry UUID, package
   scope, credential and policy revisions, storage binding, expiry and byte
   allowance. Persist an opaque upload ID and committed offset. Create resumable
   parts under an upload prefix. A successful offset reply means the referenced
   parts and offset are durable. Claim offset changes by revision, recover the
   last confirmed offset across nodes, and reclaim uncommitted parts after expiry.
2. **Verify and stage.** Stream under bounded memory and scratch quotas, enforce
   declared and actual sizes, and compute the required digests. Store verified
   bytes with create-only semantics or validate the already-present immutable
   body before reusing it. Obtain a durable receipt for the exact storage
   generation, digest and size. Pin staged bytes against GC before writing them.
3. **Commit.** Revalidate authorization and coordinate. In one Registry Cell
   transaction, consume the receipt, add the version and graph edges, update
   protocol pointers and append an audit event and outbox entry. Reject missing
   required dependencies. OCI finalized blobs get repository-scoped membership
   before manifest upload, so native clients can resume and check them. OCI
   subject links follow the spec's out-of-order rule.
4. **Resolve retries.** Native retries use upload or digest identity.
   Management mutations use actor-bound idempotency keys and a canonical request
   fingerprint. The same key and payload returns the recorded result. A
   different payload conflicts. After an ambiguous reply, query the exact
   receipt before attempting another effect. Publish succeeds only after the
   catalog commit. Indexing, notifications and exports replay from the outbox.

One package can have several separately published assets. Record completeness
according to the ecosystem. For a multi-file publish or imported release that
requires atomic visibility, stage all members and expose them as one publication.
For protocols that publish files independently, such as Python distributions,
commit each accepted asset atomically and preserve all previously accepted
assets. Generated indexes refer only to committed, installable bytes.

Generated indexes read a package's versions, and its files where a format lists
every file, in pages that each fit one Cell reply, so they list every live
version. Past 20,000 versions, 100,000 files or, for an index of every package
such as PyPI's root, 100,000 packages, an index answers 409 rather than omit
any: clients retry a 5xx, but the index stays too large until versions are
deleted. Package and container image lists, Cargo and NuGet search, a
package's tags and registry usage likewise read in pages or SQL totals, so
none stops at a fixed count. Tag pages and usage check versions through a
narrow index of each version's state, since a lookup in the versions table
reads every row it compares in full, README included.
Publication refuses a version whose stored metadata would encode past
1 MiB, or a file record past 256 KiB, so one version always fits a page. The
package page reads one version's record with counts over every version, then
pages through the versions, newest first and deleted ones included, and
through the chosen version's files. A yank
or deprecation message holds at most 16 KiB and counts toward its version's
metadata; one that would grow the version past 1 MiB is refused with 413.
RubyGems downloads
name only `{name}-{version}.gem`, which can split into a gem name and version
in several ways. Within a registry, each gem file name therefore belongs to the
first gem that publishes it.

For signed and static repositories, build each index generation from one
catalog snapshot. Upload the payloads, checksums, index files and signatures,
then compare-and-swap the active generation. Concurrent publishers retry from
the latest snapshot. Preserve content-addressed child index URLs for clients
that read the prior root. For protocols with fixed child URLs, retain a
coherent old view when the protocol can select it and qualify revalidation
when it cannot. A failed build leaves the previous generation readable.

### Read and delete

- Resolve package membership and effective read access before any backend lookup,
  cache disclosure, or signed redirect. Use the protocol's content type, length,
  digest and range behavior. For downloads from Xet, verify scoped reconstruction
  before enabling the representation. Tie direct URL and cache lifetimes to the
  promised revocation and retention window. Start with server-proxied private
  reads and range support.
- Tombstone deletes transactionally and hide them from normal lookup. Adopt a
  proposed 30-day restore window with auditable legal/security purge as a
  separate operation. Restore only while the namespace is compatible and the
  complete graph is still retained. Retagging alone keeps the old digest
  addressable until its retention policy permits removal. Unlisting or yanking
  uses ecosystem semantics where clients distinguish it from deletion.
- Retention rules remove package versions through that same tombstone, so a
  removed version stays restorable for the restore window. A registry's rules
  keep each package's newest N versions, ranking yanked versions last, and
  every tagged version. They remove the rest once they are at least D days old.
  A RubyGems version counts once with all its platform builds, which stay or
  go together and age from the newest build. Saving rules first enrolls the registry in the registry catalog. A sweep
  claims due registries there once a day, so replicas never repeat a registry,
  and an idle fleet costs one catalog read an hour. Container image registries
  take no rules yet. Until registry GC lands, tombstones are not purged and
  their bytes are not reclaimed.
- Own registry GC separately from Git repo GC and bucket lifecycle rules.
  Retain live versions, recently finalized OCI blobs, image indexes and child
  manifests, attachments and referrers, restore windows, active uploads, copy
  pins, published index generations, and active transfer holds. Inventory
  candidates by registry and storage generation. A sweep claims each candidate
  under its catalog revision, confirms there are no roots or writer pins, and
  deletes the exact object generation using provider-qualified semantics.
  Publishers encountering a claimed object wait for confirmed deletion and
  then restage verified bytes. Keep the tombstone and retry ambiguous deletes.
  Start with GC disabled and qualify mark, restore, and delete races before
  enabling physical reclaim.
- Copy and promotion take different paths. Moving an alias inside a registry
  changes metadata. Cross-registry copy acquires a source retention pin and
  destination write admission, verifies and stages bytes in the destination,
  and commits the destination once. Preserve lineage and original digests.
  Never let failure in copy alter the source version.

### Whole objects, Git LFS, and Xet

Ship a whole-object backend first. Keep two forms of reuse measurable.
Registry-local whole-object deduplication reuses identical layers by digest.
Authorized OCI mounts can skip the client upload of an existing layer when
the source and destination image repositories share the same Crab registry
and storage domain. The mount adds destination membership only after source
read and destination push checks. Xet chunk deduplication reuses matching byte
ranges across distinct blobs, including versions of the same large file. The
registry owns its physical namespace, and existence grants no client access.

Keep LFS semantics at the Git import boundary. Resolve the pointer using the
authorized source repository and verify its OID and size, then publish the
resolved bytes. The same flow can hydrate a native Crab pointer or read a
workflow artifact. Lock and verify the exact source revision during import.

#### Xet storage for exact package bytes

Benchmark after R1 and qualify Xet for selected large workloads independently
of composite registries. Reuse chunking, xorb construction and verified range
reconstruction from
[Crab preparation](../../../crates/crab-remote/src/prepare/native.rs) and
[Crab hydration](../../../crates/crab-read/src/hydrator/mod.rs). Current native
preparation shares the builder and candidate inventory within a preparation
call. Its S3 caller prepares one source at a time. Registry reuse across
separate finalized uploads needs a durable chunk candidate lookup and a
retained recipe owned by the registry. Use the existing candidate and
reconstruction mechanics where their contracts fit. [S3 content path](../../../crates/crab-server/src/s3/content.rs),
[candidate storage](../../../crates/crab-metadata/src/capsule_protocol/chunk_candidates/store/mod.rs).

1. **Convert.** Begin with a bounded background job on a finalized whole
   object. Read the exact uploaded bytes, compute content-defined chunks, and
   reuse verified placements in the same registry and storage-binding domain.
   Pin reused xorbs while selecting them and commit a complete offset-aware
   recipe with newly written xorbs. Keep the chunk lookup internal and
   rebuildable from committed storage metadata. Losing the lookup can reduce
   reuse while committed recipes continue to serve reads.
2. **Verify and activate.** Reconstruct and verify the original wire digest
   and size before switching the blob locator by compare-and-swap. Retain the
   prior whole object for in-flight reads and a bounded rollback window. One
   active locator serves the blob. Both locator generations and their
   dependencies are protected until the respective holds expire. A failed or
   abandoned conversion leaves the current locator usable.
3. **Serve.** Resolve package access and the logical blob identity first.
   Return the original media type, length and digest. For a range request,
   resolve only the needed recipe spans, verify their chunks and delivered
   length, and bound read amplification. Hold the selected recipe generation
   through completion. Whole-object redirects are available only when the
   selected locator can serve the exact object. Xet-backed downloads stream
   through the server initially. Surface corruption and missing chunks as
   failed transfers even when the response has started.

OCI descriptors identify the stored byte stream. The image config's DiffID
identifies the uncompressed tar. Chunk the original wire stream and preserve
the descriptor digest across conversion. Gzip and zstd may reduce byte
similarity between rebuilt layers, and gains depend on the build and layer
layout. Start with large related checkpoints, uncompressed artifacts and
controlled OCI corpora. Use layer separation and reproducible builds to
increase reuse of unchanged OCI layers. See [OCI descriptors](https://github.com/opencontainers/image-spec/blob/v1.1.1/descriptor.md),
[OCI DiffID](https://github.com/opencontainers/image-spec/blob/v1.1.1/config.md#layer-diffid),
[OCI mounts and ranges](https://github.com/opencontainers/distribution-spec/blob/v1.1.1/spec.md),
and [Docker build cache and layering](https://docs.docker.com/build/cache/optimize/).

Compare Xet with the whole-object baseline after layer deduplication. Include
identical layers, a rebuilt image with one changed gzip or zstd layer, large
uncompressed layers, and versioned checkpoint or data files. Measure net
physical bytes including recipes, indexes, and retained copies, object-store
requests and transferred bytes, conversion CPU, scratch usage, and cold/warm
full and range pull latency. Reuse contiguous spans when that meets the pull
budget. Before enabling a profile, verify byte-identical native pulls and
ranges, restore and GC racing with conversion, and an authorization denial
when two repositories share physical bytes. Standard Docker clients still
send new layer bytes to the registry and pull complete requested bytes or byte
ranges. Background conversion can lower retained storage after the whole
object retires and adds conversion I/O. A future ingest path that writes chunks
directly can reduce origin writes where it finds reuse. Client transfer savings
require whole-layer reuse or a separately qualified client protocol. See
[Xet chunk reuse and read locality](https://huggingface.co/docs/xet/deduplication)
and [Crab model workload evidence](../benchmarks/capsule-v2-xet-100g-rustfs-ga.md).

## 4. Access and supply chain

- **Visibility.** Start private. Add internal visibility for active members
  of the owning organization and public anonymous downloads where the ecosystem
  supports them. An explicit `Everyone` grant means active organization
  members. Registry visibility is a ceiling for package visibility. A
  registry can contain packages with tighter visibility. Discovery, release
  links, dependency metadata, counters and `HEAD` requests use the same
  disclosure policy as downloads.
- **Roles.** Separate owner administration, registry management, publication,
  read, and delete/restore permissions. Support user and team grants plus an
  explicit linked-repository inheritance mode. Resolve current team and
  repository authority by UUID. A credential caps access by operation, target
  and lifetime. Treat repository transfer, org removal, credential revocation,
  and changes in package visibility as admission changes. For an inherited
  write, hold the source policy admission lease through the commit and check the
  registry policy generation in the committing transaction. Abort on lease loss
  or generation change. Prove the ordering and lease fencing in R0 before
  enabling inherited writes.
- **Credentials.** Support revocable read-only registry tokens and scoped user
  credentials, with a one-time secret display. OCI uses the standard scoped
  challenge/token exchange. Workload tokens are short-lived, scoped to registry
  and operation, and bound to current policy. Validate issuer, audience, time,
  and configured workload claims during CI exchange. Start with explicit
  GitHub Actions, Buildkite and CircleCI provider profiles and test that an
  untrusted fork or workflow ref cannot receive publish rights. Native Crab
  Actions can join through an attempt-bound identity when its runner contract
  is ready. Existing Git-only credentials retain their scopes.
- **Provenance and approval.** Store signatures, SBOMs and SLSA attestations
  against the exact artifact digest. Distinguish uploaded, verified and
  policy-approved states. Check trusted issuer and signer, digest binding,
  and workflow or builder identity. Verify on publish/promotion when policy
  requires it. For private staging or quarantine, allow authorized inspection
  without exposing the candidate to package resolution. Store scan results with
  scanner and advisory snapshot identity, and reevaluate when policy changes.
  OCI uses referrers, and the other adapters expose provenance through their
  qualified native metadata and the management API.
- **Resource boundaries.** Limit upload bytes, sessions, concurrency, archive
  entry counts, expansion ratio and parsing time. Inspect metadata through
  bounded parsers and stream package contents. Authenticate before serving
  redirects. Apply destination allowlists and credential isolation to external
  fetches. Record event actor and scope without secrets, tokens or private
  package URLs in public telemetry.

References: [GitHub Actions package access](https://docs.github.com/en/packages/managing-github-packages-using-github-actions-workflows/publishing-and-installing-a-package-with-github-actions),
[Distribution token authentication](https://distribution.github.io/distribution/spec/auth/token/),
[Buildkite OIDC](https://buildkite.com/docs/package-registries/security/oidc),
[Buildkite SLSA workflow](https://buildkite.com/docs/package-registries/security/slsa-provenance),
and [baseline SLSA provenance](https://slsa.dev/spec/v1.1/provenance).

## 5. Management, UI, and operations

Use typed request and response models for registry create, list, read, update
and delete, package and version list/details, multipart asset ingest and
finalization, alias compare-and-swap, delete and restore, copy and import jobs,
permissions, credential issue and revoke, webhooks, and usage. Draft and freeze
paths with the existing Crab API conventions before releasing R1. Page all
catalog lists with opaque cursors tied to the authorized query. Version
mutations return a stable publication or operation ID, and long-running jobs
expose progress and actionable failure. GraphQL and scoped saved operations
in R4 call those same application operations.

The proposed REST shape uses owner-qualified collection routes and registry
UUID resource routes under the existing API base.

| Example route | Contract |
| --- | --- |
| `GET, POST /owners/{owner}/package-registries` | List or create. A list reads each registry's record and usage; `routes_only=true` names registries from the catalog alone. Creation takes ecosystem, display settings, visibility and initial grants. |
| `GET /owners/{owner}/package-registries/{slug}` | Inspect one registry by the slug in its links, without paging the owner's list. |
| `GET /package-registries/{registryId}/packages` | Page packages in name order, 50 at a time. `q` matches names and display names ignoring case, `skip` offsets the page, and the reply counts every match. |
| `GET /package-registries/{registryId}/images` | Page a container registry's images the same way. `q` matches image names. |
| `GET, PATCH, DELETE /package-registries/{registryId}` | Inspect or update a registry or request retirement. Policy edits require the current revision. |
| `GET /package-registries/{registryId}/packages/{packageId}/versions` | Return visible versions, checksums and asset metadata with a continuation cursor. |
| `DELETE /package-registries/{registryId}/versions/{versionId}` and `POST` on its `/restore` subresource | Update the version's visibility and restore record. Return the resulting state or a typed conflict. |
| `PUT /package-registries/{registryId}/packages/{packageId}/aliases/{alias}` | Require the expected alias revision and target version. Return the new revision and audit event ID. |
| `POST /package-registries/{registryId}/imports` and `GET /package-registries/{registryId}/operations/{operationId}` | Return a durable operation ID and expose progress and final receipts. |

Authorize the registry and verify all child IDs in the resolved registry.
Native adapters preserve client error formats. Management returns typed
conflicts, quota errors and retry information with a request ID.

The UI ships with each backend slice. Registry creation includes name,
description, ecosystem, visibility and initial grants. Show the package list
with search and pagination, version details with checksums and provenance,
client-specific setup and publish instructions, and access, retention,
storage and webhook settings. Add package links to repository views when
authorized. A failed action shows the server outcome and a safe retry.
Visibility changes, deletion and restore show the affected versions and
retention consequences. Expose an ecosystem in the picker only after its
client gate passes.

Write webhook events with the catalog mutation. Use stable IDs, per-registry
sequence, HMAC signatures, bounded retries and operator replay. Test
`package.published`, version updates such as yank or restore, alias changes,
copy completion, and registry policy changes. Deliver at least once and
document that receivers deduplicate by event ID. Bound queue size, retry age
and subscriber fan-out. Follow the [Buildkite webhook contract](https://buildkite.com/docs/apis/webhooks/package-registries)
for the package-created workflow, and [Buildkite portals](https://buildkite.com/docs/apis/graphql/portals)
for scoped saved operations.

Use the deployment's configured package storage by default. Where allowed,
administrators can attach an operator-approved storage binding per registry.
New writes follow the current binding. An authorized relocation inventories,
copies and verifies a pinned publication set, switches exact locators by CAS,
and drains old reads before reclamation. Qualify S3 and GCS for BYOS and Azure
for Crab's deployment matrix before advertising them. Buildkite's GCS docs
currently label the integration preview. Track logical and physical storage
and operation totals without presenting deduplication as billable usage.
See [Buildkite private storage](https://buildkite.com/docs/package-registries/registries/private-storage-link).

## 6. Client qualification by ecosystem

Each row requires a clean-client publish and install through the deployment
entry point, private access and denial, identity and checksum verification,
version discovery, and recovery after an interrupted publish wherever the
protocol supports resumption. Pin tested client versions and include at least
the oldest published supported client and a current one.

| Ecosystem | Required endpoint behavior | Client release proof |
| --- | --- | --- |
| OCI / Docker | OCI Distribution v1.1.1. `/v2/` challenge, upload initiation/status/PATCH/finalization/cancel, Docker and OCI media types, exact manifest and index bytes, digest/tag pulls, blob HEAD/GET and ranges, paged tags, and native referrers. Qualify cross-repository mounting and deletion at their own gates. | R1 Docker login, buildx multi-platform push, cold tag and digest pull, ORAS, and OCI conformance for the advertised categories. R4 tests real signature/SBOM discovery, cross-repository mount authorization and bounded deletion. |
| Helm OCI | Chart-specific media types, chart-name and SemVer tag mapping, digest pull, provenance attachment. Shares OCI backend. | R3 `helm registry login`, push, pull, install and verify. |
| npm | Scoped and unscoped packages, package metadata and abbreviated install response, original tarballs and integrity fields, dist-tags and deprecation. | R2 `npm publish`, `npm ci`, `npm dist-tag`, deprecate, and reject an overwrite. |
| Maven / Gradle | Maven repository layout, POM and module metadata, checksums, classifiers, release and timestamped snapshot discovery. | R2 Maven deploy and resolution, Gradle publish and dependency resolution in Kotlin and Groovy fixtures. |
| NuGet | V3 service index, package content, registration and search, API-key push, unlisting and restore semantics. | R2 `dotnet nuget push`, cold `dotnet restore`, prerelease and unlist. |
| RubyGems | Push and yank endpoints, gem file access, Bundler compact index, index checksum and range compatibility. | R2 `gem push`, `gem install`, `bundle install`, and yank. |
| Files | Authenticated upload/download, stable file and release identity, checksums, range and replace-by-new-version semantics. | R3 REST upload, ranged download, checksum and copy. |
| PyPI | Twine upload, normalized project names, Simple API HTML/JSON, hash and metadata links, wheels/sdists and yank. | R3 `twine upload`, isolated `pip install --require-hashes`, multiple distributions per version, and yank. |
| Classic Helm | `index.yaml`, chart and provenance files, consistent index generations, and chart-name/version checks. | R3 REST publish, `helm repo add`, update and install. |
| Debian / Ubuntu | APT distributions, components and architectures, Packages indexes, signed InRelease or Release metadata, and by-hash reads. | R3 publish a DEB, run `apt update` and install with the configured signing key. Qualify a signing-key rotation and a reader holding an earlier index. |
| Red Hat RPM | RPM repository metadata and checksums, signed content and repository metadata under the deployment policy. | R3 publish an RPM, run `dnf makecache` and install with signature checks enabled. |
| Alpine APK | Package and signed architecture-specific indexes for the declared APK client versions. | R3 publish an APK, run `apk update` and `apk add` in clean environments with the configured key. |
| Terraform modules | Service discovery, namespace/name/provider version list, and download response pointing at a pinned archive. | R3 publish a module, run fresh `terraform init`, and verify a version constraint selects the expected bytes. |
| Hugging Face models | Native Hub client endpoint for model publication and per-commit snapshot/file download. Use verified Git revision paths and large-file storage. | R5 set `HF_ENDPOINT`, use pinned Hub clients to upload and download a private model revision, compare the retrieved tree and weights, measure large-file transfer. Release as preview until qualified. |

Protocol references: [OCI Distribution and conformance](https://github.com/opencontainers/distribution-spec/tree/v1.1.1),
[OCI content descriptors](https://github.com/opencontainers/image-spec/blob/v1.1.1/descriptor.md),
[Helm OCI](https://docs.helm.sh/docs/topics/registries/),
[classic Helm](https://docs.helm.sh/docs/topics/chart_repository/),
[npm registry API](https://github.com/npm/registry/blob/main/docs/REGISTRY-API.md),
[Maven layout](https://maven.apache.org/repositories/layout.html),
[NuGet V3](https://learn.microsoft.com/en-us/nuget/api/overview),
[RubyGems Compact Index](https://guides.rubygems.org/rubygems-org-compact-index-api/),
[Python Simple API](https://packaging.python.org/en/latest/specifications/simple-repository-api/),
[Python yank](https://packaging.python.org/en/latest/specifications/file-yanking/),
[Debian repository format](https://wiki.debian.org/DebianRepository/Format),
[DNF metadata](https://dnf.readthedocs.io/en/latest/api_base.html),
[Buildkite Alpine client setup](https://buildkite.com/docs/package-registries/ecosystems/alpine),
[Terraform modules](https://developer.hashicorp.com/terraform/internals/module-registry-protocol),
and [Hugging Face Hub client](https://huggingface.co/docs/huggingface_hub/en/guides/repository).

## 7. Implementation sequence

| Milestone | Changes and primary review owner | Exit criteria |
| --- | --- | --- |
| **R0 — Prove the boundaries** | Server/storage. Prototype a Registry Cell command with a durable upload receipt, lost reply recovery, access fencing, and exact object read. Pin the on-wire contract, schema/migration plan and provider behavior before publishing any format. | Native two-node test proves read-after-write, idempotency, cross-authority revocation, and writer-versus-retention ordering. Record real provider conditional and multipart behavior. Classify each parity row as required, preview or deferred in qualification evidence. |
| **R1 — Private OCI** | Server/UI. Add private org registries, team grants, credentials, OCI route, whole-object backend, catalog, upload state and basic version UI. Ship one provider on which the full gate passes. | A team member creates a registry, CI pushes multi-platform content, a fresh Docker client pulls by digest, unauthorized access is denied, and an operator moves a tag back to a retained digest. Interrupted upload resumes after process failover. |
| **R2 — GitHub Packages baseline** | Server/UI and ecosystem adapters. Add npm, Maven/Gradle, NuGet and RubyGems via independent vertical slices. Add personal ownership, public and internal policies, repo links/inheritance, package administration, REST and webhook delivery, logical delete and restore, and scoped CI workflows. | GitHub client matrix passes. Teams can browse and manage versions by UI and API. A linked workflow publishes using its own package grant. Delete, restore, unauthorized CI and repository transfer pass. |
| **R3 — Buildkite ecosystem breadth** | Ecosystem adapters/UI. Add Helm OCI, Files, PyPI, classic Helm, DEB, RPM, APK and Terraform. Reuse sign-and-publish logic for immutable repository generations. | Each ecosystem row passes independently, including signed OS indexes and old-generation reads during republish. Every qualified client has setup, publish, install and troubleshooting docs. |
| **R4 — Registry management and supply chain** | Server/security/operations. Add restricted GraphQL and saved operations, import/copy jobs, OIDC provider profiles, attestation policy, registry storage links, audited usage, lifecycle workers, registry backup and restore, and OCI discovery/management category qualification. | Capture proof for supported copy, API, migration and OIDC workflows. Pass public/private cache revocation, storage isolation, backup restore, failed webhook replay, and GC versus read/write/restore. Exercise S3, GCS and Azure before claiming those deployments. |
| **R5 — Model preview, Xet and composites** | Data plane and adapters. Qualify Hub client profile, selected Xet-backed packages, upstream proxy and composite policy. Benchmark and gate each representation independently. | Model revision round trip, corruption and CAS-switch recovery, reproducible dependency resolution, origin outages, upstream approval and digest races pass. Document the upstream protocols and preview limitations explicitly. |

R0 and R1 are the critical path. Use npm as the first R2 adapter to validate
the shared contract before expanding the format matrix. Then one adapter per
pull request can proceed independently where it uses the same publish, lookup
and lifecycle owner. R3 ecosystem work can overlap R2 client work once the
shared schema and permissions stabilize. Provider qualification and migration
fixtures begin during R1. Start the Xet comparison after R1. Ship a qualified
profile only after proving its retention and recovery behavior, independently
of the rest of R5. Each milestone ships docs, metrics, and deployable smoke
proof. Dates and staffing depend on R0 protocol and provider measurements.

## 8. Composite resolution, imports, and rollout

### Composite registries

Expose a read-only composite with one ecosystem and an ordered set of authorized
local registries and configured upstream connectors. Reject cycles and
cross-tenant entries. A reserved internal namespace only resolves from
designated internal sources, including after an outage or an unpublish. Pin
selection to the configured source, normalized coordinate and digest. Record
origin, verification and policy decision. Cached content follows current
authorization, approval and freshness rules. An unavailable authoritative
source produces an actionable client error. It cannot change the selected
origin for a pinned coordinate.

Pull-through support starts with OCI, npm and PyPI. Qualify others per adapter.
Allowlist upstream hosts, use limited outbound credentials per connector,
bound parallel fills and size, enforce digest checks, and keep unapproved or
quarantined artifacts outside install resolution. Approval attaches to the
origin and exact digest. A changed upstream payload requires a new decision.
Keep publisher writes on source registries.

### Imports and migration

Provide dry-run inventory, validation and conflict reports for existing OCI
registries, exported package repositories, hosted workflow artifacts, and
source Git revisions. Start with OCI mirror/import by digest and generic
directory export manifests for supported package assets. Qualify GitHub and
Buildkite exports plus documented JFrog, Cloudsmith and Packagecloud export
formats against pinned fixtures where supported. Preserve names, versions,
filenames, checksums, tags and verifiable provenance. Map source grants through
an administrator-supplied policy rather than treating foreign identities as
Crab roles. Resume per version using durable receipts, leave conflicting
immutable coordinates intact, and compare counts and digest manifests before
cutover. See [Buildkite migration coverage](https://buildkite.com/docs/package-registries/migration).

### Operations and release gates

- **Correctness.** Run native client suites in isolated Linux CI, OCI
  conformance by category, two-node Cellar recovery, real provider qualification,
  and browser E2E for registry creation, publish visibility, permissions, and
  failed mutations. Inject lost responses, concurrent publishes, policy
  changes mid-upload, stale index reads, missing blobs, expired sessions,
  failed webhooks and races with physical deletion.
- **Performance.** Publish metadata p50/p95/p99, concurrent large layer upload
  and pull throughput, range latency and amplification, and storage overhead
  for identical, near-duplicate and compressed corpora. Measure against raw
  object storage and the same registry with whole-object backing. Freeze
  supported object size, client timeouts, quotas, and SLOs after R0/R1 load
  testing on the reference deployment. Keep memory and work bounded as the
  retained package count grows.
- **Recovery.** Coordinate catalog and object backup generations. Restore
  against an isolated deployment, reconcile reachability and replay event
  checkpoints, then prove byte-identical pulls and authorization. Document
  recovery point/time targets from the exercise. Suspend GC during backup
  reconciliation, upgrades that change root representation, and provider
  relocation until exact-generation coverage is verified.
- **Rollout.** Start on an isolated private registry, then opt in pilot
  organizations and expand protocol/provider coverage as gates pass. Keep
  package schema migrations forward-safe through each rolling upgrade.
  Document a rollback to read-only serving and preserve the latest committed
  package data and operation receipts. Disable new writes through admission
  before changing catalog ownership or storage bindings.
- **Completion.** Publish a matrix with client versions, enabled capabilities,
  provider, dataset and CI artifact for every applicable parity row. Product
  parity requires all R1–R4 workflows and their operational gates. Claim preview
  and composite support separately once their R5 gates pass. Publish limitations
  for each unsupported upstream or client profile.
