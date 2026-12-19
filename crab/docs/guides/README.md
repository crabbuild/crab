# Crab CLI command reference

For team hosting, start with the [Crab Server guides](../../../crates/crab-server/docs/README.md).
These commands cover the [serverless CLI](../../../crates/crab-cli/README.md)
and its Git remote helper.

## Pick a starting point

```text
Existing Crab remote → clone → inspect files → hydrate as needed
Files in a bucket    → import → inspect the resulting history
Local files          → configure storage → add → commit → push
```

For a first local project, follow the [storage walkthrough](../../../crates/crab-cli/docs/storage.md).
Check the remote URL and the latest commit before sharing it.

## Getting Started

| Command | Description |
|---------|-------------|
| [`crab init`](init.md) | Initialize a new Crab repository |
| [`crab clone`](clone.md) | Clone a Crab repository |
| [`crab mirror`](mirror.md) | Mirror an external Git repository into a Crab remote |
| [`crab import`](import.md) | Onboard an existing object-storage bucket as a Crab repo |
| [`crab export`](export.md) | Export a Crab snapshot as raw materialized files |
| [`crab install`](install.md) | Install or remove the Crab Git drivers |
| [`crab track`](track.md) | Track/untrack file patterns |

## Daily Workflow

| Command | Description |
|---------|-------------|
| [`crab add`](add.md) | Stage tracked files and add their pointers to Git |
| [`crab reset`](reset.md) | Unstage files and clean staging data |
| [`crab hydrate`](hydrate.md) | Materialize pointer files into full content |
| [`crab dehydrate`](dehydrate.md) | Replace files with pointers to free space |
| [`crab storage status`](status.md) | Report hydration state of the working tree |
| [`crab diff`](diff.md) | Chunk-level diff between git refs |
| [`crab fetch`](fetch.md) | Pre-fetch objects into the local cache |
| [`crab worktree`](worktree.md) | Manage Git worktrees with Crab hydration state |

## File Inspection

| Command | Description |
|---------|-------------|
| [`crab ls-files`](ls-files.md) | List tracked files with hydration state |
| [`crab du`](du.md) | Disk usage breakdown |
| [`crab stat`](stat.md) | Staging area and performance statistics |

## Collaboration

| Command | Description |
|---------|-------------|
| [`crab lock`](lock.md) | Advisory file locking (lock/unlock/locks) |

## Maintenance

| Command | Description |
|---------|-------------|
| [`crab gc`](gc.md) | Garbage collect unreachable remote objects |
| [`crab fsck`](fsck.md) | Check and repair repository integrity |
| [`crab repack`](repack.md) | Consolidate remote Git pack files |
| [`crab optimize xorbs`](optimize-xorbs.md) | Rewrite xorbs to a workload-specific size profile |
| [`crab replica`](replica.md) | Configure primary-write read replicas |
| [`crab audit`](audit.md) | Inspect and verify local audit events |
| [`crab data release`](release-manifests.md) | Dataset/model release manifest namespace |
| [`crab recover`](repository-recovery.md) | Operator recovery plan/apply namespace |
| [`crab prune`](prune.md) | Trim eligible cached payloads to a configured budget |
| [`crab staging`](staging.md) | Manage the local staging area |
| [`crab storage cache`](cache.md) | Manage the local chunk cache |
| [`crab migrate`](migrate.md) | Rewrite history for Crab tracking |

## Virtual Filesystem

| Command | Description |
|---------|-------------|
| [`crab mount`](mount.md) | Mount a virtual filesystem for on-demand access |
| [`crab daemon`](daemon.md) | Multi-repo daemon with shared cache |

## Workflow

| Guide | Description |
|-------|-------------|
| [Workflow](workflow.md) | Content-addressed caching and deterministic replay: `crab data run`, `params`, `metrics`, `exp`, and the run journal |

## Guides

| Guide | Description |
|-------|-------------|
| [ETL and Data Platform](data-platform.md) | Pinned inputs, lineage manifests, catalog export, cache warming, and table coexistence |
| [Large-File Versioning](large-file-versioning.md) | Chunk/range diff, safetensors, Parquet, RAG, and model-evaluation evidence |
| [Native LFS Import](native-lfs-import.md) | Import LFS-format object-storage trees into Crab-native content |
| [Release Manifests](release-manifests.md) | Reproducible dataset/model release records |
| [Repository Recovery and Repair](repository-recovery.md) | Historical manifest restore plus operator recovery planning and verified repair |
| [Hermetic Workflows](hermetic-workflows.md) | Workflow sandbox enforcement for declared deps and outs |
| [Audit Logs](audit.md) | Local audit events, digest verification, export, and future mutation hooks |
| [Prefetch Profiles](prefetch.md) | Always-materialized files, named hydration sets for CI/IDE/monorepo workflows |
| [Local Dev: RustFS](local-dev-rustfs.md) | Run a local S3-compatible backend for end-to-end testing |
| [Provider Qualification](provider-qualification.md) | Retained S3/GCS/Azure contract evidence and the explicit canonical v1 development reset |
| [Large-repository RustFS qualification](large-repository-qualification.md) | Replay Kubernetes history and verify large-repository correctness and performance |
| [Kubernetes 4,500-commit benchmark](../benchmarks/kubernetes-4500-rustfs.md) | Published local RustFS push, repack, resource, and concurrent-read measurements |
| [Enterprise Auth](auth/enterprise-auth.md) | Federated identity and multi-cloud credential management |
| [Auth: Static / Multi-Cloud](auth/enterprise-auth-static.md) | Default env-var credentials for S3, GCS, or Azure |
| [Auth: AWS OIDC](auth/enterprise-auth-aws.md) | Corporate IdP → AWS STS temporary credentials |
| [Auth: GCP Workload Identity](auth/enterprise-auth-gcp.md) | Corporate IdP → GCP Workload Identity Federation |
| [Auth: Azure Entra ID](auth/enterprise-auth-azure.md) | Corporate IdP → Azure Blob Storage via Entra ID |
| [Auth: Crab Auth](auth/enterprise-auth-crab-auth.md) | Corporate IdP → custom authorization endpoint |
| [Structured Output](structured-output.md) | `--json` / `--jsonl` envelope contract, error schema, command table |

## Configuration & Diagnostics

| Command | Description |
|---------|-------------|
| [`crab config`](config.md) | Read or update Crab configuration |
| [`crab doctor`](doctor.md) | Comprehensive health check |
| [`crab env`](env.md) | Print diagnostic environment information |
| [`crab version`](version.md) | Print version information |
| [`crab errors`](errors.md) | Look up error codes |
| [`crab logs`](logs.md) | Manage diagnostic log files |

## Git LFS Compatibility

| Command | Description |
|---------|-------------|
| [`crab lfs`](lfs.md) | Crab-managed LFS operations and standalone-agent integration |

## Internal (not for direct use)

| Command | Description |
|---------|-------------|
| [`crab filter-process`](filter-process.md) | Git clean/smudge filter driver |
| [`crab diff-driver`](diff-driver.md) | Git external diff driver |
| [Internal recovery](recovery.md) | Inflight operation recovery |
