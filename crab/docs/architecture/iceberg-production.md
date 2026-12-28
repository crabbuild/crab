# Production plan for native Iceberg in Crab Server

**P0 implementation plan · baseline `03d2b0e5` · status remains preview**

The first production target is a self-hosted, Git-backed Iceberg REST catalog
on AWS S3. Keep publication, table verification, maintenance and recovery in
`crab-server`. A team should be able to write with Spark, review code and data
in one pull request, query the merged table with another engine, and reproduce
an older release from a tag after cleanup and restore.

Use the [current table contract](iceberg-tables.md#preview-status) for what
exists today. This plan orders the work from the [format assessment](iceberg-parity.md),
[SQL design](iceberg-query.md#native-worker-preview) and
[scale trials](iceberg-scale-qualification.md). All new limits, schedules,
service targets and storage structures below are proposals. No gate has
passed by virtue of this document.

## Release decisions

| Release | Required evidence | Keep disabled or in preview |
| --- | --- | --- |
| Self-hosted catalog | A through G below on one recorded S3 deployment, including native upkeep, recovery and the gateway data path | Unqualified engine operations, other providers and broader SQL |
| Direct cloud reads | Self-hosted gates plus the direct-read tests in D for each engine and provider | Direct writes and clients that cannot preserve table locations or policy |
| Managed service | Self-hosted gates plus H for every enabled access path, including direct reads if offered | Any path without certified usage, quotas and recovery |

Start with v2 Parquet and qualify v3 Parquet independently, including upgrades,
deletes and replacement lineage. An unsupported operation must fail before it
can change a ref or return a partial answer. Existing v3 users need the same
protection during upgrades. Leave a failing combination in preview and publish
the precise boundary. Require both versions to pass before calling the full
v2/v3 offering production ready.

Use external engines for general SQL writes. The native workbench must respect
the same access, retention, resource and recovery rules. General warehouse SQL,
BI protocols, streaming guarantees, automatic same-table Git merges, cross-repo
table sharing and an AWS-specific control plane have separate acceptance criteria.
See [SQL expansion](iceberg-scale-qualification.md#3-qualify-analytical-sql-and-branch-safe-changes).

## Execution order

The seven P0 gaps retain their assessment numbers. A adds the common
correctness tests that each implementation needs before release.

| Order | Deliverable | Depends on | First reviewable change |
| --- | --- | --- | --- |
| A | [Compatibility and correctness](#a-catalog-and-format-correctness) | Existing listeners | Isolate the engine job and record every case |
| B | [P0.2 Publication and scale](#b-publication-and-large-histories) | A reference results | Count provider calls for one append at increasing history depths |
| C | [P0.4 Access and audit](#c-identity-authorization-and-audit) | A operation list | Enumerate every access path and test a shared decision in shadow mode |
| D | [P0.3 Data access](#d-scalable-data-access) | B object identity, C grants | Page a large S3 listing and measure gateway saturation |
| E | [P0.1 Continuous maintenance](#e-native-table-maintenance) | B publication, C authority | Persist one table job and resume it on a second owner |
| F | [P0.5 Retention and collection](#f-retention-and-garbage-collection) | B identity, C authority, D reader leases, E staging | Compare candidate sets without deleting |
| G | [P0.6 Cloud reliability](#g-cloud-reliability-and-recovery) | Start with A, close after B–F | Add a real S3 run of the two-owner fixture |
| H | [P0.7 Managed billing](#h-managed-billing-and-capacity) | Instrument alongside B–F, enable after G | Reconcile one unbilled table from upload through deletion |

Build B and C in parallel after A establishes the baseline. Develop D and E
against the same object and actor identities. Exercise F first with the gateway.
A direct-read deployment must repeat F with outstanding provider credentials.
Keep collection disabled for objects whose protection cannot be established.

### Trace one append

1. A writer loads `owner/repository/dev` through the
   [catalog handlers](../../../crates/crab-server/src/iceberg/handlers.rs).
   Resolve one repository UUID, current actor, branch head and table UUID.
2. The engine uploads immutable data, manifests and a manifest list through
   [table storage](../../../crates/crab-server/src/s3/tables.rs). Protect
   staged files before they become visible. Upload alone cannot move a Git ref.
3. The [commit path](../../../crates/crab-server/src/iceberg/commit.rs)
   checks requirements against current metadata, applies updates, writes
   immutable metadata and constructs the `.iceberg/` pointer edit.
4. The [receive path](../../../crates/crab-server/src/git/receive/publish.rs)
   applies repository policy and the table observer. Publish all edits against
   the expected old Git head in one transaction. The native publication
   receipt settles an ambiguous outcome.
5. Load the new head from a second replica. Verify the exact row change on
   `dev`, unchanged `main` and tag, and one Git commit after a keyed retry.
   Start with [catalog tests](../../../crates/crab-server/src/iceberg/tests/mod.rs)
   and the [engine fixture](../../../crates/crab-server/tests/qualify_iceberg.py).

For a multi-table read, resolve the branch once and give every load the same
commit warehouse. Independent loads from a moving branch can observe different
commits. A multi-table write is atomic only within one repository and branch.

## A. Catalog and format correctness

**Owners.** [REST routes](../../../crates/crab-server/src/iceberg/mod.rs),
[metadata builder](../../../crates/crab-server/src/iceberg/metadata/builder.rs),
[dependency verifier](../../../crates/crab-server/src/iceberg/dependencies/mod.rs)
and [architecture workflow](../../../.github/workflows/architecture.yml).

**Implementation progress.** The [Iceberg job](../../../.github/workflows/architecture.yml)
separates qualification from Cell recovery. Its
[signed catalog test](../../../crates/crab-server/tests/qualify_iceberg.py)
checks the advertised operations, two-table replay, purge refusal, tagged
history and a PyIceberg append read independently by DuckDB. The Apache
1.11.0 Java subset runs as a separate case. New metadata checks cover
identifier field ancestry, initial partition and sort IDs, partition ID
exhaustion, implicit main and ref retention. Physical Parquet
verification rejects duplicate IDs across nested groups and leaves.
See [coverage and exclusions](iceberg-tables.md#preview-status). The format
matrix and full compatibility gate remain open.

1. Extract the existing RustFS engine step into an independently reported job
   with its own prerequisites. Keep owner loss, promotion, restore, lifecycle,
   versioned-object and repository GC coverage. Report the separate ignored
   query coordinator loss test explicitly. A skipped prerequisite leaves the
   dependent capability unqualified.
2. Pin a released [Apache REST Compatibility Kit](https://github.com/apache/iceberg/blob/main/open-api/README.md)
   and matching [OpenAPI revision](https://github.com/apache/iceberg/blob/main/open-api/rest-catalog-open-api.yaml).
   Run against a disposable repository and real listener. Configure the client
   for Crab authentication, endpoint and warehouse. Never bypass admission in
   the fixture. Record unsupported harness features separately from failures.
3. Compare `GET /v1/config` under `/api/iceberg` with reachable handlers and
   actual client calls. Cover pagination across branch movement, namespace
   properties, staged creates, registration, views by dialect, credential
   refresh, rename, drop, transactions and error bodies. Never advertise an
   optional endpoint until its contract passes. Document the managed-location
   restriction and resolve explicit purge requests as described in F.
4. Extend [format fixtures](iceberg-parity.md#format-coverage) with a writer,
   an independent reader and expected values from a seeded source. Capture
   Git head, metadata location, schema and field IDs, snapshot refs, sequence
   numbers, row IDs and delete counts. Compare ordered rows for ordered reads
   and multisets otherwise. Validate the previous tag after every mutation.

| Case | Required assertions |
| --- | --- |
| V2 append, overwrite, MERGE and rollback | Position and equality deletes apply only to eligible rows. Same-key reinsertion survives. Old snapshots retain their recorded schemas. |
| V2 to v3 with active deletes | Race a stale v2 writer, upgrade with named refs and evolved partitions, replace vectors, expire parents. Reject downgrades and unsupported histories without moving the head. |
| V3 rewrite | Preserve live values, partitions, row IDs and last-update sequences. Check shared Puffin ranges, duplicate targets, missing files, defaults, nulls, NaNs and nested field evolution. |
| Physical validity | Test valid lengths with damaged pages, inconsistent row counts, type mismatches and missing IDs. Define which v2 checks require full physical reads and charge them once per verified immutable version. |
| Cross-path publication | Submit the same valid and invalid fixtures through REST, registration, Git push, fast-forward and merge-commit PRs, restore and maintenance. Compare rejection and prior rows. |
| Unsupported features | Test ORC, Avro data, spatial and variant values, nanoseconds, encryption and alternate encodings separately. Record read, write, upgrade and rewrite results independently. |

Start with the workflow pins for Spark 4.0.3 with Iceberg Java 1.11.0,
PyIceberg 0.12.0, DuckDB 1.5.4 and Trino 484. Test the next supported client
version before updating a pin. Exercise the native reader only for its declared
subset. Verify pruning against a full scan with the same snapshot and deletes.

**Exit.** Every advertised operation has a passing case or loses its production
claim. Any wrong row, changed head after rejection, silent data loss or skipped
required case blocks the corresponding release. Keep the evidence matrix with
the build described in G.

## B. Publication and large histories

**Baseline.** The [branch turn](../../../crates/crab-server/src/iceberg/mod.rs)
serializes catalog changes within one process. Each commit can revisit retained
snapshots. The [v2 prefix cache](../../../crates/crab-server/src/iceberg/dependencies/prefix.rs)
still checks provider versions. The v3 verifier needs parent, lineage and delete
context. The current ceiling of 100,000 distinct file references can exclude
a 1 TiB table with 131,072 files of 8 MiB apiece.

**Implementation progress.** Debug events named `Iceberg publication timing`
record elapsed microseconds by phase. Dependency verification runs inside
publication, so their durations overlap. The server rechecks grants after
queueing and before delivering keyed results. It prepares every table update
before starting transaction metadata writes. A failed requirement on the
last of N changed tables avoids up to N − 1 metadata PUTs and their write
markers. [Replay tests](../../../crates/crab-server/src/iceberg/replay_tests.rs)
count zero additional GETs when the Cell chooses the verified local upload
and one GET for a competing result, bounded at 64 MiB. Receipt recovery
still reads and authenticates the saved bytes.

The [transaction recovery case](../../../crates/crab-server/src/server/peer_e2e_tests/iceberg.rs)
interrupts the owner after storage accepts a two-table commit. It checks an
unreadable replay object, retries the same request through both listeners
after another branch update and compares both REST locations with one Git
commit. The two listeners can route to one Cell owner. Separate owners racing
to publish still require dedicated qualification.

The local v2 receipt now spans
checksummed SQLite rows. It cannot authorize deletion or replace a shared
index. Cross-owner preparation, replay reclamation, v3 reuse and larger
reference limits remain open.

The [history tests](../../../crates/crab-server/src/iceberg/tests/preview/index.rs)
retain one manifest, 513 files and a distinct list per snapshot. At 100
and 10,000 snapshots, cold verification and forced rebuilds require one GET
per list plus one manifest GET. Warm verification replaces each GET with a
HEAD. Each path also starts one current inventory listing. The test counts
logical LIST operations, excluding provider pagination and retries. This
measures metadata transfer savings. It does not meet a constant request budget.
A separate in-memory fixture uses multiple manifests and one, two and three
snapshots to verify the current limit. It accepts 100,000 distinct references
and rejects 100,001 and 131,072, including when the cache is warm.

### Commit ordering and retry

1. Instrument time waiting for the turn, owner lookup, validation, storage,
   publication and receipt recovery. Keep the local turn for queueing.
   Require current owner epoch, repository placement, expected head and the
   existing receive lease at publication. Race REST changes against ordinary
   Git pushes, PR merges, maintenance and repository transfer.
2. Move expensive preparation outside the serialized section where safe.
   Bind the result to its base pointer, table UUID, input object versions and
   policy revision. Under current authority recheck all requirements and the
   Git head. Reuse preparation only when those dependencies still match.
   Rebuild on an unrelated branch advance within the current retry budget.
   Return a conflict if the caller's preconditions no longer hold.
3. Preserve [keyed replay](../../../crates/crab-server/src/iceberg/replay.rs)
   and [REST errors](../../../crates/crab-server/src/iceberg/error.rs).
   Recover the saved attempt before rebuilding. Bind the key to the actor,
   operation and request digest. Recheck access before response delivery.
   Distinguish a proven conflict (409), pre-admission overload (503) and
   unknown publication outcome (500). Never retry an ambiguous write as a
   new operation. Include all table edits in one receipt.
4. Bound replay storage. Keep artifacts through the advertised 30-minute
   retry window and all unresolved leases and receipts. Reclaim resolved
   payloads in fenced pages. Preserve the shared file-command ledger's
   reservation semantics. Test delayed delivery, changed bodies, key reuse,
   crash after publication and concurrent recovery by two replicas.

### Incremental verification

1. Add a versioned, paged dependency index alongside the
   [disposable cache](../../../crates/crab-server/src/iceberg/manifest_cache.rs).
   Put shared encodings in `crab-metadata` and path construction in
   `crab-storage` when consumed by both publication and GC. Keep policy in
   the server. Avoid one Cell document per file.
2. Bind each immutable page to repository, placement, table UUID, parser
   version, metadata digest and storage identity. Record snapshot parents,
   manifest descriptors, file identities and sizes, partition specs, statistics,
   delete targets and effective lineage ranges. Include inherited sequence,
   schema and delete context when reusing a projection.
3. Build changed pages under writer admission, verify their digests and
   publish a completed index root keyed by the immutable metadata identity.
   A partial root cannot authorize reuse. Associate it with a Git head only
   after publication is proven. Discard abandoned builds through F.
4. Reuse unchanged subtrees only with proof of continued presence and
   immutability. Define a storage generation that covers every deletion,
   restore and placement change under exclusive Crab control. Enforce that
   control at the provider before relying on it. A cached version alone
   cannot prove a file still exists. For other stores retain fresh version
   checks or bounded inventory. Never skip verification to meet a cost goal.
5. Compare incremental and full verification in shadow mode. Invalidate on
   missing pages, provider changes, ambiguous versions, schema changes
   affecting projection, expired parents or parser upgrades. Rebuild within
   an explicit resource budget or fail with a retryable preparation status
   before admission. Reject malformed data. No unverified success.
6. Stream bounded manifest pages, spill large joins of references to reserved
   scratch and check duplicates across pages. Measure before lifting the
   current limits on manifests, references and 50 MiB metadata. Coordinate
   any format or limit changes with readers, registration, backup and GC.
   Provide warnings ahead of exhaustion and a supported rewrite path.

**Exit.** Compare cold, warm and rebuilt results at 1, 100 and 10,000
snapshots. Exercise 100,000 references, one above and the 131,072-file case.
Require equal decisions after eviction, same-size object replacement, GC,
restore and failover. Extend the [versioned store tests](../../../crates/crab-server/src/iceberg/tests/preview/index.rs).
Enforce the [cost budgets](#request-and-storage-budgets) separately for each
qualified storage mode.

## C. Identity, authorization and audit

**Owners.** [HTTP boundary](../../../crates/crab-server/src/server/http/boundary.rs),
[repository admission](../../../crates/crab-server/src/app.rs),
[S3 delegation](../../../crates/crab-server/src/s3/delegation.rs),
[compute access](../../../crates/crab-server/src/iceberg/query/access.rs)
and [security audit delivery](../../../crates/crab-server/src/server/security_audit.rs).

1. Keep SigV4 account keys. Support OAuth2 bearer access tokens from a trusted
   issuer for the catalog, including service identities for pipelines. Bind
   issuer, audience, expiry, subject, organization and scope using established
   verification libraries. Separate catalog and browser authentication.
   Provision, rotate, suspend and revoke workloads without a personal key.
   Add a delegation path for workloads without a parent S3 key. Preserve the
   existing parent-key revocation check for SigV4 delegation.
2. Store revisioned namespace and table grants in the Repository Cell. Bind
   table grants to UUID, repository ownership epoch and placement. Define
   namespace inheritance and recompute access on move. Require source and
   destination privileges for rename. A same-name replacement receives a
   fresh identity. Provide policy preview and an audit trail for changes.
3. Intersect current repository and organization authority, credential scope
   and object grants. Separate discovery, metadata read, physical read,
   query, append, overwrite, schema change, drop, maintenance and grant
   management. Compute permission alone cannot authorize data access. Inspect
   the proposed snapshot change before granting append-only publication.
4. Apply one decision at every boundary below. Validate permissions again
   before publication, credential refresh, peer recovery and result delivery.
   Resolve policy from trusted state independently of the proposed Git tree.
   Reject a transaction if any affected table fails authorization.

| Boundary | Proof required before enforcement |
| --- | --- |
| REST, views and browser | Filter discovery, history and diffs consistently. Loading a view grants no access to underlying tables. |
| Git push, PR and restore | Inspect old and new pointers, including removals and renames. Require permission on both identities. Branch protection remains mandatory. |
| S3 keys and delegated access | Check table scope on reads, ranges, listing, writes and multipart completion. Prevent broader parent keys from bypassing object policy. |
| SQL, comparison and exports | Check each pinned input, both sides of a diff, background execution, saved results and every download. |
| Maintenance and administration | Persist the initiating identity and recheck authority after transfer, recovery, suspension or policy change. |

**Confidentiality boundary.** Git readers can see committed pointer names
and shared SQL. Physical files may contain logically deleted rows and data
from multiple revisions. A table-prefix grant can expose the entire table
history. State this in policy preview. Keep confidential metadata in separate
repositories when Git readers must not see it.

For row filters or column masking, require a server-only execution path.
Reject raw file access, browser-local preview, direct credentials and external
engines for restricted principals until equivalent enforcement is proven.
Apply filters before aggregates and joins, and masking before delivery.
Test every alternative route and fail closed on unsupported plans. Keep these
policies unavailable until those tests pass. Do not claim fine-grained
isolation for repositories whose readers already hold raw copies.

**Audit.** Use the existing durable outbox pattern. Persist an admitted
operation ID and scope before release of protected data. Record actor,
policy revision, repository, table, revision, outcome, byte counts and receipt
reference. Reconcile interrupted operations to a terminal or explicit unknown
state. Separate denials from successful delivery. Deduplicate by event ID,
bound the backlog and stop audited operations if durability cannot be assured.
Exclude keys, bearer tokens, row values and SQL literals. Keep high-volume
read accounting separate from the administrative audit queue.

**Exit.** Run two independent identities and a service principal through
grant, use, expiry, refresh and revocation. Revoke mid-query, during upload,
before PR merge and between result pages. Repeat on a peer after restart.
Prove no unauthorized delivery, no privilege retained by a recreated table
and a reconciled audit trail after the sink recovers.

## D. Scalable data access

**Owners.** [Table S3 operations](../../../crates/crab-server/src/s3/tables.rs),
[multipart uploads](../../../crates/crab-server/src/s3/multipart.rs),
[scan planning](../../../crates/crab-server/src/iceberg/dependencies/scan/mod.rs)
and [storage contracts](../../../crates/crab-storage/).

### Gateway release

The gateway now streams unordered listings into a sorted page with one
lookahead entry. V2 tokens bind the last emitted key or common prefix to
the repository, ownership epoch, placement, prefix and delimiter. Each
request repeats admission. Full unconditional reads use the GET metadata.
Ranged and conditional reads compare the HEAD and GET responses before
streaming the body.

[Table object listings](../../../crates/crab-server/src/s3/table_listing.rs)
can now exceed 10,000 objects. A large V2 continuation can reuse a
64 MiB sorted window after checking the backing store and writer epochs.
A stable 100,001-object fixture takes two full scans over 101 client
pages. Four concurrent listings per listener and a 120-second deadline
bound admission. An uncached request still scans the entire folder.

1. Bound provider requests per cold page.
   Require ordering by decoded key or an equivalent ordered index.
   The generic store stream promises no ordering. Stopping after the
   first page of provider results could hide keys on subsequent pages.
   Test empty pages, duplicates across boundaries and concurrent changes.
   Keep REST catalog pagination pinned to its Git commit. S3 listings have
   a separate live object contract.
2. Measure the existing 64 read and eight write slots per server. Schedule
   fairly by tenant and repository. Reserve capacity for Git, catalog
   commits, lease renewals and small reads. Bound in-flight bytes, ranges,
   retry time, staging disk and admission wait. Distinguish queue pressure
   from owner loss in telemetry.
3. Stream conditional ranges with object identity checks. Preserve the
   [create-only upload contract](iceberg-tables.md#table-storage) across
   multipart completion, disconnect and identical retry. Keep the 5 GiB
   limit until a new promotion path passes integrity and recovery tests.
4. Run 64 concurrent readers and 16 uploaders, including slow clients and
   cancellation. Check decoded checksums, staging cleanup and Git latency.
   Verify listing 100,001 keys through bounded pages without skipping a
   permitted key or disclosing a sibling.

### Direct reads

The current `s3://<repository-id>--tables/<table-uuid>` addresses denote
virtual buckets. A provider credential cannot make those addresses resolve
to the underlying storage layout.

1. Prototype one provider-backed placement for **new** tables. Require a
   stable engine-readable URI and exclusive Crab authority over writes and
   deletion. Map metadata, manifests and data paths consistently. Extend the
   location validator, reader, GC and backup tools together. Keep existing
   virtual locations readable through the gateway.
2. Try a scoped read-only provider session or remote signing with a client
   that supports the chosen addressing model. Grant the minimum object set
   and lifetime. Record issuance and a reader lease before returning access.
   Bind refresh to current grants. Protect files through credential expiry,
   clock skew and admitted transfers. Use gateway access when immediate
   revocation, per-request audit or hard egress limits are required.
3. Prove that a second engine reads identical current and tagged rows,
   including after transfer and restore. Exercise expiry and denied refresh.
   Compare provider logs to issued sessions and measured bytes. A client
   that cannot preserve these semantics stays on the gateway.
4. For existing tables, require an explicit copy and validated path rewrite
   before migration. Preserve original locations for historical refs.
   Stop new issuance on rollback and drain grants before changing placement.
   Never rewrite an immutable metadata object in place.

**Exit.** Measure the same physical 100 GiB and 1 TiB scans via gateway
and direct reads. Report client, server and provider bytes independently.
For direct reads require zero data payload bytes through Crab, complete
authorization and retention evidence, and a tested way to halt new grants.
All uploads still pass through Crab.

## E. Native table maintenance

**Owners.** [Scheduler](../../../crates/crab-server/src/iceberg/maintenance/mod.rs),
[durable jobs](../../../crates/crab-server/src/cells/repository/iceberg_maintenance.rs),
[compactor](../../../crates/crab-server/src/iceberg/maintenance/compact.rs)
and [publication](../../../crates/crab-server/src/iceberg/commit.rs).

A scheduled run can compact four groups of up to 128 files and 128 MiB
each in one table. The job processes groups sequentially and publishes a
single v2 replacement. Catalog snapshot commits enqueue per-table work
on the configured branch. Each table becomes due ten minutes after its
first notification. A full four-group rewrite queues another turn if a
pair of untouched files still fits. Daily reconciliation rotates its
starting table and covers missed notifications and Git changes within
the 256-table and 256-namespace limits.

The planner considers 4,096 live files. A 10 MiB file every minute adds
1,440 files and 14.06 GiB per day. Ten such files fit in one group at
the first deadline. Qualify sustained throughput under queue contention,
the 120-second execution deadline and competing reads.

### Schedule work per table

1. Extend the existing policy with per-table overrides for minimum small-file
   count, target bytes, delete density, snapshot retention, maximum delay and
   resource budget. Begin with a 256 MiB target and test 64–512 MiB. Use a
   publication outbox and bounded reconciliation cursor. Today a crash
   between Git publication and the Cell command can lose a notification.
   Do not scan every repository's manifests on a timer.
2. Page discovery from a pinned root. Coalesce work by repository, branch,
   table UUID and policy revision. Persist the base head, snapshot, partition
   group, input digest, due time, actor, lease generation, attempt, output
   inventory and publication key. Recover missed notifications from the
   last confirmed publication. Avoid requeueing an already optimized group.
3. Fairly interleave tenants and tables. Limit bytes, CPU, storage requests
   and scratch per job. Checkpoint at group boundaries. Keep SQL recovery
   running even when no maintenance policy is enabled. The current scheduler
   drives both. Exercise that dependency during owner replacement.

```text
due → leased → planned → staged → verified → publishing → settled
                  │                         │
                  └─ stale → replan         └─ unknown → receipt lookup
```

Cancellation before publication fences the attempt and transfers staged
outputs to cleanup. Once publication may have started, resolve its receipt
before reporting cancellation or scheduling another attempt.

### Expand the native rewrite in increments

| Change | Implementation and proof |
| --- | --- |
| Multiple v2 groups | Qualify the four-group path with owner loss, conflicting appends and large inputs. Page discovery and drain a backlog larger than 256 tables. |
| Partitioned and sorted Parquet | Group by spec ID and partition tuple. Respect field IDs, defaults, transforms and sort order. Reserve spill for sorting. Recompute file statistics and verify pruning against a full scan. |
| Delete-aware v2 | Apply position and equality deletes with the shared reader. Preserve deletes still needed by untouched files. Verify same-sequence inserts and shared delete targets. |
| V3 Parquet | Materialize live values with effective row IDs and update sequences. Apply vectors and carried v2 deletes. Verify the replacement edge with the existing lineage verifier before publication. |
| Manifest maintenance | Rewrite fragmented manifests separately. Preserve file membership, partition summaries and inheritance. Bound metadata growth and measure the change in planning requests. |
| Expiration | Preserve current snapshots, named refs and longer retention policies. Publish metadata through Git. Pass physical reclamation to F. |

For each group, revalidate the exact input set, applicable deletes and
current branch policy at publication. Discard a stale plan and replan.
Use a maintenance PR when branch rules require review. Never bypass rules.
The [Spark job](../../../crates/crab-server/deploy/iceberg_jobs.py) supplies
an independent rewrite reference and an explicit operator option for formats
outside native coverage. Qualify the supported native path without Spark
running as an operational dependency.

**Exit.** Sustain the one-file-per-minute workload for 24 hours alongside
queries and conflicting appends. Require bounded backlog, at least 95% of
eligible input bytes processed within one hour, no starvation and equal
live rows in two engines. Exclude unfinished groups below threshold from
the latency denominator and report their age and bytes. Kill the owner after
staging and after publication. Require one terminal history entry, no second
replacement and an unchanged tagged result. Expose pending bytes, oldest
eligible work, skipped reasons, cost, retry and cancellation in Tables.

## F. Retention and garbage collection

**Owners.** [Repository GC](../../../crates/crab-cli/src/cmd/gc/iceberg.rs),
[repository write markers](../../../crates/crab-server/src/repository/mod.rs),
[reader pins](../../../crates/crab-server/src/iceberg/snapshot.rs)
and [managed history retirement](../../../crates/crab-server/docs/billing.md#retire-managed-repository-history).

Repository GC now reports six pre-sweep byte categories in text and
structured output. History totals count an eligible object once even
when several roots pin it. Two additional counters distinguish reader
deferrals and bytes eligible after planning. The full walk owns marking. A sweep with
eligible table objects rechecks the exclusive lease before each batch.
See [maintenance and GC](iceberg-tables.md#maintenance-and-cleanup) for the data path.

1. Separate expiration of table snapshots, retirement of restore checkpoints,
   removal of Git history and physical deletion. Show retained bytes by root
   and distinct object identity. Explain shared bytes separately. Expiring
   checkpoints does not remove ancestors reachable from a live Git ref.
   Default to preserving all reachable history.
2. Build an incremental mark set over the exact fenced capture. Include
   branches, tags, internal refs, Git ancestors, restore roots, views,
   metadata logs, named Iceberg refs, manifest lists, data, deletes and
   statistics. Include legal holds, writer reservations, staged jobs and
   reader claims. An incomplete traversal or unknown version stops deletion.
   Compare the index with the canonical full walk before any destructive use.
3. Replace the table-wide inactivity requirement for upgraded writers with
   durable per-upload or per-object protection. Register before promotion,
   refresh multipart and identical retries, and retain protection after
   completion through publication or abandonment. Use provider time and at
   least the existing three-day grace plus its safety margin, or the longer
   configured grace. Keep the table-wide guard until every writer participates
   and previous protections have drained. Unmarked objects stay protected.
4. Under exclusive repository admission, recheck root digest, placement,
   reader and writer fences, grace and exact candidate identity. Persist
   intent before each bounded delete batch. Reconcile ambiguous responses
   by identity under fresh admission. Stop on a changed fence. Release
   billing capacity only after absence is confirmed. Keep shared Xet objects
   outside this table collector.
5. Provide a dry run listing why files remain and how much is reclaimable.
   Keep ordinary drop as pointer removal. Preserve the explicit 400 response
   to `purgeRequested=true` until retirement is supported. Qualify the
   behavior change with upgrade tests and the full client matrix.
   Require an administrator to approve a separate audited retirement plan
   bound to an exact root. Block on retained references, holds
   or unknown backup retention. Never silently rewrite Git history.
6. For opt-in history windows, first show which commits, restores and tags
   would lose access. Require explicit retirement of every affected root
   through its owner. Recalculate reachability after approval. Track retained
   provider versions and backup copies separately from live objects. Report
   physical purge complete only with evidence for all covered copies.

**Exit.** Seed a continuously written table with aged abandoned uploads,
a tag, an active query, a partially completed multipart write, a legal hold,
a restore checkpoint and a failed rewrite. Race collection with re-use,
restore and owner loss. Require zero reachable or protected deletions,
eventual removal of every eligible orphan and exact tagged rows after a
fresh restore. Run only repository-scoped fixtures in isolated storage.

## G. Cloud reliability and recovery

**Owners.** [Two-owner fixture](../../../crates/crab-server/src/server/peer_e2e_tests/iceberg.rs),
[physical scans](../../../crates/crab-server/src/iceberg/tests/preview/scale.rs),
[Cellar runtime](../../../crates/crab-server/CELLAR.md) and
[backup fixture](../../../crates/crab-server/tests/project_root_backup.py).

A recorded local 102.45 GiB scan used 13,600 ranges. The
[mixed RustFS trial](iceberg-scale-qualification.md#fleet-durability-on-local-rustfs)
also recorded failed lease renewals on an earlier runtime. Rerun on the
release candidate. A checksum alone gives no availability guarantee.

1. Keep deterministic local tests for every change. Run the pinned engines
   and multi-process recovery on isolated RustFS. Add a release-build job
   on real S3 with separate hosts, production TLS, a versioned bucket and
   independent capacity for control operations. Test unversioned storage
   separately. Repeat the full matrix on GCS and Azure before advertising
   those placements. Reuse the S3 client contract against each gateway.
2. Capture queue, storage, verification, owner lookup, lease renewal,
   publication and delivery timings. Track retries, conflicts, ambiguous
   outcomes, fencing, memory, spill, backlog age, orphan bytes and admission
   failures by bounded reason. Keep repository and actor IDs out of metric
   labels. Link restricted traces to receipts by request ID.
3. Reserve control-plane capacity under scan load. Test delayed responses,
   throttling, exhausted disk, stalled peers and owner death at each
   transition. A fenced worker must stop publishing and delivering results.
   Drain query pins, staged bytes, leases and permits on every terminal path.
4. Restore a consistent full root to isolated storage with fresh Cell and
   manifest caches. Include outstanding receipts, policy, audit, maintenance
   and billing state. Fence the previous deployment before granting write
   authority. Rebuild derived indexes and compare branch and tag rows,
   schema, refs, object inventory and scoped access before reopening.

### Proposed acceptance workloads

Use fixed seeds and report each cold and warm run separately. Baseline
against the same deployment with Git traffic alone and the same Iceberg
workload without maintenance. Record sample size, p50, p95, p99, failures
and timeouts. Never omit unsuccessful requests from availability.

| Workload | Proposed pass condition |
| --- | --- |
| Load one table and append one 10 MiB file | Across 1,000 operations, warm p95 load under 200 ms and catalog commit under 2 s after upload, in-region. Report cold start and upload latency separately. |
| Concurrent writers | Run 1, 8, 16 and 32 against one table and independent tables on one branch. At 16 require eventual completion with bounded retries or a demonstrated semantic conflict. At 32 allow explicit overload. No lost or duplicate changes. |
| Queries and ingestion | Scan 100 GiB and 1 TiB of physically distinct files, then repeat with small files, skew and deletes. Validate actual decoded rows and selected bytes. Separate external engine runs from eligible native plans. |
| Mixed load | Run for 24 hours with Git, 64 range readers, 16 uploaders, catalog writes, native queries, compaction and GC. Target at least 99.9% success for in-budget requests and at most 10% Git p95 regression. Report injected outages separately. |
| Owner loss | Stop the owner before and after each durable transition, including lost upload and commit replies. Target recovery within 120 s on a healthy peer with zero lost acknowledged commits and no partial transactions. |
| Disaster recovery | Restore a 1 TiB fixture to a clean deployment. Target recovery within four hours and at most 15 minutes of backup lag. Demonstrate the capture cadence and measure actual loss relative to the last verified backup. |

These are engineering gates for a specified deployment. If a budget fails,
change the design or narrow the published workload explicitly. Do not infer
multi-region failover from local owner replacement.

### Request and storage budgets

Count attempts at the provider, including range GETs, pagination, multipart
parts, copies and retries. Record bytes transferred, staged, retained and
reclaimed. Use [request fixtures](../../../crates/crab-server/src/tests/requests.rs)
for regressions and provider counters for reconciliation. The examples below
isolate table I/O. Report Git, Cell, GC fences, accounting, audit and retry
overhead separately and include them in total cost.

| Action | Baseline or proposed budget before retries |
| --- | --- |
| Known pointer load | One metadata GET up to 50 MiB. No listing, manifest or data read. Track metadata bytes against history depth. |
| Single append | A new data file, manifest, list and metadata require four logical object creations. Count staging and promotion separately. For a proven unchanged prefix, target zero old data GETs, zero table LISTs and at most eight extra index page reads independent of file count in the tested range. |
| Publication without reusable proof | Today 31 remaining files can cost 31 HEADs. At 32 the verifier streams a table prefix. A 100,000-key prefix at 1,000 keys per page can require 100 LISTs plus metadata reads. Measure and qualify this mode separately. |
| External full scan | At 256 MiB per file, two footer probes and 16 data ranges per file give 7,200 GETs for 100 GiB or 73,728 for 1 TiB. Measure actual engine requests, overlapping ranges and deletes. No PUT or DELETE for the scan itself. |
| Compaction | Combining 32 files of 8 MiB reads 256 MiB of input and writes roughly 256 MiB at similar compression. Budget one whole GET per input if streamed, one logical data PUT plus manifests and metadata. Count verification reads and actual multipart calls. Retain both generations until F permits deletion. |
| GC | Budget one inventory LIST per provider page on full reconciliation. In steady state page only changed roots and candidates. Count rechecks, marker PUTs, actual DELETE batches and confirmation reads. A dry run deletes nothing. |
| Idle scheduling | Current ten-second loop considers up to eight repositories per tick, up to 69,120 repository checks per replica per day before work time. Measure Cell I/O separately. Target zero idle table-object requests with no due jobs. |

At one commit per minute, 1,440 metadata files averaging 1 MiB add about
1.41 GiB daily before replication, even if most data files are shared.
Measure this growth over the entire trial. For each provider sum request
counts times regional unit prices, transferred bytes by network path,
byte-hours by storage class, worker time and scratch. Divide by successful
commits, jobs and scanned GiB. Keep failed attempts in the numerator.
Require a budget and an owner for each regression before promotion.

### Release evidence

Save one machine-readable report per build, provider and engine combination.
Include source SHA, binary digest, Cellar and client versions, storage mode,
hardware, network, workload seed, input distribution, expected and observed
row digests, request counts, latency distributions, recovery timelines,
cleanup results and every skip reason. Strip credentials and row contents.
Validate report completeness in CI. A missing, cancelled, stale or mismatched
report cannot satisfy a release gate.

## H. Managed billing and capacity

The [billing pilot](../../../crates/crab-server/docs/billing.md) currently
excludes the [catalog](../../../crates/crab-server/src/server/http/mod.rs),
[browser APIs](../../../crates/crab-server/src/api/mod.rs) and
[table buckets](../../../crates/crab-server/src/s3/mod.rs). Preserve all
three exclusions during development. Replay synthetic or isolated deployment
events into a shadow ledger before admitting customer traffic.

1. Extend [capacity](../../../crates/crab-server/src/billing/capacity.rs)
   and [upload reservations](../../../crates/crab-server/src/billing/uploads/)
   to cover table objects and multipart staging. Resolve payer, placement,
   ownership epoch, operation ID and immutable object identity before writes.
   Reserve before promotion. If a commit fails, retain the orphan charge
   classification and capacity reservation until cleanup proves absence.
2. Project physical storage intervals from upload, maintenance, transfer,
   restore and GC receipts. Count each physical version once across refs.
   Track current, historical, staging, orphan and private job bytes separately.
   A snapshot expiration or pointer drop cannot release capacity. Reconcile
   transfer boundaries against both payers before changing custody.
3. Extend [delivery coverage](../../../crates/crab-server/src/billing/delivery_coverage.rs)
   to gateway ranges, multipart responses, browser downloads, exports and
   peer forwarding. Attribute user egress once at the delivery boundary.
   Record internal reads separately. Disable direct delivery where provider
   records cannot prove the required attribution or enforce reservations.
4. Meter query and maintenance attempts by job, actor and payer. Capture
   worker time, bytes read, spill, temporary results, storage operations and
   retries. Separate measured infrastructure cost from the customer tariff.
   Publish retry, cancellation and orphan charging rules before collection.
   Replaying an event must never create a second charge.
5. Add table storage and delivery coverage to deployment enrollment, month
   close and ledger restore. Reconcile every opening inventory, ordered
   change and final balance against independent provider evidence.
   Hold collection on missing, ambiguous or duplicated intervals. Exercise
   the existing [test billing workflow](../../../crates/crab-server/docs/billing.md#verify-against-stripe-test-mode).
6. Once certified, replace the three blanket exclusions with one consistent
   deployment eligibility decision applied at each existing boundary and
   background worker. Include peer dispatch and delegated access. Stop new
   admissions on loss of coverage while continuing reconciliation, cleanup
   and recovery of admitted operations.

**Exit.** Run two payers through upload retries, failed commits, tagged
compaction, abandoned multipart, interrupted delivery, transfer, GC, month
close and restore. Require zero unreconciled billable bytes, no duplicate
charges, no quota release before proof and no uncovered enabled route.
Repeat with the billing service unavailable. Preserve normal non-billing
behavior and current pilot exclusions outside the qualified cohort.

## Upgrade and rollout

1. **Prepare.** Inventory tagged deployments, table locations, outstanding
   uploads, replay records, grants and protected refs. Rehearse from
   `v2.0.0-alpha.4` and the oldest supported table-bearing tag. Back up
   the entire root and demonstrate restore. Follow the
   [Cellar preparation model](../../../crates/crab-server/CELLAR.md).
   Add explicit, resumable preparation for new Cell records and indexes.
   Keep preparation out of the request path.
2. **Shadow.** Compare new verification, policy, GC candidates and usage
   with existing outcomes on identical pinned inputs. Backfill in bounded
   pages and replay concurrent changes through a known watermark. Persist
   differences and resolve them before cutover. Never issue new grants,
   remove objects or collect charges in shadow mode.
3. **Fence mixed versions.** Confirm every server, CLI collector and
   maintenance writer understands the new protection records. Block stale
   writers and old destructive collectors before activating the new format.
   Keep existing pointer locations, keys and Git history readable.
4. **Canary.** Start with one disposable repository, then one opted-in
   organization. Enable verified reads, writes, native rewrites, collection
   and finally managed enrollment in that order. Repeat G for each new
   provider or access mode. Publish limits, migration instructions and
   incident recovery procedures with the exact release evidence.
5. **Roll back safely.** Stop affected admissions, freeze collection and
   billing, drain or fence writers and outstanding grants, then reconcile
   receipts. Disable derived index reuse and return to bounded verification
   when supported. Never restore an older binary that ignores active grants,
   policy or protection records. After incompatible state changes use a
   forward repair or coordinated restore with a verified recovery point.

| Stop condition | Immediate response | Resume only after |
| --- | --- | --- |
| Wrong row, unexpected ref or duplicate publication | Freeze affected writes and maintenance. Preserve receipts and object versions. | Independent reader and full verifier agree on the repaired head and retained refs. |
| Missing dependency or inconsistent reachability | Stop collection and physical retirement. Retain claims and restore evidence. | Full traversal agrees with the rebuilt index and all protected reads pass. |
| Access or audit discrepancy | Stop affected delivery and delegation. Revoke grants and drain outstanding provider sessions. | Access tests and audit reconciliation pass. |
| Lease or admission instability | Shed bulk work and pause rewrites. Preserve capacity for control and recovery. | Owner replacement and mixed-load gates pass again. |
| Usage discrepancy | Hold enrollment, new chargeable work and collection. Keep recovery running. | Capacity and delivery ledgers reconcile to independent evidence. |

## First implementation checks

Run from the repository root after the [host build checks](../../../AGENTS.md#rust-builds-across-worktrees).
These commands exercise existing focused coverage. They do not run the
ignored release qualifications.

```sh
npm ci --prefix packages/ui
npm run build --prefix packages/ui
cargo check -p crab-server --locked
cargo nextest run -p crab-server --locked --lib iceberg::tests::transactions_land_every_table_or_none
cargo nextest run -p crab-server --locked --lib iceberg::tests::preview::index
cargo nextest run -p crab-server --locked --lib cells::repository::iceberg_query
```

Then run the [engine and recovery workflow](../../../.github/workflows/architecture.yml)
on the candidate and the [physical scan trials](iceberg-scale-qualification.md#repeat-locally).
Record expected and actual results in the release report. The first milestone
is a reproducible commit, conflict, replay and restore across two real server
processes with independently verified rows. Keep unsupported combinations
visible in the published matrix.
