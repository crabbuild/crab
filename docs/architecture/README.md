# Crab architecture

Start with [Crab Server](../../server/docs/architecture.md)
for managed repositories and [Crab CLI](system-overview.md) for direct object
storage. The [workspace manifest](../../Cargo.toml) lists the Rust packages.
The [crate map](../../crates/AGENTS.md#code-map) describes which crate owns
each operation and the [architecture checks](../../scripts/check-architecture-gates.py)
enforce dependency boundaries.

## Trace a repository read

```text
Browser → Crab Server → authorized repository view
Direct CLI ───────────→ captured repository view
                          ├─ Git objects → tree and history
                          └─ File recipe → verified bytes
```

Start with [the captured metadata](../../crates/crab-metadata/README.md)
to see what stays fixed during a read. Then compare
[Git object lookup](../../crates/crab-remote-git/README.md) with
[file reconstruction](../../crates/crab-read/README.md).

## Documents

| Document | Scope |
|----------|-------|
| [Crab Server](../../server/docs/architecture.md) | Managed repositories, client access, authorization, and publication |
| [Crab Server at Gitaly scale](crab-server-gitaly.md) | Push durability, standalone recovery, clone and fetch costs, hot repositories and qualification gates |
| [Rust workspace migration plan](rust-workspace-migration.md) | Product directories, shared tooling, crate extraction and build measurements |
| [Organizations and teams](../../server/docs/organizations.md) | Team grants, automation credentials, and organization audit history |
| [Client compatibility](../../server/docs/github-api.md) | Supported GitHub CLI commands and GitHub API boundaries |
| [Immutable releases](crab-immutable-releases.md) | Proposed publication policy, permanent tag and asset protection, recovery and rollout |
| [Crab Actions parity audit](crab-actions-parity.md) | Cellule job execution, GitHub Actions compatibility, workflow inventory and CI/CD release gates |
| [Crab Actions implementation plan](crab-actions-implementation.md) | Run Crab's Linux CI on Cellule 0.5.0, qualify required checks, scale runner pools and control deployments |
| [Crab Server and serverless CLI commands](crab-server-cli.md) | Proposed command ownership, conflicts, namespace migration and API coverage |
| [Crab CLI implementation plan](crab-server-cli-implementation.md) | Hosted and direct Git routing, credentials, end-to-end tests and rollout |
| [Crab CLI](system-overview.md) | Direct object storage, Git remote helper, and filter driver |
| [Native Cellar runtime](../../server/CELLAR.md) | Repository Cells, native storage and peer boundaries, lifecycle, and outstanding release gates |
| [Crab Actions runner](crab-actions-runner.md) | Native workflow execution, sandbox isolation, check provenance and qualification evidence |
| [Crab Agent](crab-agent.md) | Proposed Pi and Cellar coding sessions, isolated workspaces, reviewed Git publication and delivery gates |
| [Server/UI enterprise contract](enterprise-server-ui.md) | Shared wire models, existing enterprise infrastructure, authority boundaries, coverage gaps, and delivery gates |
| [Rust SDK architecture](crab-sdk.md) | Public remote/local API, publication recovery, Git compatibility, executable phases and acceptance criteria |
| [Crab SDK API](crab-sdk-api.md) | Unified repository facade, remote/local interfaces, task namespaces, feature boundaries, and qualification gates |
| [Package registry design](crab-package-registry.md) | OCI and package ecosystem parity, registry authority, object storage, access, and release gates |
| [S3 gateway design](crab-s3-gateway.md) | Logical crabfs URIs, S3 protocol, durable multipart design, phased implementation and acceptance gates |
| [Iceberg Tables on Crab Repositories](iceberg-tables.md) | Iceberg REST catalog with Git-ref commits and rename-stable table storage: preview status, design, cleanup, and delivery milestones |
| [Native Iceberg production plan](iceberg-production.md) | Implementation order and release gates for compatibility, scale, access, maintenance, retention, recovery and managed billing |
| [LanceDB Enterprise gap analysis](lancedb-enterprise.md) | Data Studio baseline, managed Lance tables, retrieval checks, operating costs and competitive benchmarks |
| [LanceDB Enterprise implementation plan](lancedb-enterprise-plan.md) | Proposed PR dependencies, acceptance criteria, qualification commands, rollout and rollback |
| [Server-side SQL production plan](iceberg-sql-production.md) | Durable jobs, Arrow results, resource isolation, compute workers, distributed execution, SQL correctness and release gates |
| [Lance and LanceDB in Crab Datasets](crab-datasets-lance.md) | Local LanceDB imports, native row edits, atomic Git publication, vector search and measured costs |
| [Enterprise Lance workloads](crab-datasets-lance-enterprise.md) | LanceDB Enterprise 1.17 comparison, retrieval review, serving architecture, cost budgets and qualification plan |
| [Storage Layer](storage-layer.md) | Object store abstraction, S3 layout, xorb format, retry/multipart |
| [Engine: Chunking & Dedup](engine-chunking-dedup.md) | CDC algorithm, dedup tiers, xorb packing, staging area |
| [Metadata Subsystem](metadata-subsystem.md) | Shards, file-index, chunk-index, bloom filters, pack metadata |
| [Git Integration](git-integration.md) | Remote helper protocol, filter driver, clean/smudge, push/fetch pipelines |
| [Coordination & Consistency](coordination-consistency.md) | Push locks, CAS loops, heartbeat, pipelined commit |
| [Caching Architecture](caching-architecture.md) | Local cache, remote cache service, `.crab/*` path contract, service dedup, eviction |
| [Cache Service Implementation](cache-service-implementation.md) | Internal source map, HTTP contract, storage layout, dedup index, and implementation gaps |
| [PB-Scale Repository Technical Design](pb-scale-repositories.md) | Canonical v1 PB layout, partitioned metadata, paged recipes, authoritative add-stage, inventory GC |
| [Virtual Filesystem](virtual-filesystem.md) | NFS/FUSE mount, overlay, snapshot, on-demand hydration, daemon |
| [Chunk-Level Diff Engine](diff-engine.md) | Term resolution, chunk comparison, format hints, output modes |
| [LFS Compatibility Layer](lfs-compatibility.md) | Dual pointer system, transfer agent, batch resolver, lock manager |
| [Error Model & Observability](error-observability.md) | Error taxonomy, exit codes, tracing, metrics, error catalog |
| [Configuration System](configuration-system.md) | Four-layer config resolution, TOML schema, engine feature flags |

## Pull request CI

`.github/workflows/rust.yml` uses one preflight job for change classification,
workflow syntax, repository documentation whitespace, and JSON evidence checks.
Rust, VFS, browser, and web checks follow that job directly. `Required CI status`
remains the final gate and rejects failed or cancelled checks, including preflight.

### Which tests run

Web source and content changes share one dependency installation, production
build, and link check. Source changes also run TypeScript, ESLint, and Vitest;
content-only changes retain their build and link checks. The workspace test job
and the isolated Linux VFS job together run the full Rust suite.

The VFS job
enables both FUSE and NFS and runs one fixture at a time with live diagnostics.
The embedded frontend build typechecks the browser specs once for all four shards.

Routine Desktop CI runs the full native integration suite on one runner per OS.
Every target still builds and qualifies its own runtime and the packaged targets
run their own smoke checks. Releases and manual runs execute the full native
suite on every target.

### When CI saves build caches

Architecture and native workflow jobs cache the external target directories
used by Cargo. Static auth-helper and release-archive packaging checks share
the architecture guardrail job. Cache mappings use paths relative to the workspace,
as required by `Swatinem/rust-cache`.

These jobs restore caches on PRs and save them only on `main` and `crab-v2`
to avoid evicting shared entries. The [Linux CI rehearsal](crab-actions-implementation.md#1b-one-workflow-on-both-systems)
runs Rust and VFS without restoring or saving compiler caches. Measure both
cold builds before promotion.
