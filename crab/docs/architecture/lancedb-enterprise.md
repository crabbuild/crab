# Crab Server and LanceDB Enterprise

**Decision proposal · 29 December 2026**

Build a managed Lance table service on Crab Server. Start with teams that
change an embedding model, corpus or index and need to know **which queries
got worse, whether the release is safe, and how to roll it back**.
A reviewer should be able to answer all three from one pull request.

Keep [PR #1135](https://github.com/crabbuild/crab/pull/1135) focused on
Data Studio. Its pinned reads, exact scorer and reviewed commits are useful
for the first customer workflow. Production retrieval needs a different
execution path. Shared writes need a managed storage and publication contract.
Neither follows from raising the editor's limits.

| Decision | Recommendation |
| --- | --- |
| First customer | A retrieval team running private search over a changing text and media corpus in its own cloud. Bring existing vectors, a stable document key and judged queries. |
| First product | Compare two commits on real queries, block a regression, promote a tested snapshot, then restore the previous release without a rebuild. |
| Enterprise floor | Remote clients, concurrent writes, online search, maintenance, permissions over the actual bytes, recovery, workload isolation, support and predictable cost. |
| Broader market | Add streaming updates, large-scale curation, managed feature computation and distributed training. Keep these on the roadmap even if the first customer only needs search. |
| Competitive claim | Win a named workflow on equivalent data, quality, durability, hardware and cost. Broad superiority remains unproven until the other workloads pass separately. |

[Current evidence](#what-crab-can-do) · [Gap matrix](#enterprise-gap-matrix) ·
[Opportunities](#where-crab-can-lead) · [Design](#service-design) ·
[Delivery](#delivery-order) · [Scorecard](#how-to-judge-the-result) ·
[Local experiment](#local-experiment)

## What Crab can do

Compared `origin/main` at `1c26f81d717` with the open PR at `4399bf5ec86`
(base `87b994fdc01`). These are source snapshots. The comparison uses the
[Enterprise 1.17.0 edition](https://docs.lancedb.com/enterprise/v1-17-0/about-this-version)
and its [Embedded comparison](https://docs.lancedb.com/enterprise/v1-17-0/basics/embedded-vs-enterprise).
Vendor documentation describes capabilities. No Enterprise cluster was
benchmarked. The local experiment and the PR author's results are separate.

### On main

- [Data Studio](../../../crates/crab-server/docs/browser.md#data-studio)
  resolves a Git commit, serves rows, profiles and SQL, and compares datasets.
  The [manifest parser](../../../crates/crab-server/src/api/datasets/mod.rs)
  accepts versions 1 and 2. The `lance` entry in
  [discovery](../../../crates/crab-server/src/api/datasets/discovery.rs)
  preserves Hugging Face file selection. It supplies no native table reader.
- The [configured S3 gateway test](../../scripts/e2e/s3_gateway_ecosystem.py)
  creates, appends, searches and reopens three rows using LanceDB 0.38.0.
  The client runs search. The separate [account S3 listener](../../../crates/crab-server/docs/s3.md#write-objects)
  publishes object writes to Git. Its unit of publication is an object operation.
- [Dataset jobs](../../../crates/crab-server/src/cells/repository/dataset_jobs.rs)
  already carry repository identity, ownership epoch, placement generation,
  leases and checkpoints. The [peer test](../../../crates/crab-server/src/server/peer_e2e_tests/datasets.rs)
  exercises sharded Parquet. [Background SQL](../../../crates/crab-server/docs/repository-apis.md#resumable-background-sql)
  partitions eligible work across up to three replicas. Those workers have no
  Lance index execution contract.
- [Crab Tables](iceberg-tables.md#preview-status) already has a preview
  precedent for private multipart storage, table IDs, ref publication,
  receipts, restore, SQL grants and maintenance. Reuse the mechanics after
  qualifying them for Lance. Iceberg manifest and delete semantics stay separate.
- [Dataset quality checks](../../../crates/crab-server/docs/checks.md#require-a-dataset-quality-check)
  can block merges on approved workflows for explicit version 1 JSONL or
  Parquet inputs. [Keyed comparison](../../../crates/crab-server/src/api/datasets/review.rs)
  is bounded to 250,000 rows and 256 MiB per side. Neither certifies retrieval quality.

### What #1135 adds

PR-only paths below refer to the
[reviewed source revision](https://github.com/crabbuild/crab/tree/4399bf5ec86b1f44f3b6b490013307ec1a9fcbc7).
See the [PR's API contract](https://github.com/crabbuild/crab/blob/4399bf5ec86b1f44f3b6b490013307ec1a9fcbc7/crates/crab-server/docs/repository-apis.md#native-lance-splits)
for request shapes.

| User action | Execution and boundary |
| --- | --- |
| **Use with LanceDB** | Copy a paged Parquet split into a new local database. Provenance follows the copy. Revoking the source token cannot recall downloaded data. |
| **Open a Lance split** | A version 3 declaration pins a directory and Lance version at a Git commit. A separate Lance 11 Rust process requests verified ranges through Crab and returns Arrow IPC. It rejects external bases, Lance branches, blobs, overlays and unsupported flags. |
| **Run SQL** | One read-only DataFusion input, one target partition, no joins or spill. The broker caps a request at 128 messages, 4 MiB per range, 16 MiB input and 8 MiB IPC. The reader admits 64 top-level fields and 1,000 fragments. |
| **Find similar** | A writer seals existing float32 embeddings, model revision, metric and optional fields. The server loads every partition, filters, scores all eligible rows and sorts them. One native table is one partition. Inline Parquet supports up to 32 files. The sharded v2 path is excluded. |
| **Discover from Python** | A commit-bound REST namespace exposes five read operations and one declared version per binding. The client also needs account S3 access. Opening the directory directly can select a later manifest. |
| **Edit rows** | Preview up to 100 changes in 1 MiB. Submit 2–64 files, up to 900 KiB each and 4 MiB decoded including the declaration. The coordinator replays append, update or delete against one existing unindexed split, verifies dependencies and calls the normal file publisher with an expected head and request UUID. |
| **Compare versions** | The UI compares schema, version, model, metric and coverage. The edit preview shows actual values. A before/after query set with relevance judgments is still missing. |

**Why search stops at small splits.** The server admits at most 16,384 rows, 16 MiB sealed
overall and 8 MiB per partition. At 768 dimensions, 8 MiB holds only 2,730
raw float32 vectors before other fields and encoding. Actual capacity depends
on the encoded size. A new table tree invalidates the entire native search
partition. The row reader disables
index scans and the broker has no index-file route. A client-built index on
S3 therefore gives no acceleration to `/datasets/retrieve`.

Trace a search at the PR head. The
[job handler](https://github.com/crabbuild/crab/blob/4399bf5ec86b1f44f3b6b490013307ec1a9fcbc7/crates/crab-server/src/api/datasets/jobs.rs#L61-L98)
accepts the specification. The [preparation worker](https://github.com/crabbuild/crab/blob/4399bf5ec86b1f44f3b6b490013307ec1a9fcbc7/crates/crab-server/src/api/datasets/index/mod.rs#L967)
calls the [partition builder](https://github.com/crabbuild/crab/blob/4399bf5ec86b1f44f3b6b490013307ec1a9fcbc7/crates/crab-server/src/api/datasets/search/build.rs#L17-L80).
At query time the [retrieval handler](https://github.com/crabbuild/crab/blob/4399bf5ec86b1f44f3b6b490013307ec1a9fcbc7/crates/crab-server/src/api/datasets/search/mod.rs#L188-L226)
loads each sealed partition before [ranking](https://github.com/crabbuild/crab/blob/4399bf5ec86b1f44f3b6b490013307ec1a9fcbc7/crates/crab-server/src/api/datasets/search/mod.rs#L301-L325).
Even a highly selective display-column predicate saves no partition reads.

| PR evidence | What it establishes |
| --- | --- |
| [Search and catalog](https://github.com/crabbuild/crab/blob/4399bf5ec86b1f44f3b6b490013307ec1a9fcbc7/crab/docs/architecture/crab-datasets-lance.md#private-native-and-search-results) | Five-row private search and version-specific catalog reads. Small fixtures cover access loss and exact distance ordering. |
| [Physical scale](https://github.com/crabbuild/crab/blob/4399bf5ec86b1f44f3b6b490013307ec1a9fcbc7/crab/docs/architecture/crab-datasets-lance.md#physical-scale-results) | At 10M rows, a warm 25-row scalar page took 54.1 ms median on Lance vs 3.5 ms on Parquet. In one warm burst, 3 of 32 Lance requests returned 429 vs 0 for Parquet. This measured paging and separately local import. It gives no 10M server search result. |
| [Account S3](https://github.com/crabbuild/crab/blob/4399bf5ec86b1f44f3b6b490013307ec1a9fcbc7/crab/docs/architecture/crab-datasets-lance.md#account-s3-results) | One append produced three Git commits. Interrupting a manifest PUT also produced three commits while the last readable table stayed at 259 rows. Keep this path out of managed publication. |
| [Transaction](https://github.com/crabbuild/crab/blob/4399bf5ec86b1f44f3b6b490013307ec1a9fcbc7/crab/docs/architecture/crab-datasets-lance.md#private-transaction-results) | Racing appends from one parent admitted one winner. Exact replay returned the accepted commit. In the 19-row UI run, the mixed edit produced one commit. Multi-owner recovery is still a gate. |

**Is #1135 the best fix?** For reviewing bounded edits, keep the single
receipt and [exact-parent checks](https://github.com/crabbuild/crab/blob/4399bf5ec86b1f44f3b6b490013307ec1a9fcbc7/crates/crab-server/src/api/datasets/lance/commit.rs#L200-L310).
For a database service, build beyond the
file-command transport. A local merge simulation against the main revision
above found a conflict in `packages/ui/src/features/repository/datasets/grid.tsx`
with the staged JSONL editor. Preserve both workflows. Resolve the
[integer precision finding](https://github.com/crabbuild/crab/pull/1135#discussion_r5081599837)
before relying on result IDs. `similar.tsx` uses the generic JSON mutation
decoder, which can round `9007199254740993`. Test the displayed value and
row link together. Re-run both editors, search and publication after rebase.

## Enterprise gap matrix

Priority indicates implementation order for a private retrieval deployment.
P0 blocks that deployment. P1 broadens production workloads. P2 completes
the broader lakehouse offering. A customer with high-rate upserts needs the
real-time work before adopting Crab.

| Area | Enterprise 1.17.0 baseline | Crab gap after #1135 | Priority |
| --- | --- | --- | --- |
| Remote clients | [Python, TypeScript and Rust](https://docs.lancedb.com/enterprise/v1-17-0/basics/sdk) connect to a service | Serve queries and mutations remotely. Qualify each client, version, error and auth mode independently of local imports. | P0 Python, P1 others |
| Catalog and migration | [Databases and namespaces](https://docs.lancedb.com/enterprise/v1-17-0/basics/catalog), [attach](https://docs.lancedb.com/enterprise/v1-17-0/ingestion/attach-database), [import](https://docs.lancedb.com/enterprise/v1-17-0/ingestion/import) | Stable table IDs, rename, lifecycle, schema evolution, controlled storage integrations and a cutover path for existing buckets. | P0 |
| Batch writes | [Distributed imports and staged SDK writes](https://docs.lancedb.com/enterprise/v1-17-0/enterprise/distributed-write), [compatible concurrent appends](https://docs.lancedb.com/enterprise/v1-17-0/basics/guarantees) | Create tables, stage large parts privately, commit or abort, handle indexed upserts and retry compatible conflicts safely. | P0 |
| Serving | [Distributed search](https://docs.lancedb.com/enterprise/v1-17-0/enterprise/distributed-search), [hybrid ranking](https://docs.lancedb.com/enterprise/v1-17-0/search/hybrid-search) | Approximate nearest neighbors (ANN), full-text and scalar indexes, prefilters, reranking, distributed top-k and bounded handling of new rows. | P0 |
| Cache and placement | [Data pages](https://docs.lancedb.com/enterprise/v1-17-0/enterprise/data-page-cache), [tiered indexes](https://docs.lancedb.com/enterprise/v1-17-0/enterprise/tiered-index-cache), [prewarm](https://docs.lancedb.com/enterprise/v1-17-0/enterprise/cache-prewarm), [replica groups](https://docs.lancedb.com/enterprise/v1-17-0/enterprise/horizontal-scaling) | Verified cross-request memory and NVMe reuse, hot-segment affinity, replica placement, eviction, failover and noisy-neighbor tests. | P0 |
| Operations on tables | [Automatic maintenance](https://docs.lancedb.com/enterprise/v1-17-0/enterprise/intelligent-auto-maintenance), [distributed indexing](https://docs.lancedb.com/enterprise/v1-17-0/enterprise/distributed-indexing), [compaction](https://docs.lancedb.com/enterprise/v1-17-0/enterprise/distributed-compaction) | Own index freshness, fragment rewrites, remapping, cleanup, cancellation, repair and resource budgets across versions. | P0 |
| Permissions and audit | [API keys and OAuth](https://docs.lancedb.com/enterprise/v1-17-0/enterprise/authentication), [object privileges](https://docs.lancedb.com/enterprise/v1-17-0/governance/privileges), [configurable audit sinks](https://docs.lancedb.com/enterprise/v1-17-0/governance/audit-log) | Extend repository identity to namespace, table, operation and compute grants. Cover files, history, cached data, exports, workers, service identities and durable audit delivery. | P0 |
| Operations and procurement | [Kubernetes](https://docs.lancedb.com/enterprise/v1-17-0/enterprise/deployment/kubernetes), [Console](https://docs.lancedb.com/enterprise/v1-17-0/enterprise/console), [support](https://docs.lancedb.com/enterprise/v1-17-0/deployment/support), [vendor compliance statements](https://docs.lancedb.com/enterprise/v1-17-0/enterprise/security) | Production qualification, private networking, encryption and key procedures, recovery drills, service objectives, on-call, independent control evidence and cost attribution. | P0 |
| SQL and curation | [Flight SQL](https://docs.lancedb.com/enterprise/v1-17-0/basics/sql), joins, sampling, [near-duplicate detection](https://docs.lancedb.com/enterprise/v1-17-0/curation/dedupe), [late blob reads](https://docs.lancedb.com/enterprise/v1-17-0/curation/blob-late-materialization) | Multi-table planning, streaming results, DDL/DML, explain, cancellation, spill, stable IDs and deferred media access. | P1 |
| Streaming | [Realtime Engine](https://docs.lancedb.com/enterprise/v1-17-0/tables/realtime-engine) uses a durable write-ahead log, fresh indexes and background compaction | Acknowledge durable upserts, merge by key, fence shard owners and expose a reproducible checkpoint. Per-object Git publication cannot serve this workload. | P1 |
| Feature engineering | [Incremental computation](https://docs.lancedb.com/enterprise/v1-17-0/enterprise/incremental-refresh), [scheduled views](https://docs.lancedb.com/enterprise/v1-17-0/enterprise/auto-refresh), [jobs](https://docs.lancedb.com/enterprise/v1-17-0/basics/jobs) | Versioned dependencies, invalidation, materialized outputs, resumable refreshes, lineage and explicit partial-failure states. | P1 |
| Training | [PyTorch streaming](https://docs.lancedb.com/enterprise/v1-17-0/training/data-loading), [resume](https://docs.lancedb.com/enterprise/v1-17-0/training/resuming), [cache](https://docs.lancedb.com/enterprise/v1-17-0/training/training-cache) | Qualify upstream loaders against pinned, authorized reads. Verify deterministic sharding, throughput, replay boundaries and changed worker counts. | P2 |
| Custom compute | [Functions](https://docs.lancedb.com/enterprise/v1-17-0/curation/create-function) and [Function checkpoints](https://docs.lancedb.com/enterprise/v1-17-0/enterprise/checkpointing) are early access. [Multicloud](https://docs.lancedb.com/enterprise/v1-17-0/deployment/multicloud) and [Slurm](https://docs.lancedb.com/enterprise/v1-17-0/deployment/slurm) expand placement. | Isolate CPU/GPU code, pin images, scope secrets and egress, account for retries, handle failed inputs and prove residency. | P2 |

### The API boundary

I counted 54 operation IDs in the versioned
[Lance Namespace v0.13.0 OpenAPI file](https://github.com/lance-format/lance-namespace/blob/v0.13.0/docs/src/spec.yaml).
The PR's `crates/crab-server/src/api/datasets/lance/catalog.rs:13` admits
only `ListNamespaces`, `ListTables`, `DescribeTable`, `ListTableVersions`
and `DescribeTableVersion` shapes. It restricts names, delimiter and version
selection. This count measures protocol breadth. Some operations are optional
and no conformance percentage follows from it.

1. Publish a tested capability matrix. First exercise open, describe,
   version, count, `QueryTable` with Arrow IPC and explain. Verify cancellation
   separately at the transport and job layers.
   The PR tested PyLance 11.0.0 with `lance-namespace` 0.8.6. Package and
   OpenAPI versions have separate numbering.
2. Add create, insert, merge, update, delete, schema changes and index
   lifecycle. Test conflict codes, pagination, exact integer transport,
   retry keys and unknown outcomes with unmodified clients.
3. Qualify managed version commits, tags, branches, restore and atomic
   metadata batches separately. The [REST catalog](https://lance.org/format/catalog/rest/)
   and LanceDB's `db://` remote clients are separate compatibility targets.
   Capture client requests for both. Never advertise a drop-in endpoint
   on the strength of a namespace read.

## Where Crab can lead

| Proposed advantage | Starting point in 1.17.0 | What would demonstrate a win |
| --- | --- | --- |
| Review **retrieval behavior** on a PR | [Console history](https://docs.lancedb.com/enterprise/v1-17-0/enterprise/console) already has branches, tags, schema comparisons and stable-ID change counts. | Show missed documents, changed ranks, actual before/after values, access regressions, latency and cost per query slice. Block a bad merge, then prove a fixed candidate passes. |
| Publish a **complete release** | [SQL statements autocommit](https://docs.lancedb.com/enterprise/v1-17-0/sql/transactions). The open spec also defines [atomic catalog batches](https://github.com/lance-format/lance-namespace/blob/v0.13.0/docs/src/spec.yaml#L846-L909). | One protected Git ref selects compatible code, prompts, table versions, model digest, index generation and evaluation evidence. No reader observes mixed generations during promotion or rollback. |
| **Recover after ambiguity** | [Write timeouts](https://docs.lancedb.com/enterprise/v1-17-0/basics/guarantees) can leave an append outcome unclear. [Manual cleanup](https://docs.lancedb.com/enterprise/v1-17-0/maintenance/cleanup) requires operator coordination with restore and new references. | Recover the accepted receipt after owner loss. Enforce cleanup fences across every writer. Show which release still retains each byte and refuse unsafe deletion. |
| **Cheaper experiments** | [Computed columns](https://docs.lancedb.com/enterprise/v1-17-0/enterprise/incremental-refresh) can recompute a whole affected fragment. [Shallow clones](https://docs.lancedb.com/enterprise/v1-17-0/management/table) already share data. | Reuse unchanged verified embeddings across branches when input, model, transform and policy match. Show incremental GPU time, retained bytes and dollars saved versus a matched refresh. |
| **Reproducible live data** | [Realtime reads](https://docs.lancedb.com/enterprise/v1-17-0/search/realtime-read) have limitations including time travel. | Seal a named high-water mark into a reviewable snapshot while ingestion continues. Reproduce the same training examples and retrieval results after compaction. |

**First demo.** A team changes chunking and the embedding model. An approved
runner evaluates a fixed query set against the base and the exact merge
candidate. Each side embeds queries with its own pinned model. Compare ranked
document keys and judged relevance across models. Raw distances are meaningful
only under a compatible model and metric. The PR shows a rare-language slice
that regressed despite a better average. Reviewers open the missing source
rows, fix chunking, re-run, promote and roll back.

Bind the trusted check to candidate tree, base, evaluation set, policy,
model and index build. A changed input invalidates approval. Keep sensitive
examples behind current read checks. A public check summary must not expose
restricted records. Compare keys only after verifying uniqueness and nulls
on both sides. Otherwise display coverage and aggregate results only.

Decide whether to invest further by timing the current process with design
partners. Start with three tasks. Identify a missed result, decide whether
to approve the change, then recover a previous release during ingestion.
Record elapsed time, errors, assistance, copied bytes and compute spend.
If buyers spend most of their time chasing index lag instead, move the
streaming and maintenance work ahead of broader curation.

## Service design

Keep Git as the authority for **published** state. Use Lance for table
semantics, object storage for immutable bytes, and the Repository Cell for
work ownership, reservations and recovery. Separate serving capacity from
Git receive and interactive browsing.

```text
SDK / Flight SQL / Data Studio / approved check
  └─ Crab Server    identity, grants, quota, resolve ref once
      ├─ Read       snapshot → planner → segment workers → ranked keys
      │                                      └─ verified page/index cache
      ├─ Write      private parts → validate → publish Git ref → receipt
      └─ Jobs       leases → build, verify, compact, evaluate → ready

Git release → table UUID + exact manifest digest + model + index root
                                  └─ immutable data, deletes and blobs
```

### 1. Own one publication protocol

1. Resolve repository UUID, ownership epoch, placement generation, branch,
   expected parent, table UUID, version and manifest digest. Bind the actor,
   request ID and intent digest to a durable reservation. A branch name or
   integer version alone cannot distinguish divergent histories.
2. Stage large parts privately with quotas, checksums, resumable uploads and
   expiry. Use [create-only table storage](../../../crates/crab-server/src/s3/tables.rs)
   as a reference. Keep staging invisible to Git, readers and unprivileged
   listings. Finalize immutable payloads before publishing their pointers.
3. Validate the [Lance transaction](https://lance.org/format/table/transaction/),
   schema, complete dependency set, deletion files, indexes and blob references.
   Add the same publication guard to Git receive, PR merge, browser, SDK,
   catalog and account S3 paths. Reject unmanaged edits to managed pointers.
   Git file merging cannot resolve competing manifests.
4. Recheck permissions, ownership, rules, ref and GC fence under the normal
   publication lease. Publish once, record a recoverable receipt and release
   on every exit. Reconcile an ambiguous response before retrying. See
   [Iceberg commits](../../../crates/crab-server/src/iceberg/commit.rs)
   and [replay](../../../crates/crab-server/src/iceberg/replay.rs).
5. Keep reviewed proposals exact-parent. For bulk ingestion only, allow a
   bounded replan after proving compatible intervening writes. Reject
   overlapping updates, changed keys or incompatible schema. Return the new
   snapshot token so the caller can read its write on any replica.

Start with one managed table per transaction. A release can later atomically
select several **already prepared** snapshots in one repository. External
side effects and cross-repository transactions remain outside that guarantee.
Reverting a release creates a new publication and preserves the audit trail.

For example, a release manifest can point to source commit A, corpus v42,
labels v9, model digest M and index root I. A trusted runner records a
verdict over that immutable candidate. Promote the candidate with an
expected-ref check only while the verdict is current. Resolve the release
once per request and carry that identity through retrieval and media fetch.
If a replica lacks I, route to a ready one or fail explicitly. Keep the
previous generation available until rollback and retention windows close.

### 2. Separate access to data from access to compute

[Current table controls](../../../crates/crab-server/docs/browser.md#table-access)
illustrate the risk. Restricting server SQL leaves Git, raw downloads and
S3 access unchanged. A user who can clone the bytes can read every row.

- Keep ordinary Git-backed splits under repository permissions. For narrower
  grants, store protected data outside cloneable history. Git holds an opaque
  binding. Resolve it through the service with current permissions. A
  repository containing readable historical payloads needs separate isolation
  or explicit migration before offering narrower access.
- Start with table access, separate read/write/maintain/export/compute grants
  and short-lived service identities. Mediate queries for row restrictions
  and column masking. Never grant raw credentials to restricted readers.
  Apply policy before ranking, counts, examples, exports and cache responses.
- Reauthorize on queued work, resume, result delivery, token refresh and
  ownership transfer. Isolate tenants in caches, spill files and workers.
  Retain principal, action, snapshot, decision, job and request IDs with
  durable audit export. Exclude query contents, credentials and vectors.
  Integrate [sign-in](../../../crates/crab-server/docs/sign-in.md) and
  [audit delivery](../../../crates/crab-server/src/server/security_audit.rs).

### 3. Serve and maintain indexes

Use upstream Lance implementations for ANN, full-text and scalar indexes.
Do a compatibility spike before selecting versions. The PR isolates Arrow
58 in the worker from Arrow 59 in [the server](../../../crates/crab-server/Cargo.toml).
Keep a versioned Arrow IPC boundary. Do not move untrusted table decoding
or customer functions into the Git process.

- Bind a verified root to table snapshot, field IDs, model revision, metric,
  tokenizer, index parameters, format and build generation. Track coverage
  by fragment and delete state. Reuse only compatible segments. A changed
  shared quantizer can invalidate every segment.
- Route probes to warm replicas. Merge shard candidates with deterministic
  ties, combine text and vector results using reciprocal rank fusion, then
  rerank and read selected media. Expose plan, coverage, cache hits, bytes
  and age. A missing shard must cause retry or explicit failure.
- Cover the [unindexed tail](https://docs.lancedb.com/enterprise/v1-17-0/indexing/incremental-indexing)
  under a scan budget. Apply deletes and key overrides to old hits. Beyond
  budget, report pending or offer an explicitly older snapshot. Never silently
  drop fresh rows or start an unbounded scan.
- Trigger work from publication events plus bounded reconciliation of due
  jobs. Separate interactive, ingestion and maintenance quotas. Use
  [lease fencing](../../../crates/crab-server/src/cells/repository/dataset_jobs_tests.rs)
  and [peer task authorization](../../../crates/crab-server/src/iceberg/scheduler/mod.rs)
  as precedents. Keep an old valid generation until replacement verifies.
  Start with synchronous remapping or rebuild at compaction. Qualify
  [deferred remapping](https://docs.lancedb.com/enterprise/v1-17-0/enterprise/advanced-conflict-resolution)
  before overlapping rewrites and builds.
- Extend [repository GC](../../../crates/crab-remote/src/repository_gc.rs)
  with verified dependency roots for retained Git history, tags, branches,
  PR candidates, leases, ambiguous writes, release bundles and training
  checkpoints. Preview retained bytes and blockers. Fence root changes,
  revalidate before deletion and respect grace periods. Keep cleanup off
  for externally owned data. Retaining every historical commit may prevent
  reclamation indefinitely. Price and disclose this before onboarding.

### 4. Keep real-time and reproducible reads distinct

For streaming tables, route primary-key upserts to a fenced log owner.
Acknowledge only after durability and read visibility at a returned sequence.
Serve the base snapshot plus fresh records for live reads. A checkpoint
seals a consistent set of per-shard positions and publishes one Git binding.
Pinned reads never consult a moving tail. Test owner death after persistence,
out-of-order retries, duplicate keys, compaction and checkpoint replay.
Evaluate upstream MemWAL before building a log. Crab's Git push log has a
different unit of recovery.

## Delivery order

See the [implementation plan](lancedb-enterprise-plan.md) for the proposed
PRs, dependencies, owners, acceptance tests and rollout gates. The
assessment above describes the original PR head before those changes.

| Stage | Deliverable and owner | Exit evidence |
| --- | --- | --- |
| 0. Qualify the preview | Data Studio and server maintainers reconcile main, fix exact IDs, package the worker and verify Linux isolation, memory, scratch and concurrency. | Repeat the PR fixtures on the rebased binary. Exercise Git, LFS, Crab, catalog, revocation, malformed inputs and both editors. Reproduce and explain 429s. |
| 1. Prove the first workflow | UI and checks owners build the judged-query PR comparison on small pinned splits. In parallel, storage and identity owners implement managed staging, grants, receipts and a read-only migration inventory. | Deliberately regress retrieval, block and repair the candidate. Two writers race a large append. Kill the owner on both sides of publication. Reopen the old and new versions with an unmodified client. |
| 2. Run a private pilot | Search and platform owners deliver remote Python reads/writes, indexed search, hybrid ranking, cache, maintenance, usage and a protected release switch. | Pass 100k and 10M retrieval, ingest-under-load, cross-tenant denial, restore and cost gates. Shadow real traffic with permission. Roll back without rebuilding. |
| 3. Operate the service | Platform and reliability owners deliver multi-zone recovery, fleet upgrades, TypeScript/Rust coverage, Flight SQL, multi-table plans, administration and support. | Complete provider-specific recovery and rolling-upgrade drills, a sustained load test and incident handoff. Close the [native Cellar release gates](../../../crates/crab-server/CELLAR.md#scope-and-release-gate). |
| 4. Reach full workload coverage | Dedicated ingestion and ML owners deliver real-time checkpoints, functions, refresh, curation, training and placement controls. | Demonstrate live-to-pinned replay, interrupted GPU refresh, unchanged-input reuse, distributed training resume and matched production-scale comparisons. |

**First three engineering changes.** Keep them independently testable.

1. Add a paired-query fixture and trusted evaluation report keyed by exact
   candidate, query-set and model identities. Start with the PR's exact
   scorer and [required checks](../../../crates/crab-server/docs/checks.md).
2. Implement one managed large append, abort and receipt lookup with a shared
   pointer guard. Extend the [Iceberg failure scenarios](../../../crates/crab-server/src/server/peer_e2e_tests/iceberg.rs)
   to a Lance fixture without reusing Iceberg metadata validation.
3. Serve `QueryTable` on a pinned indexed table. Compare a single worker to
   exact reference results, then split across workers. Include the
   [fresh-append case](#local-experiment) before adding more index types.

**Adoption path.** Inventory format versions, flags, indexes, external bases,
blobs, history, grants and writer ownership. Attach read-only first. Reject
unsupported dependencies explicitly. Compare counts, keys, sampled bytes
and judged queries. Before cutover, stop old writers, reconcile the last
version and establish one publication authority. For rollback, stop new
writes, settle pending receipts and verify any post-cutover changes before
returning control. Keep readers for retained manifests through upgrades.

## How to judge the result

These are proposed acceptance criteria. Agree on thresholds with the pilot
customer before collecting results. Use the same corpus, model, filters,
query mix, return columns, cloud region, resources, replication and durability.
Run cold, warm and post-failover. Record offered load, completed QPS, p50,
p95, p99, errors, timeouts and throttles. Report rejected work alongside
successful latency. Use multiple runs and disclose the distribution.

| Workload | Proposed gate |
| --- | --- |
| Search correctness | 100k then 10M rows, 768 dimensions, 1 and 32 clients. At least 1,000 held-out queries per slice. Exact IDs match the reference with a defined tie rule. ANN recall@10 ≥ 0.95 separately for unfiltered, 10%, 1% and 0.1% eligibility. Test empty matches and fewer than k separately. |
| Relevance | Use human judgments on real text and media. Track nDCG@10 (rank-weighted relevance) and critical misses per language, tenant and query class. Block a drop over 0.02 in any mandatory slice. Block any unauthorized result. |
| Online pilot | At 10M rows start at 100 queries/s for 24 hours with mixed ingestion. Target warm vector p99 ≤ 100 ms, hybrid p99 ≤ 250 ms, under 0.1% failed or throttled at admitted load. Report cold start and recovery separately. |
| Writes and recovery | 32 writers on one hot table and on disjoint tables. Inject lost replies, storage faults, owner loss and transfer. Zero lost acknowledged writes or duplicate accepted intents. For single-node loss target recovery within 60 seconds. Measure regional restore from independent backups separately. |
| Streaming | Start with 1,000 upserts/s and measure submit-to-searchable p99 ≤ 250 ms. Report acknowledgement latency separately. Verify every acknowledged key across replay and checkpoint. |
| Operations | Exercise tenant saturation, quota enforcement, audit completeness, revocation during queued and cached reads, key rotation, upgrade, rollback and full-root restore. Publish runbooks, support ownership and provider limitations. |
| ML | Compare identical output hashes for deterministic refresh, rows recomputed, GPU-hours, samples/s, GPU idle time and recovery after interruption. Verify documented replay at training checkpoint boundaries. |
| Differentiation | Against the customer's current Enterprise plus CI setup, halve median diagnosis-to-rollback time with zero wrong-version promotions. Target ≥ 20% lower fully loaded cost per million successful searches at matched quality, throughput and p99 before claiming a cost lead. |

**Billion-row comparison.** The vendor reports fully cached vector p50/p99
of 28/58 ms for 1B rows, 1,536 dimensions, IVF-RQ, eight probes and k=100.
It separately reports 62/274 ms for a mixed full-text workload on FTS v3.
Treat the [vector](https://docs.lancedb.com/enterprise/v1-17-0/search/vector-search)
and [full-text](https://docs.lancedb.com/enterprise/v1-17-0/search/full-text-search)
measurements as benchmark references only. Reproduce both after the pilot.
Require comparable cluster size, selectivity,
concurrency, recall and cost before drawing a conclusion. An unavailable
Enterprise deployment leaves the comparison open.

### Cost and request budgets

**Reported baseline.** In the [19-row local run](https://github.com/crabbuild/crab/blob/4399bf5ec86b1f44f3b6b490013307ec1a9fcbc7/crab/docs/architecture/crab-datasets-lance.md#preview-read-costs),
preview used 3 GETs, 3 HEADs and 1,554 read bytes. Publication used 52 full
GETs, 5 range GETs, 17 HEADs, 10 LISTs, 27 PUTs, 2 DELETEs and 71,502 read
bytes including concurrent metadata. Separately, the 10M local import
recorded 5,832 metadata LISTs. Trace their source before estimating a cloud
bill. Client S3 calls, worker ranges and backing-store operations are
different counters.

**Planning model.** Each row has 768 float32 components plus an eight-byte
ID. Model packed 64 MiB payloads and one root. Count two source ranges per
10,000-row file, one PUT and one verification GET per payload and root,
then one DELETE per eligible object after expiry. No HEAD or LIST in this
idealized layout. These are illustrative lower-level costs, excluding index
training, shuffle, Git, Cellar, replicas, metadata, retries and scratch.

| One build | 100k rows | 10M rows |
| --- | ---: | ---: |
| Raw derived bytes, decimal | 308 MB | 30.8 GB |
| Source range GETs | 20 | 2,000 |
| PUTs / verification GETs / eventual DELETEs | 6 / 6 / 6 | 460 / 460 / 460 |
| Two independent retained builds | 616 MB | 61.6 GB |

- **Incremental work.** At 10M rows a 1% change is 100k rows. Aim for
  roughly 308 MB of new vector and ID payload when segment boundaries and
  shared training permit. Track physical rewrite amplification. A metadata-only
  change should add zero vector payload PUTs.
- **Serving.** Start with the PR's outer limit of 64 additional range GETs
  and 16 MiB for a warm top-10 lookup. At 100 QPS that allows 6,400 GETs/s
  and 1,600 MiB/s, too costly as a steady target. Require zero origin reads
  for resident index pages and measure misses per query, including metadata.
  No per-query artifact HEAD, LIST, PUT or DELETE. Validate with counters
  at both sizes and under eviction.
- **Background cost.** No extra object traffic for disabled tables.
  For enabled idle tables use a bounded due-job queue. One per-table
  object poll every minute would add 14.4M requests/day at 10,000 tables.
  Count prewarm, invalidation, retries, multipart parts, pagination,
  abandoned staging and grace retention per tenant.
- **Price the workload.** Multiply actual operation counts, transferred
  and retained bytes, CPU/GPU time, memory, NVMe and standby capacity by
  the deployment's rates. Include support, idle hours and failed jobs.
  Report cost per million successful queries, per million rows ingested,
  per refreshed feature and per retained release. Extend
  [usage reporting](../../../crates/crab-server/docs/billing.md) only after
  reconciling measurements against provider records.

## Local experiment

I ran the PR's six Python range protocol tests and its loopback import
fixture. All six passed. The imported table reopened with five rows and
returned IDs 4, 2 and 7 first. The same fixture generated 100,000 rows
across ten physical files. I opened those files directly in **LanceDB
Embedded**. This isolates engine behavior. It bypasses Crab Server, remote
storage, network authorization and Enterprise.

| L2 top 10, single client | Unfiltered recall | 1% eligible recall | Unfiltered median | Filtered median |
| --- | ---: | ---: | ---: | ---: |
| Exhaustive reference | 100% | 100% | 24.8 ms | 25.4 ms |
| IVF_FLAT, 8 of 128 partitions | 12.5% | 11.3% | 4.8 ms | 3.3 ms |
| IVF_FLAT, 32 of 128 | 49.4% | 41.6% | 5.4 ms | 3.8 ms |
| IVF_FLAT, 128 of 128 | 100% | 100% | 10.4 ms | 7.1 ms |

The index added 308,051,332 bytes to a 307,723,348-byte source. The eight-probe
run recovered 40 of 320 exact neighbors unfiltered and 36 of 320 filtered.
Uniform random vectors have little cluster structure. This is a stress case
for tuning and coverage. Real model selection needs real embeddings and
judged queries. Timings reflect one local run with small samples and a
warm filesystem.

### Reproduce the engine checks

1. At the PR revision, follow its [fixture instructions](https://github.com/crabbuild/crab/blob/4399bf5ec86b1f44f3b6b490013307ec1a9fcbc7/crab/docs/architecture/crab-datasets-lance.md#reproduce-the-measurements)
   for the Python packages and generator with `--rows 100000`. Use a fresh
   disposable output directory. The probe used an Apple M2 Max, 32 GiB,
   Python 3.14.6, NumPy 2.6.0, LanceDB 0.38.0, PyLance 11.0.0, PyArrow
   25.0.1 and `RAYON_NUM_THREADS=4`. The generator seeds the corpus with 42.
2. Connect to `scale`, open `table` and build one L2 IVF_FLAT index with
   128 partitions. Generate queries with
   `numpy.random.default_rng(2026).random((32, 768), dtype=numpy.float32)`.
   Run each setting once for warmup on the first query, then time all 32
   calls through Arrow ID extraction. Repeat with a `group_id = 7` prefilter.
   For each query compare the returned ID set with `bypass_vector_index()`,
   sum the intersections and divide by 320. Check the ANN plan. Index training
   can vary between runs.
3. Append ID 100007, group 7, twice 200014 and the first query as its vector.
   With eight probes and the filter, normal search returned it first.
   `fast_search()` omitted it from the top ten. Delete that row. Reopening
   version 3 still returned it first. Versions 2 and 4 excluded it.
   Test coverage and deletes together on every serving release.
4. Separately create two PyLance tables with IDs 1, 2, 3, toggling
   `enable_stable_row_ids`. Delete ID 2 and compact with
   `materialize_deletions_threshold=0.1`. For ID 3, `_rowid` changed from
   2 to 4294967297 by default and stayed 2 with stable IDs.
   [Lance row identity](https://lance.org/format/table/row_id_lineage/)
   explains this behavior. Keep ordinals in pinned links only. Use a
   verified application key across independent tables and branches.

The PR's server, distributed failover, Linux packaging, provider cost,
production load and Enterprise comparisons were not run for this assessment.
