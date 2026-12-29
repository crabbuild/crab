# Enterprise Lance workloads in Crab Datasets

**Decision proposal · 29 December 2026** · [Implementation and measurements](crab-datasets-lance.md) · [Server API](../../../crates/crab-server/docs/repository-apis.md#native-lance-splits)

## Where to compete first

Build a release workflow for teams deploying retrieval systems from private data.
A reviewer should be able to answer **which records changed, which customer
queries got worse, who approved the change, and how to restore the last good
combination of data and code**. Make that possible in one pull request (PR),
with an API for automation. In parallel, prove Crab can serve an indexed
table at the customer's scale. Both are required to replace a production service.

Start with batch-updated knowledge bases, evaluation corpora and multimodal
datasets whose owners already review code in Git. A team that needs continuous
upserts, distributed hybrid search or an existing Flight SQL application should
keep its serving system during the pilot. Let that team evaluate immutable
exports first. Offer migration only after the corresponding workload passes
the [comparison gates](#how-to-demonstrate-an-advantage).

| Buyer | First outcome to prove | Reason to decline a migration today |
| --- | --- | --- |
| Search or ML lead | Locate a relevance regression and reproduce it from a PR | Crab's hosted search is bounded exact retrieval |
| Data platform owner | Publish a consistent set of inputs, indexes and code with recovery evidence | Catalog writes, large imports, maintenance and distributed serving are missing on the Lance path |
| Security and operations | Grant query access without exposing raw history, audit delivery and restore service | Repository readers can access source bytes. A table grant alone cannot restrict them |

### Evidence boundary

[PR #1135](https://github.com/crabbuild/crab/pull/1135) merged as
`a966c42bc`. This assessment uses Crab `main` at `1d99cafea`, including
the subsequent Iceberg work in [#1142](https://github.com/crabbuild/crab/pull/1142)
and [#1145](https://github.com/crabbuild/crab/pull/1145).
A merge establishes source availability. Check the deployed image, feature
configuration and release tag before promising availability to a customer.

The comparator is the [qualified Enterprise 1.17.0 edition](https://docs.lancedb.com/enterprise/v1-17-0/about-this-version),
which references Lance Namespace REST v0.13.0. Distinguish the open Lance
file format, [LanceDB Embedded and Enterprise](https://docs.lancedb.com/enterprise/v1-17-0/basics/embedded-vs-enterprise), and the
[Enterprise Console](https://docs.lancedb.com/enterprise/v1-17-0/enterprise/console). A local SDK can do work that Crab Server
never sees. The tables below credit capabilities available to Enterprise users,
including shared SDK features. Evidence comes from code, recorded Crab
qualifications and published vendor behavior. No matched deployment was run.
A gap means the assessed Crab Lance path lacks a demonstrated equivalent.
All targets and designs below are proposals.

## What an application can do today

| Entry point | Verified boundary in Crab | Customer consequence |
| --- | --- | --- |
| [Native table](../../../crates/crab-server/lance-reader/src/main.rs) | Version 3 dataset declaration binds a configuration and split to a self-contained directory and exact Lance version at a Git revision. The worker accepts deletion files but rejects other reader flags, external bases, blobs and Lance branches | Inventory reader features before import. A Git branch can contain a table that this worker cannot open |
| [Data Studio](crab-datasets-lance.md#review-and-publish-in-data-studio) | Browse, inspect vectors, run [read-only SQL](../../../crates/crab-server/lance-reader/src/sql.rs) against `data`, append, update, delete, review normalized values and follow the receipt | No Python needed for small edits. Live row ordinals belong to one snapshot. An update can move a row |
| [Coordinator](../../../crates/crab-server/src/api/datasets/lance/commit.rs) | One existing split, one successor Lance version, one Git commit. Checks the parent, repository scope, branch policy and immutable delta. Same request UUID and exact payload recover a lost response | Good basis for controlled publication. A stale editor must replan. No general multi-table transaction |
| [Staging limits](../../../crates/crab-server/docs/repository-apis.md#shared-publication-contract) | Native draft 1–100 edits, 4 MiB request and 4 MiB generated files. Commit 2–64 files, 900 KiB inline per file, 4 MiB total inline including declaration. Up to 1 GiB of verified LFS data fragments | A 1 GiB staging allowance does not make the browser a bulk importer |
| [Indexed edits](crab-datasets-lance.md#indexed-tables-and-large-fragments) | Existing local index metadata is validated. B-tree and IVF_FLAT survived a 512-row fixture. A fresh external reader found changed rows, excluding deleted ones | Newly written fragments may be outside index coverage. An index-only client can miss them. Native scans disable index use |
| [Find similar](../../../packages/ui/src/features/repository/datasets/similar.tsx) | [Preparation](../../../crates/crab-server/src/api/datasets/search/build.rs) creates separate sealed Lance files. [Search](../../../crates/crab-server/src/api/datasets/search/mod.rs) scores vectors exhaustively with cosine, squared L2 or negative dot product, optional filters and top 1–100 | Existing table indexes do not accelerate this endpoint. It accepts a vector or a row. It does not generate embeddings |
| [Catalog](../../../crates/crab-server/src/api/datasets/lance/catalog.rs) | Read-only namespace/table discovery and one declared version per binding. The [private test](../../scripts/e2e/qualify_lance_catalog.py) uses separate Git and S3 grants | An SDK opening the returned location must honor the managed version. No remote search, mutations or general Enterprise SDK compatibility follows |
| [Account S3](crab-datasets-lance.md#account-s3-results) | A client append produced three Git commits. Interruption before manifest publication could leave committed files while the previous table remained readable | Restrict production table mutations to coordinated publication. Preserve read access for compatible external tools |

The [native request budget](../../../crates/crab-server/docs/repository-apis.md#native-lance-splits)
also limits a table to 64 fields and 1,000 fragments, with 128 reader messages,
4 MiB per range, 16 MiB total input and 8 MiB of Arrow output per request.
Frequent small edits can exhaust the fragment limit even on a small corpus.
Measure remaining capacity before admitting writes. Trigger compaction early
enough to validate the successor within budget and reserve capacity for recovery.

### The practical search ceiling

[Exact search](../../../crates/crab-server/docs/repository-apis.md#exact-vector-search)
admits 16,384 rows and 16 MiB total, up to 32 partitions and 8 MiB each.
One native table forms **one partition**. Inline Parquet uses one per
file. Sharded version 2 inventories lack the required vector column contract.
A change to a native table can therefore invalidate the entire derived partition.

At 768 float32 components a raw vector takes 3,072 bytes. An 8 MiB partition
holds about **2,730 raw vectors** before encoding, metadata and other columns.
This is a sizing illustration, not a row guarantee. One million such vectors
take 3.072 GB, ten million take 30.72 GB and a hundred million take 307.2 GB.
Increasing the limit would leave each query proportional to the entire corpus.

## Capability gaps against Enterprise 1.17

**P0** blocks a credible first customer trial for the stated workload.
**P1** blocks general production replacement. **P2** expands the workloads
Crab can serve. A customer requiring a P2 capability must wait for its proof.

### Query and storage

| Capability in 1.17 | Gap and proposed owner in Crab | Priority |
| --- | --- | --- |
| [Vector search](https://docs.lancedb.com/enterprise/v1-17-0/search/vector-search), [filters](https://docs.lancedb.com/enterprise/v1-17-0/search/filtering), [BM25](https://docs.lancedb.com/enterprise/v1-17-0/search/full-text-search), [hybrid ranking](https://docs.lancedb.com/enterprise/v1-17-0/search/hybrid-search) and [reranking](https://docs.lancedb.com/enterprise/v1-17-0/reranking) | Search team to add an approximate nearest neighbor (ANN) plan over validated indexes with exact reference results, filtered recall checks and uncovered-row handling. Add text, fusion and reranking with per-result explanations | P0 vector, P1 hybrid |
| [Distributed search](https://docs.lancedb.com/enterprise/v1-17-0/enterprise/distributed-search) and [replica placement](https://docs.lancedb.com/enterprise/v1-17-0/enterprise/horizontal-scaling) | Cellar and query owners to route immutable segments to executors, bound fan-out and merge global top-k. Test replica loss, skew, tenant fairness and cancellation | P1 |
| [Page cache](https://docs.lancedb.com/enterprise/v1-17-0/enterprise/data-page-cache), [tiered index cache](https://docs.lancedb.com/enterprise/v1-17-0/enterprise/tiered-index-cache) and [prewarming](https://docs.lancedb.com/enterprise/v1-17-0/enterprise/cache-prewarm) | Current worker reuse is request-local. Add verified, scoped memory and disk caches outside the sandbox, prewarm candidate generations and report cold latency | P1 |
| [Flight SQL and SQL DDL/DML](https://docs.lancedb.com/enterprise/v1-17-0/sql) | Native SQL is a bounded one-table reader. Extend the shared planner and admission policy for joins, large Arrow results and Flight clients. Route DML through the same coordinator as the UI | P1 |
| [Catalog](https://docs.lancedb.com/enterprise/v1-17-0/management/catalog), [storage integrations](https://docs.lancedb.com/enterprise/v1-17-0/management/storage-integration) and [SDKs](https://docs.lancedb.com/enterprise/v1-17-0/basics/sdk) | Catalog team to map immutable table identities to refs, add time travel, create, rename and drop, scoped storage grants and a per-method compatibility suite for Python, TypeScript and Rust | P0 read matrix, P1 lifecycle |

### Ingestion, curation and training

| Capability in 1.17 | Gap and proposed owner in Crab | Priority |
| --- | --- | --- |
| [Distributed import and staged writes](https://docs.lancedb.com/enterprise/v1-17-0/enterprise/distributed-write) with [jobs](https://docs.lancedb.com/enterprise/v1-17-0/basics/jobs) | Ingestion team to stream verified shards from Parquet, Lance and approved external locations. Add resumable parts, durable job status, schema evolution, idempotent retries and one final publication | P1 |
| [Maintenance agents](https://docs.lancedb.com/enterprise/v1-17-0/enterprise/intelligent-auto-maintenance), [incremental](https://docs.lancedb.com/enterprise/v1-17-0/indexing/incremental-indexing), [distributed](https://docs.lancedb.com/enterprise/v1-17-0/enterprise/distributed-indexing) and [GPU indexing](https://docs.lancedb.com/enterprise/v1-17-0/indexing/gpu-indexing) | Storage team to expose fragment debt, index coverage, compaction, cleanup, rebuild and intervention controls. Qualify CPU builds before purchasing GPU capacity | P0 coverage, P1 automation, P2 GPU |
| [Realtime Engine](https://docs.lancedb.com/enterprise/v1-17-0/tables/realtime-engine), [sharded durable writes](https://docs.lancedb.com/enterprise/v1-17-0/enterprise/distributed-real-time-write) and [merged reads](https://docs.lancedb.com/enterprise/v1-17-0/search/realtime-read) | A commit per batch cannot absorb continuous small upserts efficiently. Add an optional durable log, primary-key reconciliation, visibility watermarks and periodic snapshot commits | P2 |
| [Change processing](https://docs.lancedb.com/enterprise/v1-17-0/curation/changes), [near-duplicate detection](https://docs.lancedb.com/enterprise/v1-17-0/curation/dedupe) and [late blob reads](https://docs.lancedb.com/enterprise/v1-17-0/curation/blob-late-materialization) | Data team to add provenance-preserving import, lazy media access, duplicate review and change feeds. Define update and delete events independently of append-only change scans | P2 |
| [Computed columns](https://docs.lancedb.com/enterprise/v1-17-0/feature-engineering/add-computed-column), [materialized views](https://docs.lancedb.com/enterprise/v1-17-0/feature-engineering/materialized-views), [incremental](https://docs.lancedb.com/enterprise/v1-17-0/enterprise/incremental-refresh) and [scheduled refresh](https://docs.lancedb.com/enterprise/v1-17-0/enterprise/auto-refresh) | Workflow team to record dependencies and model versions, recompute changed inputs, meter inference, manage credentials and enforce egress policy | P2 |
| [PyTorch loading](https://docs.lancedb.com/enterprise/v1-17-0/training/data-loading), [checkpoints](https://docs.lancedb.com/enterprise/v1-17-0/training/checkpointing) and [executor cache reuse](https://docs.lancedb.com/enterprise/v1-17-0/training/training-cache) | Start with exported, pinned splits. Qualify deterministic sampling and restart across worker counts, then measure trainer utilization with shared caches | P2 |

### Governance and service ownership

| Capability in 1.17 | Gap and proposed owner in Crab | Priority |
| --- | --- | --- |
| [Authentication](https://docs.lancedb.com/enterprise/v1-17-0/enterprise/authentication), [object privileges](https://docs.lancedb.com/enterprise/v1-17-0/governance/authorization) and [configurable audit sinks](https://docs.lancedb.com/enterprise/v1-17-0/governance/audit-log) | Extend [tenant identity and membership](../../../crates/crab-server/docs/sign-in.md) to query, export, stage, operate and promote grants. Record authorization decisions and result delivery with protected retention | P0 isolation, P1 granular grants |
| [Console](https://docs.lancedb.com/enterprise/v1-17-0/enterprise/console) with SQL, media, history, restore, jobs, usage and access | Extend Data Studio from editing and [comparison](../../../packages/ui/src/features/repository/datasets/comparison.tsx) to ranked result review, job recovery, cost by ref, coverage, access explanations and restore rehearsal | P0 review, P1 operations |
| [Kubernetes](https://docs.lancedb.com/enterprise/v1-17-0/enterprise/deployment/kubernetes), [OpenTelemetry](https://docs.lancedb.com/enterprise/v1-17-0/deployment/opentelemetry), [deployment options](https://docs.lancedb.com/enterprise/v1-17-0/enterprise) and [support](https://docs.lancedb.com/enterprise/v1-17-0/deployment/support) | Reliability team to own a qualified image matrix, upgrade and rollback tests, on-call procedures, private networking, usage attribution, restore objectives and customer evidence | P0 pilot environment, P1 supported service |

Use the [vendor's compliance description](https://docs.lancedb.com/enterprise/v1-17-0/enterprise/security) as a procurement checklist.
Confirm edition, deployment, contractual scope and independent evidence for
each assurance. Neither source inspection nor a feature list establishes a
customer's compliance.

## Three opportunities for a measurable lead

### 1. Explain a regression before merge

Enterprise already provides branches, tags, history and restore. Its
[Console comparison](https://docs.lancedb.com/enterprise/v1-17-0/enterprise/console) reports inserted, updated and deleted counts
for ordered versions with stable row IDs, excludes ranges crossing a restore
and returns no row values in that comparison. Crab's draft review shows
values for the current edit. [Prepared comparisons](../../../crates/crab-server/src/api/datasets/review.rs)
exclude search receipts, and [required quality workflows](../../../crates/crab-server/docs/checks.md#require-a-dataset-quality-check)
target JSONL and Parquet. Neither path supplies a Lance retrieval check.

Proposed review of a support knowledge base, with illustrative values only.

```text
PR 42   Knowledge base v18 → v19       Release blocked
Rows    +34   changed 6   removed 2     Key: article_id
Search  300 judged queries              4 critical regressions

Query   "Can I return an opened item?"
        Base                         Candidate
1       A17  Return conditions       B09  Packaging
2       B09  Packaging               C31  Refund timing
        A17 dropped out of top 10    Inspect changed text

Evidence   Text diff   Embedding revision   Filter   Exact replay
Actions    Open source row   Run comparison again   Request review
```

1. Open **Compare** on a PR. Resolve both commits once. Validate the declared
   key for type, uniqueness and non-null values on each side. Report duplicates
   privately and block keyed claims if validation fails. Mark a key change as
   removal plus insertion unless an approved mapping proves continuity.
2. Compare canonical typed values by key. Collapse unchanged fields and show
   vector dimension, model revision and a distance summary for compatible
   spaces. Keep changed text, images and raw arrays permission-aware.
   A compaction that only moves records must show zero logical changes.
3. Run an approved query set with graded relevance judgments against both
   snapshots. Show gained and lost documents, rank shifts, filter effects,
   index coverage and latency. Compare by document ID across models. Never
   compare raw distances between unrelated embedding spaces. Use controlled
   reruns with one factor changed to distinguish data, model and index effects.
4. Require a trusted check for critical queries and cohort thresholds.
   Missing judgments, incomplete coverage or stale evidence must be visible.
   Keep private queries and answers out of PR logs. Link to authorized detail.
   Support keyboard navigation, text labels for status and an API export.

Start with the current exact engine for small corpora. For a large customer,
run the same harness against pinned external snapshots until Crab has a
qualified serving path. Label engine and index generation on every result.

### 2. Promote the whole release and roll it back

[LanceDB table transactions](https://docs.lancedb.com/enterprise/v1-17-0/basics/guarantees) provide atomic table writes.
[Enterprise SQL](https://docs.lancedb.com/enterprise/v1-17-0/sql/transactions) commits statements independently. Crab can make a
broader promise inside **one repository**. A release selects multiple Lance
versions, any co-versioned Parquet or Iceberg inputs, retrieval code, embedding
model digest, index roots and evaluation recipe in a single Git tree.

```text
Data Studio / SDK → private staging → validated candidate tree
                                         │
                       pinned evaluation + trusted approval
                                         │
                          Repository Cell checks parent
                                         │
                         one protected Git ref update
                                         │
                 pinned reads ← release ID → serving receipt
```

- **Prepare.** Extend the [file publisher](../../../crates/crab-server/src/cells/repository/file_commands.rs)
  and [transaction validator](../../../crates/crab-server/lance-reader/src/transaction.rs).
  Verify each expected table identity, predecessor and successor. Seal data,
  indexes and dependencies before taking the ref lock. Never expose writable
  staging as a published table. Give abandoned uploads expiring leases.
- **Approve.** Bind the trusted result to repository ID, ownership epoch,
  placement generation, destination ref, expected parent, final candidate tree,
  immutable dependency digests, evaluator version, approved suite and policy.
  Store the signed result outside the tree it certifies. Changing the merge
  tree or base invalidates it. Candidate code cannot choose a weaker evaluator
  or read the held-out judgments.
- **Publish.** Recheck grants, required checks and expected head under ref
  serialization. Flush staged content, atomically advance one ref with one
  commit and reconcile retries by request identity. Enforce the same policy
  for merges, direct pushes and object/API writes to protected destinations.
  For competing updates, replan on the new parent and regenerate evidence.
- **Serve.** Resolve the release once per request. Require every shard to
  serve that generation. Return its commit and coverage. If a shard is
  unavailable, retry another replica or fail explicitly. Keep the previous
  release active until the new one is ready and expose desired versus active
  versions. Exact-revision requests must never silently substitute a version.
- **Recover.** Restore by a new reviewed forward commit referencing retained,
  verified content. Exercise restore after cleanup. Git publication does not
  atomically deploy application binaries, switch every cache, or transact
  across repositories or external databases.

### 3. Show the cost and risk of every proposed change

Before approval, estimate rows affected, changed bytes, index rebuild scope,
embedding calls, cache warm-up, retained history and projected monthly spend.
After execution, reconcile estimates to observed counters by repository,
ref, job and release. A model change might require complete re-embedding.
A metadata-only edit should preserve every eligible segment. Let tenants
enforce budgets, pause maintenance and explain a bill down to the PR.

## Architecture changes behind the product

### Serve indexes safely

Keep [Crab Server and Cellar](../../../crates/crab-server/CELLAR.md)
responsible for authorization, placement, leases, quotas and publication.
Reuse upstream Lance readers and index kernels inside the
[isolated worker](../../../crates/crab-server/src/api/datasets/lance/worker.rs).
The parent owns storage credentials, verified range reads and cache admission.
Start with fresh workers. Benchmark a pool of prestarted single-use workers
if startup dominates. Preserve process isolation and aggregate resource caps.

1. Produce an immutable coverage map for each snapshot, including source
   fragment identities, row mapping, deletion state, field IDs, metric, model,
   schema, index format and query compatibility. Prefer validated native
   segments. Build Crab-owned derived segments when the source lacks suitable
   indexes. Never edit a source manifest to attach a cache.
2. Apply authorization and filters before exposing candidates. Combine indexed
   matches with an exact scan of uncovered rows, masking deletes and superseded
   records. If the delta exceeds budget, return a rebuild requirement or queue
   a complete query. No silent omission. Do not present ANN misses as deletes.
3. Route work by segment. Merge by stable key with deterministic tie breaks.
   For hybrid queries, keep global text statistics consistent and expose
   fusion and reranking settings. Validate against an independent exact scan.
4. Build and verify replacements in the background. Switch immutable roots
   after coverage and recall checks. Pin old roots for active reads. Invalidate
   reuse on incompatible row remapping, security scope or model changes.
   [Compaction conflicts](https://docs.lancedb.com/enterprise/v1-17-0/enterprise/advanced-conflict-resolution) make fragment numbers alone insufficient.

Adapt [dataset job leases and receipts](../../../crates/crab-server/src/cells/repository/dataset_jobs.rs)
and [distributed Parquet tests](../../../crates/crab-server/src/server/peer_e2e_tests/datasets.rs).
Study [Tables SQL](iceberg-query.md) for compute admission, distributed
planning and result delivery, and [Iceberg publication](iceberg-tables.md)
for staged handoff and retention. Their tests do not qualify Lance execution.

### Decide what maintenance may change

Derived indexes can refresh without changing user data. Compaction rewrites
the table and must produce a new version through the coordinator. For a
protected branch, propose a maintenance PR with a zero logical diff, verified
key coverage and before/after query results. Keep optimization off the critical
read path. When a writer wins the race, discard stale work or recompute from
the new snapshot. Charge the job to the owning tenant.

Use commit events to enqueue work by uncovered bytes, deletion density,
fragment count and observed query latency. Expose pending work, last success,
failure, cancellation and next retry in Data Studio. A branch pinned for
reproducibility must survive [history cleanup](https://docs.lancedb.com/enterprise/v1-17-0/maintenance/cleanup).
Trace reachability from Git refs, retained releases, active queries, legal
holds and unfinished transactions before reclaiming any shared object.

### Define the supported client and ingestion contract

- Pin a matrix by client version, transport, authentication, operation,
  snapshot semantics and error behavior. The recorded LanceDB 0.38.0 and
  `lance-namespace` 0.8.6 tests are useful starting points. Independently test
  the v0.13.0 REST methods. Publish unsupported methods and test actual
  unmodified clients before advertising drop-in compatibility.
- Offer an import preflight that reports unsupported reader flags, branches,
  index types, media references, schema and estimated cost. Preserve source
  identity, validate counts and sampled digests, replay real queries, then
  shadow production traffic with consent. Keep the original service authoritative
  until cutover. Rehearse reversal and reconcile writes before switching back.
- Add streamed, resumable, content-verified part uploads and a durable
  transaction record for bulk writers. Workers prepare fragments. One
  coordinator validates, checks quotas and commits. Retry pure appends only
  after proving compatibility. Require an explicit conflict decision for
  overlapping keys, deletes, schema changes or compacted row addresses.
- Keep **live** ingestion opt-in. Partition a write-ahead log by primary key,
  persist deduplication offsets and acknowledge only after the configured
  durability threshold. Merge base and fresh changes at a declared watermark.
  Publish periodic immutable checkpoints. PRs, historical reads and training
  consume committed checkpoints. Test replay, backlog limits and failover
  independently of Git. The [vendor's reported throughput](https://docs.lancedb.com/enterprise/v1-17-0/enterprise/distributed-real-time-write) of roughly
  85–90 MB/s per shard is a workload observation, not a service guarantee.

### Make the permission boundary real

A repository read grant can expose raw files and historical versions through
Git, LFS, [S3](../../../crates/crab-server/docs/s3.md) or downloads.
Branch protection controls modification. A SQL view cannot take those
existing read privileges away.

| Principal | Pilot policy | Evidence required |
| --- | --- | --- |
| Repository collaborator | Assume access to all repository history. Authorize compute separately | Revocation blocks new work and result delivery, including cached replies |
| Query-only consumer | No raw repository grants. Serve an approved projection from a separate protected source or physically sanitized repository | Test Git, S3, LFS, exports, row links, earlier revisions, caches and logs with the same identity |
| Importer or maintenance worker | Short-lived grants limited to job inputs and staging. No independent ref advance | Transfer, lease loss and cancellation fence writes and clean up private staging |
| Reviewer or operator | Separate promote, restore, administer and audit rights | Durable actor, policy, query fingerprint, snapshot, outcome and cost. Redact values and credentials |

Keep sensitive data in separate repositories until all delivery routes enforce
the intended boundary. For hosted and customer-managed deployments, define
key custody, private connectivity, identity provisioning, region placement,
audit export, retention, incident response and backup ownership. Prove tenant
isolation under concurrency. A logical row delete leaves historical bytes.
Before promising erasure, account for reachable refs, retained snapshots,
staged objects, caches, indexes, replicas, backups, legal holds and grace
periods. Report what cannot yet be purged.

## Operating costs and limits

### What has actually been measured

These are separate development fixtures. Counts include metadata where
reported. They are useful regression baselines, not vendor comparisons.

| Recorded action | Evidence | Interpretation |
| --- | --- | --- |
| [Cold exact top two](crab-datasets-lance.md#private-native-and-search-results) | Five-row fixture, 5 full GET, 0 ranges, 3 HEAD, 0 dataset PUT, 1,841 bytes read | Demonstrates private retrieval and small payloads only |
| [First 25 rows](crab-datasets-lance.md#first-25-rows-three-scalar-columns) | 10M rows, three scalar fields, ten warm runs. Lance p50/p95 54.1/71.9 ms, Parquet 3.5/3.9 ms | Investigate process startup, range coalescing and metadata reuse before defaulting to Lance for browsing |
| [32 simultaneous readers](crab-datasets-lance.md#32-concurrent-readers) | 10M Lance fixture, 3 warm and 4 cold HTTP 429s. Warm successful p95 219.7 ms | Include admission failures in service objectives. This was a page read |
| [Indexed fragment validation](crab-datasets-lance.md#indexed-tables-and-large-fragments) | Linux ARM64 worker read 15,902 bytes in ten ranges for 6,293,651 bytes | Bounded validation saves reads. Upload still transfers the full object |
| [Private browser publish](crab-datasets-lance.md#indexed-tables-and-large-fragments) | 1,124,943-byte fragment. Preview 4 GET, 3 HEAD, 1,557 bytes. Stage and publish 48 full GET, 32 ranges, 22 HEAD, 6 LIST, 27 PUT, 1 multipart upload, 4 DELETE and 1,279,272 bytes read | Measure metadata amplification and count multipart parts separately for billing |
| [Private writer race](crab-datasets-lance.md#private-transaction-results) | One winner from the same parent. Lost response replay produced zero additional commits | Repeat with live replica failure, migration and recovery before rollout |

### Proposed budgets to verify

The [existing exact path](crab-datasets-lance.md#bounded-search-cost) reads
one root and up to N partitions. A cold build adds N reuse-record GETs and
up to 2N + 1 PUTs before source and repository traffic. For the new indexed
path, instrument **both** logical work and provider requests. The following
illustrations cover derived objects only, with one 256 KiB packed range per
touched segment, one root read, no retries, no final row hydration and no
external model call. They are initial design budgets, subject to recall
tests. Keep the [existing cost gates](crab-datasets-lance.md#cost-and-performance-gates)
as outer limits and add request-count tests for these narrower targets.

| Action | Typical pilot, 1M vectors | Larger deployment, 100M vectors |
| --- | --- | --- |
| Cold top 10 | 1 GET + 8 range GET, up to 2 MiB + 32 KiB root | 1 GET + 32 range GET, up to 8 MiB + 32 KiB root |
| Fully warm top 10 | 0 origin reads of cached index data | Same, with admission and authorization still enforced |
| Daily 1% change, 10k vectors per immutable segment, ideal locality | 1 changed segment, 30.72 MB raw, 1 reuse lookup and up to 3 PUTs | 100 changed segments, 3.072 GB raw, 100 reuse lookups and up to 201 PUTs |
| Idle data plane | No per-table polling. No index GET, HEAD, LIST, PUT or DELETE | Same. Meter separate queue reconciliation and fleet standby cost |

Assume a persisted delta inventory for the build estimate. Count additional
root pages, source ranges, validation and retries explicitly. Random updates
may touch every segment. Track actual rewritten bytes divided by changed
bytes, with rebuild, compaction and model changes reported separately. Add
an event-driven maintenance queue with a bounded reconciliation sweep over
due work. A single rewrite must never trigger a bucket-wide listing.

At 100,000 cold queries per day the two examples imply 0.9M and 3.3M GETs,
respectively, and up to about 213 GB and 842 GB of index reads per day.
With 30 daily 1% changes and no reclamation, raw vector retention alone
would reach 3.99 GB and 399.36 GB including the base under ideal locality.
Add replicas, metadata, originals, index bytes, temporary outputs and historical
pins. Budget zero derived HEAD, LIST, PUT and DELETE for foreground queries.
Count cleanup DELETEs per expired object after reachability and grace checks.

Report provider-priced cost per 1,000 successful queries and per published
change. Include failed work, range GETs, paginated LISTs, HEADs, multipart
parts, retries, egress, storage over time, CPU/GPU, cache disks, idle nodes,
model calls, licenses and support. Compare at equal recall and availability.
Use customer region and contract rates rather than a universal dollar estimate.

## Delivery sequence

The first 90 days are a proposed planning window for two concurrent efforts,
one for Data Studio and policy, one for the serving engine and reliability.
These are exit criteria, not calendar commitments. Re-estimate after the
first workload replay.

| Window | Deliverable | Exit evidence |
| --- | --- | --- |
| Days 1–14 | Select two design partners. Obtain sanitized workloads, supported SDKs, deployment constraints and a 1.17 comparison environment. Add import preflight, operation matrix and cost tracing | Reproduce recorded behavior, classify every unsupported feature, agree on relevance, latency, freshness and recovery thresholds |
| Days 15–45 | Keyed Lance comparison and judged query replay on small exact fixtures. In parallel, single-node native B-tree and IVF_FLAT proof with explicit coverage and delta scan | Reviewer locates a seeded regression. Index path uses measured index reads, survives mixed edits and matches reference semantics. Incompatible inputs fail visibly |
| Days 46–90 | Required PR check, one-repository release pilot and forward restore. Run private shadow queries against 1M vectors. Add job inspection, scoped grants and cost report | Stale checks cannot publish. Recover a failed publish and reopen the previous release. Show measured comparison results including failures. Limit pilot to workloads that passed |
| Next production gate | Resumable imports, catalog lifecycle, automated maintenance, hybrid search, replicas, caches, quotas, query-only access, audit export, backup and rolling upgrades | 10M then 100M trials, sustained load, deletion and fault drills, complete SDK matrix for advertised methods, operator runbooks and cost envelope |
| Broader replacement | Flight SQL, transformations, media and training. Fund realtime ingestion separately when sustained write demand justifies it | Per-workload conformance, recovery, freshness and cost results. Publish unsupported combinations and explicit migration instructions |

**First engineering changes, in dependency order**

1. Extend [private qualification](../../scripts/e2e/qualify_dataset_lance_private.py)
   and [transaction tests](../../scripts/e2e/qualify_lance_commit.py) with
   versioned workloads, engine identifiers and provider counters. Establish
   separate fixtures for logical changes, compaction only and model changes.
2. Add a snapshot-bound comparison job, verified key mapping and evaluation
   receipts to the repository job owner. Connect the PR comparison and
   trusted check. Keep individual queries private.
3. In parallel, add index capability and coverage reporting to the worker
   protocol. Benchmark eligible native indexes against the exact oracle.
   Reject unsupported plans before increasing any limits.
4. Extend publication to a validated candidate tree. Test protected merges,
   direct writer enforcement, stale approvals, replay and rollback. Promote
   only after the required serving generation passes readiness checks.

## How to demonstrate an advantage

Freeze hardware, region, storage, replication, concurrency, client versions,
datasets, judgments, filters and freshness requirements. Compare Enterprise
1.17 with the customer's normal tools, Crab, and an independent exact
reference. Use equal resource budgets and also report cost at a fixed
service level. If a customer cannot provide a comparator, publish Crab-only
results and withhold relative claims.

| Experiment | Proposed acceptance threshold |
| --- | --- |
| PR review, diagnosis and rollback | Randomize task order across reviewers. At least 30% lower median time from seeded regression to correct diagnosis and verified recovery, with no increase in missed critical failures |
| Retrieval quality | At least 0.95 recall@10 against exact filtered neighbors per major cohort. Separately measure graded relevance with nDCG@10 on held-out judgments. Block a drop greater than 0.01 or loss of a required result |
| Query service | At 1M × 768 dimensions, start at 50 queries/s for one hour, warm p95 ≤100 ms and p99 ≤250 ms, errors including 429s <0.1%. Repeat cold, during writes and with 1%, 10% and unfiltered selectivity. Publish saturation curves |
| Correctness and freshness | Zero out-of-scope, deleted or mixed-generation results. Probe new rows before and after indexing. Measure commit-to-visible p50/p99, active version lag and time to full coverage separately |
| Resilience | Kill a worker, coordinator and replica before and after ref advance. Race two writers, revoke credentials, transfer ownership, lose a response, fill scratch and restore from backup. No duplicate or lost acknowledged publication within the tested failure domain |
| Operations | Qualify full server images on Linux x86-64 and ARM64 with sandbox checks enabled. Conduct a 72-hour mixed-workload soak, restore a retained tag after cleanup and measure recovery time and data loss against agreed objectives |
| Economics | At matched quality, freshness and availability, target at least 20% lower total cost per 1,000 successful queries for a cost leadership claim. Report sensitivity to hit rate, changed fraction and tenant count |

Report the distribution, sample size, confidence intervals and failure counts
for each run. Separate retrieval recall from human relevance. For filters with
fewer than ten eligible rows, compare against the actual eligible count.
Use exact equality tests for authorization, deletion and deterministic fixtures.
Do not infer relevance from the synthetic embeddings used for transport tests.

**Decision point.** Fund the review workflow and indexed serving proof now.
If the review workflow wins but serving misses the agreed target, offer Crab
as the release and evaluation layer with an external serving engine. If both
win, expand to managed serving for those measured workloads. Defer a broad
Enterprise replacement claim until client, operations and workload gates pass.
