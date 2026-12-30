# Crab Tables and Apache Iceberg v3

Crab can already publish versioned tables through Git and serve selected v3
workloads to external engines. The largest remaining risks are accepting data
that engines interpret differently, rewriting it during maintenance, and
scanning more metadata on every commit as history grows. Keep the
[preview designation](iceberg-tables.md#preview-status) until the correctness
and recovery tests below pass on the target deployment.

```text
Table change
  ├─ Format        Can another engine read the same values?
  ├─ Maintenance   Do those values survive a rewrite?
  └─ Query service How many files and metadata pages were read?
```

## What to compare

Treat format correctness, managed operations and query service as separate
release decisions. Specify the engine, version, operation, storage provider and
table features for each supported combination. A catalog round trip proves
nothing about reading the corresponding data files.

| Reference capability | Implication for Crab |
| --- | --- |
| [Apache Iceberg format](https://iceberg.apache.org/spec/) and [REST catalog](https://github.com/apache/iceberg/blob/main/open-api/rest-catalog-open-api.yaml) | Use the specified snapshot, delete, lineage and commit semantics as the correctness baseline. Advertise optional REST endpoints only when implemented and exercised by clients. |
| [Amazon S3 Tables](https://docs.aws.amazon.com/AmazonS3/latest/userguide/s3-tables-maintenance.html) automates compaction, expiration and file cleanup. Its default target is 512 MB with a configurable 64–512 MB range. | Compare file sizing, delete application, sorted layouts, maintenance cost and time to reclaim eligible bytes. A Git tag can legitimately prevent reclamation indefinitely. |
| [Databricks managed Iceberg](https://docs.databricks.com/aws/en/iceberg) automates optimization and documents copy-on-write or v3 vectors for external row changes. | Test both write modes and multiple writers. Publish client-specific DML limits. |
| [Snowflake v3](https://docs.snowflake.com/en/user-guide/tables-iceberg-v3-specification-support) documents row lineage and feature-specific ingest restrictions. | Verify identity through rewrites before offering incremental change queries or replication based on row IDs. |
| [BigQuery managed Iceberg](https://docs.cloud.google.com/bigquery/docs/biglake-iceberg-tables-in-bigquery) combines SQL with adaptive file sizing, clustering and metadata optimization. | Measure selected bytes, latency and total object-store cost for a workload before and after maintenance. |

## Reproduce the high-risk workflows

- **Publish invalid deletes.** Run the `crab-server` library test
  `iceberg::tests::preview::v3_vectors_and_time_travel_are_scoped_to_each_snapshot`.
  It uploads through S3, commits through REST, rejects an absent target and a
  duplicate across manifests, corrupt payloads and invalid row allocations,
  then checks the Git head, schema-only change, deleted positions, unavailable
  snapshot response and idempotent restore.
- **Upgrade shared deletes.** Run
  `iceberg::tests::preview::positions::upgrade_and_vector_replacement_cannot_resurrect_deleted_positions`.
  It upgrades a table with a position file shared by two targets, checks
  both stages of conversion and rejects shifted or dropped positions
  without advancing the branch.
- **Preserve equality deletes.** Run
  `iceberg::tests::preview::equality::upgrade_preserves_equality_matches_without_deleting_same_sequence_inserts`.
  Check the pinned preview positions and rejected predicates. Rewrites
  that resurrect a deleted ID, swap update sequences or change values under
  intact lineage pairs must leave the Git head unchanged. After adding a
  column, check that omitting its non-null initial default or substituting
  the write default also fails. The Spark gate verifies a newer insert with
  a previously deleted key and a sorted rewrite.
- **Change scalar schemas and formats.** Run `spark_schema_rewrite` in the
  Spark gate. Compare rows, IDs and update sequences after rewriting two
  Avro files as Parquet. Reject a retroactive initial default change, then
  change the write default and check it with Iceberg Java. Check the old
  snapshot independently. The registration test submits conflicting
  retained schemas and checks the branch stays put.
- **Reopen the dependency index.** Run
  `iceberg::tests::preview::index::publication_rechecks_both_objects_before_reusing_a_projection`.
  The same HTTP test runs as
  `iceberg::tests::preview::index::versioned_rustfs_rechecks_both_objects_before_reusing_a_projection`
  against a separate versioned RustFS bucket in Architecture Gates. Check that an
  unchanged data file and vector need two HEADs and zero body reads on the
  next commit. Replace either file at the same length and check rejection.
  Corrupt the first ordinary Parquet page with intact file magic, footer and
  lineage columns. A REST update and registration must fail on the source.
  A Git push and fast-forward pull request merge of that already-known
  commit must fail on the target. Check both branch heads, restore the
  files, verify the preview mask and remove the vector.
  After restoring the vector and rewriting in reverse order, expect three
  HEADs and zero data GETs on the next property update. Swap values in the
  output without changing lineage or length and verify rejection.
- **Interrupt scheduled compaction.** Run the ignored
  `server::peer_e2e_tests::iceberg::rustfs_iceberg_release_gate` with the
  Architecture Gates engine fixture. The storage proxy withholds the successful
  transaction response. Stop the publishing process and leave it down through
  lease expiry. The peer must recover the original start time and two input
  files in one history entry. Verify the new head has the tagged commit as its
  only parent. PyIceberg must read IDs 0–3 from one file on `maintenance` and
  two files on `refs/tags/maintenance-before`, including after backup restore.
- **Exercise the browser.** Run `npm run test:browser -- iceberg-tables.e2e.ts`
  from `packages/ui`. The fixtures use real Parquet and DuckDB-WASM with mocked
  HTTP responses. Check the full-width snapshot ID, deleted rows, missing
  field IDs and query reset when changing snapshots.
- **Cross-check Spark output.** In the RustFS engine gate, open
  `qualification.v3_changes` on the dev branch after the Spark phase. In
  **Rows and SQL**, run `SELECT id, label FROM data ORDER BY id`. Current IDs
  should be `0,3,4,5,6,7,8` with the update on 3 and insert on 8. Select the
  first delete snapshot using the same Git commit. Expect `0,2,3,4,5,6,7`
  with the original labels. The interactive browser step is a separate smoke
  test. The automated engine gate checks the current result with DuckDB.

## Format coverage

The [engine suite](../../../crates/crab-server/tests/qualify_iceberg.py) and
[architecture workflow](../../../.github/workflows/architecture.yml) pin
Spark 4.0.3 with Iceberg Java 1.11.0, PyIceberg 0.12.0, DuckDB 1.5.4 and Trino
484. Each row describes what the code and fixtures cover. A passing run must
record the revision, actual engine versions, provider and skipped cases.

| Area | Current boundary | Required proof to expand it |
| --- | --- | --- |
| Creation and upgrade | V2 by default, v3 on request. Spark upgrades v2 position and equality deletes, adds vectors and reads earlier snapshots. DuckDB checks the upgraded rows. | Upgrade tables carrying evolved partitions, tags and staged snapshots. Race the upgrade with a v2 writer. Reject downgrade and stale publication without moving the Git head. |
| [Deletion vectors](https://iceberg.apache.org/spec/#deletion-vectors) | Publication checks target, uniqueness, partition field IDs and values, sequence, [Puffin descriptors](https://iceberg.apache.org/puffin-spec/), disjoint ranges, checksum, bitmap cardinality and positions against record counts reconciled with Parquet metadata or decoded Avro. Retained parent edges preserve prior position deletes on unchanged files. | Check cross-schema rewrites and equality keys with complex defaults. Exercise malformed vectors through every promotion path. Prove the upgrade boundary after history expiration. |
| [Row lineage](https://iceberg.apache.org/spec/#row-lineage) | [Check allocation, uniqueness and replacement across snapshots](#verify-row-identity) | Qualify nested schema evolution, complex format conversions and changes to partition specs. Verify unchanged, updated, inserted and deleted IDs under both write modes, compaction, concurrent retries and rollback. |
| Defaults and schema evolution | [Test typed defaults and field identity across engines](#verify-schema-changes) | Qualify collection defaults, map key evolution and missing required values across writers against Java. Check provenance when imported histories omit schemas. |
| V3 logical types | Spark writes and reads variant. The suite includes DuckDB and Trino nanosecond values. Java and PyIceberg parse geometry, geography and unknown. The Java scan fixture checks geometry and geography as Avro WKB bytes. The pinned generic writer rejects spatial columns. | Round-trip real values across writers and readers, including time zones, precision, spatial reference systems and null-only unknown fields. Record unsupported combinations explicitly. |
| Encryption | Wrapped key metadata round-trips through Java. The catalog refuses active manifest encryption. | Define key ownership, rotation, revocation and restore. Decrypt and validate under bounded resources before publication and GC. Prove inaccessible keys fail safely on every replica. |
| Layouts and statistics | Spark exercises partition evolution. The server verifies referenced statistics objects and sizes. Browser SQL and native compaction require compatible Parquet. | Test evolved transforms, sort orders, partition statistics and column bounds under nulls, NaNs and truncation. Qualify Avro and ORC data separately from the Avro manifest reader. |

### Verify row identity

Publication checks allocations, stored ID bounds, update sequences and
effective ID uniqueness under deletion vectors and equality predicates for
Parquet and Avro. Replacements compare live values, partitions, IDs and update
sequences across retained v3 parents using field IDs for scalar values and
matching physical shapes for complex values.

Spark checks stable row IDs and update sequences through MERGE and partitioned
rewrites.

### Verify schema changes

The catalog checks typed defaults, retained field identity and schema
promotions. Spark rewrites Avro to Parquet after a rename, numeric promotions
and an initial default. DuckDB inserts with write defaults. Spark rewrites and
aggregates nested structs, arrays, maps and decimals. The browser projects by
field ID and distinguishes missing fields from stored nulls.

Spark 4.0.3 has limitations on defaulted SQL writes.

## P0 — Protect published results and scale publication

1. **Validate physical data.** The publication observer in
   `crates/crab-server/src/iceberg/dependencies/mod.rs` decodes each distinct
   manifest once per table and evaluates deletes separately in each owning
   snapshot. The [physical reader](../../../crates/crab-server/src/iceberg/dependencies/physical/mod.rs)
   checks Parquet ranges, decodes all Parquet columns and bounded Avro, and validates
   explicit lineage values by field ID. The [equality reader](../../../crates/crab-server/src/iceberg/dependencies/equality/mod.rs)
   handles multi-column keys, nulls, strict sequence ordering and global
   or partition-specific applicability. The [snapshot verifier](../../../crates/crab-server/src/iceberg/dependencies/lineage/mod.rs)
   reconciles stored IDs, inherited ranges and deleted positions. The
   [delete verifier](../../../crates/crab-server/src/iceberg/dependencies/deletes/mod.rs)
   checks retained files through branching and vector replacement. The
   [rewrite comparison](../../../crates/crab-server/src/iceberg/dependencies/deletes/rewrite/mod.rs)
   binds live values to row IDs across changed files on retained replacement
   edges. Nested schema evolution, physical type compatibility and
   non-replacement operations still need independent checks. Extend the cross-path
   page corruption test to malformed delete and row allocation fixtures.
   Check prior rows and Git heads.
2. **Scale to long histories.** A persistent, disposable per-server index
   reuses parsed summaries across commits. Bound, immutable provider versions
   can replace reads of manifests, lists, data files and Puffin vectors
   with HEADs. The [physical reader](../../../crates/crab-server/src/iceberg/dependencies/source.rs)
   checks response identity across ranges. Other sources need fresh bytes.
   Larger inventories use streaming LIST for remaining partial reads. The
   server bounds distinct manifests, live file references and retained v3
   data and vector entries at 100,000 each. Measure GET, HEAD and LIST
   counts for sparse updates, restored tables and long histories. Compare
   indexed results with a full walk after GC, replacement and crash recovery.
   Exercise mixed versions, null versions, routing changes, shared vectors
   and eviction against each deployment. Measure repeated position and
   equality delete projections and SQLite contention during publication.
   [Server turns](iceberg-scale-qualification.md#compare-coordinated-producers)
   coordinate independent PyIceberg sessions before they write manifests.
   Measure long uploads that outlive a turn and contention with other engines
   that skip the queue. Keep schema edits separate from append retries.
3. **Prove recovery and retention together.** Reuse the
   [two-replica fixture](../../../crates/crab-server/src/server/peer_e2e_tests/iceberg.rs).
   It covers owner loss around catalog publication and after scheduled
   compaction, branch review, pinned reads and restore. The
   [mixed workload](iceberg-scale-qualification.md#mixed-traffic-during-compaction-failover)
   interrupts the same job during output and after publication while
   producers append and readers scan the live branch and a tag. The same
   test completes a staged multipart upload and replays a lost completion
   reply on both survivors. A separate RustFS test races two compaction
   claims and checks one history entry plus tagged rows.
   The [repository sweep](../../../crates/crab-cli/src/cmd/gc/captured_index_tests/iceberg_tables.rs)
   overlaps a range read, upload and GC using live leases and simulated
   object ages. Add loss during multipart assembly and GC during a long
   distributed SQL scan. Require exactly one commit
   for a replayed key, no partial transaction, identical old tag results and
   zero reachable objects collected. Run separate S3, GCS and Azure jobs
   before claiming backend support. RustFS exercises the S3-compatible path.

## P1 — Operate and query large tables

The [native SQL preview](iceberg-query.md#native-worker-preview) binds up to
two tables to one retained Git view. The Repository Cell records the commit
for retries. The owner plans the query and requests selected
Parquet groups as needed.

The server bounds parallel reads and reuses
version-checked manifest entries. [Native distributed aggregation](iceberg-query.md#native-distributed-execution)
supports up to four file partitions, durable task recovery, integer groups
and direct integer equijoins.
Use [operator Spark jobs](iceberg-tables.md#spark-operator-jobs) for larger
distributed joins and shuffles.

| Deliverable | Current constraint | Acceptance test |
| --- | --- | --- |
| Delete-aware v3 compaction | The [Spark job](iceberg-tables.md#spark-operator-jobs) supports sorted and bin-packed partitioned rewrites with 64–512 MiB targets. Scheduled native v2 compaction combines one compatible, unsorted, unpartitioned Parquet group up to 128 files and 128 MiB. | Integrate the operator job with scheduled policy and durable ownership. Compare old tag and new rows in independent engines. Include 512 MB targets, cancellation, conflicting writes and owner loss. |
| Fair scheduling and cost visibility | A poll considers eight repositories with two running concurrently. Runs have a 120-second budget, 256-table and 256-namespace limits and 20 recent results. | Persist resumable per-table progress, expose backlog and skipped reasons, allow retry and cancellation. A large repository must not starve small ones. Report files, bytes, requests, retained bytes by root and failures per run. |
| Query planning | Native SQL uses per-input projection, delete-aware identity summaries, file partitions, runtime integer join ranges and typed Parquet statistics for single scans and inner joins. Browser preview requires the entire snapshot within 64 manifests, 64 files, 16 MiB stored, 32 MiB expanded, 128 columns and 100,000 rows. Browser SQL returns up to 1,000 rows. | Keep preview bounded. Add snapshot-pinned REST scan planning with projection, partition and statistics pruning, residual filters, delete association, paged tasks and cancellation. Compare every pruned result with a full scan through partition evolution. |
| Managed SQL | Operators can submit SQL to Spark. DuckDB-WASM runs locally on flat boolean, numeric and string fields. The server resolves legacy and equality deletes for bounded previews. Complex schemas require external engines. | Extend the opt-in streaming DataFusion worker to nested types, temporal values, views, larger exchanges and operator spill beyond the bounded file-backed shuffle. Enforce per-identity quotas, statement deadlines, cancellation and result expiry. Show bytes scanned, elapsed time, resolved revision and an engine handoff for unsupported queries. |
| Governance | SigV4 and short-lived table credentials use repository permissions. The gate renews a grant and tests sibling isolation. Structured request logs cover admitted catalog operations. DuckDB and Trino fixtures disable credential vending. | Exercise expiry, refresh, revocation and simultaneous identities in real engines. Add workload identity, durable auditing and direct file read attribution. Resolve direct object access before promising row filters or column masking. |
| Catalog and migration | Paged catalogs, SQL views and registration are available. Registration requires managed storage. CTAS imports one snapshot into a new history. | Test cross-engine view dialects, long listings under concurrent changes and resumable migration of full histories including deletes, refs and statistics. Verify a manifest-by-manifest inventory before cutover. |
| Git and table UX | The browser pins history links to a commit, pages through retained snapshots in groups of 50, compares totals and previews restores. Writers can edit schemas and stage compatible v2 Parquet appends in a same-repository PR. | Add searchable history, named refs and policy dry runs. Show the exact ref retaining storage. Qualify safe append replay independently from destructive changes. |

### Tables priorities after handoff qualification

Use the [Tables browser guide](../../../crates/crab-server/docs/browser.md#iceberg-sql-workbench)
as the baseline for these checks.

1. **Resume large catalog searches.** Finder builds a server index with
   an 8 MiB budget per repository and commit. Page past that limit, evict
   the index and change owners. Check for gaps and duplicate matches at
   the pinned commit. Measure cold and warm catalog requests.
2. **Qualify schema edits across engines.** The editor validates a proposed
   field-ID patch against a pinned head before publication. Check nested
   edits, reused names, defaults and required fields in independent readers.
   Include schema and data changes on both sides of a pull request.
3. **Deliver quality failures outside Tables.** Scheduled checks retain
   results and the dashboard can show alerts while open. Test delivery
   with no browser running, access revoked and a replica lost between
   delivery and acknowledgement. Deduplicate alerts for the same failure.
4. **Measure storage reclaimed.** File analysis shows size distributions,
   compaction candidates and estimated GET savings. Measure rewrite cost
   and bytes retained by Git roots. Verify reclaimed bytes after cleanup
   with and without a tag pinning the original files.

## P2 — Broaden integration after correctness

- Add incremental reads with a durable cursor over table UUID, Git commit and
  snapshot. Define behavior for rewrites, branch divergence, reset and
  expiration before offering change feeds or streaming checkpoints.
- Evaluate the remaining REST capabilities, including metrics, remote signing
  and functions, against the clients that need them. Keep an optional
  [AWS S3 Tables control plane](https://docs.aws.amazon.com/AmazonS3/latest/API/API_Operations_Amazon_S3_Tables.html)
  behind the same publication and permission checks. Bucket identity, policy,
  maintenance and metadata version tokens need independent SDK tests.
- Publish an operator runbook for regional recovery, backup retention, legal
  holds and explicit purge. Prove recovery objectives from actual restore
  drills with pinned Git and Iceberg refs.

## Proposed release measurements

Run the same seeded workload cold and warm with one and two replicas. Start
with the [1, 8 and 32 writer check](iceberg-scale-qualification.md#concurrent-append-check)
on one hot table and on independent tables, then
repeat with 64 range readers and 16 simultaneous uploads. Sweep history depth
and file count up to the admission boundary and one step beyond.

Include a small-file workload, a partition-selective query and a delete-heavy rewrite.
Capture p50/p95/p99 commit and query latency, conflicts, retries, peak memory,
temporary disk, provider calls and bytes, and recovery time. Report cost per
successful commit and per scanned GiB. Set service targets from these results.

Any wrong result, duplicate publication, partial transaction or deletion of a
reachable object blocks release regardless of throughput. Above a documented
limit require an actionable error without a partial result. Keep the
provider and engine results separate so a skipped combination remains visible.
