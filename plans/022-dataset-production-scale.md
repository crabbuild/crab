# Plan 022 — Deliver production-scale datasets for teams and enterprises

## Status

| Field | Value |
| --- | --- |
| Status | Local 115 MiB compatibility and two independent 81 MiB runs pass on the capture-admission build. The latest 10 GiB replay returned all mixed reads, and warm deep p95 reached 666 ms. Cold first and spread waves rejected requests. Warm equality and spread exceeded 750 ms. Stable 10 GiB admission, cross-replica tenant isolation, and first-cloud qualification remain open. |
| Source baseline | `codex/crab-datasets` rebased onto `76712074e4c`. The qualification reports identify their captured binary separately. |
| Priority, effort, risk | P0 · L · High, across publication, authorization, and retention |
| First delivery | 10 GiB pre-sharded Parquet split with pinned browsing, one selective filter, and one-shard rebuild |
| Release dependency | Exact-build provider, identity, and recovery qualification for each advertised deployment |

Crab should give teams reproducible dataset versions, fast selective exploration, and predictable costs. An enterprise operator should be able to bound workload consumption, investigate access, resume interrupted work, and restore service from durable state. Git commits remain the source of dataset identity. Customer-controlled repository storage remains the source of data bytes.

Deliver the 10 GiB pilot on one customer-owned deployment first. Complete durable preparation and tenant isolation before opening it to a team. Use the same snapshot and capability contracts for the 100 GiB team release and the 1 TiB enterprise release. Add providers and deployment profiles individually as their qualification reports pass.

Run D1.3 against the exact projection build. Use its phase timings to select any further D1.2 work on concurrent reads. The remaining D2.2 organization budgets can proceed on the existing fenced preparation path. The [implementation packets](#implementation-packets) name the owners, dependencies, and exit evidence.

1. **P0 · Qualify concurrent pinned reads.** Requalify the retained file bindings with the 10 GiB fixture. Require 32 correct responses in each cold, warm, spread, and mixed wave, warm p95 ≤750 ms, and cold p95 ≤3 s. Measure page and lease admission separately before adjusting capacity. Keep the ordinary Git share.
2. **P0 · Protect team workloads.** Meter and enforce durable submission and usage budgets. Then qualify worker takeover, stale-fence rejection, grant revocation, and reservation settlement across two replicas and two tenants. Complete bounded authorized catalog discovery and run the combined workload on the pilot deployment.
3. **P1 · Qualify 100 GiB team exploration.** Deliver streaming conversion, typed filters, text indexes, mergeable profiles, and expiring exports. Expose capability coverage, bounded results, and job progress in Data Studio.
4. **P2 · Qualify 1 TiB enterprise operation.** Ship retention, holds, audited recovery, and budgeted SQL in an isolated worker. Verify the packaged release with the supported storage and identity configuration.

## Delivery sequence

| Release | First user outcome | Work that gates exposure | Evidence owner |
| --- | --- | --- | --- |
| 10 GiB private pilot | A team discovers and prepares a pinned native Parquet split, browses projected rows, applies a selective filter, and replaces one shard while a teammate reads the original commit. | D1 concurrent delivery and D2 durable preparation, quota, catalog, and failover. The first customer-owned cloud passes the packaged-server gate. | Server read and Cell owners, with the deployment owner running qualification |
| 100 GiB team production | An analyst imports flat files or pinned Parquet, searches and filters, reads split profiles, shares a pinned view, and downloads an authorized export. | D3 streaming ingest, indexed exploration and jobs. Cross-organization traffic, account changes, recovery and cost ceilings pass at this tier. | Dataset and Data Studio owners, with operations signing off on recovery and usage |
| 1 TiB enterprise production | A customer operates governed datasets in its own storage, restores a held snapshot, and runs explicitly budgeted SQL or exports when enabled. | D4 support row per exact release, topology, provider and identity mode. Operator controls, audit, hold, restore and workload isolation pass. | Deployment, identity, and operations owners |

The first pilot supports pre-sharded native Parquet and repository-level access. Flat-file conversion, large LFS range delivery, compound filters, export formats, and server SQL each earn a capability flag through their own qualification. Keep the browser SQLite and DuckDB workbenches available within their file budgets. Declare the first provider and its region, identity integration, workload, and cost envelope in the pilot support row before provisioning cloud test capacity.

## Current implementation

| Path | What exists in the reviewed worktree | Consequence for production |
| --- | --- | --- |
| Manifest v1 | Whole-split SQLite stores row bodies, scalar indexes and text search. Conversion, profile and SQLite publish through one immutable receipt. Limits include 384 MiB of source, 128 MiB decoded per Parquet row group, and a 512 MiB SQLite index. | A cold request downloads the full index. Keep this bounded path for compatible inputs during migration. |
| Manifest v2 | Ordered Parquet inventory with up to 16,384 shards, declared top-level fields, projected native ranges, direct row seek, signed continuation and verified equality bounds for one signed 64-bit field. | Rows and selective equality are the pilot capability. Whole-split profiles and indexed search for sharded splits are separate deliverables. |
| Preparation | Repository Cell jobs persist admission, the due entry, a renewable lease, retry state, and a fenced terminal receipt for both manifest versions. Sharded jobs checkpoint ordered inventory pages and resume at the first unfinished page. Writers can prepare or cancel jobs and readers can poll progress. Managed organizations have one durable preparation ticket. Each replica rotates tenant turns independently of the 15-second catalog discovery sweep. | Verified sharded pages survive retries. Cumulative usage and queued work limits, personal namespace budgets, multi-replica qualification, and bounded catalog reconciliation remain open. Legacy jobs keep their bounded split-level work. |
| Discovery | Current grants checked before returning metadata. Discovery opens Git for up to 16 candidate repositories per page. | Project verified declarations into the catalog to bound request cost as repository count grows. |

[Viewer API and limits](../crates/crab-server/docs/repository-apis.md#discover-and-query-datasets) · [Preparation worker](../crates/crab-server/src/api/datasets/index/worker.rs) · [Cell job records](../crates/crab-server/src/cells/repository/dataset_jobs.rs) · [Current discovery path](../crates/crab-server/src/api/datasets/mod.rs) · [Sharded read planner](../crates/crab-server/src/api/datasets/sharded/page.rs)

| Existing owner | Reuse |
| --- | --- |
| `crates/crab-server/src/api/datasets/mod.rs` and `index/mod.rs` | Exact revision resolution, manifest validation, repository-scoped readiness, digest checking, conditional publication |
| `crates/crab-server/src/api/datasets/index/db.rs`, `convert.rs`, and `profile.rs` | Current scalar semantics, ordered row results, conversion behavior, profile contract, and compatibility fixtures |
| `crates/crab-server/src/api/artifact_content/delivery/mod.rs`, `native.rs`, and `crates/crab-storage/src/store.rs` | Verified Git, LFS, and native content delivery, ranged I/O, conditional writes, resumable uploads |
| `crates/crab-server/src/app.rs`, `api/read_admission.rs`, and `api/representation.rs` | Current repository admission, request budgets, and authenticated cursor patterns |
| `crates/crab-server/src/cells/repository/dataset_jobs.rs`, `cells/organization/`, and `git_import/jobs/` | Existing Repository Cell preparation, organization authority for reservations, and native restart recovery patterns |
| `crab/src/cmd/release.rs` and `crab/docs/guides/release-manifests.md` | Release identity, verification, and provenance |
| `packages/ui/src/features/repository/datasets/` | Data Studio's pinned rows, profile, status, and chart surfaces |
| `packages/ui/src/features/repository/files/previews/data/` | Browser DuckDB and SQLite workbenches |

The baseline evidence includes small native HTTP fixtures, browser fixtures, and a 100,000-row offline profile smoke. The existing large-repository qualification measures Git/storage behavior. Dataset ingest and query scale require their own evidence. [Large-repository qualification](../crab/docs/guides/large-repository-qualification.md)

## Support tiers and proposed gates

Measure scale as the sum of stored source bytes in one pinned split. Also record decoded bytes, rows, columns, partitions, skew, and index amplification. These thresholds are proposed acceptance targets. Record the fixture seeds, provider, region, worker sizes, concurrency, and actual budgets beside each result.

| Tier | Target | User journey and release gate |
| --- | --- | --- |
| Compatibility | 100 MiB representative fixtures | Existing manifest-v1 imports, rows, filters, search, profiles, and Parquet export match reference results. Wide rows and unsupported shapes return typed errors. |
| Team pilot | 10 GiB split on RustFS, then on the first supported cloud | Pinned first and deep pages, projected reads, and one selective equality filter. At 32 concurrent readers, target p95 ≤750 ms warm and ≤3 s with cold API caches for 25 rows and four fixture columns. Per qualifying request, target ≤32 MiB source reads, ≤64 MiB total object-store reads, and ≤192 body GETs. Open the pilot after the D2 restart and tenant isolation gates pass. |
| Team production | 100 GiB split, with concurrent work across two organizations | Indexed search, compound filters, schema evolution, split profiles, and asynchronous exports. Repeat the 10 GiB latency and I/O bounds on the selective fixture. Prove restart recovery, admission isolation, permission revocation, and backup/restore. |
| Enterprise production | 1 TiB split on each advertised cloud and deployment profile | Selective browse/filter/search use a bounded number of partitions and indexed shards. Dataset-wide scans, joins, full exports, and exact expensive aggregates run as job workloads with declared budgets. Pass the support matrix, audit, recovery, retention, and cost gates. |

Test warm and cold scenarios separately with an independent reference oracle. Reset Crab's index/metadata caches and use documented provider-cache conditions for cold runs. Measure from client request to complete response, including storage and authorization work. Record p50/p95/p99, queue delay, GET count, transferred bytes, CPU, peak memory and temporary disk, retry volume, and derived bytes. Define provider-specific throughput, ingest completion, and recovery-time objectives from pilot evidence before team GA. The initial correctness targets are zero missing or duplicate rows, zero unauthorized result delivery after revocation at a new authorization boundary, and zero rebuilds of unchanged shards during a one-shard update.

For the pilot, generate ordered Parquet shards totaling at least 10 GiB after compression. Distribute a selective equality key over known shard and row-group boundaries. Include wide unprojected columns that account for most of the stored bytes. Exercise first and deep pages, a miss, a match across a boundary, and continuation. Use independent request origins and report one result distribution per operation and cache condition. Compare an appended or replaced shard against the original pinned revision.

The reported p95 covers a named selective workload. Broad searches, highly overlapping bounds, and high-cardinality aggregations have separate completion and cost objectives. Measure metadata-cold and process-cold cases separately. Document the retained provider cache state. Include a burst to the same row group, a spread across disjoint shards, and mixed Git and dataset work so one popular cache key cannot establish the capacity claim. Record `expected`, `completed`, `correct`, status counts, and latency for all requested operations. A 429 fails the qualifying wave and contributes to the admission breakdown.

For mixed traffic, measure ordinary Git and repository metadata alone, then repeat the same workloads during dataset reads and saturated batch work. The pilot release owner signs off the permitted latency regression and the minimum workload completion rate before the run. Separate each class in the report so a fast metadata cohort cannot mask a payload failure. At 100 GiB and 1 TiB, exercise a skewed dataset alongside the selective fixture, with deliberate overlap, wide rows, and common terms. Full scans and exact expensive aggregates have job completion and cost budgets. Record the rejected or deferred work alongside successful jobs.

## Architecture and ownership

```mermaid
flowchart LR
    G["Git commit and dataset declaration"] --> I["Resolved shard inventory"]
    I --> J["Repository Cell job state and leases"]
    J --> W["Bounded dataset workers"]
    W --> A["Immutable Parquet, indexes, and summaries"]
    A --> M["Verified capability manifest"]
    M --> R["Authorized Crab Server reads"]
    R --> U["Data Studio and API clients"]
    J --> Q["Isolated SQL and export workers"]
    Q --> X["Expiring result artifacts"]
```

- **Source authority.** Git binds a repository UUID and full commit to a dataset declaration. Resolve its paths against that commit using verified Git, LFS, or native content readers. Treat declared statistics and file metadata as hints until verified. Use repository-relative paths for dataset input.
- **Control plane.** Use Repository Cells for jobs, readiness, leases, publication references, and artifact-retention decisions. Use current Directory/Organization authority for tenant budgets, membership, and audit delivery. Keep artifact bytes in the repository's object store. Reuse Cellar's native command and replay model and the Git import team's recovery patterns. [Enterprise server and UI contract](../crab/docs/architecture/enterprise-server-ui.md)
- **Data plane.** Workers read bounded source ranges or stream source files, write immutable objects under the repository's derived namespace, and return verified receipts. Build and query workers run within the customer's deployment boundary. Keep remote-helper Git operations independent of the optional Data Studio worker deployment. Qualify the existing storage adapter's conditional and immutable read semantics per provider. [S3 conditional writes](https://docs.aws.amazon.com/AmazonS3/latest/userguide/conditional-writes.html) · [GCS preconditions](https://cloud.google.com/storage/docs/request-preconditions) · [Azure Blob concurrency](https://learn.microsoft.com/en-us/azure/storage/blobs/concurrency-manage)
- **Serving plane.** Crab Server authorizes every readiness, data, result, export, and artifact request using current repository grants. It serves bounded row and index reads directly. Browser SQL remains available for local exploration. A queue and isolated workers own heavier SQL and exports. [DuckDB workload limits and spilling](https://duckdb.org/docs/current/guides/performance/how_to_tune_workloads)
- **Tenant boundary.** The first enterprise deployment is a customer-owned Crab installation with independent organization quotas and repository ACLs. Treat personal namespaces as separate budget scopes. A deployment-wide operator manages health and policy through existing private management surfaces. Advertised enterprise capabilities apply to this deployment model.

## Snapshot, schema, and storage contracts

### Git declaration and resolved inventory

Keep reading existing authored manifest-v1 files and normalize their declaration into the same internal inventory model as the large path. Manifest v2 already declares a split's inventory and schema by Git path. Start with pre-sharded Parquet, mandatory stable field IDs, and explicit declared logical types. The Git root references an index of bounded, ordered inventory segments. Each segment lists paths, partition values, and stable ordering. Git binds every segment to the same commit.

```json
{
  "version": 2,
  "configurations": [
    {
      "name": "default",
      "splits": [
        {
          "name": "train",
          "format": "parquet",
          "schema": "data/schema.json",
          "inventory": "data/train.inventory.json"
        }
      ]
    }
  ]
}
```

The inventory index contains `{"version":1,"pages":["data/train/0000.json"]}`. Each page contains `{"version":1,"shards":[{"path":"data/train/0000.parquet","partition":{"1":"2026-01"}}]}`. Array position defines order across pages and shards. Partition keys are schema field IDs and values use the declared wire type. The builder verifies every path at the exact commit and rejects duplicate source paths, repeated pages, and invalid partition values. A partition hint only becomes eligible for pruning when preparation verifies it for the rows it covers.

The schema document contains `{"version":1,"fields":[{"id":1,"name":"month","type":"utf8","nullable":false,"source":["month"]}]}`. `name` is the current logical name. `source` gives the physical Parquet path components. IDs and paths must be unique within their respective namespaces. A shard missing a nullable field contributes absent values. A shard carrying an incompatible required field blocks publication of that capability with the offending field ID and shard ordinal.

Use stable schema field IDs for matching, projection, rename, and cursor identity. Where Parquet lacks field IDs, require an unambiguous declared mapping from logical IDs to physical column paths and include its digest in shard identity. Start with compatible nullable additions and explicitly listed safe widenings such as signed 32-bit to signed 64-bit. Reject incompatible physical/logical types or publish a new schema version with an explicit conversion. Preserve distinct null and absent semantics. Encode 64-bit integers, decimal values, and full-resolution timestamps losslessly in the new wire contract. Bound nested fields, decoded strings, and binary cells before response serialization. Generate public TypeScript types from their Rust wire owners via `api/contracts.rs`. [Field-ID and manifest design precedent](https://iceberg.apache.org/spec/)

### Derived manifests and reuse

The snapshot key is `(repository UUID, full commit, configuration, split, format version)`. The manifest records the schema digest, an ordered inventory digest, page descriptors with first source row and row count, verified content identities, logical types, row-group offsets, and capability roots for browsing, search, profile, and export. Partition and row-group manifests use bounded pages with their own integrity identities. Maintain an index of page bounds so deep row lookups open only the relevant page and shard metadata.

Start the pilot with inventory pages capped at 1,024 entries and 1 MiB of encoded metadata. Seal a page at the first limit reached. Keep both root fan-out and directory depth bounded. Reuse the current 128 MiB decoded row-group limit as the first worker admission envelope. Stream larger physical Parquet files by verified range. A row group exceeding the limit requires a separately admitted conversion or a typed unsupported response. Keep the existing response bounds of 100 rows and 4 MiB. A 256 MiB compressed shard target produces about 400 shards at 100 GiB and 4,096 at 1 TiB, both within the current 16,384-shard limit. Use 256 MiB as a fixture and starting conversion target, then size shards and row groups using measured schema width, compression, and partition skew. Qualify a skewed fixture that forces inventory page rollover and measures metadata bytes for a deep lookup.

Derive reusable shard identity from the repository UUID, verified source identity, relevant schema mapping, converter/index/profile version, and work options. Include any logical input that changes output, such as CSV parsing rules or field inclusion. The snapshot separately maps each shard to its base row ordinal. An append can reuse old indexes and profile fragments even when global ordinals or file paths change. Existing Crab, LFS, and Git identities can anchor reuse when they cover the exact immutable content and read contract. Scope all cache lookup and reuse by repository and storage authority.

Qualify native pointer ranges first using the retained artifact reader. For LFS, the committed SHA-256 establishes source identity. The current ranged delivery also requires a matching strong provider validator and can stream the full object when a verification receipt is missing. Establish or refresh that receipt in preparation, then serve only ranges bound to the verified provider target, validator, and size. A stale receipt returns a typed unavailable state and queues verification. Keep full verification out of interactive read budgets. For ordinary Git, bound the verified blob size before loading it. [Native range reader](../crates/crab-server/src/api/artifact_content/native.rs) · [LFS range and receipt contract](../crates/crab-lfs/src/object_store.rs)

Workers write verified content-addressed shard receipts first. A Repository Cell transaction then publishes the immutable capability-root reference at the expected generation. Publish only a verified dependency closure. Browse readiness can precede search, profile, and export readiness. A complete capability root always covers the exact declared inventory. Progressive previews carry explicit coverage fields and an independently identified result set. A previously ready root remains available to pinned readers during a rebuild where retention permits. Garbage collection treats checkpoint receipts, roots, and active read leases as references. If a worker loses its fence after upload, the uploaded object remains unreachable until a valid receipt claims it or collection reclaims it after the grace period.

For external Parquet, validate footer ranges to locate reads and verify pruning statistics against source values. During pilot preparation, read the equality column for each new shard and record checked counts and observed min/max per group. The current viewer skips nonmatching page, shard and row-group bounds. If overlapping bounds exhaust the candidate budget in D3, add a paged field index over verified values. Use source ordinals for ordering. Keep candidates with unknown or overlapping bounds within the normal budget. Reuse these summaries for unchanged verified source identities. A Crab conversion worker can produce the same verified facts while writing Parquet.

## Durable execution and isolation

Preparation deduplicates on `(snapshot key, capability, input fingerprint, implementation version)`. A task adds the deterministic shard position and immutable input identity. Hash a versioned, unambiguous encoding of these fields. Keep submission idempotency separate from work deduplication. It is scoped to the caller, repository, and request ID and compares a normalized request digest. Use caller-scoped job identities for SQL and exports. Include the authorized input-root list and normalized options in their execution fingerprint.

### Repository Cell records and commands

Store jobs, bounded task checkpoints, a paged due-work index, and one readiness pointer per snapshot and capability. Bind commands to the immutable repository UUID and current ownership epoch. Start with versioned feature-owned Cell documents and a time-ordered due-work index pointing at job IDs. A due-work entry and its primary state change commit together. Store one task or manifest-page checkpoint per document to keep wide splits within the Cell's existing result and document limits. Route typed reads and mutations through Repository Cell dispatch. [Cell transaction and output gate](../crates/crab-server/src/cells/application.rs) · [Repository dispatch](../crates/crab-server/src/cells/repository/dispatch.rs) · [Repository binding precedent](../crates/crab-server/src/cells/repository/file_commands/mod.rs)

| Command | Preconditions and durable effect |
| --- | --- |
| Admit | Resolve exact Git commit and declaration under current authority. Record the request digest, work identity, source pin, and due entry. An exact retry returns the existing job. Write a durable wake event with the job. |
| Attach reservation and claim | Check the live reservation and ownership binding. Increment the fence and record lease expiry using the Cell clock. Claim at most the worker's reserved capacity. Use a 60-second lease and 20-second renewal as pilot defaults to test under provider jitter. |
| Renew and checkpoint | Match live job generation, task lease and reservation. Update progress and verified artifact reference atomically. An identical checkpoint replay is idempotent. A conflict leaves the prior checkpoint intact. |
| Retry, fail or cancel | Set a bounded, jittered retry deadline for transient errors. Record permanent input, authorization loss and exhausted budgets as typed outcomes. Advance the fence on cancellation and schedule cleanup. |
| Publish | Check current ownership, live fence, expected publication generation and the verified dependency closure. Install the capability root and terminal job outcome atomically. Persist audit and catalog events through an outbox owned by that transaction. |

Separate preparation from publication in `index/mod.rs`. The worker may upload immutable bytes before completing the Cell command. Only the successful Cell transaction makes new output readable. On an uncertain response, re-read the durable outcome. On an expired claim, a new worker may validate and adopt completed artifacts by exact input and output digest. It must reacquire the lease before recording them. Use `sharded::build`'s existing receipt lookup for reuse and checkpoint at its shard or page boundary. Convert large legacy work into the same fenced path as D3 lands. Preserve existing valid legacy receipts through explicit adoption under the same repository and commit. During cutover, drain all legacy publishers for the migrated capability before activating Cell authority. Test the upgrade with a pending job and an existing ready receipt.

### Tenant and replica coordination

Use expiring Organization Cell reservations keyed by repository, job and reservation generation. Personal namespaces get the corresponding owner-scoped policy. Reserve before attaching the reservation and claiming a task in the Repository Cell. A task lease ends no later than its reservation. Acquisition and release replay by reservation ID. The reconciler releases unattached expired reservations and fences an attached reservation in the Repository Cell before releasing it. A worker stops on loss of renewal, access, or local admission. Its supervisor enforces the original deadline and resource limits even while the control plane is unavailable. Account for the termination interval before reusing shared physical capacity. Schedule eligible organizations round-robin within each protected workload class. A quota-blocked tenant waits until its next eligible time and releases any unneeded local permits. [Import recovery precedent](../crates/crab-server/src/git_import/jobs/recovery.rs)

Use separate limits for queued submissions, active execution, and cumulative resource use. A queued job has no execution reservation. Default-branch work and explicit submissions use the same organization budget. Version the policy and carry the admitted resource quantities through the reservation, job status, and final accounting receipt. Bound idempotency and accounting history by a documented replay window and retention policy. Closed budget windows retain their attributed usage while duplicate deliveries remain harmless.

| Transition | Durable owner and invariant |
| --- | --- |
| Reserve | Resolve the tenant from current catalog authority. The Organization Cell atomically checks class limits, creates an expiring ticket, and schedules recovery. Charge once for a replay of the same ticket and quantities. |
| Attach and run | `dataset_jobs::Claim` records the ticket, job attempt, repository ownership epoch, placement generation, and execution deadline. Renewal checks both owners and may extend the repository lease only within the renewed ticket. The supervisor holds local CPU, memory, and disk capacity until execution has drained. |
| Finish | `dataset_jobs::Advance` publishes or records a terminal outcome under the current fence. The same transaction records release and accounting events. A bounded outbox consumer settles actual usage exactly once against the ticket. |
| Reconcile | On expiry, replay the repository fence command for the ticket generation before returning shared capacity. A delayed attachment after fencing is rejected. During an owner outage the ticket remains charged until fencing is confirmed and the enforced termination interval has elapsed. Record this delay and test recovery with both owners back online. |

Use different owners for logical usage and physical cost. The worker enforces cumulative limits for the job across retries. The tenant ledger reserves each attempt's maximum debit against a specific policy window. Each durable settlement receipt replaces that reservation with measured usage once. A replay of the same receipt is harmless, and a conflicting receipt fails. When a dead worker leaves no trusted usage receipt, charge the reserved maximum and record the outcome. A still-running attempt stays charged to its admission window across a window boundary. Release its active slot separately after the fence and drain are confirmed. Apply a durable queue allowance before creating the due job and return it on terminal outcome. Give each workload class explicit dimensions for jobs, input bytes, output bytes, and compute time. Account for storage requests, temporary storage, and provider charges in the deployment report. Begin with one active preparation slot per managed organization and set the additional ceilings from the pilot workload and approved spend.

Admission and settlement tests must start from public job submission. Exercise duplicate submissions and completion delivery, process loss after work but before settlement, reservation expiry during a Cell outage, a worker crossing a policy-window boundary, and a skewed batch that exceeds its job limit. Prove that another organization retains capacity throughout and every ticket reaches one accounted outcome. Use metered provider traffic for physical cost and attribute shared fills to every waiter for individual request limits.

Use the existing Organization and Repository Cell native alarm owners for bounded due work. Each Cell has one alarm. Compose the earliest dataset deadline with the deadlines already owned by that Cell, and test job recovery while an unrelated native alarm is pending. Keep network calls outside the Cell transaction and re-arm durable work before dispatch. [Organization recovery alarm](../crates/crab-server/src/cells/organization/projects/issue_creation.rs) · [Cell transaction API](../crates/crab-server/src/cells/application.rs)

Persist the wake or catalog outbox entry in the same transaction as any dataset job or capability change. Observe default-ref changes from the authoritative Git state, including direct object-store pushes that bypass Crab Server. Use available ref events to accelerate processing and a bounded, resumable repository sweep to reconcile authoritative state. A delayed event schedules a fresh observation. Commit it only against the current repository UUID, ownership epoch, placement generation, and observed source ref identity under a fenced projection attempt. Use tombstones for removed declarations. Bind the catalog cursor to its query, projection generation, and last scanned key. Reauthorize every returned item against live grants and use bounded scan-through pagination for sparse visibility. Continue after the last scanned key so a filtered page cannot loop. Redact candidate counts and failure details for inaccessible repositories.

The job API reports state at three levels.

- **Job** — queued, running, retrying, blocked, cancelled, failed, or ready.
- **Capability** — unavailable, preparing, ready, or failed with a typed reason and coverage.
- **Shard** — pending, leased, verified, or terminal failure. Expose stable failure codes and retry eligibility. Keep raw rows, query literals, credentials, and provider error bodies out of operational events.

Default-branch preparation runs under tenant policy. For historical revisions, scheduling requires current Write or a scoped automation identity. Existing reads and polling report capability status. Batch conversion, indexing, SQL, and exports use capacity alongside protected interactive slots. Reserve peak decoded memory, spill disk, CPU and storage concurrency before claiming work. Enforce scanned bytes, output bytes, wall time and attempt limits during execution. Size reservations from measured shard distributions. Expose queued progress and retry intervals in Data Studio.

After the Parquet pilot, add streaming flat-file ingest. Checkpoint complete Parquet outputs and durable parser positions only at verified format boundaries. CSV record boundaries include quoted newlines. JSON Lines can checkpoint record offsets. JSON arrays and unsplittable compressed streams can replay the unfinished shard or stream segment under a measured retry budget. Keep one explicit schema and deterministic shard order for a conversion. Publish its outputs to the same snapshot contract as pre-sharded Parquet.

## Query and Data Studio contract

| Surface | Behavior |
| --- | --- |
| `GET /api/datasets` | Search verified default-branch dataset summaries using bounded, deterministic pagination. Bind each summary to repository UUID, ownership epoch, commit, and readiness. Authorize every page against current repository grants. |
| `/splits`, `/index`, `/profile` | Preserve the pinned request model. Add versioned capability status, exact coverage, and paged shard metadata. Read summaries independently of row indexes and large payloads. |
| `GET /rows` | Preserve source ordinal semantics for existing clients. Support column projection and opaque continuation on the sharded path. Locate the ordered shard and row group, then use verified column/range reads. |
| `/filter` and bounded structured queries | Ship equality on a declared field first. Add typed range and compound predicates once correctness and budgets are qualified. Prune with compatible partition and row-group statistics. Preserve candidate groups when statistics are missing or incomparable. Evaluate the actual predicate on candidate values. |
| `/search` | Ship per-shard indexes for declared text fields, with the current substring semantics where advertised. Merge shard hits in stable source row order and fetch projected winner rows. Apply an index I/O and posting-traversal budget. A broad query can transition to a job. |
| `/parquet` and exports | Preserve existing single-file delivery. Expose a paginated, verified shard manifest for large Parquet exports. Produce new CSV/Parquet exports as expiring artifacts through authorized job workflows. |

Use projected row groups and optional page indexes where the reader can verify their bounds and predicate semantics. Keep Parquet as the canonical row body. Use row locators and selective secondary indexes for lookup. Start with bounded local SQLite per shard for scalar and text search. Cache independently addressable metadata and index shards under byte and tenant budgets. Deduplicate concurrent downloads per authorized repo and immutable artifact. Measure cold startup and broad-query I/O before selecting any replacement index engine. [Parquet page indexes and row offsets](https://parquet.apache.org/docs/file-format/pageindex/) · [SQLite FTS5](https://www.sqlite.org/fts5.html)

For D3, publish a sparse capability directory for the indexed fields. A bounded page keyed by partition and typed value range directs structured queries to candidate shards. For substring search, use a conservative trigram-to-shard directory over declared text fields, followed by verified per-shard postings and exact matching. Version text normalization independently and test it against the legacy API's case and substring semantics. For a query shorter than three Unicode characters, use an independent verified pruning method or offer an explicit job. SQLite trigram full-text matching gives no results for those terms. Common terms, overlapping ranges, unindexed fields, and unsupported Boolean branches can also exceed interactive budgets. Provide a typed budget response with an authorized job action for those cases. Preserve null, absent and type distinctions on every predicate path. Cache and prefetch only within the same authorized repository and immutable capability identity. [SQLite trigram tokenizer contract](https://www.sqlite.org/fts5.html#the_trigram_tokenizer)

Run the structured query in four steps. Resolve the authorized capability root and field IDs. Plan candidate groups from verified bounds and index directory pages. Evaluate the exact predicate or substring against candidate values, then fetch projected columns for confirmed rows. Emit rows in source ordinal order. For conjunctions, intersect conservative candidate sets. For disjunctions, include all branches, including groups with unknown metadata. Accept equality, ordered comparisons, and null/absent tests over declared scalar fields first. Reject unsupported types and operators before reading payloads. Preserve the existing `/search` minimum length and lowercasing semantics for compatible clients. Add optional short substring support only through an explicitly admitted job or a verified index covering that case. Test cold misses over both sparse and overlapping shard bounds so a good result on partition-sorted data alone cannot qualify the index. [Search request validation](../crates/crab-server/src/api/datasets/rows.rs) · [Existing SQLite search](../crates/crab-server/src/api/datasets/index/db.rs)

Bind each continuation to the repository UUID, commit, schema, exact capability-root digest, canonical predicate/search and projection, sort order, last emitted ordinal, and expiry. Authenticate the token with the existing server cursor pattern and a dataset-specific domain. Reauthorize each use. A budget exhaustion response returns a typed limit, a bounded partial result with exact coverage, or an accepted job. A normal end-of-results response requires proof that no later matching row remains.

### Job API and planned extensions

Under `/api/repos/{owner}/{name}`, the worktree uses `POST /datasets/jobs` to prepare an exact commit, config, and split, `GET /datasets/jobs/{job_id}` for status, and `POST /datasets/jobs/{job_id}/cancel` for cancellation. Preparation and cancellation require current Write. A new preparation request ID retries a failed or cancelled job. Read-only polling reports verified shards where available. Extend the operation and typed options for structured queries, SQL, and exports after tenant admission is in place. Those operations require Read plus tenant execution policy. Mutations use the existing browser CSRF and actor-scoped idempotency contracts. Keep automation restricted to credential scopes explicitly admitted for the operation. [Repository API](../crates/crab-server/docs/repository-apis.md#discover-and-query-datasets) · [HTTP job handlers](../crates/crab-server/src/api/datasets/jobs.rs)

An admitted job returns `202` with its durable ID, normalized scope, and status location. Retrying the same request returns the same job identity. A changed body under that request ID returns `409`. Status includes the phase, unit, completed and expected work where known, retry eligibility, and result reference when ready. Queue rejection returns `429` with `Retry-After`. Quota exhaustion identifies the exhausted budget without exposing other tenants' data. An expired result or obsolete cursor returns a typed response after the access check and offers a fresh request for the same selection. Each result uses a repository-scoped authorized URL with a fixed revision and expiry.

Preparation status is visible to current repository readers. Query and export jobs and their results are private to the submitting identity by default. An explicit share publishes a separate authorized artifact or view. Generate a result URL only after publication and recheck every pinned source grant when resolving it. Keep data and status responses private and non-cacheable at the HTTP boundary. A pinned view link carries the view definition and snapshot selection. It confers no source or job-result grants.

### Profiles and UI

Merge per-shard type, null, absent, count, and compatible min/max summaries. Use a mergeable profile representation with a versioned method and reported approximation for histograms, quantiles, and high-cardinality top values. Values below a local cutoff can still appear in the global top results, so use a mergeable heavy-hitter summary for approximate global top values. Offer exact expensive summaries as jobs and label sampled or approximate charts clearly.

Data Studio keeps **Rows**, **Profile**, **Charts**, and **SQL workbench** at the same selected commit. Use existing icon buttons with accessible names for projection, filtering, refresh, copying the pinned link, and exporting. Keep view controls usable while preparation runs. Show independent readiness, exact or estimated progress, and a retry action for users with the relevant grant. A share link restores the commit, split, field IDs, and normalized view definition. Store saved team views in existing repository authority with normal access checks.

Offer bars for categories, histograms and box plots for distributions, lines for ordered axes, and scatter plots for numeric pairs. Label charts as current page, sample, full split, or query result according to their inputs. Render chart summaries from bounded aggregate results. Keep a tabular equivalent for accessibility and show the sample or approximation method where applicable. Browser DuckDB and the SQLite workbench remain bounded, local file tools. Offer a pinned server query when an authorized user exceeds the browser envelope and the deployment has enabled server compute.

Keep commit, split, and capability status visible while switching Studio panels. Retain filter and projection controls when the server reports a limit and offer the budgeted job action beside the result. Show an indexed empty result separately from preparation, capped output, and an expired continuation. Derive available filter operators and chart axes from the selected schema. Use one progress and result surface for preparation, exports, and remote SQL, with permissions determining which actions appear. Browser acceptance starts at repository discovery, checks keyboard use of icon controls and table pagination, follows a pinned chart link under a second account, and verifies denied access after that account loses its grant.

## Enterprise security and operations

- **Access lifecycle.** Bind sessions, cache entries, jobs, and artifacts to stable repository and organization IDs as appropriate. Use existing signed group and team authority. Recheck authorization on admission, job/result publication where actor authority governs the output, and each result or export read. Cancel or quarantine actor-owned jobs when their required grant is lost. Replicas use current authority for authorization. Browser links use authenticated Crab routes. Provider delivery requires its own scoped and measured authorization contract.
- **Workload isolation.** Begin server-side SQL in opt-in, isolated native DuckDB workers over verified, read-only inputs with explicit memory, CPU, disk, statement, network and output limits. Allow a supported read-only query subset and require the isolated worker to enforce the boundary as well. Keep privileged object-store credentials and arbitrary URLs out of user SQL. Run cancellation and resource exhaustion tests before exposing this capability. Qualify any additional execution backend separately. [DuckDB security guidance](https://duckdb.org/docs/current/operations_manual/securing_duckdb/overview)
- **Audit and policy.** Emit native audit events for job submission, retry/cancel, quota or retention changes, export issuance and use, and operator deletion actions. Record actor, organization/repository UUID, commit, capability, and result class. Publish status, queue time, lease age, index reuse and cache hit rates, I/O amplification, and build/query cost telemetry. Retain detailed diagnostic data under the tenant's policy.
- **Retention and restore.** Treat reachable configured snapshots, explicit release pins, active jobs/read leases, and retained export receipts as roots. Preparation pins its source revision for the life of the verified read/build. Jobs register artifact references before exposing a root. A bounded collection pass records an epoch and tombstones eligible objects only after rechecking current roots and fencing new claims. Resume deletion against that epoch after interruption. Reclaim abandoned output and multipart uploads only inside the repository namespace, in bounded batches after a grace period. A restore reconstructs readiness from verified manifests and repairs job claims against current leases. Rebuild disposable indexes from retained Git and source bytes. Tie legal holds, deletion, and backup expiry to the customer's retention policy. [Crab release manifests](../crab/docs/guides/release-manifests.md)
- **Operational runbooks.** Document how to diagnose queue saturation, provider throttling, stuck claims, schema rejects, stale workers, corrupt artifacts, and deletion failures. Provide an operator preflight covering storage capabilities, worker connectivity and quotas, identity mapping, and required permissions. Record approved providers, identity paths, data residency, backup policy, and restore time per advertised deployment.

### Deployment and capacity envelope

| Boundary | Planning rule and evidence |
| --- | --- |
| Interactive API | Reserve metadata and interactive capacity during import, SQL, and export load. Track request latency, admission wait and provider wait as separate intervals. Stop work at the first exhausted read, decoded-byte, candidate or deadline budget. |
| Prepare/query workers | Start with one bounded shard or task per reservation. Size slots from the minimum of measured CPU capacity, available decoded-memory budget divided by peak per task, spill budget divided by peak per task, and provider transfer capacity divided by measured concurrent I/O per task. Measure the upper tail and leave host headroom. |
| Storage and cost | Budget live source, retained derived generations, active result leases, and in-flight uploads. Report derived/stored ratios separately for Parquet, indexes, profiles and exports. Report GET, PUT, transferred bytes, temporary GiB-hours and compute seconds per GiB prepared, per 1,000 interactive requests, and per named batch job. Price them using the provider and region from the support row. Approve storage, cost, and throughput ceilings from pilot evidence before team GA. |
| SQL isolation | Run each job in an OS-enforced resource boundary with a private scratch directory and no ambient object-store credentials. The supervisor supplies pinned read-only inputs via a bounded reader. Deny network and arbitrary filesystem access in the worker. Cap CPU, RSS, spill, scanned bytes, elapsed time and output, then terminate and reconcile on cancellation. DuckDB configuration limits complement these controls. [DuckDB security](https://duckdb.org/docs/lts/operations_manual/securing_duckdb/overview) · [DuckDB limits](https://duckdb.org/docs/current/operations_manual/limits) |
| Backup and restore | Restore into an isolated target and validate Git refs, Cell state, cursor and encryption key handling, current grants, held roots, and verified artifacts before serving. Rotate the execution epoch so pre-restore workers cannot finish old claims. Measure actual recovered point, time to first pinned read, and time to restore each required capability. |

Each support-matrix row identifies provider and region, storage adapter, deployment profile and exact image, identity and group source, supported input transports and capabilities, tier size and concurrent workload, quota/cost limits, recovery objectives and qualification run IDs. Treat RustFS as a repeatable engineering environment. The first cloud selection, published RPO/RTO, retention period, identity provider, and cost ceilings are deployment decisions recorded before a production launch.

| Support row | Required storage and identity proof |
| --- | --- |
| RustFS engineering | Fresh endpoint per run, deterministic native I/O and restart scenarios, verified report schema and binary digest |
| S3 | Create-only and conditional update behavior through the `crab-storage` adapter, stable validators for ranged reads, provider throttling and multipart cleanup, approved bucket-scoped worker identity |
| GCS | Generation-bound create/update and immutable range verification through the adapter, approved bucket-scoped workload identity, restore against the deployment retention policy |
| Azure Blob | ETag-bound create/update and immutable range verification through the adapter, approved container-scoped workload identity, restore against the deployment retention policy |

For each cloud run, test concurrent conditional writers against the same mutable pointer and an object version change between consecutive reads. Require one winning writer and rejection of a stale validator. Drive these cases through the exact deployed Crab adapter. Record any provider errors by category. Only publish a support row once its advertised tier, authentication mode, and recovery configuration pass together. [S3 conditional writes](https://docs.aws.amazon.com/AmazonS3/latest/userguide/conditional-writes.html) · [GCS preconditions](https://docs.cloud.google.com/storage/docs/request-preconditions) · [Azure Blob concurrency](https://learn.microsoft.com/en-us/azure/storage/blobs/concurrency-manage)

## Implementation packets

Deliver each packet as a runnable increment. Verify narrower contracts with native and browser tests before advancing the supported tier. Human owners and provider environments are assigned at kickoff.

| Packet | Work | Depends on | Exit evidence |
| --- | --- | --- | --- |
| D0 · Measurement baseline | Dataset qualification harness, versioned report, independent correctness oracle, current MB baseline | — | Repeatable fixture identity, measured bytes/GETs, cold/warm distinction. Local `mb` passed. |
| D1 · 10 GiB Parquet path | Canonical inventory, schema identity, paged derived manifest, projected rows, indexed equality, one-shard reuse | D0 | 10 GiB pinned reads and one-shard update meet the pilot I/O and correctness gates |
| D2 · Durable workers and publish | Repository Cell job, fenced checkpoint/restart, admission isolation, projected catalog and capability readiness | D1 snapshot contract. Implementation can proceed alongside D1 load qualification. | Fault injection recovers without duplicate publication or rebuilding completed shards |
| D3 · Production ingest and exploration | Streaming conversion, typed compound filters, field-selective search, whole-split summaries, Data Studio status and shareable views | D1, D2 | 100 GiB workload passes complete search/browse/profile checks |
| D4 · Enterprise operation | Isolated async SQL, tenant policy and audit, retention/restore, real-provider and identity qualification | D2, D3 | Enterprise support matrix and 1 TiB gates pass |

Land in independently verifiable changes. First deliver D1 timing, then the measured throughput improvement and a passing 32-reader report. In parallel, deliver the D2 reservation ledger, connect it to Repository Cell claims, and wire durable wake, audit, and catalog events. Run the D1 and D2 gates together before the team pilot. Land D3 conversion and query capabilities separately, then expose pinned exports and charts. D4 retention, restore, SQL, and provider rollout can qualify separately, with an advertised enterprise deployment requiring all features in its support row.

Use the owning modules listed in each packet. In D1, keep changes inside Crab's dataset, artifact, and read/cache paths. In D2, use the existing Repository and Organization Cells, catalog, auth, and audit owners. D3 extends the dataset API, importer, generated contracts, and Data Studio. D4 adds deployment and operator wiring through the existing server. Remote-helper Git publication and external table formats remain outside the implementation scope. Run Git/artifact sibling tests when changing the shared read path.

### First implementation changes

| Change | Owning paths and steps | Merge evidence |
| --- | --- | --- |
| D1.2a · Attribute slot hold time | In `api/datasets/rows.rs::page`, separate page admission, snapshot/index lookup, grants, and response completion. In `api/artifact_content/native.rs::ProjectedRead` and `api/datasets/sharded/{source,page}.rs`, separate projection admission, retained catalog capture, staging setup, pointer binding, verified range delivery, and decode. Record cleanup when buffers or permits outlive the request. Extend `api/datasets/qualification/pilot.rs` with stage medians and tails plus admission outcomes. Use low-cardinality stage and outcome names. | Existing authorization and cancellation tests pass. A native payload records capture, range and decode time. A no-match records zero source work. Rejected requests identify the exhausted admission layer. Preserve exact-build 1/8/16/32-reader traces for same-key and spread workloads. |
| D1.2b · Shorten the measured critical path | Use the traces to choose the optimization. If repeatedly opening verified catalog views dominates, evaluate request-scoped reuse with the same capture and retention fence. If reconstruction or decode dominates, remove redundant work at that boundary and measure memory and cancellation. Change capacity only after measuring per-replica headroom. | Two independent `sharded-smoke` reports from the exact binary verify. Every 32-reader cohort returns 32 correct results, including spread, and Git and metadata maintain their protected capacity. The targeted phase improves against the baseline and byte, memory, and disk use stay in budget. Then run D1.3. |
| D2.2a · Account for attempts | Extend `cells/organization/dataset_admission.rs::{Reserve,Release,Expire}` and Repository Cell `Claim`/`Advance` to record policy version, tenant window, reserved resources and terminal usage. Add durable settlement to the shared alarm path. Cover personal namespaces before enabling shared batch work there. | Focused Cell and HTTP tests pass. An exact duplicate settlement charges once, a lost worker reaches a charged terminal outcome, a stale worker cannot publish after its reservation is returned, and a second tenant's request can start while the first is blocked. |
| D2.3a · Publish the discovery projection | Carry verified readiness and observed default refs across the catalog outbox. Replay missed direct pushes with bounded discovery. Swap `api/datasets/mod.rs::discover` to authorized pagination over ready projection pages. | Integration fixture proves a discovery page opens zero Git snapshots, with sparse access, repo rename/recreate, declaration removal, direct push, and revocation exercised. Report candidate and grant attempts at 10,000 repositories. |

Paths in this table start in `crates/crab-server/src/`. D1.2a and D2.2a can proceed together. Land D1.2b only with before/after evidence. Keep D2.3a in the catalog and admission boundaries so index execution can continue independently. Check shared read admission, ordinary artifact delivery, Git freshness, and the existing project alarm when changing their owners.

### D0 — Establish the dataset qualification harness

1. Add `crab/scripts/e2e/run_dataset_scale.py` and `crab/scripts/verify-dataset-scale-report.py`, with a dedicated opt-in workflow under `.github/workflows/`. Reuse the dataset HTTP fixture patterns in `crates/crab-server/src/api/datasets/tests.rs` and the reporting conventions in `crab/scripts/e2e/run_large_repo_rustfs.py`. Generate data deterministically, stream it to run-scoped storage, and report physical bytes, decoded bytes, shard distribution, and expected answers.
2. Produce a repeatable 100 MiB baseline against the current path. Add fixture families for common values, high-cardinality/skewed text, wide/nested rows, and large integers. Capture independent expected rows and predicates, exact source/result hashes, and the full measurement boundary.
3. Define a strict report schema with warm/cold mode, browser/API entry point, build hash, provider, network topology, phase timings, object request counts, bytes transferred, local disk peak, memory peak, and test outcomes. Reject absent cases, incomplete runs, mismatched snapshots or fixtures, and reports marked simulated. Qualify releases from the controlled workflow and retain original reports with their exact build and provider setup.

**Verify** the new harness and verifier with the `mb` tier using the commands below. The acceptance report has byte-identical expected results and required metrics for two independent runs.

Local baseline on 2026-12-05 used the same Crab test binary with two isolated RustFS 1.0.0-rc.1 instances and fresh repository state. Both runs matched the independent fixture and expected-row digests. The split contained 32,768 rows in 115 MiB of JSONL. Readiness took 25.7 seconds in both runs and published 182 MiB of derived artifacts. The first row page requested 136 MiB from object storage and took 2.19–2.28 seconds. The warm repeat requested about 2 KiB and took 7.4–8.5 ms. These are single-reader loopback observations. The pilot gate requires concurrent readers and qualification on the first supported cloud.

### D1 — Qualify pinned shard browsing and selective filters

The native HTTP smoke verifies projected Parquet rows, committed shard identity,
lossless signed 64-bit equality, cursor binding, and old/new revision reads.
It blocks the unchanged shard's source objects during preparation of the
replacement revision. The Data Studio fixture covers projection and continuation.
[Native HTTP smoke](../crates/crab-server/src/api/datasets/tests.rs) · [Browser smoke](../packages/ui/tests/browser/repository.e2e.ts)

| Evidence | Observed result |
| --- | --- |
| 81 MiB projection experiments | Verified chunk-range reads reduced cold deep-page source I/O from 32.1 MiB to about 178 KiB. Retaining one native setup per shard reduced preparation from 1,012 to 393 object body requests and from 13.7 to 5.4 seconds. |
| 81 MiB pinned Git reuse (`dataset-capture-reused.json`) | Cold deep-page body requests fell from 61 to 58 after retaining the selector's Git snapshot. Cold and warm first-page waves each returned 14 of 32 correct responses. Deep-page and equality waves returned 8 of 32. Both no-match waves returned 32 of 32. |
| 81 MiB page-scoped projection (`dataset-page-session.json`, `dataset-page-session-repeat.json`) | Two independent RustFS runs used the same build and fixture. Cold deep-page and equality body requests fell from 58 to 43 in both runs. Deep-page waves improved from 8 to 14–16 of 32. Equality waves improved from 8 to 13–16 of 32. First-page waves returned 15–16 of 32. All solo results matched, all no-match waves returned 32 of 32 with zero source bytes, and both replacements reopened zero unchanged source bodies. The verifier rejected both runs because of page-admission 429s in the payload waves. |
| 81 MiB shared origin probes (`dataset-coalesced-probe.json`, `dataset-coalesced-probe-repeat.json`) | Both cold no-match waves returned 32 of 32, with 76–82 object body requests compared with 145–148 on the preceding build. Both warm no-match waves used 84 requests, down from 144. Successful cold deep pages spent a median 15–37 ms resolving the snapshot and 1.87–1.88 seconds producing the page. Both runs matched all solo answers and reused the unchanged shards. Payload waves completed 8–16 requests out of 32, with the remaining responses rejected at page admission. These loopback measurements leave the concurrent payload gate open. |
| Earlier 10 GiB diagnostic (`dataset-projection-gb-diagnostic.json`) | 10,745,059,840 stored bytes, 40 native Parquet shards, 163,840 rows, and 35.3 seconds of preparation after fixture ingest. All solo cases matched the oracle. The cold deep page read 210,398 source bytes. The replacement reopened zero unchanged source bodies. Both no-match waves completed 32 of 32. Payload waves completed 8–16 of 32. This version-1 report predates the current verifier's version-2 sharded requirements. |
| Explicit-job baseline (`dataset-explicit-jobs-sharded.json`) | The 81 MiB fixture reproduced 8–16 correct responses per payload wave. The eight successful cold deep reads consumed 1,457,392 source bytes, exactly eight times the 182,174 bytes in the solo sample. These measurements precede the shared verified range cache. |
| Shared verified ranges (`dataset-shared-range-sharded-a.json`, `dataset-shared-range-sharded-b.json`) | Two fresh RustFS runs from the same binary read 182,174 source bytes per cold deep wave. Warm same-key waves read zero source bytes. Both no-match waves returned 32 of 32 and both replacements reopened zero unchanged source bodies. The payload waves still returned 8–16 correct responses and the spread waves returned 14–16. Both verifications rejected incomplete concurrent results. |
| Zero-budget disk cache (`dataset-no-disk-open-sharded-a.json`, `dataset-no-disk-open-sharded-b.json`) | All 14 focused native dataset and admission tests passed. In two fresh RustFS sharded runs the same-key payload waves returned 8–16 correct responses, the spread waves returned 16, and both no-match waves returned 32. The verifier rejected incomplete concurrent results. The 32-reader gate remains open. |
| Fair dispatch (`dataset-fair-dispatch-sharded-smoke.json`) | Of 32 same-key requests per operation, cold first/deep/equality completed 15/16/15 and warm first/deep/equality completed 13/15/14. Spread completed 8 cold and 15 warm. Both no-match waves completed all 32. Page admission rejected most remaining requests, and warm first had one projection-admission rejection. The current verifier rejected incomplete concurrent results. |
| Stage attribution (`dataset-read-phases-sharded-a.json`) | With the same 81 MiB fixture, the warm deep successes spent median 883 ms in projection admission, 786 ms registering retention, 19 ms delivering ranges, and 2 ms decoding. Warm spread medians were 447 ms in projection admission and 802 ms registering retention. Warm equality spent median 1,586 ms registering retention. Both no-match waves skipped projection work and completed all 32 requests. Spread completed 14 cold and 16 warm. The verifier rejected the incomplete payload waves. |
| Shared live retention (`dataset-shared-capture-sharded-a.json`) | On 81 MiB, cold first/deep/equality completed 31/24/24 and warm first/deep/equality completed 32/24/16. Spread completed 23 cold and 24 warm. Warm deep median query time fell from 1,688 ms to 785 ms across the two loopback runs. Its median projection admission was 424 ms and joining the retained session took 175 ms. Both no-match waves completed all 32 and the replacement reopened zero unchanged source bodies. The native fixture proved claim reuse after initiator cancellation and a new claim after ref advance. The verifier still rejected incomplete concurrent results. |
| Local lease handoff (`dataset-slot-handoff-sharded-a.json`, `dataset-slot-handoff-sharded-b.json`) | Two fresh 81 MiB RustFS runs verified 32 correct responses in each of ten cohorts. Warm deep median projection admission fell from 424 ms to 0.021 ms in the first replay. Warm spread p95 was 588–617 ms. Warm deep p95 was 956–1,028 ms, above the separate pilot target. Both replacements reopened zero unchanged source bodies. The admission regression observed one conditional acquisition and one release for two sequential readers, with an independent replica still bound by the fixed deployment inventory. |
| Mixed-traffic diagnostic (`dataset-mixed-wire-smoke-a.json` and test log) | On the same host as a separate 10 GiB fixture ingest, all 16 reader-count probes returned complete dataset results. Each mixed wave completed all four actual Git fetches and all four repository ref requests. The cold and warm mixed dataset cohorts completed 32 and 22 of 32. Maximum Git fetch time was 261 ms in the peer baseline, 1,025 ms in the cold mixed wave, and 902 ms in the warm wave. The standard sharded-smoke verifier rejected an incomplete cold deep wave on that run. |
| Mixed replay (`dataset-mixed-wire-smoke-b.json` and test log) | After the separate ingest finished, all 16 reader-count probes and all four Git fetches and four ref requests per mixed wave completed. The cold and warm mixed dataset cohorts completed 24 and 32 of 32. Maximum Git fetch time was 348 ms in the peer baseline, 447 ms in the cold mixed wave, and 584 ms in the warm wave. The standard verifier rejected an incomplete cold first wave. |
| 10 GiB lease-handoff replay (`dataset-slot-handoff-gb-a.json`) | 10,745,059,840 source bytes across 40 shards and 163,840 rows. The split prepared in 40.1 seconds after fixture ingest. Every solo result matched. Cold and warm first pages and no-match lookups completed all 32 requests. Cold deep/equality/spread completed 24/16/31, and warm deep/equality/spread completed 22/29/8. The verifier rejected the cold deep wave. Warm first p95 was 1,843 ms. In the warm spread successes, median projection admission was 1,247 ms and joining retained capture was 690 ms. The cold deep solo request read 210,398 source bytes. Replacement reopened zero unchanged source bodies. |
| Bounded retention reuse (`dataset-retained-window-smoke-a.json`, `dataset-retained-window-smoke-b.json`) | At `5a0745da7d0`, 43 focused tests, strict Clippy, and 115 MiB compatibility passed. Both 81 MiB runs completed every warm cohort and reopened zero unchanged source bodies. Warm spread p95 was 998 and 387 ms. Run A completed 8 of 32 cold deep reads. Its successful cold deep reads spent a median 1,246 ms on projection admission and 860 ms joining retained capture. Run B passed all ten standard cohorts. Both mixed runs completed all Git fetches and repo ref reads. Cold mixed dataset waves completed 30 and 32 requests. |
| Paired projection slots (`dataset-paired-handoff-smoke-a.json`, `dataset-paired-handoff-smoke-b.json`) | At `8bc714f77cb`, 43 focused tests and strict Clippy passed. Both 81 MiB runs shared the host with a separate 10 GiB fixture ingest. Run A passed all ten standard cohorts. Run B completed 8 of 32 cold first pages and all 32 reads in the other standard cohorts. Warm first p95 was 562–644 ms. Warm deep p95 was 1,350–2,404 ms, and the slowest projection admission in run A's warm deep wave was 2,287 ms with zero new retention setup. Both mixed runs completed all dataset spread, Git fetch, and ref reads. |
| 10 GiB retention reuse attempt (`dataset-retained-window-gb/test.log`) | The loopback runner reached its 45-minute budget during serial fixture ingest. RustFS held about 8.0 GiB on disk at termination. The run produced no read measurements or qualification report. |
| Paired replay after ingest (`dataset-paired-handoff-smoke-c.json`, `dataset-paired-handoff-smoke-d.json`) | Both 81 MiB runs completed every standard cohort and mixed request, and both replacements reopened zero unchanged source bodies. Warm first p95 was 266–415 ms. Warm deep p95 was 439–1,064 ms. Run D passed the verifier comparison with run A. Run C used the same test binary with an uncommitted plan edit and passed its individual verifier. Run D's warm equality p95 reached 2,867 ms with a maximum 1,834 ms spent in projection admission and zero new retention setup. |
| Three-worker fixture staging (`dataset-parallel-fixture-smoke.json`, `dataset-parallel-fixture-gb.json`) | The exact 10 GiB fixture and query digests matched the previous serial run. Staging took 26m31s compared with 42m11s serially. All ten standard cohorts returned 32 correct results and the replacement reopened zero unchanged source objects. The verifier rejected the warm latency gate. Warm first/deep/equality/spread p95 was 1,351/2,365/1,780/1,099 ms. Both mixed runs completed all Git fetches and ref reads. Cold and warm mixed dataset runs completed 32 and 30 of 32. |
| Job-local preparation catalogs (`dataset-preparation-catalog-smoke.json`) | All 20 focused tests and the 81 MiB verifier passed. Relative to the previous smoke run with identical fixture and query digests, preparation used 259 versus 496 body requests and the same 2,635,050 source bytes. Observed preparation time was 1.64s versus 9.89s. The HTTP test proves one preparation claim across two native shards and a separate claim for pages. |
| Verified file and shard bindings (`dataset-projection-bindings-smoke.json`, `dataset-projection-bindings-smoke-b.json`, `dataset-projection-bindings-gb.json`) | At `964aadfab63`, 53 hydration tests, 12 focused server tests, and strict Clippy passed. Both 81 MiB runs reduced the warm deep wave from 288 to 84 body requests. Run B passed the verifier. Run A returned 8 of 32 cold equality pages and reported 24 page admission rejections. Both mixed waves in both runs returned all 32 dataset reads and all Git and ref peers. The 10 GiB replay used the same fixture and ordered query digests as the three-worker baseline. All ten standard and both mixed waves returned 32 correct results. Warm first, deep, equality, and spread p95 moved from 1,351/2,365/1,780/1,099 ms to 164/1,041/274/194 ms. The verifier rejected warm deep against the 750 ms gate. The warm deep wave made 209 instead of 295 body requests and read zero xorb bytes. Preparation used 1,878 instead of 3,185 body requests across the preparation and binding changes. Replacement reopened zero unchanged source objects. |
| Capture-only projection admission (`dataset-capture-admission-mb.json`, `dataset-capture-admission-smoke-a.json`, `dataset-capture-admission-smoke-b.json`, `dataset-capture-admission-gb-a.json`) | At `d8d0813fd6b`, 21 focused server tests, strict Clippy, 115 MiB compatibility, and both independent 81 MiB reports passed. A paused origin write proved that a second reader of the same capture leaves payload capacity available. The 10 GiB replay matched the previous fixture and ordered query digests. Cold first and spread returned 30 and 23 of 32 with page-admission rejections. All other standard cohorts and both mixed waves returned 32 correct dataset reads. All Git and ref peers completed, and replacement reopened zero unchanged source objects. Warm first, deep, equality, and spread p95 measured 538/666/761/1,761 ms. The run shared the host with other RustFS work. The verifier rejected cold first. |

The same verified-binding binary passed 115 MiB compatibility
(`dataset-projection-bindings-mb.json`).

After rebasing onto the Cellar catalog cutover, dataset recovery uses the
shared alarm transaction and dataset operation IDs occupy their own range.
At `23e8c962a17`, 14 focused server tests and both 81 MiB standard-wave
verifiers passed (`dataset-capture-admission-cellar-smoke.json` and
`dataset-capture-admission-cellar-smoke-b.json`). The first cold mixed wave
returned 20 of 32 dataset pages with 12 page-admission rejections. The repeat
and both warm mixed waves returned all 32. All Git and ref peers completed.
The version 3 sharded report includes the peer baseline and cold and warm
mixed waves. Both waves require all 32 dataset results, all four Git fetches,
and all four ref responses. The verifier checks each cohort independently.

The harness reports are worktree build artifacts. Archive their sanitized
equivalents alongside the exact release build during qualification.

Interactive pages open their native projection session on first use. Shards
in that page share the retained catalog, hydrator, staging, and transfer slot.
The shared-capture implementation lets overlapping and sequential pages use
one session when their freshly verified catalog state and repository placement
match. Each replica caches at most eight retained catalogs for up to ten
seconds. A hit uses the exact state digest from the page's existing origin
revalidation. Eviction drops the cache's ownership and drains active reads
under the original claim. The cache can hold up to 64 MiB of idle staging
reservations under the existing node disk budget.
Each page keeps a separate transfer slot, cancellation token, and grant checks.
During a cold catalog capture, the initializer holds one deployment
projection slot through registration and blocking setup, then uses it for
its page. An interactive request holds a bounded request reservation as it
moves between admission stages. It releases active page capacity before
waiting for a native catalog or projection slot and reacquires page capacity
before reading ranges. Background preparation uses its existing worker budget.
Each pointer resolves from the pinned Git snapshot and binds to the retained
catalog before its ranges are read. Each retained catalog keeps up to 64
verified file bindings and rechecks the committed pointer's declared size at
each bind. Range workers use the selected shard identity and encoded length.
The cache holds up to 16 MiB of shard bodies per catalog, with a 256 KiB
limit per binding. Active reads can drain after eviction. Larger shards are
verified when read. Each range worker keeps its own retention pin and
authorization checks. Each preparation attempt keeps at most
one retained catalog and releases transfer permits between shards. Its
catalog drops at expiry or when the attempt ends. [Dataset source reads](../crates/crab-server/src/api/datasets/sharded/source.rs) · [Native projection session](../crates/crab-server/src/api/artifact_content/native.rs)

Interactive sessions share one 64 MiB verified xorb range cache per server.
Repository UUID, ownership epoch and storage placement isolate entries.
Preparation uses its own operation cache. Each caller still resolves its own
pinned pointer and authorizes at the response boundary. The sharded report now
requires separate same-key and spread waves. The 10 GiB spread sends 32 readers
to distinct row groups. The 81 MiB fixture spreads them across all 20 groups.

The slot owner can hand the acknowledged lease and its local permit to a
successor on the same replica after its previous reader has drained. Each pair
covers at most one reader. An idle lease stays reusable for at most 150 ms, and
eligibility ends two seconds after the original acquisition. The local permit
becomes free after remote retirement finishes. Separate page queue time and
retained catalog setup at 1/8/16/32 readers on the 10 GiB split. Measure physical
lease acquisitions and releases around cold capture and warm burst boundaries.
Use the results to keep cold capture from competing with each waiting page for
deployment admission. Compare latency with fixed slot capacity, current grants,
and cancellation checks.
Record mixed-traffic evidence before the first cloud pilot. [Transfer admission](../crates/crab-server/src/transfer_admission.rs)

1. **D1.1 · Amortize native reads (M).** Trace admission wait, snapshot open,
   native retention, pointer verification, range fetch, decode, and response
   release independently. Keep one native projection session per interactive
   `Reader` in `rows.rs` and per admitted preparation shard in `sharded/mod.rs`.
   Preserve cancellation through EOF, digest and size checks, and final
   authorization. The HTTP regression covers two native shards, three row
   groups, one preparation claim, one page-cache claim, and occupied ordinary
   transfer slots. Compare
   exact builds with the same `sharded-smoke` fixture and tune the stages
   demonstrated to dominate hold time.
2. **D1.2 · Protect mixed traffic and account for concurrency (M).** The
   current dataset page share is eight of twelve bulk slots. Native projections
   have eight independent deployment slots, while ordinary transfers keep
   four. Dataset page timing now separates admission, snapshot resolution and
   query work. The queued-origin regression verifies one shared fresh probe and
   a new probe after a ref advance. Split the measured query time further into
   index and grant reads, projection admission, native capture, range delivery,
   and decode. Use the measured per-replica CPU, RSS, disk and
   storage headroom to decide any slot changes. Use per-reader attributed
   object I/O plus separate aggregate provider I/O. For a shared cold fill,
   attribute the resource to every waiting request for the per-request
   ceiling and record the physical cost once. Probe at 1, 8, 16, and 32
   readers before recording the 32-reader gate. Run concurrent ordinary Git
   reads and metadata work during the dataset load and preserve their reserved
   slots. Compare identical key bursts with disjoint reads. Consider sharing
   immutable in-flight reads only if the timing shows repeated I/O dominates
   and every waiter retains independent authorization and cancellation.
   The shared range experiment removed repeated source bytes while the cold
   and warm payload acceptance counts stayed low. A separate warm-deep stack
   sample caught directory `sync_all` calls while opening zero-budget decoded
   caches. The read runtime now leaves those disk caches unopened. The 53-test
   hydration suite passed, including zero-budget, reopened disk cache, grant
   denial and retention cases. Requalify the full HTTP build and measure catalog
   binding, native capture, reconstruction setup and decode independently if the
   gate still fails.
3. **D1.3 · Requalify the 10 GiB path (M).** After `sharded-smoke` reaches
   32 correct responses in every wave, run `gb` twice on fresh RustFS state
   using the same build. Stage with up to three workers and fold the shard
   digests in manifest order. On the capture-admission build, all waiting
   readers leave projection capacity available until the shared catalog is
   ready. They still occupy admitted page capacity. In the cold first wave,
   registration reached 1.22 s and successful requests waited a median 1.70 s
   for page capacity. In the warm spread wave, projection-slot wait reached
   2.16 s and range delivery took a median 17 ms. Separate local queue time
   from origin lease acquisition and retirement. Qualify bounded cold capture
   and payload scheduling together while protecting mixed traffic. Attribute
   remaining metadata bodies by object family before tuning the cache budget.
   Replay the qualifying
   workload on the intended cloud and deployment profile. Compare ordered
   result hashes, latency, attributed reads, memory, disk, and unchanged-shard
   body reads to the declared gates. Keep the pilot private until D2 passes
   on that deployment.

**Verify** the focused tests, then the `sharded-smoke` and `gb` commands in
[Verification](#verification-commands-and-acceptance). Keep authentication,
ordinary content delivery, and Git freshness semantics covered by their
sibling tests when changing shared read code.

### D2 — Persist and resume background work

The first D2 increment moves the legacy and sharded preparations behind one
Repository Cell job per pinned split. A repository-scoped queue limit,
renewable leases, persistent retries, and a fenced terminal receipt are
wired through the existing viewer and worker. This increment uses an in-process
wake hint with a periodic repository sweep. Explicit preparation, status, cancel,
and retry now use the same job authority. Organization quotas, fair dispatch,
durable audit and catalog events, and multi-replica qualification remain open.
The job scope includes the ownership epoch and storage placement generation.
Carry verified readiness forward during catalog rename or transfer as part of
the catalog cutover work, with a fence for stale events.

The native Cell test gave two concurrent claims one lease, expired it,
restarted Cellar, and completed the same job with a new attempt. The earlier
attempt's publication was rejected. HTTP tests passed for both manifest
versions and verified that a read-only caller can observe pending status
while Write access is required to enqueue the exact revision on demand.
The 115 MiB RustFS compatibility verifier passed against the same test binary.
The fixture published three derived objects and kept readiness in the Cell.
[Cell recovery test](../crates/crab-server/src/cells/repository/dataset_jobs/tests.rs) · [Dataset HTTP tests](../crates/crab-server/src/api/datasets/tests.rs)

The page-checkpoint build passed seven focused tests. A native Cell restart
preserved the page receipt and rejected writes from the expired attempt,
out-of-order and conflicting checkpoints, and incomplete publication. An HTTP
fixture with 33 declared native shard paths failed on the last shard, then
retried with the completed shard's source bodies and its cross-job lookup
blocked. The split reached ready and returned the expected rows across the
checkpoint boundary. The same binary passed the 115 MiB RustFS compatibility
verifier (`dataset-durable-checkpoints-mb.json`). On the 81 MiB RustFS sharded
fixture it matched all solo queries and reopened zero unchanged source bodies
during replacement. Payload waves still returned 8–16 correct responses out
of 32 because of page-admission limits (`dataset-durable-checkpoints-sharded.json`).

The explicit job lifecycle HTTP test passed on the captured test binary. It
checked replay, conflicting reuse of a request ID, cancellation fencing, and a
new attempt after retry. The six Playwright dataset and Data Studio tests passed,
including the prepare, progress, cancel, and retry flow. The scale measurements
above refer to their earlier captured builds. [Lifecycle test](../crates/crab-server/src/api/datasets/tests.rs) · [Data Studio preparation UI](../packages/ui/src/features/repository/datasets/preparation.tsx)

1. **D2.1 · Checkpoint prepared pages (L).** The Repository Cell records an
   ordered page checkpoint under the current lease after each immutable page
   upload. A page covers up to 32 shards, bounding both the replay window and
   the number of Cell transactions. On resume, the worker verifies the page
   artifact digest, its ordered Git paths and row boundaries, and the rolling
   page commitment in the Cell. The current lease may publish only after the
   verified prefix covers the declared split. Fault tests cover identical and
   conflicting replays, an expired worker, and a retry with the completed
   shard's data and cross-job lookup unavailable.
2. **D2.2 · Enforce tenant admission (L).** Keep both builders on the existing
   fenced path in `api/datasets/index/mod.rs`. Extend the Organization Cell's
   reservation ledger with durable submission and cumulative usage limits.
   Key submission charges by pinned target and request identity, and settle
   each execution ticket once using its fenced generation. Persist metering
   checkpoints and conservatively charge the unreported interval when an
   attempt crashes. Test replay, lost settlement replies, and stale tickets
   across replicas. Keep
   interactive reads on their dedicated capacity. Persist audit outbox events
   with committed state, then deliver through `server/security_audit/`. Extend
   `api/datasets/jobs.rs`, `api/contracts.rs`, and Data Studio with typed quota
   and retry information. Exercise writer, reader, automation, and revoked
   account behavior. Preserve readable legacy receipts where the tagged
   contract requires them.

   The managed-organization increment uses one active preparation ticket
   across repositories and replicas. `Reserve` issues a monotonic generation,
   `Claim` consumes it, and `FenceTicket` rejects both late attachment and
   renewals from the expired attempt. The Organization alarm shares the
   existing project alarm deadline and retries settlement when the repository
   owner is unavailable. Separate submission and cumulative usage quotas,
   personal-namespace budgets, and cross-replica contention qualification remain
   in this packet. Each worker replica now probes tenant turns in order and
   places at most one job per tenant in its bounded dispatch queue. Repository
   turns rotate after an offer and new admissions can enter the queue while
   builds run. Separate catalog discovery continues at its own cadence.
   The focused suite passed 31 tests, including restart with an occupied
   organization ticket, fencing delayed claims, independent capacity for a
   second organization, and existing project-issue alarm recovery. A managed
   HTTP fixture showed one repository's pinned job waiting for the slot and
   both repositories reaching ready after release. A second HTTP fixture held
   all but one maintenance permit and observed another organization's source
   read between two jobs from the same organization. The same build passed the
   115 MiB RustFS compatibility run (`dataset-fair-dispatch-mb.json`). At 81 MiB,
   the two no-match waves completed all 32 requests and replacement reopened
   zero unchanged source bodies. Spread waves completed 8 of 32 cold and 15 of
   32 warm, so the concurrent-read gate remains open
   (`dataset-fair-dispatch-sharded-smoke.json`).
3. **D2.3 · Project discovery and bound reconciliation (L).** Feed published
   snapshot summaries and authoritative ref observations into the
   `catalog/` projection. Replace the broad worker sweep with bounded pages
   of eligible repository IDs and due work. In `api/datasets/mod.rs::discover`,
   switch reads to the projected index when its generation is ready. Prove the
   discovery route opens zero Git snapshots per page and measures a bounded
   number of candidate/grant checks with 10,000 repositories, including sparse
   authorized results. Cover missed or duplicate ref events, direct pushes,
   removal, rename, transfer, delete/recreate, and revocation while paging.
4. **D2.4 · Qualify faults and contention (M).** Kill the worker before upload,
   after upload, after checkpoint, and immediately after Cell commit. Run a
   second replica to claim expired work, then resume the paused worker and
   verify its old fence rejects renewal, checkpoint and publication. Interrupt
   the reservation protocol before attachment and during release. Saturate
   one organization while a second organization submits work and both use
   interactive reads. Confirm that a prior ready root remains available to
   authorized pinned readers throughout a rebuild under its retention policy.

**Verify** focused Repository Cell, Organization Cell, and HTTP tests. Extend `gb` with mandatory restart, tenant isolation, cross-replica revocation, and durable dispatch cases. Require one selected capability root per key, zero stale-fence successes, zero reopening of completed unchanged source shards, zero leaked reservations after the documented reconciliation window, and complete authorized pages throughout a rebuild where a prior root exists. Run the gate on the first pilot cloud before opening the pilot.

### D3 — Qualify 100 GiB ingestion and exploration

1. **D3.1 · Stream ingest (L).** Extend `api/datasets/index/convert.rs` to stream CSV, TSV, JSONL, and supported JSON into verified Parquet shards with deterministic row order. Close and verify each shard before committing its checkpoint. Cover quoted newlines, malformed input after a valid shard, schema drift, and crashes at parser checkpoints. Store source identity and parser options with the resume position. Extend the existing pinned Parquet import in `crab/scripts/import_hf_dataset.py` to emit v2 inventory and schema segments and validate retained shard digests when resuming from the original upstream commit. Qualify large LFS inputs independently if included in the support row.
2. **D3.2 · Index exploration (L).** Extend `api/datasets/sharded/` with typed compound predicates, field-selective substring search and mergeable profiles. Add a versioned predicate representation with a bounded field and operator set. Extend the existing page planner to prune only when candidate metadata proves a group cannot match. Capture per-shard normalization, verified coverage, and reusable index identities in preparation. Merge results by source ordinal and verify them against an independent full scan for each test fixture. Cover overlapping shard bounds, Unicode, short and common terms, nullable field additions, wide rows and lossless values. Publish each capability only when its required inputs are resolved, and generate the versioned TypeScript contract from Rust. An indexed miss with complete coverage returns an empty result. A scan ending at a budget boundary returns a typed limit and preserves its verified position.
3. **D3.3 · Share pinned work (L).** Wire schema-aware filters, column controls, charts and pinned share links into `packages/ui/src/features/repository/datasets/`. Exercise keyboard use and the end-to-end path from preparing a committed split to rows, a chart, and an authorized Parquet export. Produce CSV and Parquet exports through D2 jobs with fixed projection, verified result receipts, expiry, and private downloads. Exercise permission loss during generation and before each download. Reuse that workflow for SQL results in D4.

**Verify** the `team` tier. The report contains typed and compound predicate cases, text search across shards, restart recovery during conversion, profile correctness with marked approximations, and browser checks for partial readiness and pinned share links.

### D4 — Qualify enterprise operation on real deployments

1. **D4.1 · Isolate server SQL (L).** Reuse D2 execution and the D3 artifact contract. Expose opt-in single-node DuckDB over a declared set of authorized pinned relations. The supervisor binds each relation alias to its capability root and gives the worker range handles scoped to that job. The worker uses a private spill area and streams results through the supervisor to the result writer. Meter input and output at that boundary and enforce CPU, RSS, spill and wall time in the worker supervisor. Run the process with an OS-enforced filesystem and network boundary. Pin trusted extensions in the build and disable SQL-controlled extension loading and settings changes. Give the first profile read-only queries with filters, aggregates, and joins over declared aliases. On cancel or revocation, stop issuing ranges, terminate the worker within the enforced drain window, and fence result publication. Exercise worker cancellation, grant revocation across replicas, isolation between inputs, and expiry of published results. Measure API availability while the SQL pool is saturated. [DuckDB security model](https://duckdb.org/docs/stable/operations_manual/securing_duckdb/overview) · [DuckDB limits](https://duckdb.org/docs/current/operations_manual/limits)
2. **D4.2 · Protect lifecycle state (L).** Add retention, hold and release-pin references to the Repository Cell and export events through the existing audit owner. Compare dry-run reachability against the retained roots. Exercise deletion raced with readers and publishers, orphan multipart cleanup, and restored state with pre-restore workers still alive. Require verified held roots, rejected stale fences, an attributable audit record, and measured RPO/RTO.
3. **D4.3 · Qualify a deployment (L).** Run the `enterprise` tier at 1 TiB against each advertised provider and deployment identity. Use RustFS for repeatable local evidence and the actual cloud adapter for the support row. Qualify enterprise sign-in, group membership and revocation, private repositories, multiple organizations, isolated workers, and customer-controlled storage. Publish sanitized benchmark and recovery reports linked to the exact image and policy profile.

**Verify** the `enterprise` report per provider. The new verifier must require workload and fault coverage, matched release artifacts, authorized delivery, and agreed provider-specific latency, quota, throughput, cost, and recovery objectives. Run the packaged SQL profile acceptance through the normal API. Verify a permitted aggregation and join, rejection of undeclared relations or filesystem/extension access, bounded behavior during resource exhaustion, and denied result delivery after source access is revoked. A cancelled job leaves no reachable result and one accounted terminal outcome. Exercise the same export access boundary for SQL and structured-query results.

## Verification commands and acceptance

Use the checkout's mounted-volume `CARGO_TARGET_DIR` and build-directory policy from `AGENTS.md`. The commands below assume it is already exported. Build the UI before Cargo commands that compile `crab-server`.

```bash
npm run build --prefix packages/ui
cargo fmt --check -p crab-read -p crab-server
RUST_MIN_STACK=8388608 cargo test -p crab-server --locked --lib api::datasets::tests -- --test-threads=1
RUST_MIN_STACK=8388608 cargo test -p crab-server --locked --lib cells::repository::dataset_jobs::tests
RUST_MIN_STACK=8388608 cargo test -p crab-server --locked --lib transfer_admission::tests
RUST_MIN_STACK=8388608 cargo test -p crab-server --locked --lib api::read_admission::tests
cargo check -p crab-read --locked --no-default-features
npm run contracts:check --prefix packages/ui
npm run typecheck --prefix packages/ui
npm run test --prefix packages/ui
npm run test:browser --prefix packages/ui -- tests/browser/repository.e2e.ts tests/browser/datasets.e2e.ts -g 'Data Studio|dataset catalog'
```

The above commands must pass. The dataset suite must cover original v1 behavior, lossless values, old/new revisions, pointer-backed files, failed publication, authorization changes, and page/cursor validity. Add cross-provider scenario tests to dedicated CI before advertising those providers.

D0 starts with the `mb` runner and the manually dispatched `Dataset scale RustFS qualification` workflow. The runner starts an isolated loopback RustFS instance and drives the repository HTTP API. The workflow runs twice against fresh provider state and compares reports from the same binary. Local runs require `rustfs`, the AWS CLI, and a mounted worktree target. Run the first measurement with a unique run ID and retain its report.

```bash
python3 crab/scripts/e2e/run_dataset_scale.py --tier mb --run-id dataset-mb-01 --report "$CARGO_TARGET_DIR/dataset-mb-01.json"
python3 crab/scripts/verify-dataset-scale-report.py --require-tier mb "$CARGO_TARGET_DIR/dataset-mb-01.json"
```

The same workflow accepts `gb` for the 10 GiB target and `sharded-smoke` for a smaller fixture using the same HTTP cases and concurrency. Run `gb` on a mounted volume with at least 16 GiB free after the build. Other tiers require at least 4 GiB free at startup. The runner stops when the volume drops below 1 GiB free and retains logged measurements from completed waves. Use the corresponding tier for both the runner and verifier. The runner removes successful runs' reproducible fixture payloads after saving the report. [Dataset qualification workflow](../.github/workflows/dataset-scale-rustfs.yml)

For D1.1 and D1.2, use the same captured executable for repeated smoke runs.
Use a new run ID each time. Repeat these commands with `gb` for D1.3 and use
the verifier's `--compare` option to check both independent reports.

```bash
cargo test -p crab-server --locked --lib --no-run --message-format=json > "$CARGO_TARGET_DIR/dataset-build.jsonl"
dataset_binary=$(jq -er 'select(.reason == "compiler-artifact" and .target.name == "crab_server" and .profile.test and .executable) | .executable' "$CARGO_TARGET_DIR/dataset-build.jsonl")
python3 crab/scripts/e2e/run_dataset_scale.py --tier sharded-smoke --run-id dataset-smoke-01 --binary "$dataset_binary" --report "$CARGO_TARGET_DIR/dataset-smoke-01.json"
python3 crab/scripts/verify-dataset-scale-report.py --require-tier sharded-smoke "$CARGO_TARGET_DIR/dataset-smoke-01.json"
```

The verifier rejects incomplete waves and applies the p95 limit in the `gb` tier. It checks body GETs and response bytes on solo reads and as a wave aggregate. The version-2 sharded report records same-key and spread waves. Cold runs evict dataset metadata, retained projection sessions, and verified ranges and retain the RustFS and Git caches. The harness appends diagnostic cohorts for 1, 8, 16, and 32 readers and pairs dataset spread reads with real Git fetches and repository ref requests. The log records their separate completion and latency and their aggregate object-store traffic. The release gate still needs approved peer workload thresholds, per-reader I/O attribution, process-cold coverage, and the packaged deployment tests. Record each cache reset and the captured build digest. Fail verification when expected data, workload, fault, or provider evidence is missing. Capacity reports aggregate physical requests, including metadata calls, separately from the qualifying body GET gate.

Keep diagnostic and release evidence distinct. The current runner drives the repository HTTP stack from a test binary and the verifier accepts only an identified loopback RustFS origin. The deployment gate must drive the packaged server over its deployed HTTP entry point. Add a provider-aware report contract that binds the release image digest, source revision, configuration digest, provider/region, topology, fixture, load tier, identity mode, and per-operation results. Exclude credentials and source or result values from the evidence bundle. Negative verifier fixtures must omit required coverage, change the image digest, hide an incomplete wave behind a warm-cache case, and omit a recovery outcome. Require nonzero exit for each fixture. [RustFS workflow](../.github/workflows/dataset-scale-rustfs.yml) · [Current verifier](../crab/scripts/verify-dataset-scale-report.py)

For every release run, declare the expected scenarios and thresholds before issuing traffic. Require the verifier to match each expected tuple of operation, cache state, concurrency, fixture family, and deployment profile exactly once. Capture client wall time through response-body completion and compare ordered rows or artifact digests with an independent oracle. Validate all latency and resource limits alongside completeness. Record restart, revoke, cancel, and restore outcomes with the same image and policy digest. Publish a support row only after all of its required capabilities and scenarios verify. Requalify a row when its image, storage adapter, identity mapping, workload envelope, or policy defaults change.

The runner currently accepts `mb`, `sharded-smoke`, and `gb`. Add `team` and `enterprise` support, fault sequences, and provider setup in the respective packets. Use these minimum fixtures in addition to the 32-reader workload.

| Gate | Required additional proof |
| --- | --- |
| D2 recovery | One worker death per transition in the publication path. Two replicas contend for a lease. Every completed shard keeps its verified checkpoint, every obsolete claim is fenced, and each expired reservation reaches a terminal outcome. |
| D2 isolation | Saturate one organization's batch allowance while a second submits work and both run interactive reads. Record completion, latency and admission outcomes per organization and workload class. |
| D3 team | Exercise initial import, interrupted conversion, append and replacement, overlapping predicates, text search, exact counts, marked approximate profiles and end-to-end export. Compare ordered result hashes and exact coverage to the oracle. |
| D4 enterprise | On the advertised image, restore from backup, hold and delete data under the retention policy, revoke a live group grant across replicas, and exercise SQL cancellation, disk and provider throttling. Probe pinned reads during recovery and compare actual RPO, RTO and cost to the deployment's approved targets. |

### Team and enterprise acceptance journeys

1. A contributor imports a dataset, prepares a pinned split, and sees durable progress while a teammate reads the prior ready revision. The contributor replaces a shard. The next revision becomes ready and the unchanged artifacts are reused.
2. An analyst discovers the dataset with the correct organization grants, searches a declared text field, combines typed filters, opens a chart with a labeled source, and shares a pinned view. The recipient can reproduce the view with current access. A downloaded export matches the pinned query and its recorded result digest.
3. An operator saturates one tenant's batch budget. A second tenant continues to prepare datasets and both retain their interactive allocation. After a replica dies, the supervisor and reconcilers recover the work and produce one accounted result per job. Verify those outcomes from the API, worker metrics, and durable receipts.
4. An enterprise administrator applies a retention hold, revokes membership, and restores the deployment to a clean target. The held snapshot and its access rules match their restore point. New reads enforce current permissions, stale workers cannot publish, and operators can trace the full lifecycle in the audit sink.

### Release checklist

- [ ] Pinned rows, projected fields, exact counts and extrema, and authorized results match the independent oracle. Compatibility fixtures pass.
- [ ] Cold and warm reads stay within declared byte and latency budgets. Measured temporary disk and memory stay within worker budgets.
- [ ] Restart, duplicate claim, timeout, retry, cancellation, and one-shard update proofs pass. Unchanged shards reuse their verified artifacts.
- [ ] Revocation, repository rename/recreate, tenant overload, quota accounting, and cleanup races pass across replicas.
- [ ] The exact release image passes its tier and provider matrix. Operator preflight, alerts, rollback and restore steps, and public support limits are documented.

## Rollout and decision points

1. Qualify the sharded path on an identified environment, then open an opt-in team pilot after D1 and D2 gates pass. Retain a published prior generation and record verification evidence before moving read traffic. Expand team and provider coverage after the corresponding tier gates pass.
2. Normalize existing declarations through the shared inventory/read path as capabilities qualify. Backfill reachable default-branch splits in budgeted waves. Keep published small-split artifacts available during cutover under the documented retention policy. Readers resolve a single authoritative generation for each capability.
3. Retain rollback roots and credential scopes through the agreed grace period. Roll back by changing the serving generation, pausing the affected worker capability, and restoring the last qualified package if needed. Old pinned results verify against their own generation. Retire superseded derived objects only after the retention verifier passes.
4. Record pilot provider, region, quotas, IdP, data residency, retention and holds, and performance/recovery objectives in the release evidence. Dedicated validation precedes any claim about row/column-level policies, externally writable table catalogs, or distributed SQL. The proposed enterprise tier starts with repository-level visibility and isolated optional compute.

At kickoff, assign a server read owner for D1, a Cell and organization owner for D2, a dataset and UI owner for D3, and a deployment and operations owner for D4. The release owner records who approves the provider, identity mapping, per-tenant resource ceilings, retention and holds, and measurable cost and RPO/RTO objectives. Treat those values as required support-row inputs and use the pilot evidence to set them.

Capture these decisions in the pilot support row before consuming cloud capacity.

| Decision | Required input | Accountable owner |
| --- | --- | --- |
| First deployment | Customer-owned provider, region, repository identity, networking and dedicated test budget | Deployment owner |
| Representativeness | Source transports and formats, row width, schema drift, hot partitions, read/write mix, and expected concurrent organizations | Dataset owner and pilot team |
| User access and policy | Identity provider and group lifecycle, repository grants, automation scopes, tenant budgets, legal hold and retention policies | Identity and policy owner |
| Readiness and rollback | Tail latency, job completion and cost ceilings, backup schedule, maximum data loss and recovery time, verified rollback generation | Release and operations owners |

### Stop conditions

- A provider or reader cannot prove conditional publication, immutable ranges, or retention fencing. Keep that provider/capability outside the advertised tier until qualified.
- Correctness requires disclosing rows, counts, an index, or a result under broader grants than the repository and effective policy allow.
- Cold projected requests grow with full split bytes, or one-shard changes reopen unchanged source shards. Profile the owning path before increasing limits.
- Results change for a pinned snapshot or a continuation under the same capability root without a versioned contract change. Verify the ordered inventory, schema mapping, fingerprints, and cursor binding before resuming rollout.

Follow repository and scoped instructions when editing. At kickoff compare the live dataset, auth, storage, and worker owners with the baseline above. Keep implementation commits separated by packet and update this plan's status and retained evidence as gates pass.
