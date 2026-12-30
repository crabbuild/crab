# Iceberg tables on Crab repositories

Status: preview. [Preview status](#preview-status) lists the current server
and repository UI features.

Crab Server can serve Apache Iceberg tables from its repositories. Engines use
the standard Iceberg REST catalog and Crab's S3 interface, and each catalog
commit is a Git commit.

A branch therefore isolates table writes, a pull
request promotes tables together with the code that produced them, and a tag
reproduces both. This document records the design, the reasons for each
decision, and the delivery milestones.
It builds on
[multi-tenant S3 access](crab-server-s3.md).

## Preview status

The preview serves one workflow: an engine creates a table on a branch,
appends to it, and reads any snapshot, and every catalog change is a Git
commit on that branch. It needs `[s3]`; without it the catalog answers 404.

It is not for production data. See the [parity assessment](iceberg-parity.md)
for engine coverage, operational limits, and proposed release criteria.
The [native SQL preview](iceberg-query.md#native-worker-preview) runs bounded
joins at one Git commit in a separate DataFusion process.

It requires a
signed-in repository admin or direct member with a compute grant and current
table access. The server launches its own executable
as the worker.

What runs:

- **Table storage** (`crates/crab-server/src/s3/tables.rs`). The bucket
  `<repository id>--tables` on the S3 listener holds keys
  `<table uuid>/<path>`, stored at `StoreLayout::table_path`. Writes of up to
  5 GiB are create-only, in one request or a multipart upload. Large files
  stream through bounded disk staging and are verified before conditional
  promotion. An identical retry succeeds and different bytes answer 412. Reads
  support ranges and conditions, and `ListObjectsV2` lists keys. Deletes and
  copies are refused. Writes need a write-scoped key with write access to a
  repository that is neither archived nor a mirror.
- **Catalog** (`crates/crab-server/src/iceberg/`). The REST routes under
  `/api/iceberg/v1` on the public listener, signed with SigV4 and an S3 access
  key (`crates/crab-server/src/auth/s3_keys/sigv4/`): configuration,
  paginated namespace, table, and view listings, namespace properties, table
  creation and registration, SQL views, multi-table transactions, and
  table-scoped S3 credential vending.
- **Commits.** Each change publishes one Git commit on the warehouse branch
  through native publication, so a protected branch refuses it as it refuses
  a push. Tags and commit IDs are read-only warehouses. A requirement that
  fails answers 409. A commit without an idempotency key can rebuild on a new
  head, up to four times. With an `Idempotency-Key`, a Repository Cell records
  the exact attempt and the native publication receipt settles its outcome
  across replica restarts. Keyed catalog publication leases expire after
  six seconds without renewal. A live publisher renews every two seconds.
  A continuously held lease can require 30 renewals per minute, up from
  12 with a 15-second lease. A short publication that
  finishes before the first renewal incurs no renewal requests.
- **Publication validation.** Git pushes, pull request merges, and catalog
  changes share a guard over `.iceberg` pointers. It verifies that metadata,
  manifest lists, manifests, live data and delete files, and statistics belong
  to the target table and exist at the declared sizes where available.
- **Metadata rules** (`crates/crab-server/src/iceberg/metadata/`). The default
  table format is v2. V3 accepts row lineage, deletion vector references,
  schema defaults, and wrapped encryption key metadata. Managed tables
  require `gc.enabled=false`.
- **Repository UI.** The Tables tab browses namespaces and tables in bounded
  pages at the selected Git revision and shows catalog connection settings.
  Continuation cursors retain the first page's commit. Links on later pages
  open the pinned revision, and returning to the first page refreshes the
  branch. Opening a table reads its pointer without listing its siblings.
  On a branch, signed-in writers can
  create namespaces and tables, rename tables within their namespace, and drop
  table pointers. The browser submits the displayed commit as a precondition
  and retries recover through the native publication receipt. A table pointer
  in a pull request shows schema and snapshot changes between its two revisions.
  Select a retained snapshot to compare writer-reported file counts, physical
  records, delete counts and bytes against the current snapshot. Missing
  totals remain unknown. Enter a monthly USD rate per GiB for an estimate
  covering that snapshot alone. Shared files, history, requests and storage
  tiers affect actual charges. Writers on a branch can confirm a restore
  to move the Iceberg main ref in a new Git commit. The schema, named refs,
  retention policy and next row ID survive. The displayed branch head is
  required and a retry with the same request ID recovers the original result.
  **SQL** runs server queries against the displayed Git commit and returns
  bounded Arrow results and per-input scan metrics. **Preview** offers a
  compute-authorized server sample of up to 100 rows and a separate local
  preview under **Open rows and SQL**. Both use the current schema by default.
  **History** orders retained snapshots by descending timestamp, sequence and
  ID. Select an ID to pin the Git commit and query its recorded schema.
  Table detail returns up to 50 snapshots. The first response also includes
  `snapshot_context` for the selected and current snapshots when outside that
  page, including after restore. A positive `snapshot_offset` requires a full
  Git commit and a table. Continuations omit schema contents and comparison
  context. An out-of-range offset returns 400. Each additional page costs one
  pinned detail read, including one table metadata GET (up to 50 MiB before
  retries), with no sibling listing, manifest or data file reads.
  The table detail and rows endpoints accept an optional decimal `snapshot`
  ID. IDs stay strings in the
  browser to preserve all 64 bits. A missing snapshot returns 404. Only a
  snapshot without a recorded schema ID uses the current schema during time
  travel, following [Iceberg Java](https://github.com/apache/iceberg/blob/main/core/src/main/java/org/apache/iceberg/util/SnapshotUtil.java#L336-L351).
  For local preview the server resolves live files and the browser runs read-only
  DuckDB SQL against them, without exposing object credentials. The browser
  supports flat v2 and v3 Parquet schemas with boolean, integer, long, float,
  double, and string columns. It projects by Iceberg field ID across adds,
  drops, reorders, renames, and compatible integer or float promotions. A
  field missing from an older file uses its initial default. A stored null
  stays null. [Spark](https://github.com/apache/iceberg/blob/main/spark/v4.0/spark/src/main/java/org/apache/iceberg/spark/SparkTypeToType.java)
  can assign field ID zero. An absent Parquet field ID is never treated as zero.
  The server resolves equality deletes, legacy position files and v3 vectors
  to file-local positions against the pinned snapshot. DuckDB removes those
  positions before running the query. The browser receives physical files,
  including deleted rows. This feature requires repository read access and
  does not enforce row-level permissions. Encrypted manifests, unsupported
  projections or incompatible schemas need an external engine.
  The complete snapshot must fit within 64 manifests, 64 live file entries,
  16 MiB of stored data and deletes (counting the referenced ranges of Puffin
  files), 32 MiB of uncompressed Parquet data, 128 columns, 100,000 physical
  data rows and 100,000 delete records. Each vector is limited to 1 MiB.
  The server also bounds manifest decoding. SQL results are
  capped at 1,000 rows.
- **Maintenance.** Administrators can schedule daily snapshot expiration and
  bounded v2 Parquet compaction on a selected branch or the repository default.
  The Tables tab shows policy, run status, and recent results. Repository GC
  collects eligible orphans while retaining files reachable from Git history
  and restore checkpoints. See [Maintenance and cleanup](#maintenance-and-cleanup).

Not yet:

- Repository-wide FIFO ordering for append waiters. Each server queues its
  own waiters. The Repository Cell arbitrates the active turn per table and branch.
- Scheduled native rewrites of partitioned, sorted, delete-bearing or v3
  tables. Use the [Spark operator job](#spark-operator-jobs) for these.
- History retention windows, administrative purge and incremental GC indexing.
- Durable request auditing and maintenance cost attribution.
- Full v3 engine qualification, encrypted manifest publication, OAuth2, and
  the S3 Tables control plane.

`crates/crab-server/src/iceberg/tests/mod.rs` covers the catalog through real
listeners. `crates/crab-server/tests/demo_iceberg.py` runs the workflow with
PyIceberg against a running server. The [Iceberg CI job](../../../.github/workflows/architecture.yml)
runs the pinned Spark, PyIceberg, DuckDB and Trino suite with RustFS. It
reports catalog, Java compatibility, transaction recovery, engine,
coordinator loss, lifecycle, compaction, repository GC and index checks
separately. GCS and Azure require their own provider runs.

The [catalog probe](../../../crates/crab-server/tests/qualify_iceberg.py)
checks each advertised method, path and response status against Apache
Iceberg 1.11.0. It checks selected response bodies, pagination across a Git
update, staged and two-table retries, transaction conflicts and purge refusal.
It compares PyIceberg appends with DuckDB rows and the Git pointer read
through S3. It checks the earlier Iceberg tag after re-registration.
A separate Java REST Compatibility Kit case runs 16 catalog and four view
tests on disposable branches. Full compatibility remains open. For example, Apache’s
`testLoadTable` requests an external location and `renameView` selects a
mixed-case name. Crab rejects both under its location and naming rules.

## Spark operator jobs

Submit [iceberg_jobs.py](../../../crates/crab-server/deploy/iceberg_jobs.py)
from a trusted operator environment with Spark 4.0.3 and both Iceberg
1.11.0 jars (`iceberg-spark-runtime-4.0_2.13` and `iceberg-aws-bundle`).
Give the isolated driver and executors access to the Crab account's S3
credentials using the AWS SDK credential chain. Keep secrets out of command
arguments. The server and S3 origins must be reachable from the cluster.

```sh
spark-submit --jars "$ICEBERG_JARS" crates/crab-server/deploy/iceberg_jobs.py \
  --server "$CRAB_ORIGIN" --storage "$CRAB_S3" --warehouse team/private/dev \
  compact analytics.sales --sort id --target-mib 256

spark-submit --jars "$ICEBERG_JARS" crates/crab-server/deploy/iceberg_jobs.py \
  --server "$CRAB_ORIGIN" --storage "$CRAB_S3" --warehouse team/private/dev \
  sql report.sql --explain
```

### Operator quality checks

Use a trusted SQL file that returns one row per violation, for example
`SELECT id FROM crab.analytics.sales WHERE id IS NULL`. The checker requests
a single constant if a violation exists. A scheduled runner can collect
the JSON status, SQL digest and elapsed milliseconds from stdout.

Exit 0
means pass, 2 indicates a violation on a completed check, and an engine
exception fails the job. Command-line errors also exit 2, so require the
JSON status. Keep SQL and exception logs restricted to operators.

```sh
spark-submit --jars "$ICEBERG_JARS" crates/crab-server/deploy/iceberg_jobs.py \
  --server "$CRAB_ORIGIN" --storage "$CRAB_S3" --warehouse team/private/dev \
  check violations.sql

python3 crates/crab-server/deploy/iceberg_jobs.py trino-check violations.sql \
  --coordinator "$TRINO_ORIGIN" --user "$TRINO_USER" --catalog crab
```

Trino uses the coordinator's preconfigured Crab catalog. Install the
workflow's Trino client and provide `TRINO_JWT` from the operator's secret
store. Use a read-only identity and HTTPS. Schedule these commands in an
external scheduler with concurrency one, a timeout and a scan budget.

Even a one-row violation check may read the full selected snapshot.
Crab does not install a timer or run operator jobs with browser credentials.

### Rewrite options

The [rewrite procedure](https://iceberg.apache.org/docs/latest/spark-procedures/#rewrite_data_files)
groups files by partition and applies deletes through Iceberg. Specify
`--sort` repeatedly for ascending top-level keys or omit it for bin packing.
The 64–512 MiB target defaults to 512 MiB. Actual files may be smaller.
Use `--rewrite-all` to include files already within size thresholds. Partial
progress is disabled. On a conflict, inspect the new snapshot before retrying.

Use fully qualified names such as `crab.analytics.sales` in one trusted SQL
statement. Omit `--explain` to execute and display up to 1,000 rows. The
operator controls Spark resources and cancellation. SQL executes with the
operator's privileges and can change data.

Never route untrusted browser SQL
to this entry point. For large scans review Iceberg's
[planning options](https://iceberg.apache.org/docs/latest/configuration/)
and compare selected file counts with an unfiltered scan at the same snapshot.

To schedule both data and delete manifest planning on a Spark cluster, pass
`--conf spark.sql.iceberg.data-planning-mode=distributed` and
`--conf spark.sql.iceberg.delete-planning-mode=distributed` to `spark-submit`
before the job path. Iceberg 1.11.0 selects local planning for driver result
limits below 256 MiB. Pin the input with `VERSION AS OF` for reproducible
scans across branch updates. Spark owns task assignment and retries.

Use the [native query fixture](iceberg-query.md#reproducing-the-integrated-check)
on a fresh disposable server, replacing `native-query` with `distributed-query`.
This starts two local executor JVMs with one core each and checks actual
executor IDs in the scan stage.

The fixture reads 16 partitions at the
snapshot after a v3 delete and excludes an insert made after that snapshot.
It exercises the operator path. The separate
[native check](iceberg-query.md#native-distributed-execution) exercises
DataFusion on up to 16 Crab replicas for additive scalar scans and up to four for exchanges.
The engine gate exercises a one-partition selection across 34 files, a
delete-bearing rewrite with stable row identity and a nested decimal join.
For spatial values the gate uses [Iceberg's Avro mapping](https://iceberg.apache.org/spec/#avro)
to check geometry and geography WKB bytes through Java file planning.

Spark SQL support for these types and spatial predicate evaluation remain open.

Admitted catalog mutations, maintenance, credential issuance, REST table loads
and browser previews emit structured `crab_server::iceberg::audit` events.
These carry the repository, operation, result and, where available, a
repository-scoped actor digest and table UUID. A successful request can be
a replay. Use Git history to count publications. These operational logs
exclude direct S3 reads and requests denied before admission.

## Decisions

These are proposed. Three need explicit approval before work starts: the data
path, the metadata engine dependency, and the rule changes listed under
[Contracts this design changes](#contracts-this-design-changes).

| Decision | Choice | Reason |
| --- | --- | --- |
| Published state | The repository's Git ref is the only record of a published table version. One catalog commit publishes one Git commit. | Rulesets, protected branches, archive state, attribution, and webhooks apply as they do to a push. A tag pins code and tables together. |
| Table files | Immutable objects in per-repository table storage, outside Git trees. Git holds one small pointer file per table. | Iceberg metadata stores absolute file locations, so a file's address must survive branches, renames, and transfers. Iceberg manifests already index data files, so Git trees need not grow with them. |
| Data path | Engines read and write table files through Crab's S3 listener at a virtual address. Crab issues no credentials or signed URLs for the backing object store. | The address can survive storage moves and lets an engine use one S3 key for tables. Each backing provider needs its own qualification. Every table byte passes through Crab Server, and every manifest records the virtual address. |
| Catalog API | The Iceberg REST catalog at `/api/iceberg` on the server's public listener. | Spark, Trino, PyIceberg, and DuckDB all use it. S3 Tables and lakeFS both expose it. |
| Credentials | An account S3 access key signs catalog requests. Engines can request temporary credentials for one table on Crab's S3 listener. | Each delegated request still uses the account's current membership, S3 policy, and key scope. |
| Addressing | `warehouse = <owner>/<repository>/<ref>`, with the ref written as in Git. Tags and commit IDs are read-only warehouses. | One catalog names one version of the repository, as a checkout does. |
| Concurrency | Iceberg requirements are checked per table. The owning replica runs catalog commits to one branch in order, and the branch moves by compare-and-swap. | Writers to different tables on one branch neither conflict nor starve each other. A stale commit to the same table fails with 409, and the client retries. |
| Recovery | The Iceberg `Idempotency-Key` header, backed by a Repository Cell reservation and the publication receipt. | A retried commit whose response was lost returns the published result and never publishes twice. |
| Cleanup | Table storage refuses client deletes and overwrites, and tables carry `gc.enabled=false`. Crab expires snapshots and removes a file only after proving that no retained ref or commit reaches it. | A file can be shared by every branch and tag that descends from the commit that wrote it. Engine-side expiration sees only one branch. The storage refusal is the guarantee. The property makes engines stop before they try. |
| Forks | A fork cannot use the tables it inherits, and a fork's pull request cannot promote a table. | Inherited pointers name the source repository's storage. The fork cannot write there, and the source's cleanup cannot see the fork's refs. |
| Metadata engine | Crab applies updates and validates a bounded immutable file closure. | The [upstream comparison](#dependency) identifies reusable format logic and the publication checks that Crab must own. |

## Goals and non-goals

Goals:

- Unchanged Spark, Trino, PyIceberg, and DuckDB create, append to, update,
  and read Iceberg tables stored in a Crab repository.
- A branch isolates table writes, so readers of other branches keep their
  snapshot. A pull request shows and promotes table changes with the code. A
  tag reproduces the table state of its commit after later writes and cleanup.
- Table commits follow the same publication policy as a Git push.
- Concurrent writers get Iceberg's optimistic concurrency. A commit to a table
  never silently overwrites another writer's commit to it.
- A client can recover a lost response without a second publication.
- Cleanup never deletes a file that a retained branch, tag, or commit can
  reach.
- One credential configures an engine, and a read-only credential exists.

Non-goals for the first release:

- Iceberg functions, server-side scan planning, query execution,
  Delta Lake, and Hudi.
- Credentials or signed URLs for the backing object store.
- Tables that reference files in another repository, and tables shared across
  a fork network.
- Row-level merges of conflicting table changes.
- Table data in Git checkouts, clones, and mounts. A clone holds the pointer
  files only.
- Tables on repositories without Crab Server, and on the standalone S3
  gateway. The catalog is a Crab Server feature.
- Chunk-level deduplication of table files.

## What Crab adopts from S3 Tables and lakeFS

| Concern | Amazon S3 Tables | lakeFS Iceberg catalog | Crab |
| --- | --- | --- | --- |
| Container | Table bucket, addressed by ARN | Repository | Repository |
| Version selector | None | Branch in the namespace: `<repo>.<branch>.<namespace>` | Ref in the warehouse. A ref-as-namespace mode comes in Milestone 3. |
| Table commit | The server swaps the metadata pointer. The control-plane API guards it with `versionToken`. | Staged on the branch until a separate lakeFS commit | One Git commit, visible on the branch immediately |
| Multi-table commit | `transactions/commit` is not among the endpoint's supported operations | Table transactions are on the roadmap; one lakeFS commit publishes all staged table changes | `transactions/commit` publishes one Git commit |
| Staged creation (CTAS) | Not supported | Not stated | Supported |
| Table location | Generated per table, for example `s3://<id>--table-s3` | The repository's storage namespace | `s3://<repository-id>--tables/<table-uuid>` |
| File I/O | S3 API against the table location | Vended STS credentials, S3 only | Crab's S3 listener, with the account's S3 key |
| Object deletes | The documented data permissions cover reads, writes, and multipart uploads. None covers deletes. | Engine expiration and orphan removal must stay disabled | Refused |
| Merging | Not applicable | Whole-table conflict. Tagged compaction commits can resolve automatically. | Git conflicts with explicit combination of compatible appends in a pull request. |
| Maintenance | Managed compaction, snapshot management, and unreferenced file removal | Tables Cleanup Spark job | Crab-owned expiration and file removal. Scheduled v2 Parquet compaction within one unpartitioned table. |
| Authentication | SigV4 with the signing name `s3tables` | OAuth2 with lakeFS access keys | SigV4 with Crab S3 access keys. OAuth2 sign-in with the same keys comes in Milestone 5. |

Sources: [S3 Tables Iceberg REST endpoint](https://docs.aws.amazon.com/AmazonS3/latest/userguide/s3-tables-integrating-open-source.html),
[S3 Tables access management](https://docs.aws.amazon.com/AmazonS3/latest/userguide/s3-tables-setting-up.html),
[S3 Tables maintenance](https://docs.aws.amazon.com/AmazonS3/latest/userguide/s3-tables-maintenance.html),
and the [lakeFS Iceberg REST catalog](https://docs.lakefs.io/iceberg/), which
is a lakeFS Enterprise feature in private preview.

Two differences are deliberate. Crab publishes each catalog commit
immediately instead of staging it, because the Git ref is the authority and
staged state would be a second source of truth. Crab names table files by
repository and table IDs, not by branch, because a manifest written on one
branch is read unchanged on every branch and tag that inherits it.

## Architecture

```text
Spark, Trino, PyIceberg or DuckDB
  ├─ Load or commit a table → /api/iceberg
  │    ├─ Write metadata files → repository storage
  │    └─ Publish Git pointer commit → advance branch
  └─ Read or write files → S3 table bucket
       └─ Create-only writes and range reads → repository storage
```

The catalog and the S3 listener share the server's repository admission
(`app::membership`, `crates/crab-server/src/app.rs:1244`). Catalog commits
publish through native receive, as S3 writes
(`crates/crab-server/src/git/receive/mod.rs:218`) and browser edits
(`crates/crab-server/src/git/receive/mod.rs:246`) do. Table files never pass
through publication. They are plain objects that become part of a table only
when a catalog commit references them.

Catalog requests run on the replica that owns the repository, so a load that
follows a commit sees it. The boundary resolves the repository from the
`warehouse` parameter or the prefix and dispatches as it does for other
repository requests (`crates/crab-server/src/server/http/owner.rs:85`). Table
file requests resolve the repository from the bucket name.

## Addressing

### Warehouse

A catalog binds to one repository and one ref:

```text
warehouse = <owner>/<repository>/<ref>

acme/datasets/main
acme/datasets/feature/backfill
acme/datasets/refs/tags/v1.0            read-only
acme/datasets/<40-digit commit ID>      read-only
```

The first two segments name the repository, and the rest is the ref as Git
writes it. Nothing follows the ref, so it needs no encoding. It resolves by
the rules that S3 keys use (`resolve_reference`,
`crates/crab-s3-gateway/src/namespace.rs:91`): 40 hexadecimal digits name a
commit, `refs/heads/…` a branch, `refs/tags/…` a tag, and anything else a
branch.

`GET /v1/config?warehouse=...` resolves the warehouse and returns a `prefix`
that binds the repository UUID and the full ref name, so a running engine
survives a repository rename. The prefix uses only letters, digits, `-`, `_`,
and `.`, because clients differ in how they encode it into request paths.

A
catalog that is configured with a repository's earlier name resolves through
the catalog's retained name claims, which recheck the account's grant
(`crates/crab-server/src/server/repository_route.rs:17`). Engines configure
one catalog per ref, for example `crab_main` and `crab_dev`.

Engines with statically configured catalogs, such as Trino's catalog
properties files, would need one catalog per ref. For them, a
repository-level warehouse makes the ref the first namespace level, as in
lakeFS. It is part of Milestone 3. A transaction that names tables on two
refs is refused there, because one Git commit cannot span refs.

### Tables in the Git tree

Catalog state is a reserved directory in the ref's tree:

```text
.iceberg/
  analytics/
    .namespace.json        namespace marker and properties
    events.json            table pointer
    daily/
      .namespace.json      nested namespace
      rollup.json
```

A pointer names the table and its current metadata file:

```json
{
  "format": "iceberg",
  "table-uuid": "6f1c2a4e-…",
  "metadata-location": "s3://0190f3c1a2b37000800000000000001a--tables/6f1c2a4e-…/metadata/00007-<uuid>.metadata.json"
}
```

- Namespace and table names follow S3 Tables' namespace rules: lowercase
  letters, digits, and underscores, starting and ending with a letter or
  digit. Crab allows at most 250 characters, so that `<name>.json` fits common
  255-byte file name limits. Names that Windows reserves for devices, such as
  `con` and `nul`, are refused, because they would break checkouts. These
  rules keep every name a valid path component that cannot collide with
  `.namespace.json`.
- Namespaces may nest. Each level needs its marker, because Git stores no
  empty folders. The marker holds the namespace properties.
- Schema, partitioning, snapshots, and Iceberg refs live in the metadata file,
  not in Git. The pointer changes only when a catalog commit lands.
- The catalog writes every pointer in one canonical form with each field on
  its own line. A table that changed on both sides of a merge therefore always
  conflicts on its `metadata-location` line.
- Git writes to `.iceberg/` are allowed. A revert restores an earlier metadata
  file, which is a valid table state. The catalog validates every pointer it
  reads. A malformed pointer, a metadata location outside the repository's
  table storage, or a `table-uuid` that differs from the one in the location
  or in the metadata file makes the table unavailable, with an error that
  names the path. Validation on read is enough: a branch writer can already
  delete a pointer, so an invalid one grants nothing new.
- A table UUID can have more than one pointer. A branch shares it by design,
  and a pointer copied through Git gives the same history a second name.
  Cleanup works per file, so sharing is safe.
- Pointers in history are never rewritten. The pointer and marker formats
  therefore become permanent once released, and every later reader must accept
  them.

### Table storage

Engines read and write table files through the S3 listener at a
rename-stable address:

```text
s3://<repository-id>--tables/<table-uuid>/<path>
s3://0190f3c1a2b37000800000000000001a--tables/6f1c2a4e-…/data/00000-0-<uuid>.parquet
```

`<repository-id>` is the repository UUID as 32 lowercase hexadecimal digits.
The server resolves it with `by_id`
(`crates/crab-server/src/repository/catalog.rs:49`). The repository's storage
prefix is stored on its catalog record, so renames, transfers, and a restore
after deletion keep both the UUID and the files.

Table files cannot use `s3://<owner>/<repository>/<ref>/...` addresses:

- Iceberg manifests store absolute file locations
  ([table specification](https://iceberg.apache.org/spec/)), and manifests are
  immutable.
- Renames and transfers move owner-based S3 addresses, and S3 has no
  redirects (`crates/crab-server/docs/s3.md:185`). A rename would orphan every
  table in the repository.
- A branch-based address would make a manifest written on `dev` unreadable
  once `dev` is deleted, even after `main` merged it.
- Each S3 write to a branch publishes a commit, so one Iceberg append would
  publish several commits and expose files before the catalog commit.

The `--` suffix cannot collide with an account or organization: their
handles never contain `--`
(`crates/crab-server/src/cells/directory/profiles.rs:47`,
`crates/crab-server/src/catalog/mod.rs:643`). Operator-configured owners can
(`crates/crab-server/src/config.rs:699`), so configuration validation
must reject the reserved shape. `ListBuckets` never lists table storage.

| Operation | Behavior |
| --- | --- |
| PutObject, multipart upload | Create-only. The object is stored at `{repo_prefix}/tables/<table-uuid>/<path>` with an atomic create-if-absent write. When the key already exists, the server compares the upload with the stored object, by length and then by content hash, and answers success only for identical bytes. A client that retries after a lost response therefore succeeds. Different bytes answer `PreconditionFailed`. Checksums are verified as for other S3 writes. |
| GetObject, HeadObject | Require repository read access. Single byte ranges, as for repository files. |
| ListObjectsV2 | Lists the repository's table files. Scans and commits do not list. Maintenance procedures and inspection do. |
| HeadBucket, GetBucketLocation | Answer as for owner buckets, because some S3 clients probe a bucket before they use it. |
| DeleteObject, DeleteObjects | `AccessDenied`. Crab removes table files during cleanup. |
| CopyObject, UploadPartCopy | `NotImplemented` in Milestone 1. No engine needs them to read or write a table. Milestone 4 revisits them for imports. |

An unconditional full GET uses one provider GET. A ranged or conditional
GET uses one HEAD and, if conditions pass, one streaming GET. Crab rejects
a mismatch in returned object metadata before sending the body. Retries
add provider requests.

Each live listing rechecks repository access. V1 uses raw markers. V2
requires the previous page's token for the same repository, ownership
epoch, placement, prefix and delimiter. After a scope change, restart
the listing. A page returns up to 1,000 entries. A cold request scans
the whole folder, keeping the smallest remaining keys and one lookahead
in decoded order. Each listener admits four concurrent table listings.
A busy listener or a listing that exceeds 120 seconds returns `SlowDown`.

After a scan of more than 10,000 objects, V2 continuations can share one
sorted window per listener with an estimated 64 MiB budget. Reuse requires
the same storage target and unchanged GC control and writer epochs. A
writer, sweep, unknown target or busy window forces a fresh scan. The
window depends on all table writes using the repository writer fence.

At 1,000 keys per provider and client page, a 10,000-object walk costs
100 LISTs. A stable walk of 100,001 short keys that fit in the window
costs about 202 LISTs for two scans and 900 validation GETs across 100
continuations. Repeated cold scans can cost 10,201 LISTs before retries.
Use a narrow folder prefix where possible.

Writes reuse the storage layer's immutable primitives. Bodies held in memory
use `Store::put_if_absent` (`crates/crab-storage/src/store/mod.rs:707`), which
accepts identical bytes and refuses different ones. Larger bodies are staged,
then moved into place with the create-only copy that
`Store::promote_staged_content_addressed_object` uses
(`crates/crab-storage/src/store/mod.rs:1787`). On S3, both complete with a
conditional request. If an operator turns conditional writes off, large
creates fail instead of overwriting
(`crates/crab-storage/src/provider_store/mod.rs:742`).

Multipart uploads reuse the listener's upload store
(`crates/crab-server/src/s3/multipart.rs`). PyArrow can stream concurrent
parts without a declared length. Each such part reserves local disk as it
arrives, rounded up to the next MiB. Upload quota still reserves the full
part limit until the length is known.

Completion reads the parts
back and writes them as one object, so a large data file is written twice.
Milestone 1 measures that against passing parts through to the backing
store's own multipart upload, and picks one.

Table files are stored as plain objects, not as Crab chunks. Iceberg never
rewrites a file in place, so chunk-level deduplication would find little to
share, and a plain object serves a byte range with one request to the backing
store. Keys are stored exactly as sent. Partition segments such as
`day=2026-12-01` and percent-encoded values must read back unchanged.

Writes require repository write access, capped by the key's scope, and the
organization's S3 policy. They also require that the repository is neither
archived nor a read-only mirror. Publication enforces those two for every ref
update (`crates/crab-server/src/git/receive/publish.rs:1753`, `:1762`).

Table
file writes never reach publication, so they check the same state through a
shared owner. `src/s3/` calls that owner and holds no policy of its own.

Writes name no branch: a table file becomes reachable only when a catalog
commit publishes metadata that references it. `<table-uuid>` must be a UUID,
but the table need not exist yet, because create and stage-create commits
reference files that engines wrote first. Cleanup removes files that no
commit references once a safety window has passed.

Table file traffic gets its own admission. Each branch write publishes a
commit, and branch writes share four slots across the server
(`crates/crab-server/src/s3/mod.rs:59`). S3 reads of repository files draw on
twelve bulk-read slots that other bulk reads share
(`crates/crab-server/src/server/mod.rs:35`).

Both answer `SlowDown` when
full. A table file write publishes nothing, a table file read is one byte
range, and a single Spark stage issues hundreds of them at once, so table
files must not draw on those pools.

Milestone 1 sizes separate pools from
measurement. It also decides whether any replica may serve table reads. Today
the S3 listener forwards each request to the replica that owns the repository
(`crates/crab-server/src/s3/mod.rs:115`), which would send every table byte
through one replica.

This adds one repository-local namespace to the
[storage layout](object-storage-layout.md):

| Relative key or prefix | Owner and responsibility | Mutability |
| --- | --- | --- |
| `tables/<table-uuid>/<path>` | `crab-storage` layout; `crab-server` writes table files and metadata files | Immutable, create-only |

A table file is reachable from metadata named by pointers in retained
commits. [Cleanup](#maintenance-and-cleanup) removes the rest.

## Catalog API

The catalog follows the
[Iceberg REST catalog specification](https://github.com/apache/iceberg/blob/main/open-api/rest-catalog-open-api.yaml).
Clients set `uri` to `https://<server>/api/iceberg`. The catalog is available
when `[s3]` is configured, because engines read and write table files through
it and sign in with its keys. It needs no configuration of its own. An
organization that turns off S3 access also turns off its tables.

### Configuration

`GET /v1/config?warehouse=<owner>/<repository>/<ref>` is signed like every
other request and answers:

- `overrides.prefix`: the binding described under [Warehouse](#warehouse).
- `defaults.s3.endpoint` when `[s3] url` is set; otherwise engines configure
  the endpoint. `defaults.s3.path-style-access` is `true`, because
  virtual-hosted addressing needs wildcard DNS, and `defaults.client.region`
  is `us-east-1`, the region every Crab bucket reports. These are defaults, so
  a client on a private network can set its own endpoint.
- `endpoints` lists the supported standard Iceberg routes. Crab's optional
  append turns use separate extension routes.
- `idempotency-key-lifetime`: `PT30M`. Iceberg Java sends `Idempotency-Key`
  only to a server that advertises this
  ([source](https://github.com/apache/iceberg/blob/main/core/src/main/java/org/apache/iceberg/rest/RESTSessionCatalog.java)).

### Engine settings

PyIceberg configuration for Milestone 2:

```python
from pyiceberg.catalog import load_catalog

catalog = load_catalog(
    "crab_main",
    type="rest",
    uri="https://crab.example.com/api/iceberg",
    warehouse="acme/datasets/main",
    **{
        "rest.sigv4-enabled": "true",
        "client.region": "us-east-1",
        "client.access-key-id": "<S3 access key ID>",
        "client.secret-access-key": "<S3 secret access key>",
    },
)
```

| Engine | Catalog sign-in | Table files |
| --- | --- | --- |
| Spark and Flink (Iceberg Java) | `rest.auth.type=sigv4`, or `rest.sigv4-enabled=true` on older releases; `rest.signing-region`, `rest.access-key-id`, `rest.secret-access-key` | `s3.access-key-id`, `s3.secret-access-key` |
| PyIceberg | `rest.sigv4-enabled=true`, `client.region`, `client.access-key-id`, `client.secret-access-key` | The same `client.*` values |
| Trino | `iceberg.rest-catalog.security=SIGV4`. It signs with the S3 file system's keys. | `s3.aws-access-key`, `s3.aws-secret-key`, `s3.region`, `s3.endpoint`, `s3.path-style-access=true` |
| DuckDB | `AUTHORIZATION_TYPE 'sigv4'` with `SECRET`, `SIGV4_REGION`, and `SIGV4_SERVICE` | An S3 secret with `ENDPOINT` and `URL_STYLE 'path'`; `REMOVE_FILES_ON_DELETE false` |

The verifier accepts any signing name and region, so clients keep their
defaults. Iceberg Java, PyIceberg, and Trino default the signing name to
`execute-api`. DuckDB's documentation does not say whether its SigV4 mode
works against a self-hosted catalog address. Milestone 2 qualifies it.

### Concurrent PyIceberg appends

For multiple producers in one ingestion process, share a
[TableAppender](../../../crates/crab-server/deploy/iceberg_append.py) per
identity, Git branch and table. Add `crates/crab-server/deploy` to
`PYTHONPATH`. With PyIceberg 0.12 and the catalog above, prepare nonempty
Arrow batches before calling the writer.

```python
from concurrent.futures import ThreadPoolExecutor
from iceberg_append import TableAppender

writer = TableAppender(catalog.load_table("analytics.events"))
with ThreadPoolExecutor(max_workers=8) as pool:
    snapshot_ids = list(pool.map(writer.append, batches))
```

Give the writer exclusive use of its table handle. It serializes file writes
and commits for that table, using each commit's metadata for the next batch.
Other tables can proceed in parallel. For independent ingestion processes,
opt in on each producer with PyIceberg 0.12 and a Crab REST catalog.

```python
writer = TableAppender(catalog.load_table("analytics.events"), server_coordinated=True)
snapshot_id = writer.append(batch)
```

The [server](../../../crates/crab-server/src/iceberg/append.rs)
queues participating clients by repository, branch and table. The producer
refreshes the table **after** acquiring a turn and releases it after the
append. This adds two signed catalog requests and one table refresh per
batch. Use prepared batches small enough to finish within the 60-second turn.

The [Repository Cell](../../../crates/crab-server/src/cells/repository/iceberg_append.rs)
persists grants across owner changes. If the reply is lost, retry with
the same `X-Crab-Append-Request` UUID and account on that branch and table.
The server returns the active grant with its remaining lifetime. A new
batch needs a fresh UUID. This header cannot confirm a commit.

Turns are advisory. After expiry another producer can proceed.
Git pushes, maintenance and engines that skip the queue can still advance
the table. Iceberg requirements and Git publication checks always apply.
Each server admits up to 128 waiting requests. Each repository allows
128 active grants. A local release wakes the first waiter. While waiting
for a remote release, only the head of each local queue polls the Cell
every two seconds or at expiry. Saturation or a wait over 120 seconds
returns HTTP 503 before the client writes files. An abandoned grant expires.

After PyIceberg exhausts its conflict retries or reports a validation
rejection, the writer refreshes and returns the error. After a lost commit
reply the writer reopens through `reconnect` when provided, otherwise it
refreshes its current handle. It follows retained parents from the
current snapshot to find the batch's `crab.append-id`. A later append can
advance the head while the original receipt remains valid. Snapshots off
that chain, including rolled-back writes, cannot confirm it. An unresolved
failure blocks further appends. Record `writer.pending_id`, check that branch's
snapshot history and resolve the original request before starting a new
writer. Blindly retrying can duplicate rows. Without a journal, the
pending ID lives only in the current process.

### Recover during replica handoff

Use a catalog loader that resolves the current replica for the same
warehouse and branch. Reopen through a healthy endpoint on each call.
The optional `reconnect` callback adds no requests on a successful append.

```python
from iceberg_append import TableAppender, during_handoff

def load_events():
    return catalog.load_table("analytics.events")

writer = TableAppender(during_handoff(load_events), server_coordinated=True)
snapshot_id = writer.append(batch, reconnect=load_events)
```

The writer verifies the warehouse, identifier and table UUID on reconnect.
Before submitting a catalog commit, it can reacquire a turn and stage the
Arrow batch again after a transient failure. For an opaque Arrow storage
error, return a new catalog session from `reconnect` to allow one extra
attempt. The surviving gateway can keep its original address.
Restaging can upload the data and manifests again. Abandoned files remain
subject to [normal cleanup](#maintenance-and-cleanup).

Once catalog submission starts, recovery checks the current branch for
the original receipt. With a journal, the client can also replay the
exact request. It never stages a new transaction for an uncertain commit.
If the owner disappears while PyIceberg refreshes after a confirmed
conflict, the writer can reconnect without replaying the rejected request.
Any replacement proposal has its own key and remains in the journal until
confirmed or rejected. A failed refresh cannot override zero conflict retries.

Use `during_handoff` only for repeatable operations. It makes at most eight
attempts with up to 31.5 seconds of jittered waits plus request time. Each
retry can repeat the catalog reads or scan inside the callback. Avoid
wrapping a full scan when retrying just the lookup will suffice. Permission
errors and validation failures stop immediately.

### Resume a producer after a restart

Give each producer its own SQLite file on persistent local storage. Keep
the directory private. The [journal](../../../crates/crab-server/deploy/iceberg_journal.py)
contains commit metadata and manifest paths. It stores no credentials or
Arrow batches. Use the same Crab deployment, account, warehouse and table
when reopening the file. Keep a single active writer per file.

```python
from pathlib import Path

writer = TableAppender(
    during_handoff(load_events),
    server_coordinated=True,
    journal=Path("events-producer.sqlite"),
)
if writer.pending_id:
    snapshot_id = writer.recover()
else:
    snapshot_id = writer.last_confirmed
```

Reconcile that snapshot with the source checkpoint before accepting the
next batch. Submit new data with `writer.append(batch, reconnect=load_events)`.
The journal keeps the latest confirmed snapshot ID until the next proposal.
It cannot atomically advance an external source offset.

Before the first POST, the client commits the exact request bytes, target
and UUIDv7 key to SQLite. If the branch lacks the receipt, the client can
send those same bytes and key to a healthy replica. The Repository Cell
recognizes the original publication or finishes its frozen plan. The client
accepts a stored success only if the snapshot is still on the current
parent chain.

If exact replay returns a definite commit conflict, the pending request
is released. A live writer with retries enabled can use its retained
Arrow batch to rebuild once on the new parent, with a fresh key. This
shares the extra staging attempt with opaque upload failures and may
repeat file PUTs. After a restart, `recover()` reports the conflict to
the producer because the original batch is no longer in memory.

On a coordinated submission, a 503 with `Retry-After: 1` gives the
publisher up to two more attempts while it holds its turn. It waits
one second and then two seconds. Each attempt uses the original request
and key. A persistent outage returns to the normal handoff policy.

Replay stops after 29 minutes from key generation, allowing a minute
inside the advertised 30-minute window. A backward clock step can also
stop replay. A retained receipt can still confirm the batch. If recovery
cannot prove the outcome, preserve the file and investigate the original
commit before sending more rows.

Keyed commits add a Cell reservation and immutable replay artifact. Budget
one artifact PUT per new proposal, up to 64 MiB, plus a verification GET
when the store needs readback. Replaying a frozen artifact adds a GET.
Publication and receipt checks incur their own requests.
Artifacts currently remain in storage. Replaying the catalog request
does not upload the data files again.

### Endpoints

| Route | Milestone |
| --- | --- |
| `GET /v1/config` | 2 |
| `GET, POST /v1/{prefix}/namespaces` | 2 |
| `GET, HEAD, DELETE /v1/{prefix}/namespaces/{namespace}` | 2 |
| `POST /v1/{prefix}/namespaces/{namespace}/properties` | 2 |
| `GET, POST /v1/{prefix}/namespaces/{namespace}/tables` | 2 |
| `GET, HEAD, POST, DELETE /v1/{prefix}/namespaces/{namespace}/tables/{table}` | 2 |
| `POST /v1/{prefix}/tables/rename` | 2 |
| `POST /v1/{prefix}/transactions/commit` | 2 |
| `POST /v1/{prefix}/namespaces/{namespace}/register` | Register a managed table |
| `GET /v1/{prefix}/namespaces/{namespace}/tables/{table}/credentials` | Refresh table-scoped S3 credentials |
| `POST /v1/{prefix}/namespaces/{namespace}/tables/{table}/append-turns` | Crab extension. Acquire a write turn and return `turn` and `lifetime-ms` |
| `DELETE /v1/{prefix}/namespaces/{namespace}/tables/{table}/append-turns/{id}` | Crab extension. Release the calling account's matching turn |
| `GET, POST /v1/{prefix}/namespaces/{namespace}/views` | List and create views |
| `GET, HEAD, POST, DELETE /v1/{prefix}/namespaces/{namespace}/views/{view}` | Load, check, replace, and drop views |
| `POST /v1/{prefix}/views/rename` and `POST /v1/{prefix}/namespaces/{namespace}/register-view` | Rename and register views |

Start a paginated list with `pageToken=`. The continuation pins the Git
commit and is bound to the warehouse, listing kind, and namespace. The final
page returns a null `next-page-token`. Without a page token, the catalog
returns a single list within its existing catalog size limit. Functions, scan
planning, remote signing, metrics, and unregister remain outside this surface.

### Registration and import

Register a table at an unused identifier with its immutable
`s3://<repository-id>--tables/<table-uuid>/metadata/<version>-<uuid>.metadata.json`
location. The server checks that the table owns the metadata file, requires
`gc.enabled=false`, and verifies referenced files through native publication.
Registration has create semantics and rejects requests to overwrite a table.

For a table in another catalog, use an engine that can read the source and
write a new Crab table. Spark CTAS copies a selected snapshot into managed
storage and commits it to the chosen Crab branch.
The imported table starts
its own snapshot history.

```sql
CREATE TABLE crab.analytics.events USING iceberg AS
SELECT * FROM source.analytics.events VERSION AS OF 123456789;
```

SQL views store versioned schema and dialect representations. Their pointers
follow the same Git publication rules as table pointers. A table and a view
cannot share an identifier. The query engine evaluates the stored SQL and
supplies access to referenced tables.

### Table rules

- **Location.** Table creation assigns the location
  `s3://<repository-id>--tables/<table-uuid>` and accepts `stage-create`,
  which Spark's CTAS needs. A requested `location` other than the assigned one
  answers 400.
- **Initial field IDs.** Use the IDs returned by the catalog before writing
  files. Direct and staged creation assign schema ID zero and number columns
  from one, assigning siblings before nested fields. Identifier, partition
  and sort sources follow the assigned IDs. A new table starts with spec
  ID zero and partition field IDs from 1000. An unsorted table uses order
  zero and a sorted table starts at order one. Registering an existing
  table, committing a staged table or evolving a schema preserves assigned
  IDs. New partition specs reserve explicit IDs before assigning omitted ones.
- **[Identifier fields](https://iceberg.apache.org/spec/#identifier-field-ids).**
  Each retained schema must use distinct IDs of required primitive fields
  other than float or double. Every enclosing field must be a required
  struct. Engines remain responsible for row uniqueness.
- **Staged creates.** Iceberg Java and PyIceberg commit a staged table with
  `assign-uuid` and `set-location` updates
  ([Java](https://github.com/apache/iceberg/blob/main/core/src/main/java/org/apache/iceberg/rest/RESTSessionCatalog.java),
  [PyIceberg](https://github.com/apache/iceberg-python/blob/main/pyiceberg/table/__init__.py)).
  The catalog accepts `set-location` only when it names the table's assigned
  location, and `assign-uuid` only when it matches the UUID in that location.
  Any other `set-location` answers 400.
- **Namespaces** carry no `location` property, and setting one answers 400.
  Trino derives a table location from the namespace location when one exists,
  and then requests it
  ([source](https://github.com/trinodb/trino/blob/master/plugin/trino-iceberg/src/main/java/io/trino/plugin/iceberg/catalog/rest/TrinoRestCatalog.java)).
  Without one, Trino lets the catalog assign the location.
- **Reserved properties.** The catalog sets `gc.enabled=false` and refuses a
  commit that changes or removes it. It refuses `write.data.path`,
  `write.metadata.path`, `write.folder-storage.path`,
  `write.object-storage.path`, and `write.location-provider.impl`, which move
  files out of the table's location.
  `write.metadata.delete-after-commit.enabled` has no effect: the catalog never
  deletes a metadata file when it commits, because earlier Git commits name
  it.
- **[Schema evolution](https://iceberg.apache.org/spec/#schema-evolution).**
  REST schema changes match fields by ID, including struct members, list
  elements and map keys and values. They reject moves between parents,
  narrowing, optional-to-required changes and reuse of retired IDs in new
  schemas. A required addition to an existing struct needs both defaults.
  A new nullable struct can contain required children without defaults if
  the struct itself defaults to null. A non-null struct default must be
  `{}` and uses child defaults.
  Crab validates [typed literals](https://iceberg.apache.org/spec/#json-single-value-serialization)
  and compares initial defaults across retained schemas. A write default
  can change without altering historical values. V3 date promotion checks
  local midnight and rejects a bucket source whose hash would change.
  Registration and Git publication check schema IDs, field identity,
  default consistency, assigned ID bounds and retained snapshot schema
  references. They cannot reconstruct schema transitions omitted from
  imported history. Collection defaults must keep the same JSON encoding
  after parsing. Complex defaults still need independent reader checks.
- **Sequence numbers.** Every new snapshot must advance the table sequence,
  including a new root. Retained positive sequences are unique and bounded
  by `last-sequence-number`. Older v1 snapshots can share sequence zero.
  A manifest cannot be newer than its snapshot. Existing live entries
  must carry data and file sequences unless the manifest predates both
  fields. Added entries can inherit from the manifest. Crab checks that
  data sequence ≤ file sequence ≤ manifest sequence.
- **Snapshot refs.** An omitted or null refs map implies a main branch at
  the current snapshot. An explicit main branch must agree with that
  snapshot. Retention values must be positive. Tags support only
  `max-ref-age-ms` as a retention setting.
- **Snapshots.** Publication reads each retained snapshot's manifest list and
  manifests. Live data files, position and equality delete files, and
  statistics must resolve inside that table's storage with matching sizes.
  Deleted manifest entries do not add files to a snapshot's reachability.
  Each v3 deletion vector must target a live data file in the same snapshot.
  Two live vectors cannot target the same file there, even across manifests.
  Successive snapshots can replace a vector. Within a snapshot, vector
  ranges in a shared Puffin file must be disjoint. Publication checks
  partition spec and tuple, inherited sequence, byte range, checksum,
  bitmap ordering, cardinality and positions against the target record
  count. Crab compares partition values by Iceberg field ID so Avro name
  escaping cannot change applicability. V3 manifests must reference a known
  partition spec and their partition field IDs must match that spec, even
  when the decoded manifest comes from the dependency index.
  Lineage snapshots must allocate space for
  inherited rows, with non-overlapping file and manifest ranges. Publication
  rejects new position delete files with file sequences at or beyond the
  earliest retained lineage snapshot. Upgraded tables can retain older
  position deletes. Expired history limits proof of the original upgrade date.
- **[Puffin files](https://iceberg.apache.org/puffin-spec/).** A deletion
  vector is limited to 32 MiB. Publication checks the file and footer
  signatures, flags and non-overlapping blob ranges. Each referenced
  descriptor must name the same target, range and cardinality as its
  manifest, use the uncompressed deletion vector type and set the
  snapshot and sequence numbers to `-1`. A plain or single-frame LZ4 footer
  payload is limited to 4 MiB both stored and decoded. Readers share the
  footer for new vectors from the same file in a snapshot. Files up to
  64 KiB need one GET. Larger files use the header, a 64 KiB tail and
  additional ranges for missing footer bytes or vectors outside the tail.
- **Delete migration.** The verifier reads legacy position deletes by field
  ID, checks path and position ordering, and matches live targets by path,
  partition spec, tuple and data sequence. When a vector and a shared
  position file apply to the same data file, the vector must already cover
  all applicable positions. A shared delete file may still serve other
  targets. A retained file in a v3 child must keep its assigned first row
  ID and all positions deleted in its parent. Moving a ref back to an
  existing snapshot is a separate operation. The REST builder requires a
  newly added v3 snapshot's declared parent to survive that commit.
  Verification follows retained parent links in sequence order, keeping
  up to 128 MiB of estimated parent evidence until the last child is
  checked. Expired parents cannot be compared. Data-preserving replacements
  have the additional checks below.
- **[Equality deletes](https://iceberg.apache.org/spec/#equality-delete-files).**
  V3 publication includes retained v2 snapshots. The browser uses the same
  matcher for v2 and v3. A delete applies only to data with a strictly
  lower data sequence and the same partition spec and tuple. Unpartitioned
  deletes apply globally, still subject to the sequence check. Every key ID
  must identify a distinct primitive field in retained schema history and
  be present in the delete file. A composite key matches only when all
  values agree, including nulls. Renames, integer and decimal widening,
  dropped keys still present in schema history and null parent structs
  use field IDs. Identity partition constants take precedence over defaults.
  A conflicting physical key rejects the projection. Missing optional keys
  with no default project as null. Supported non-null initial defaults on
  missing fields include top-level booleans, integers, strings, binary,
  fixed, UUID, decimal, date, time and timestamp values. Decimal scale
  must match. Zoned timestamp literals require a UTC offset of `+00:00`.
  Unsupported types, unavailable defaults, empty equality files and
  ambiguous projections fail closed. Projected Parquet chunks are limited
  to 64 MiB combined per row group, with a 32 MiB decoded batch budget.
  The verifier shares predicates within a partition and keeps the latest
  sequence per key. It rechecks the data projection when applicable deletes
  change. Removing or replacing a predicate cannot make a deleted row live
  again in a retained data file. A vector can cover the prior matches.
- **Physical file checks.** For v3, including retained v2 snapshots, Crab
  checks each live data and non-vector delete file against its declarations
  across retained snapshots. Parquet field IDs must be unique across groups
  and leaves, including unprojected columns. Parquet footer, row group totals and
  decoded row and level counts must agree with the manifest and column
  metadata. Crab rejects external chunks and invalid ranges. Cold validation
  reads the file magic and a 64 KiB tail, then scans all Parquet columns
  through an 8 MiB read window. A larger page can extend a single read to
  32 MiB. The decoder checks [page CRCs](https://parquet.apache.org/docs/file-format/data-pages/checksumming/)
  when present. A validly encoded value change without a checksum can escape
  these checks. Only matching immutable object versions can reuse a persistent
  validation result. Lineage and delete projections use Iceberg field IDs.
  Avro uses bounded full-file decoding. Explicit row IDs must be
  nonnegative and below the snapshot allocation ceiling. Update sequences
  must be nonnegative and no later than the file sequence. Missing and null
  values inherit as specified by [Iceberg](https://iceberg.apache.org/spec/#row-lineage).
  The Parquet footer and each compressed or declared uncompressed lineage
  or delete projection chunk have a 32 MiB limit. Each page allows a 1 MiB
  header, 32 MiB stored and expanded, and 4,194,304 values. Repeated columns
  allow 4,194,304 levels per chunk because one record can span many pages.
  Avro files have 32 MiB stored and decoded
  limits and a 100,000-record limit. Unsupported physical formats including
  ORC and unreadable encrypted files prevent v3 publication. Check existing
  files before upgrading. V2 tables keep the storage inventory checks.
- **Live row identity.** For each snapshot with a lineage allocation, Crab
  assigns inherited file IDs in manifest entry order. Missing or null IDs
  use the file base plus the physical row position, including across
  Parquet row groups. Each stored ID replaces the inherited ID at that
  position. Vectors and equality matches exclude deleted positions before
  checking uniqueness. Duplicate live IDs within or across files reject
  publication. Legacy position files alone cannot authorize reusing an ID.
  A `replace` snapshot with a retained lineage parent must preserve the exact
  set of live IDs and the last update sequence of each ID. The verifier
  pairs lineage columns by physical row position. A missing or null update
  sequence inherits the manifest entry’s data sequence. Crab compares
  inherited ranges and sparse exceptions separately for each sequence, so
  even exchanging two update sequences rejects publication.
  Unchanged file, vector and predicate combinations reuse their results
  within a table walk. A changed vector requires a fresh mask and a rescan
  of stored IDs and update sequences.
  Inherited ranges stay compact. The verifier estimates bitmap storage
  from Roaring containers with a 128 MiB budget for retained summaries,
  discards inactive summaries under pressure and rejects an oversized live
  set. Concurrent reads and the temporary union need additional memory.
- **Data-preserving replacements.** Iceberg defines [replace](https://iceberg.apache.org/spec/#snapshots)
  as preserving table data. On each retained edge into a v3 replacement,
  Crab decodes changed data files, excludes positions deleted in the
  respective snapshot and compares BLAKE3 row fingerprints with multiplicity.
  Each fingerprint includes the partition spec and values, plus the effective
  row ID when the parent has lineage. A pre-upgrade parent has no assigned IDs.
  Reordering rows or splitting files is safe. Moving a value to another ID
  rejects publication. Temporary SQLite storage can spill to disk and holds
  digests and counts only.
  Crab projects top-level scalar fields by ID through the replacement
  snapshot's schema. Without a schema ID the schema must be unambiguous.
  This permits renames, reordering, Avro to Parquet conversion, widening
  integers, floats and decimal precision, and promoting dates to local
  timestamps within range. Identity partition constants take precedence.
  An absent historical field uses its [initial default](https://iceberg.apache.org/spec/#default-values).
  An explicit null stays null. A new output file must materialize non-null
  initial defaults unless the partition supplies the value.
  Other fields, including nested and dropped fields, require a common
  physical shape. Parquet normalizes required and optional encodings using the
  depth of the first missing node on each path. This distinguishes a null
  parent from a null child and preserves repeated elements. It reads one row group at
  a time and decodes batches of 1,024 records. The group read span and the
  sum of the larger stored or declared decoded size per projected column
  are each limited to 128 MiB. Each repeated column permits two million
  levels per group. Avro uses the file limits above and sorts map keys.
  Cross-format rewrites of complex fields, repartitioning and equivalent
  encodings such as reordered Parquet map entries can be refused.
  A replacement without a parent must start from an empty table. The
  comparison cannot prove arbitrary overwrites or recover a named parent
  that has already expired.
- **Dependency index.** The receive observer reads each distinct manifest
  once per table validation. A disposable SQLite index in the server Cell
  data directory caches decoded summaries by source digest, parser version
  and inheritance context. The index has a 64 MiB page budget and a 4 MiB
  entry limit. A missing, corrupt or busy index causes a fresh parse.
  For a bound storage target, a fresh HEAD matching the previously read
  provider version and object size permits reuse of a manifest or list
  without downloading it. The cache key includes the transport identity,
  path and parser context. Missing versions, [S3 null versions](https://docs.aws.amazon.com/AmazonS3/latest/userguide/AddingObjectstoVersionSuspendedBuckets.html)
  and ambiguous routes require a fresh bounded GET. Membership is checked
  separately for each snapshot.
- **Incremental v2 publication.** On versioned storage, the server caches
  the combined manifest descriptors and file sizes for a verified sequence
  of snapshots. It matches the storage target, table root and digest of the
  entire retained prefix and confirms every list and manifest version and
  size with up to 16 concurrent HEADs. Only the suffix needs a new walk.
  Changed versions, reordered history or expiration require fresh verification.
  Local receipts cover up to 16,384 snapshots, manifests and files combined.
  A root stores the last partial page and references content-addressed pages
  of up to 512 entries per collection. An append extends only the inline
  tail and writes new pages after the current inventory passes. Each row
  retains the 4 MiB limit. A missing or corrupt page invalidates the
  entire receipt. A rebuild may
  still reuse individually verified manifests. HEAD costs still grow with
  distinct metadata objects.
  Statistics and current file inventory are always checked. V3 uses the
  complete lineage verifier.
- **Physical verification reuse.** The same index stores compressed row
  IDs, update sequences and deletion masks for Parquet and Avro data.
  On a hit, Crab confirms the current version and size of the data file
  and any referenced Puffin file. A table walk shares that observation
  across snapshots and vectors. On a miss, each ranged response
  must agree on the object size and any available version and ETag. A change
  during the read rejects publication. Unversioned objects and mutable
  null versions cannot populate a reusable summary. The physical key
  includes the data declaration, partition, sequence and vector descriptor.
  Equality files are re-read and the projected matches depend on a digest
  of their typed keys, field IDs, schemas and partition specs. Position
  files are also read directly. Neither file contents nor equality key
  values are stored in the row summaries. Snapshot allocation bounds,
  uniqueness, delete coverage and lineage checks still run on hits.
  A separate successful replacement comparison can be reused only with
  fresh immutable versions for every changed input and matching storage
  targets, paths, declarations, partitions, allocations, delete masks,
  replacement schema, partition specs and snapshot sequence.
  Unversioned storage requires fresh comparison reads.
  Browser reads always project the bytes they return.
- **Object inventory.** Whole-file reads and verified versioned reads
  prove presence and size. For 32 or more remaining objects a table-prefix listing checks
  sizes and presence. Smaller inventories use at most 16 concurrent HEADs.
  Physical checks run on up to four files concurrently per table validation.
  Neither GC nor recovery relies on this local index.
- **`remove-snapshots`** from a client is accepted. It edits metadata and
  deletes no file.
- **Formats.** Tables default to v2. Clients can create v3 tables or upgrade
  v2 to v3. The catalog accepts wrapped key metadata, but rejects activating
  manifest encryption because publication requires readable metadata.
- **Dropping** a table without `purgeRequested` or with `purgeRequested=false`
  removes only its branch pointer. Tags and history may still reach the files.
  Explicit purge, malformed flags and duplicate flags return 400 before any
  pointer change.

### Errors

| Condition | Status | Iceberg error |
| --- | --- | --- |
| An unsigned request, an unknown key, or a bad signature | 401 | `NotAuthorizedException` |
| A requirement failed, an unkeyed writer timed out in the queue, or the branch kept moving after four attempts | 409 | `CommitFailedException` |
| A namespace or table already exists, or a namespace is not empty | 409 | `AlreadyExistsException` or `NamespaceNotEmptyException` |
| The warehouse, branch, namespace, or table is missing, or the account cannot read the repository | 404 | `NoSuchNamespaceException` or `NoSuchTableException` |
| A write to a tag or commit ID, a protected branch, a ruleset, an archived repository, or a mirror; a write with a read-scoped key; or an organization with S3 turned off | 403 | `ForbiddenException`, with the policy's reason |
| An invalid name, location, reserved property, or unsupported update; a request or metadata file over its limit; or an idempotency key reused with a different request | 400 | `BadRequestException` |
| Admission failed due to draining, capacity, owner changes, a keyed queue timeout or a full Actions queue | 503 with `Retry-After` | `ServiceUnavailableException` |
| Publication may have happened before a failure | 500 | `CommitStateUnknownException`. A client that sent an idempotency key retries with it. |

A commit that Crab knows it did not publish never answers 5xx after it is
admitted. Iceberg Java treats 500, 502, 503, and 504 on a commit as an
unknown commit state
([source](https://github.com/apache/iceberg/blob/main/core/src/main/java/org/apache/iceberg/rest/ErrorHandlers.java)),
which fails the job and leaves its files in place.

A confirmed conflict answers 409. Reload the table before submitting a new
attempt. If a keyed request times out in the branch queue, an earlier attempt
may still commit. On 503 retry the **same key and request**. Crab includes
`Retry-After`, which Iceberg
Java's HTTP layer retries on its own
([source](https://github.com/apache/iceberg/blob/main/core/src/main/java/org/apache/iceberg/rest/ExponentialHttpRequestRetryStrategy.java)).

The catalog does not create branches. Git, the browser, and the repository
API do.

### Limits

Catalog requests are limited to 8 MiB, table metadata files to 50 MiB and
namespaces to 16 levels. Transactions require at least one table and reject
duplicate identifiers. The request size limits the number of changes.
There is no separate aggregate limit on the metadata of all changed tables.

Unpaginated namespace, table and view listings allow 10,000 results. Start
with an empty `pageToken` for pages of 100 results by default. A positive
`pageSize` can request up to 1,000. Continuation tokens pin the original
Git commit and listing scope.

## Commit protocol

`createTable`, `updateTable`, `renameTable`, `dropTable`, namespace changes,
and `transactions/commit` share one path:

1. **Admit.** Verify the signature, resolve the prefix to a repository and
   ref, and require write access, capped by the key's scope. Tags and commit
   IDs are read-only.
2. **Take a turn.** The owner serializes catalog commits per branch before
   acquiring the storage writer lease. The queue waits up to 30 seconds.
   An unkeyed request times out with 409. A keyed request gets 503 so the
   client can check the original publication with the same key.
   After waiting, recheck repository identity, membership, organization
   S3 policy and writable status.
   - If an unkeyed single-table writer was already waiting when another
     unkeyed publication began, that publication can prove a conflict.
     A successful commit to the same table with a different `main` snapshot
     than the waiter requires saves the waiter a lease and metadata read.
   - The queue never approves a write. Later requests revalidate against
     Git, even if the queue still remembers an earlier snapshot. Keyed
     retries always go through the reservation path after admission.
3. **Reserve.** Bind the `Idempotency-Key` to the repository, ref, account
   and request digest in the Repository Cell. Reusing the key with a
   different request returns 400. The [reservation](../../../crates/crab-server/CELLAR.md#browser-file-command-persistence)
   holds the binding, frozen plan and digest of the immutable replay object.
   - A retry reads and verifies the stored object. The native receipt
     settles a committed plan even if the branch has since moved. Otherwise
     the server returns the recorded rejection or retries the frozen plan.
   - A new submission can reuse the verified upload when its digest matches
     the Cell's selected object. This saves one bounded artifact read.
     If another owner won, load and verify that owner's object instead.
     If a frozen commit cannot be loaded, the outcome is unknown. Retry with the same key.
4. **Read.** Open the current repository, take the branch head `H`, read each
   affected pointer and namespace marker at `H`, and load each current
   metadata file. Metadata files are immutable, so they are cached by
   location.
5. **Apply.** Check every `TableRequirement` against the current metadata,
   then apply every `TableUpdate` and the [table rules](#table-rules). A
   failed requirement answers 409. Name checks run against `H`: the table or
   namespace exists, or the new name is free.
6. **Write metadata.** After every table passes step 5, write
   `metadata/<version>-<uuid>.metadata.json` for each changed table with a
   create-only write. A stale requirement on the last table therefore
   leaves no metadata uploads from earlier tables in this attempt.
7. **Build.** Edit the affected pointer and namespace files on `H` and build
   one commit, authored by the account. Its message names the operation and
   each table, and records each new snapshot ID and its operation, so history
   is readable before table diffs exist.
8. **Publish.** Freeze the intended ref update and plan ID on the reservation,
   then publish `RefUpdate { old: H, new }` through native receive. The
   publication carries the plan ID so that its receipt can answer a retry,
   which `publish_objects` does not do today; browser file commands use the
   same mechanism. Policy refusals answer 403.
9. **Rebuild an unkeyed request on a moved branch.** A Git push, a merge, or an S3 write can move
   the branch between steps 4 and 8 (`branch_moved`,
   `crates/crab-server/src/s3/writes.rs:872`). Reread the affected pointers
   and markers at the new head and repeat the name checks. A table whose
   pointer is unchanged keeps its new metadata file, and only the Git commit
   is rebuilt. A table whose pointer changed repeats step 5 against the new
   metadata. Stop after four attempts, as S3 writes do
   (`crates/crab-server/src/s3/writes.rs:48`), and answer 409. A keyed request
   rechecks the native receipt after a conflict or uncertain publication
   in case another owner committed the plan during the attempt. A confirmed
   lost race returns 409. An unresolved publication stays uncertain.
10. **Answer.** Recheck current write access before returning a keyed
    result, including staged creates, no-ops and saved refusals. Check
    current read and write grants before issuing delegated credentials.

A metadata file written by an attempt that does not publish is unreferenced,
and cleanup removes it. `transactions/commit` runs steps 4-6 for every table
and publishes all pointer changes in one Git commit, so the tables move
together or not at all.

A rejection that depends on the request and published state, such as a failed
requirement or a policy refusal, is recorded and replayed for its key. If a
frozen attempt loses the branch compare-and-swap, the client refreshes its
requirements and submits its new request with a new key.

A client that sends no idempotency key gets standard Iceberg behavior. A lost
response surfaces as an unknown commit state, and a second attempt fails its
requirements if the first one landed.

The replay window lasts 30 minutes from reservation. For a new REST
request, issue a UUIDv7 no more than 30 minutes old or five minutes ahead
of the server clock. If the server reports an expired window or invalid
clock, inspect the branch and publication history before issuing another
write. The native publication receipt remains durable.

### Reclaim replay results

The Repository Cell indexes a new reservation in the same transaction.
Ordinary candidates share a prefix for one repository placement and minute.
Every candidate goes there, even when the uploader crashes before freezing
its digest. A maintenance job keeps its own prefix until it finishes,
including across owner changes.

| Step | Bound per repository |
| --- | --- |
| Save | One verified immutable artifact PUT, up to 64 MiB per candidate. No additional object request to index expiry. |
| Wait | Read the oldest due key in the regular maintenance status check. No idle object requests. |
| Drain | Start 40 minutes after the minute closes or the job finishes. List one prefix, take up to 101 results and delete up to 100 objects with four concurrent requests. Repeat incomplete work on a later poll. |
| Retire | After the last object page, remove up to 50 reservations per transaction. Keep a rejection marker for each opaque browser ID so a stale retry cannot publish. |

At one successful write per minute, budget one LIST and one DELETE per
minute after warmup. A minute with 1,000 distinct artifacts needs ten
listing passes and 1,000 deletes, plus the remaining Cell pages. Retries
and overlapping polls can repeat I/O. A failed list or delete leaves the
prefix queued. Pre-index shared digests cannot be deleted by this process.
The queue is placement-scoped. Drain old placements before retirement.
Existing repositories need file-command preparation before keyed writes.

## Branches, pull requests, tags, and forks

- **Branching** copies nothing. A new branch inherits every pointer, and its
  first commit to a table writes new metadata that keeps the inherited
  snapshots.
- **Review.** Choose **Data pull request** on a branch to prepare a PR with
  a pinned comparison. The pull includes every changed path. **Tables only**
  filters the review. It does not restrict the merge.
- **Merging.** A pointer changed on both sides can conflict. In the same
  repository, choose **Resolve conflicts**. Preview and
  staging each recheck the pull version, both tips and the three Git blobs.
  Only independent append chains with unchanged schema, settings and shared
  files on an unsorted, unpartitioned v2 Parquet table qualify. Each input
  permits up to 128 manifests. The combined inventory permits 4,096 files.
  Check for duplicate business records separately.
- **Staging.** A cold check reads three metadata files and up to three
  manifest lists and 384 manifests, without reading Parquet rows. Staging
  repeats the check and writes a manifest, manifest list and metadata file
  under a GC fence. **Commit merge** sends the staged pointer through
  ordinary branch update validation and publication. Abandoned files remain
  subject to normal orphan protection and cleanup.
- **Rollback.** An Iceberg rollback commits `set-snapshot-ref` to a retained
  snapshot. A Git revert restores an earlier metadata file.
- **Reproduction.** A tag or commit warehouse loads every table exactly as it
  was at that commit. Cleanup keeps every file that the tag can reach. A
  branch warehouse loads each table at the branch head of that moment, so a
  query that joins two tables can read them at different Git commits if a
  commit lands between the loads.
- **Iceberg branches and tags** inside one table work as in any catalog, for
  example for write-audit-publish within a single Git branch. Isolation across
  tables uses Git branches.
- **Forks.** Each fork has its own storage. Git publication refuses pointers
  into another repository, including when a pull request would promote a fork
  table into the target. Teams that share tables work on branches of one
  repository. Sharing table storage across a fork network would need cleanup
  that sees every fork's refs.
- **Mirrors and other servers.** A read-only mirror, and a repository pushed
  to another server, carry pointers that name storage the destination does not
  have. Those tables are unavailable there for the same reason.

## Maintenance and cleanup

A data file written on `dev` and merged to `main` is referenced by both
branches, by every tag that contains it, and by history. Engine-side snapshot
expiration and orphan removal see only one branch's metadata, so they would
delete files that other refs still read.

Iceberg's own guard prevents this:
with `gc.enabled=false`, `RemoveSnapshots` refuses to run, because deleting
files may corrupt other tables
([source](https://github.com/apache/iceberg/blob/main/core/src/main/java/org/apache/iceberg/RemoveSnapshots.java)),
and Spark refuses `DROP TABLE … PURGE`
([source](https://github.com/apache/iceberg/blob/main/spark/v4.0/spark/src/main/java/org/apache/iceberg/spark/SparkCatalog.java)).
lakeFS likewise requires engine expiration and orphan removal to stay
disabled.

The property is advisory, so table storage also refuses every
delete. Engines delete files when they clean up a failed write. Those deletes
are refused, the files stay until cleanup, and Milestone 2 confirms that each
engine tolerates the refusal.

Administrators configure scheduled work in **Tables → Table maintenance**.
Compaction and snapshot expiration can run together or independently. The
daily pass uses the selected branch or the repository default. With compaction
enabled, a catalog commit adding snapshots to existing tables also queues
those tables for the selected branch. The first notification sets a deadline
ten minutes later. Subsequent writes coalesce without delaying the job.
The worker resolves the name and table UUID against the current branch and
skips dropped or replaced tables. These runs leave snapshot expiration on
the repository schedule.

A notification adds one Repository Cell command per publication and may
load the repository root to resolve the default branch. The pending queue
uses up to 48 KiB. Overflow advances the next repository pass. Git pushes
and missed notifications depend on that pass, which supports up to 256
tables and 256 namespaces. A table job bypasses repository discovery.

The scheduling account must retain its administrator
grant, and branch rules apply at publication. A Repository Cell lease captures
the policy, branch, and actor. A replacement worker reconciles the same native
publication receipt before finishing the run.

The repository shows the latest
20 results. The Tables tab refreshes due and running jobs while visible.
Each server polls up to eight repositories in name order per batch and runs
maintenance on up to two of them concurrently.

Settings bind to the repository's ownership and storage placement.

- **Snapshot expiration** uses `remove-snapshots` to publish a new table pointer.
  It preserves the head snapshot, every named Iceberg ref, and any longer
  ref-specific retention window. Older Git commits still name their earlier
  metadata and keep their snapshots.
- **Compaction** publishes one Iceberg v2 `replace` snapshot for one
  unpartitioned table. A run packs up to four groups sequentially, each
  with at most 128 Parquet files and 128 MiB of input. The scheduler rotates
  the starting table in sorted order after each repository pass. When
  four groups succeed and another pair of untouched files fits, the lease
  holder schedules another table job. A replacement owner resumes the
  same turn.
  Planning allows one list up to 32 MiB and 32 MiB of manifests combined.
  A bounded pass considers up to 4,096 live files and at most 4,224 records
  in an Avro container. It selects the smallest files first. Files outside
  the batch become existing entries with the original snapshot, data and
  file sequences. The planner skips a partial rewrite if it cannot resolve
  those identities. The new manifest omits optional per-file statistics.
  Groups with incompatible schemas or Parquet metadata stay untouched
  if their original identities are known. Replacement paths include a
  digest of ordered input names and output bytes, so identical groups at
  different paths preserve duplicate rows and retries reuse staged data.
  Before retries and publication checks, four full groups cost up to 512
  data GETs and 512 MiB of input, four data PUTs and up to 512 MiB of
  output, plus two Avro PUTs and the write marker. A cold list and two
  manifests cost three GETs. On a versioned store,
  unchanged cached projections cost three HEADs with zero body bytes.
  The planner still reads selected data and publication verifies the result.
  The data files must have matching Parquet schemas and metadata. Tables with
  active delete files, a non-default sort order, encryption, or other file
  formats are skipped. The rewrite preserves Parquet row groups and field IDs.
  The previous snapshot and Git tag still read their original files.
- **Orphan files** are collected by repository-scoped `crab gc`. The collector
  uses the exact fenced Git capture and walks every ref, including internal refs
  and annotated tags, historical checkpoint refs available to restore, and
  all commits reachable from them. It follows table
  pointers, metadata logs, every retained Iceberg snapshot's manifest closure,
  statistics, and delete files. It checks every referenced path but only
  retains candidate data paths in memory. For bound repositories the
  `iceberg` field in structured GC output reports pre-sweep bytes.
  `recent` includes table objects and private staging inside grace.
  Older objects are classified as `unmarked`, `active_writer`, `history`,
  `orphan` or `aged_staging`. Shared historical paths count once.
  Two subsets of orphan and aged staging bytes are reported separately.
  `reader_deferred` counts bytes held back by live readers. `eligible`
  counts bytes left after planning filters, before final identity checks.
  Neither confirms deletion. Dry runs estimate age with local time. Live sweeps require representable provider time.
  A traversal or read failure prevents file collection. An active retained Git
  reader defers table deletion for that sweep. Inventory accounting adds
  no storage requests. When the plan includes table deletions, each
  mixed deletion batch rechecks ownership with one control GET and one
  clock PUT and HEAD before individual identity checks, excluding retries.
- **Uploads** share the repository GC writer fence at promotion. Each PUT,
  multipart request that writes or completes content, and catalog metadata
  write extends a durable, provider-timestamped table protection window. This
  keeps files protected after the upload response and through publication.
  Identical retries refresh the marker even when the object did not change.
  A table must be inactive for at least three days before a sweep considers
  its objects, and each candidate must also be at least that old. The sweep
  holds exclusive admission through the deletion executor, and `--force`
  preserves these rules. Use `crab gc --scope repo --dry-run` to see the
  eligible table object count before a destructive sweep.

Cleanup applies to table storage bound to a Crab Server repository identity.
Operators need to upgrade every writer replica before running table-aware GC.
Unmarked tables remain protected until a participating writer records table
activity.

Future qualification covers a persistent traversal index, larger
compaction groups, partitioned tables, delete-bearing and v3 rewrites, and
provider-specific safety under replica loss. History windows and administrative
purge remain design work. Deleting a repository does not purge its storage.

## Authorization and credentials

- Catalog requests are signed with SigV4, using an S3 access key.
  `auth/s3_keys` owns verification on the public listener and resolves the key
  as the S3 listener does (`s3_credential`,
  `crates/crab-server/src/auth/s3_keys/mod.rs:175`). The S3 listener's own
  verifier cannot be reused. `s3s` 0.14.1 keeps its signature module private
  and accepts only the `s3` and `sts` signing names
  (`src/ops/signature.rs`), and catalog clients sign for `execute-api` by
  default.
- The verifier computes the payload hash from the body it received and treats
  `x-amz-content-sha256` as an ordinary signed header, because clients put
  different values in it. It accepts the region and signing name that the
  credential scope carries. It requires the signature in the `Authorization`
  header and rejects a request whose date is more than 15 minutes from the
  server's clock. The signature covers `Host`, so a proxy in front of the
  public listener must pass that header through unchanged.
- Cookies and personal access tokens never authenticate catalog requests. The
  server refuses personal access tokens outside Git transport and the GitHub
  API (`crates/crab-server/src/auth/git_tokens.rs:66`). They also have no
  read-only scope: `repo` allows up to Admin
  (`crates/crab-server/src/auth/personal_tokens.rs:112`). S3 keys have
  read and write scopes (`crates/crab-server/src/auth/s3_keys/mod.rs:63`).
- Every request runs `app::membership` and the organization's S3 policy: read
  for loads and write for changes, capped by the key's scope. A signed key can
  read a public repository. Unsigned requests answer 401, as the S3 listener
  refuses them today.
- A key acts with its account's individual, organization, and team grants and
  no identity-provider group claims
  (`crates/crab-server/src/auth/s3_keys/mod.rs`). Access that is granted only
  through an identity-provider group therefore does not reach tables. This is
  the S3 listener's rule today.
- A client can request `vended-credentials` through
  `X-Iceberg-Access-Delegation` or refresh via the table's credentials route.
  The credentials expire after at most 15 minutes and work only under that
  table's UUID in Crab's S3 gateway. Reads use current repository access.
  A write credential also requires a writable branch at issuance and current
  write authority at use. Revoking the account key invalidates its delegated
  credentials. The catalog and other S3 buckets require account credentials.
- S3 keys belong to accounts. A pipeline therefore runs with an account's key,
  because Crab has no organization-owned S3 key, and deploy and automation
  tokens work only on Git transport.
- Engines whose REST catalog client lacks SigV4 need OAuth2. Milestone 5 adds
  the client-credentials flow with the S3 key as the client ID and secret, as
  lakeFS does. The server then issues short-lived catalog tokens, which is a
  new credential class.

## Contracts this design changes

Each item changes or adds a contract that other code and operators rely on.
The first three change written rules and need explicit approval.

1. **S3 writes go through publication.** `crates/crab-server/AGENTS.md` says
   that `src/s3/` writes only through `receive::publish_objects`. Table
   storage writes create objects directly and never touch a ref. Branch writes
   are unchanged.
2. **Only the S3 listener resolves S3 key secrets.** The catalog's SigV4
   verifier on the public listener would also resolve them, for catalog routes
   only. The alternative keeps the rule by serving the catalog on the S3
   listener, under a path that no bucket can use. It needs a second router,
   limits, and error mapping in front of the S3 service.
3. **GC writers hold shared admission.** The GC roadmap requires every writer
   to a GC-managed namespace to hold shared admission from upload through
   publication. Engine uploads to `tables/` are exempt and rely on the safety
   window.
4. **Storage layout.** `tables/` is a new repository-local namespace, a
   persistent contract of `crab-storage`.
5. **Owner namespace.** The bucket shape `<32 hexadecimal digits>--tables` is
   reserved, and configuration validation rejects an owner of that shape.
6. **Git tree.** `.iceberg/` at the repository root is reserved for the
   catalog. The pointer and marker formats are permanent once released.
7. **Repository Cell.** Idempotency reservations are a new feature with
   explicit preparation.
8. **Boundary.** Catalog routes are a new request class that only SigV4
   authenticates.

## Implementation ownership

The preview keeps the `crab-iceberg` responsibilities below in
`crates/crab-server/src/iceberg/` (`names.rs`, `tree.rs`, `metadata/`) until
the metadata engine decision is made.

| Owner | Responsibility |
| --- | --- |
| `crates/crab-storage` | The `tables/` keys in `StoreLayout`, which owns every repository-local path. |
| `crates/crab-iceberg` (new) | Name rules, the pointer and namespace marker formats, pointer validation, requirement and update application through `iceberg`, the table rules, metadata file naming, and reachability walks. No HTTP, authorization, or publication policy. |
| `crates/crab-server/src/iceberg/` (new) | REST routes, warehouse and prefix resolution, the commit protocol and its branch turns, idempotency reservations, limits, and error mapping. Publishes only through native receive, with a table-commit publication that carries its plan ID. |
| `crates/crab-server/src/auth/s3_keys/` | SigV4 verification of catalog requests. |
| `crates/crab-server/src/server/http/boundary.rs` | The catalog request class: SigV4 only, no cookies, and repository resolution for owner dispatch. |
| `crates/crab-server/src/s3/` | Table storage buckets: create-only writes, reads, listing, multipart uploads, refused deletes, and their admission pools. |
| `crates/crab-server/src/git/receive/` | The archive and mirror check, shared by publication and table file writes. |
| Repository Cell | Idempotency reservations, modeled on file commands, with explicit preparation. |
| Canonical GC engine | Table reachability as roots, table storage as a candidate source, and derived reachability metadata. |
| `packages/ui` | Table changes in pull requests (Milestone 3). |
| `packages/web/content/docs/` | User documentation, shipped with each milestone. |

## Dependency

The catalog must apply 23 `TableUpdate` types and check 8 `TableRequirement`
types, as listed in the REST specification. It must also maintain metadata and
snapshot logs and assign sequence numbers, and for format 3 row IDs.
`iceberg` 0.11 provides `TableRequirement::check`, `TableUpdate::apply`, and
`TableMetadataBuilder::build`, plus the Avro readers that cleanup needs
([documentation](https://docs.rs/iceberg/0.11.0/iceberg/)).

The crate requires arrow `^58.4`,
parquet `^58.4`, apache-avro `^0.21`, reqwest, and tokio; storage backends
live in a separate crate that Crab does not need. The workspace already
builds arrow 55 and 60 and parquet 55 and 59 (`Cargo.lock`), so the server
would build a third arrow and parquet line.

Isolating the dependency in
`crab-iceberg` keeps it out of every other crate. The alternative is a Crab
implementation of the table metadata rules. It avoids the dependency but makes
Crab responsible for specification conformance across format versions.

The Iceberg Java 1.11 reference, through Spark 4.0.3, wrote an upgraded v3
table with legacy and lineage snapshots and a Puffin deletion vector.
Iceberg Rust 0.11 reproduced Java's v2-to-v3 metadata upgrade and parsed
the same Avro files with matching row ranges and vector location, offset,
and length.

Its metadata builder also implements encryption key updates.
The Rust parser accepted nanosecond timestamps and variant, and refused
`unknown`, `geometry`, and `geography` in Java-compatible v3 schemas. Crab
retains the schema JSON for those types.

The Rust manifest reader materializes decoded entries and its file reader reads
whole files. Crab's publication boundary needs independent limits on Avro
blocks, expanded bytes, records, and referenced object ranges, even if the
metadata builder is adopted later.

The server keeps its bounded Avro reader
and managed-storage policy. Spark covers v3 publication, variant values,
and historical reads. The gate verifies a v2 position delete carried into a
v3 vector and checks replacement vectors and row identity after a merge.

A second fixture upgrades a PyIceberg equality delete, reinserts the deleted
key, adds a vector and verifies current and historical rows after a sorted
Spark rewrite. Another fixture rewrites Avro as Parquet after a rename,
integer, float and decimal widening and addition of a defaulted field.

It rejects an attempted initial default change without moving the metadata
pointer. Iceberg Java reads the new write default. Spark compares live
values, nulls and lineage, then reads the old snapshot.

DuckDB and Trino query Spark's v3 table with initial
defaults and deletion vectors, and both engines round-trip a nanosecond
timestamp. DuckDB applies the write default on insert. Spark 4.0.3 reads the
initial default for older rows and rejects inserts that omit the defaulted
column.

Encrypted manifest lists require a key manager and bounded decryption
before dependency validation.

SigV4 verification needs no new dependency. `crab-server` already depends on
`sha2` and `hmac`.

## Delivery milestones

| Milestone | Scope | Finish line |
| --- | --- | --- |
| **1. Table storage** | `<repository-id>--tables` buckets on the S3 listener: create-only writes with identical-retry success, ranged reads, listing, multipart uploads, refused deletes, write admission (key scope, S3 policy, archive, and mirror), separate admission pools, and the reserved owner shape. Decide the multipart path and which replicas serve table reads. | PyIceberg with a SQL catalog creates a table in table storage and appends twice, and DuckDB reads both snapshots by metadata location. Overwrites and deletes fail, and a retried identical upload succeeds. An archived repository refuses uploads. The table stays readable after the repository is renamed and transferred. A scan and a write at the target concurrency (proposed: 64 concurrent range reads and 16 concurrent uploads) finish with no throttled request, and throughput per replica is recorded. |
| **2. Native catalog** | `crab-iceberg`, SigV4 verification with S3 keys, the routes under [Endpoints](#endpoints), the table rules, the commit protocol with branch turns, idempotency, multi-table transactions, and limits. | PyIceberg and Spark create and append on `dev` with one S3 key each, and `main` does not see the table. Trino reads it. Spark CTAS lands through a staged create. A read-scoped key loads tables and is refused commits. Two writers race on one table: one gets 409 and succeeds after refreshing. Eight writers to eight tables on one branch all land. A server killed after publication answers the retried key with the published result, and the branch has one Git commit. A protected `main` refuses direct commits. A two-table transaction lands as one Git commit. A killed Spark write and a failed insert leave the table readable although their file deletes are refused. DuckDB attaches the catalog with SigV4, or the gap is recorded for Milestone 5. Commits per second per branch and the metadata bytes written per commit are measured. |
| **3. Branch workflows** | Pull request table diffs, table conflicts in merges, the merge check for pointers outside the target's table storage, and repository-level warehouses with the ref as a namespace level. | A pull request shows a schema change and record counts, then merges code and table together. A tag reproduces the earlier rows after more commits. Trino reads two branches through one catalog. A fork's pull request that changes a pointer is refused with a reason. |
| **4. Production operation** | Snapshot expiration, file removal in the GC engine with incremental reachability, history retention, table purge, history-preserving external imports, metrics and audit events, and replication and backup qualification. Benchmarks. | After expiration and removal on `main`, the old tag still reads its rows. Unpublished uploads and failed metadata disappear after the safety window. A purged table is gone from storage and says so on every ref. A restored backup and a replicated repository read their tables. Commit latency, scan throughput, and object-store request cost are measured against lakeFS and S3 Tables on one workload. |
| **5. Reach** | OAuth2 sign-in with S3 keys, v3 compaction, expanded browser table queries, and an S3 Tables control-plane adapter if AWS client compatibility becomes a product requirement. | Set by each design. |

The preview supports writing an Iceberg table on a branch, querying it
with Trino, reviewing its schema and snapshots in a pull request, and
reproducing earlier results from a tag. Expiration alone does not reclaim
bytes reachable from Git history. The RustFS gate exercises tagged reads
after scheduled compaction and repository GC.

The standalone gateway's ecosystem matrix already round-trips PyIceberg with
a SQLite catalog through branch paths
(`crab/scripts/e2e/s3_gateway_ecosystem.py:570`). That qualifies object
semantics only. Milestone 1 repeats it against table storage.

## Risks and open questions

- **Data-plane capacity.** Every table byte passes through a Crab server, so
  a large scan is bounded by the servers' network and CPU, not by the object
  store's. Milestone 1 measures this before the catalog is built on it. If it
  is not enough, direct access to the backing store needs new table locations
  or remote signing with an address mapping, and neither is designed.
- **Commit rate and metadata growth.** Every catalog commit is a Git
  publication. It also writes a full metadata file, which stays as long as its
  Git commit does. A metadata file grows with the snapshot list, so without
  expiration the total grows with the square of the commit count. A writer
  that commits every minute writes 1,440 metadata files a day. The size limit
  bounds one file, expiration bounds the snapshot list, and the history window
  bounds the total. Consecutive metadata files are nearly identical, so
  storing them through Crab's chunk store, or honoring
  `write.metadata.compression-codec`, are options to qualify. S3 Tables
  refuses operations on tables whose metadata file exceeds 50 MB. Milestone 2
  must measure commits per second per branch and bytes per commit before Crab
  advertises streaming writes.
- **Automation fan-out.** Each catalog commit is a push. It queues webhooks,
  synchronizes pull requests, and can start CI. Milestone 2 measures this and
  decides whether catalog commits need a quieter path.
- **Maintenance on protected branches.** An expiration commit is a direct
  commit, so a protected `main` refuses it. Milestone 4 must choose between a
  ruleset bypass for the maintenance actor and expiration through pull
  requests.
- **Repository identity in locations.** Table locations embed the repository
  UUID. Forks, mirrors, and a push to another server therefore carry unusable
  pointers, and moving a table between repositories means rewriting its paths,
  for example with Iceberg's `rewrite_table_path`.
- **Imports and external files.** Pointers that resolve to external files fail
  publication validation. Register and `add_files` workflows must first copy
  their data into the target table's storage.
- **Pipeline identity.** Pipelines sign in with an account's S3 key. An
  organization-owned key or a service identity is not designed.
- **Engines without SigV4.** The catalog requires a REST client that signs with
  static keys. The release gate uses DuckDB's SigV4 mode against Crab Server.
- **Views.** Each engine needs a stored SQL representation in a dialect it
  understands. dbt view materializations still need qualification.
- **Table-aware merge.** Replaying snapshots across branches is safe only for
  appends with the same schema and partition spec. Field IDs assigned
  independently on two branches cannot be merged.
- **Format 3.** Engine support varies by type and operation. The v3 gate
  covers selected Spark, DuckDB, and Trino workloads on RustFS. The cloud
  providers and geospatial data still need their own data-path qualification.
- **Retention default.** Keeping all history is safe but never frees data
  that history reaches. The opt-in window is a per-repository product
  decision.
- **S3 Tables control plane.** ARNs, single-level namespaces, and
  `versionToken` semantics across branches are not designed.

## References

- [Iceberg REST catalog OpenAPI](https://github.com/apache/iceberg/blob/main/open-api/rest-catalog-open-api.yaml):
  endpoints, requirements and updates, commit errors, and `Idempotency-Key`
- [Iceberg table specification](https://iceberg.apache.org/spec/)
- Iceberg Java:
  [`RESTSessionCatalog`](https://github.com/apache/iceberg/blob/main/core/src/main/java/org/apache/iceberg/rest/RESTSessionCatalog.java)
  (staged-create updates, idempotency headers, and view routes),
  [`ErrorHandlers`](https://github.com/apache/iceberg/blob/main/core/src/main/java/org/apache/iceberg/rest/ErrorHandlers.java)
  (commit errors),
  [`ExponentialHttpRequestRetryStrategy`](https://github.com/apache/iceberg/blob/main/core/src/main/java/org/apache/iceberg/rest/ExponentialHttpRequestRetryStrategy.java),
  [`AuthManagers`](https://github.com/apache/iceberg/blob/main/core/src/main/java/org/apache/iceberg/rest/auth/AuthManagers.java),
  [`AwsProperties`](https://github.com/apache/iceberg/blob/main/aws/src/main/java/org/apache/iceberg/aws/AwsProperties.java),
  [`RESTSigV4AuthSession`](https://github.com/apache/iceberg/blob/main/aws/src/main/java/org/apache/iceberg/aws/RESTSigV4AuthSession.java),
  [`TableProperties`](https://github.com/apache/iceberg/blob/main/core/src/main/java/org/apache/iceberg/TableProperties.java),
  and
  [`SparkCatalog`](https://github.com/apache/iceberg/blob/main/spark/v4.0/spark/src/main/java/org/apache/iceberg/spark/SparkCatalog.java)
- PyIceberg:
  [configuration](https://py.iceberg.apache.org/configuration/),
  [REST catalog client](https://github.com/apache/iceberg-python/blob/main/pyiceberg/catalog/rest/__init__.py),
  and
  [table commits](https://github.com/apache/iceberg-python/blob/main/pyiceberg/table/__init__.py)
- Trino:
  [REST catalog properties](https://trino.io/docs/current/object-storage/metastores.html),
  [`TrinoRestCatalog`](https://github.com/trinodb/trino/blob/master/plugin/trino-iceberg/src/main/java/io/trino/plugin/iceberg/catalog/rest/TrinoRestCatalog.java),
  and
  [`IcebergMetadata`](https://github.com/trinodb/trino/blob/master/plugin/trino-iceberg/src/main/java/io/trino/plugin/iceberg/IcebergMetadata.java)
- [DuckDB Iceberg catalogs](https://duckdb.org/docs/2.0/core_extensions/iceberg/catalogs.html)
- [Amazon S3 Tables Iceberg REST endpoint](https://docs.aws.amazon.com/AmazonS3/latest/userguide/s3-tables-integrating-open-source.html),
  [access management](https://docs.aws.amazon.com/AmazonS3/latest/userguide/s3-tables-setting-up.html),
  and [maintenance](https://docs.aws.amazon.com/AmazonS3/latest/userguide/s3-tables-maintenance.html)
- [lakeFS Iceberg REST catalog](https://docs.lakefs.io/iceberg/): identifiers,
  staging, merge conflicts, and Tables Cleanup
- [iceberg-rust 0.11](https://docs.rs/iceberg/0.11.0/iceberg/)
- [Multi-tenant S3 access](crab-server-s3.md) and the
  [server's S3 reference](../../../crates/crab-server/docs/s3.md)
