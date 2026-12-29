# Lance and LanceDB in Crab Datasets

**Development status, 29 December 2026.** Start with
[native indexed retrieval](#native-indexed-retrieval),
[the Data Studio editor](#review-and-publish-in-data-studio),
[implementation limits](#implementation-and-production-considerations)
and [qualification results](#initial-qualification). The [delivery plan](#delivery-plan)
records the release gates. The REST catalog remains read-only.
The [coordinator](../../../crates/crab-server/docs/repository-apis.md#publish-one-lancedb-transaction)
publishes a batch of up to 100 row changes as one Lance version and one Git commit.

Git selects the published repository state. [Lance](https://lance.org/format/table/)
describes a table at one version. [LanceDB](https://docs.lancedb.com/oss/v0-42-1/search/vector-search)
executes retrieval against a local import. Server-side exact search uses
verified Lance files. Keep Parquet as a first-class
source and the existing interchange format. No automatic conversion of the
repository, embedding service, separate database daemon or new CLI is required.

| User goal | First deliverable | Prerequisite |
| --- | --- | --- |
| Load a split in a notebook | Phase 1, local import | Existing Parquet source API |
| Use LanceDB over account S3 | Phase 2, qualified client operations | Enabled account listener |
| Browse a committed Lance table | Phase 3a, native rows | Phase 0, verified reader |
| Query a Lance split with SQL | Phase 3b, projected scans | Phase 3a and isolated worker proof |
| Find similar examples | Phase 4, optional search | Phase 0 and an eligible Parquet source or phase 3a |
| Review retrieval changes | Phase 5, PR comparison | Phase 4 and comparable evaluation inputs |
| Discover a table through a catalog | Phase 6a, read-only namespace | Phases 2 and 3 |
| Edit rows in Data Studio | Phase 6b, native preview and publication | Writable branch, eligible split and isolated Lance worker |

## What exists today

| Entry point | Current contract | Consequence |
| --- | --- | --- |
| [Data Studio](../../../crates/crab-server/docs/browser.md#data-studio) | Configuration and split at a Git commit, row inspector, profiles, SQL and PR comparison | Reuse the revision picker, row links and comparison view |
| [Manifest resolver](../../../crates/crab-server/src/api/datasets/mod.rs) | Version 1 inline files, version 2 [Parquet inventory](../../../crates/crab-server/src/api/datasets/sharded/inventory.rs), version 3 mixed inline and Lance splits | Each Lance split names a complete table directory and exact version |
| [External reads](../../../crates/crab-server/src/api/datasets/external.rs) | Ordered, paginated Parquet inventory and commit-pinned content URLs, including ready conversions | Start with a local Arrow import. Keep this endpoint's Parquet contract |
| [Preparation jobs](../../../crates/crab-server/src/cells/repository/dataset_jobs.rs) | Repository Cell owns job state, leases and publication receipts. Workers store derived bytes separately | Share admission and recovery. Give each search specification a distinct job identity |
| [Server SQL](../../../crates/crab-server/src/api/datasets/sharded/sql.rs) | Isolated DataFusion execution for Parquet and [native Lance](../../../crates/crab-server/lance-reader/src/sql.rs) | Both enforce the same read-only SQL policy. Browser DuckDB remains Parquet-only |
| [S3 ecosystem test](../../scripts/e2e/s3_gateway_ecosystem.py) | `_test_lancedb` creates a table, appends, searches three vectors and reopens it through the configured gateway | See the separate [account listener results](#account-s3-results) for indexed retrieval and concurrent writers |

The [fixture pins LanceDB 0.38.0](../../scripts/e2e/s3_gateway_ecosystem_requirements.txt).
Keep its results separate from tests of newer clients. The
[account listener and configured gateway](../../../crates/crab-server/docs/s3.md)
have different namespaces, credentials and publication policy. Never point a
configured gateway at storage managed by the server catalog.

## Implementation and production considerations

The [dataset API guide](../../../crates/crab-server/docs/repository-apis.md#native-lance-splits)
covers worker installation, the version 3 manifest, limits, retrieval and
catalog routes. The following choices narrow the initial implementation.

| Area | Development implementation | Production gate |
| --- | --- | --- |
| Account S3 | [Client matrix](../../../crab/scripts/e2e/qualify_lancedb_s3.py) counts requests and commits per operation | Keep tables read-only for other clients until the write and recovery cases pass |
| Native tables | [Parent broker](../../../crates/crab-server/src/api/datasets/lance/worker.rs) mediates reads, Arrow IPC crosses the process boundary | The server image packages the worker. Check seccomp support and aggregate quotas on each host |
| SQL and profiles | One process per bounded request, common SQL policy and a complete small-table profile | Limit logical scan and allocation amplification under hostile input, measure admission under concurrency |
| Exact retrieval | [Preparation](../../../crates/crab-server/src/api/datasets/search/build.rs) seals a self-describing Lance 2.0 file per partition. [Retrieval](../../../crates/crab-server/src/api/datasets/search/mod.rs) scores verified vectors in float64 | Qualify larger partitions, approximate indexes, full-text and hybrid ranking separately |
| Review and reuse | Compare schema, table versions, model, metric and indexed row counts. Reuse verified partitions within one ownership and placement scope | Require a declared, verified unique key for per-record comparison and a judged evaluation set for relevance metrics |
| REST catalog | [Read routes](../../../crates/crab-server/src/api/datasets/lance/catalog.rs) expose one version per binding | Require catalog-managed version support and separately authorized S3. Reject write operations |
| Coordinated writes | [Transaction coordinator](../../../crates/crab-server/src/api/datasets/lance/commit.rs) and [native writer](../../../crates/crab-server/lance-reader/src/edit.rs) for mixed row edits | Existing local indexes and staged LFS fragments share the file publisher. Qualify failure recovery on each deployment |

### Native indexed retrieval

The first [enterprise roadmap](crab-datasets-lance-enterprise.md) change
adds a [retrieval comparison](../../../crates/crab-server/docs/browser.md#compare-retrieval-before-merging)
to same-repository pull requests and Data Studio. [The endpoint](../../../crates/crab-server/docs/repository-apis.md#native-indexed-vector-retrieval)
uses a local IVF_FLAT index at the selected Git tree and Lance version.
The separate prepared exact path below stays available. Neither path
silently switches to the other.

The [browser test](../../../packages/ui/tests/browser/pulls/datasets.e2e.ts)
uses simulated responses for the desktop and [mobile](lance/retrieval-mobile.png)
examples. Here the required article left the top two. The warning is advisory.

![PR retrieval comparison with a missing required article and links to each pinned row](lance/retrieval.png)

The broker permits only `index.idx` and `auxiliary.idx` below a canonical
index UUID for this read. The writer still rejects new index files. A worker
retains up to 8 MiB of index data for the request. Passing all pinned fragments
alongside the chosen index segment keeps unindexed additions searchable.
An explicit comparison additionally reads every live key on each side.
Opening the comparison adds no search requests until the reviewer runs it.

| [Sandbox qualification](../../scripts/e2e/test_lance_ranges.py) | Worker range reads | Bytes in one macOS run | Test ceiling |
| --- | ---: | ---: | --- |
| 32,768 rows × 128 float32, 32 partitions, top two by vector | 24 | 2,705,982 | 64 ranges, below 4 MiB |
| Same index, held-out top ten | 75 | 15,368,750 | 96 ranges, below 16 MiB |
| 512 live rows after a delete and append, key verification on one side | 25 | 30,533 | 32 ranges, below 256 KiB |

These counts precede broker reuse. The first fixture recovered the queried
record. The second recovered a new key above the safe JavaScript integer range
and excluded the deleted row. They do not measure general recall. Budget two
bounded worker invocations per comparison plus one ordinary row page when
using a base row. At most 16 MiB of range payload per worker, zero index
LIST, PUT or DELETE operations and zero retained artifacts. Measure origin
GETs, HEADs, metadata traffic, retries and latency separately for each store.

Run `python -B crab/scripts/e2e/qualify_lance_retrieval.py` from the root with
the debug worker on PATH. The [recall probe](../../scripts/e2e/qualify_lance_retrieval.py)
compares local LanceDB at four probes with the sandboxed adaptive reader on
the **same trained index**. The reference is exhaustive float64 squared L2
over 32,768 float32 vectors of dimension 128 with 32 held-out queries per
distribution. Range counts and bytes cover the adaptive worker only.

| Synthetic distribution | Four-probe recall@10 | Adaptive recall@10 | Probes | Max ranges | Max bytes |
| --- | ---: | ---: | ---: | ---: | ---: |
| Uniform random | 35.0% | 97.2% | 29 | 76 | 15,469,693 |
| 32 separated clusters | 100% | 100% | 2–29 | 75 | 15,437,210 |

The worker estimates each partition as rows times vector width plus eight
bytes per row ID. It budgets floor(1.5 × k) MiB clamped to 3–15 MiB and
visits at most 32 partitions. It attempts at least one. For L2, after two
probes with at least k candidates, it stops when the next squared centroid
distance exceeds four times the nearest. The broker still enforces hard
limits including key checks, metadata and uncovered rows. Reusing immutable
index sizes within one scan avoids a second handshake for each range.

Higher recall costs more reads. The uniform run approached the 16 MiB cap.
Training varies across builds. These synthetic results do not establish
production recall. Gate real workloads with [versioned judgments](../../../crates/crab-server/docs/checks.md#evaluate-a-version-controlled-native-suite)
and compare against exact results before rollout. A rank change can reflect
index training even when the underlying row is unchanged.

### Bounded search cost

The partition key includes the source Git tree or file object ID, exact table
declaration where applicable, model, revision, metric, dimension, selected
columns and format revision. A native table is one partition. Parquet uses
one per file. Reordering files changes the checkpoint end ordinals. Deleting
a file removes its range. Identical content may appear at different ordinals.
A changed model forces a fresh build. Repeated jobs with identical selectors
and specification share a Cell job.

For a cold build with N partitions, budget N reuse-record GETs, at most N
sealed-file PUTs, N reuse-record PUTs and one root PUT, in addition to source
reads, Git lookup and Cell traffic. A collision on conditional create needs
a verified read. A reuse hit needs a record GET and a verified file GET
before checkpointing. A cold query reads one verified root and at most N
partition objects, up to 32 KiB plus 16 MiB. Derived objects use the existing
repository index prefix. There is no derived LIST, HEAD or DELETE on this
path. Physical provider requests, retries, admission failures and cached
reads require separate measurement. The large source-read benchmarks below
do not establish these search costs.

For a 768-dimensional float32 vector, 5,461 rows would use 16,776,192
bytes for just the components. The 8 MiB per-file limit and other fields
reduce the effective limit further. Neither 100,000 nor 10 million vectors
fit this exact path. Reject inputs over budget. Keep larger builds gated
on streaming, partition quotas, checkpoint recovery and measured recall.

### Qualification commands

From the repository root, use the Python environment described under
[reproduction](#reproduce-the-measurements) and install
`lance-namespace==0.8.6`. For the private PR test, export
`PLAYWRIGHT_BROWSERS_PATH` pointing at the Python Playwright browser cache
and run `python -m playwright install chromium` there. The test uses an
isolated home directory. Build the embedded UI first and put the debug
decoder on PATH. Use a fresh fixture directory. Omitting `--rows` selects
the small Git, LFS, native storage, search and browser checks.

```sh
export CRAB_DATASET_QUALIFICATION_DIR="$HOME/Workspace/lance-small"
python -B crab/scripts/e2e/qualify_dataset_lance.py "$CRAB_DATASET_QUALIFICATION_DIR"
RUST_MIN_STACK=16777216 cargo test -p crab-server --locked --lib lance_reads_crab_fragments_with_git_metadata -- --ignored
RUST_MIN_STACK=16777216 cargo test -p crab-server --locked --lib private_lance_qualification -- --ignored --nocapture
RUST_MIN_STACK=16777216 cargo test -p crab-server --locked --lib private_lance_catalog -- --ignored --nocapture
RUST_MIN_STACK=16777216 cargo test -p crab-server --locked --lib lancedb_transaction_publishes_one_commit -- --ignored --nocapture
RUST_MIN_STACK=16777216 cargo test -p crab-server --locked --lib lancedb_on_private_account_listener -- --ignored --nocapture
```

The configured gateway and the account listener are separate implementations.
The configured gateway run with LanceDB 0.38.0 completed create, append,
vector search and reopen on three rows in 2,396 ms. It does not establish
the account listener's write guarantees.

### Account S3 results

LanceDB 0.38.0 used the loopback account listener with a private organization
repository. The client created 256 rows with 48,000 random bytes per row,
appended one row, built IVF_FLAT and launched two concurrent appends. Fresh
processes reopened 256, 257 and 259 rows at three Git commits. The middle
commit still used its vector index. These are client requests, not bucket
operations. LIST counts ListObjectsV2 separately from GET. Body sizes exclude
headers and the injected error response.

| Operation | LIST | GET | HEAD | PUT | POST | Sent bytes | Received bytes | Git commits |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Create | 3 | 0 | 0 | 5 | 2 | 12,301,810 | 1,511 | 3 |
| Append | 1 | 0 | 0 | 3 | 0 | 1,600 | 552 | 3 |
| Reopen old commit and branch | 4 | 21 | 2 | 0 | 0 | 0 | 280,539 | 0 |
| Build vector index | 1 | 6 | 0 | 4 | 0 | 8,781 | 76,466 | 4 |
| Reopen and search index | 2 | 12 | 1 | 0 | 0 | 0 | 87,159 | 0 |
| Two concurrent appends | 6 | 3 | 0 | 6 | 0 | 4,125 | 8,378 | 6 |
| Compare three commits | 6 | 39 | 3 | 0 | 0 | 0 | 318,821 | 0 |
| Interrupt manifest PUT | 3 | 1 | 2 | 3 | 1 | 2,374 | 4,817 | 3 |
| Reopen after interruption | 2 | 17 | 1 | 0 | 0 | 0 | 92,107 | 0 |

Create used five multipart requests. Create, append, index and interruption
each attempted one conditional write. Concurrent append attempted two.
No DELETE or retry after 429 or 5xx occurred in this run. Scheduling can
change the number of requests. A protected branch and a read-only key each
denied a PUT with 403. Revocation and organization S3 disablement each
denied six LIST requests with 403. None of the denial checks advanced Git.

**Read-only recommendation.** Interrupting the final manifest PUT preserved
the last 259 readable rows but still produced three commits. Never treat
individual object publication as a table transaction. Keep shared catalog
writes disabled until the [publication gates](#one-publication-per-accepted-table-update)
pass.

### Private native and search results

The [private test](../../scripts/e2e/qualify_dataset_lance_private.py)
opened a five-row snapshot through Data Studio, followed a nearest-row link
and prepared a new index from the inspector on a second split. It checked
filtered projections, deletion handling, column backfill, profiles and SQL.
A missing fragment failed at the new revision. The old
link still opened. Logout denied both rows and retrieval. A separate
[Crab reconstruction test](../../../crates/crab-server/src/api/datasets/qualification/lance.rs)
read a native Crab fragment alongside Git metadata.

| Action | Full GET | Range GET | HEAD | Dataset PUT | LFS payload bytes |
| --- | ---: | ---: | ---: | ---: | ---: |
| Three pages, Git | 9 | 0 | 9 | 0 | 0 |
| Three pages, LFS | 14 | 4 | 17 | 0 | 2,868 |
| Prepare native vectors | 11 | 4 | 10 | 3 | 3,329 |
| Cold top two | 5 | 0 | 3 | 0 | 0 |
| Three Parquet partitions | 5 | 0 | 2 | 7 | 0 |
| README only | 9 | 0 | 2 | 1 | 0 |
| Reorder and change one file | 7 | 0 | 2 | 3 | 0 |
| Change model revision | 9 | 0 | 2 | 7 | 0 |
| Remove middle file | 6 | 0 | 2 | 1 | 0 |

The fixture counts origin reads including metadata. The LFS page window
also included two background metadata PUTs. No page or search operation
read a whole LFS payload. The cold retrieval transferred 1,841 bytes total.
The test checks derived writes separately from metadata, compares incremental
and clean results, and verifies ordinal shifts, tie order, squared L2,
cosine distance and negative inner product. A Cell test covers checkpoint
recovery and expired lease fencing. Terminating a live replica mid-build,
reopening a tag after cleanup and larger concurrent search remain release gates.

The [catalog test](../../scripts/e2e/qualify_lance_catalog.py) opened two
private splits on the same directory through the unmodified Python namespace
client with separate read-only Git and S3 credentials. Implicit and explicit
lookups returned three rows at version 1 and four at version 2. A mismatched
version returned 404, disabled S3 access returned 403 and token revocation
returned 401.

### Review and publish in Data Studio

The [browser workflow](../../../crates/crab-server/docs/browser.md#review-a-lancedb-update)
connects an exact table version to a Git parent and an accepted commit.
These captures use a disposable private Crab repository and synthetic
24-dimensional embeddings. The fixture exercises ranking and navigation.
Its distances say nothing about semantic relevance.

![Data Studio with the first embedding selected and its nearest rows ranked by cosine distance](lance/search.png)

Select a vector preview to open **Find similar**. Select a result to
open its pinned row. On a writable branch, **Edit rows** starts a draft.
The [row form](lance/form.png) in the [editor](../../../packages/ui/src/features/repository/datasets/lance-rows.tsx)
fetches a single parent row for each update or deletion. It submits only
changed fields for updates, even when the grid hides some columns.

![Draft with an update, a deletion and an append](lance/edit.png)

**Preview changes** checks the values against the Arrow schema. The review
shows the normalized values and keeps long vectors expandable.
The same [mobile review](lance/mobile.png) works on a narrow display.

![Row-level preview on a pinned branch before publication](lance/review.png)

**Publish one commit** uploads fragments over 900 KiB to repository Git LFS,
then submits the reviewed files and their content identities. The receipt
links to the original and published rows. **Review update** accepts a
downloaded recovery file or an external writer's proposal.

![Receipt showing the parent and published row counts and one Git commit](lance/success.png)

In the private browser run, preview left the survey branch unchanged.
Publishing replaced Alpine meadow with Alpine sunrise, removed Glacier
lake and added Cloud forest. The row count stayed at 19. Opening the
receipt confirmed the new values and the deletion. Fetching the branch
confirmed that the published commit had exactly the reviewed parent.

**Usability gate.** Compare with the [LanceDB Console](https://docs.lancedb.com/enterprise/v1-16-1/enterprise/console)
on matched tasks before claiming better usability. Measure completion rate,
elapsed time, wrong-version errors and assistance needed to locate a
neighbor, share a reproducible row, publish a change and recover a lost
response. Use the same fixture, account permissions and experience levels.
Record unavailable actions separately. The
[browser tests](../../../packages/ui/tests/browser/repository.e2e.ts)
cover interaction and error handling. User preference needs separate study.

### Preview read costs

The following local server counters cover the two POST windows for that
19-row table. They include concurrent metadata work. The row form reads
and subsequent count check are separate. No retry was needed.

| Action | Full GET | Range GET | HEAD | LIST | PUT | DELETE | Bytes read |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Preview | 3 | 0 | 3 | 0 | 0 | 0 | 1,554 |
| Publish | 52 | 5 | 17 | 10 | 27 | 2 | 71,502 |

In a sandboxed local probe, one LanceDB table with 200,000 integer IDs
and 24-component float32 embeddings occupied 19,654,942 bytes. An update
changed the ID at offset 100,000 and preserved its embedding. The deletion
targeted the next row. The new row included a full embedding.

| Draft | Worker ranges | Bytes read | New files | Decoded bytes |
| --- | ---: | ---: | ---: | ---: |
| Append only | 2 | 968 | 3 | 1,321 |
| Update, delete and append | 7 | 20,050 | 4 | 2,308 |

These are worker requests before broker reuse. Both append reads were
manifest bytes. Counts exclude page loads, Git metadata, publication and
retries. The [private qualification](../../scripts/e2e/qualify_dataset_lance_private.py)
separately bounds cold LFS payload reads on a small table with prior deletions
and a column stored separately. An update and deletion read 2,868 payload
bytes in four ranges with four payload HEADs and no full payload GET.
Including metadata, the window recorded 4,974 read bytes, seven full GETs,
four ranges, eleven HEADs and no LIST, PUT or DELETE. The test caps cold
payload reads at eight ranges and 256 KiB.

### Indexed tables and large fragments

On Linux ARM64 the release worker ran as UID 10001 on the server's Debian Bookworm
Slim base with a read-only root, no capabilities or network, 8 MiB of
temporary storage and a 1 GiB container memory limit. Missing sandbox
handshakes failed before the first request. The [protocol tests](../../scripts/e2e/test_lance_ranges.py)
cover an indexed edit and bound validation of a fragment larger than
900 KiB to 24 ranges and less than 128 KiB of worker traffic.

A separate 512-row table carried a B-tree and an IVF_FLAT vector index.
Mixed changes, an append and a deletion advanced versions 3 through 6.
After each edit a fresh Lance reader found the replacement by ID and vector,
excluded both old IDs and reported both indexes. Validating a 6,293,651-byte
data fragment in another indexed table requested 15,902 bytes in ten ranges.
These counts cover worker reads only. Uploading or hydrating a new fragment
still transfers the entire object.

In a separate [private Chromium run](../../scripts/e2e/qualify_dataset_lance_private.py)
an append to a B-tree indexed split generated a 1,124,943-byte fragment.
Preview left the branch unchanged. Git fetch confirmed the sole parent and
the rows API returned the complete text from the receipt commit.

| Window | Full GET | Range GET | HEAD | LIST | PUT | Multipart uploads | DELETE | Bytes read |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Preview | 4 | 0 | 3 | 0 | 0 | 0 | 0 | 1,557 |
| Stage and publish | 48 | 32 | 22 | 6 | 27 | 1 | 4 | 1,279,272 |

The upload retained one fragment plus metadata. LFS accounted for one
full GET, one 4 KiB range and two HEADs. The test caps payload reads at one
full GET, eight ranges, four HEADs and the fragment size plus 128 KiB.
Totals include concurrent metadata work. A multipart upload counts as one
store operation here. Count its parts and completion separately when
estimating provider bills.

### Private transaction results

The [transaction qualification](../../scripts/e2e/qualify_lance_commit.py)
pushed a three-row table over Git and raced two appends from the same
parent. Only the winner appeared in history. For each accepted operation,
the test fetched the branch, compared the sole parent and exact changed
paths, and reopened both the advancing split and a split pinned at version 1
through the private catalog and account S3.

| Operation | New Lance files | Decoded delta bytes in one run | Visible Git commits |
| --- | ---: | ---: | ---: |
| Winning append | 3 | 884 | 1 |
| Update | 4 | 1,879 | 1 |
| Delete | 3 | 1,389 | 1 |
| Native mixed update, delete and append | 3 | 894 | 1 |
| Replay after discarding the update response body | 0 | 1,879 resubmitted | 0 |

The native batch targeted live positions after two earlier deletions.
It preserved the exact integer 9,007,199,254,740,993. Submitting its proposal
twice advanced the branch once. The byte counts exclude base64, headers,
Git metadata and the server-generated declaration. Replay after a later branch advance returned the original append
commit. A stale parent, a changed request under the same UUID, a mismatched
repository or epoch, invalid files, protected branch and revoked credential
produced no additional commits. Read-only Git credentials failed on both
coordinator methods.

The indexed split retained its B-tree and IVF_FLAT files across a mixed
transaction. An external append staged a 6,293,651-byte fragment. Missing,
wrong-size and over-budget references left the branch unchanged. Fetching
the accepted commit confirmed the pointer and attributes. Reading through
the private catalog reproduced the full value. Another append hydrated
that LFS-backed parent and reopened the table at 514 rows.

The [ownership test](../../../crates/crab-server/src/api/repository_transfer/tests.rs)
interrupted receipt reads after publication. Once reads recovered, the same
request returned the original commit. After ownership changed, the new
owner could read both versions. Publishing the other draft from the prior
ownership epoch failed with HTTP 409 even though the Git parent still
matched. Separate [publication](../../../crates/crab-server/src/server/peer_e2e_tests/git_publication.rs)
and [push-log tests](../../../crates/crab-server/src/server/peer_e2e_tests/push_log.rs)
cover handoff and crash recovery in shared Git infrastructure. They do not
simulate killing a replica during a Lance commit or measure billed requests.

## Initial qualification

Tested on macOS arm64 with Python 3.14.7 and Rust 1.100.1. The Python
client uses the gateway's LanceDB version. A separate Cargo project compares
native feature sets. Only native browsing and search require the separate reader executable.

| Component | Arrow | DataFusion | Object store |
| --- | --- | --- | --- |
| [Crab Server](../../../crates/crab-server/Cargo.toml) direct dependencies | arrow-array 59.3.3, Parquet 59.3.1 | 54.2.0 | 0.14.2 |
| [SQL engine](https://crates.io/crates/datafusion/54.2.0/dependencies) | 58.4.2 | 54.2.0 | 0.13.2 |
| [Lance 11.0.0](https://crates.io/crates/lance/11.0.0/dependencies) and [LanceDB 0.38.0](https://crates.io/crates/lancedb/0.38.0/dependencies) | 58.4.2 | 54.2.0 | 0.13.2 |

Both upstream crates use Apache-2.0 and declare Rust 1.91. The resolver can
share the SQL engine's Arrow types. Direct server arrays and storage traits
have different crate identities. Keep byte verification in Crab and exchange
bounded batches over the worker boundary.

**Native dependency gate.** With default features disabled, Rust
`lancedb` 0.38.0 fails with E0599. [Job errors](https://docs.rs/crate/lancedb/0.38.0/source/src/job.rs)
use `Error::Http` at lines 56 and 66, but the [error enum](https://docs.rs/crate/lancedb/0.38.0/source/src/error.rs)
defines that variant only with `remote`. Enabling `remote` compiled the crate
in the isolated project. Leave it out of Crab. The isolated worker uses Lance directly for reads and sealed search files.
Requalify the native LanceDB dependency before adopting its index engine.

### Native read boundary

The [standalone Rust reader](../../../crates/crab-server/lance-reader/src/main.rs)
uses Lance 11.0.0 with default features disabled. Its
[lockfile](../../../crates/crab-server/lance-reader/Cargo.lock) resolves one Arrow
version. The initial debug build occupied 402,291,424 bytes. With SQL and
partition support it occupied 431,401,440 bytes, with debug symbols disabled. The dependency tree still
includes an HTTP client through Lance Namespace. Restrict network access
at the process boundary.

```text
Private Crab repository at one Git commit
  │ /lfs-content?rev=…&path_hex=…   (authenticated, HTTP 206)
  ▼
Python broker ── verified bytes ──► sandboxed Lance reader
              ◄─ range requests ──┘          │
              ◄───────── Arrow IPC ──────────┘
```

The [server test](../../../crates/crab-server/src/api/datasets/qualification/lance.rs)
links immutable fixture files into the existing physical Git LFS test store.
Crab verifies their size and SHA-256 before publication. Stock Git pushes
the corresponding pointers. The [broker](../../scripts/e2e/lance_ranges.py)
binds a fixed inventory and exact revision per scan. Only declared names
map to Crab requests. Each response must have the requested range and
length. The broker checks the bytes against the independent input before
passing them over a private pipe. No repository credentials enter the worker.
The [protocol tests](../../scripts/e2e/test_lance_ranges.py) reject foreign
paths, oversized or truncated messages, ignored ranges, mismatched offsets
and incorrect content.

The reader opens an explicit table version in an empty store registry with
only a pipe-backed memory store. It rejects alternate bases, listings, writes
and more than 1,000 fragments. The broker bounds every operation to 128
messages, 4 MiB per read, 16 MiB total and a 1 MiB result. A scan can
reuse its own last 128 KiB of a manifest or 64 KiB of a data file. This
combines adjacent reads without carrying authority into another request.

The macOS launcher denies access by default and allows loader support,
the executable, randomness and private scratch directory creation and removal.
The [Linux worker](../../../crates/crab-server/lance-reader/src/linux.rs)
sets a 1 GiB address-space ceiling. It initializes the
[default spill store](https://docs.rs/crate/lance-io/11.0.0/source/src/spill.rs)
in private scratch, then applies a [seccomp](https://docs.rs/seccompiler/0.5.0/seccompiler/)
allowlist to all threads. It cannot open files to spill after that point.
The parent owns scratch cleanup. Both workers check that opening the hosts
file and binding a loopback socket fail before reading private input.
CPU time is limited to 15 seconds. The qualification broker allows 30 seconds
of wall time. The server broker allows 20 seconds after admission and accepts up to 8 MiB of results or 16 MiB
for a draft containing both the diff and base64 files.

To exercise the worker from the repository root, build it as described in
the [server guide](../../../crates/crab-server/docs/repository-apis.md#native-lance-splits).
Use a Python environment with PyArrow and LanceDB 0.38.0. Confirm that
the sandbox test runs without a skip.

```sh
export PATH="$PWD/crates/crab-server/lance-reader/target/debug:$PATH"
python -B -m unittest discover -s crab/scripts/e2e -p test_lance_ranges.py -v
```

### Reproduce the measurements

Use macOS or Linux with the Rust toolchain, protoc, Git, Python 3.14,
Chromium and the [built UI](../../../packages/ui/README.md#checks).
On Linux the reader requires seccomp thread synchronization. From the repository
root in a fresh virtual environment, choose an unused output directory.
Allow about 1 GB for 100,000 rows or 100 GB for 10 million rows, plus build
outputs. The fixtures and reports stay in that directory. Only run this
test on a local filesystem that supports hard links.

```sh
python -m pip install lancedb==0.38.0 pylance==11.0.0 pyarrow==25.0.1 'fsspec[http]==2026.7.0' requests==2.34.2 playwright
python -m playwright install chromium
cargo build --locked --manifest-path crates/crab-server/lance-reader/Cargo.toml
export PATH="$PWD/crates/crab-server/lance-reader/target/debug:$PATH"
python -B -m unittest discover -s crab/scripts/e2e -p test_lance_ranges.py
export CRAB_DATASET_QUALIFICATION_DIR="$HOME/Workspace/lance-100k"
python -B crab/scripts/e2e/qualify_dataset_lance.py "$CRAB_DATASET_QUALIFICATION_DIR" --rows 100000
RUST_MIN_STACK=16777216 cargo test -p crab-server --locked --lib private_lance_qualification -- --ignored --nocapture
cargo test -p crab-server --locked --lib lancedb_reopens_a_private_paginated_split_in_source_order -- --ignored
```

Repeat the generation and private qualification commands with a new directory
and `--rows 10000000` for the large fixture. Omit `--rows` to check just the
versioned table and private browser import. The
[generator](../../scripts/e2e/qualify_dataset_lance.py) writes `report.json`
with package versions, reference rows, exact neighbors and HTTP traces.
The [private client](../../scripts/e2e/qualify_dataset_lance_private.py)
writes `private.json` with separate worker, HTTP and object-store measurements.
In each trace, offsets are zero-based with an exclusive end. `native` records
individual worker reads and `http` records the requests after suffix reuse.
The `payload_*` fields are the LFS subset of the origin counts. The
`operations` map breaks down writes and directory operations by prefix.

### Reference results

| Probe | Observed result |
| --- | --- |
| Lance storage 2.1, table versions 1 and 3 | All six original rows and five live rows after deletion and column backfill matched Parquet |
| Project three live IDs after opening version 3 | IDs 8, 1 and 7. Local Lance counters recorded 3 operations and 1,075 bytes |
| Two-page authenticated HTTP fixture | 2 inventory GETs, 2 HEADs and 2 range GETs. Parquet bodies totaled 3,603 bytes |
| Reopen local table and search without an index | All five rows in source order. Query `[4.25, 1.0]` returned IDs 4, 2 and 7 first |
| Failure cases | Pending conversion, revoked access, inconsistent revision and existing destination rejected |

### Private repository results

The built Data Studio UI used a real Crab Server test router with a local
identity provider, private repository and separate read and write tokens.
The fixture protects `main`, so the test pushes to `survey`. It chooses
**Use with… → LanceDB → Copy Python** in Chromium, captures the clipboard
write and executes the copied block. The read token is supplied at the prompt.

After inventory page one, a writer replaces the last shard's ID 32 with 99.
The branch resolves to the new commit. Page two and all content reads still
refer to the original commit. Reopening the table returned IDs 0 through 32
in order, matched the saved selection and ranked ID 32 first for its vector.
Anonymous requests failed. After revocation, both inventory and content
returned 401. A pending JSONL conversion returned 409.

The [private source tests](../../../crates/crab-server/src/api/datasets/tests.rs)
also reopened Crab-native and Git shards in order and loaded a Git and LFS
split through Hugging Face Datasets. The native reader separately reopened
both Lance versions through the private LFS endpoint. The Arrow batches
matched the Parquet reference including nulls, vectors, deletes and backfills.

| Exact snapshot | Live IDs in order | HTTP range reads |
| --- | --- | --- |
| 1 | 8, 2, 5, 1, 4, 7 | Manifest and original fragment |
| 3 | 8, 2, 1, 4, 7 | Manifest, deletion file and both column files |

### Physical scale results

The paired tables use 10,000 rows per shard, 768 float32 components per
vector, and three int64 fields (`id`, `group_id`, `twice`). The generator
uses seed 42. These totals include actual encoding and metadata. Each Lance
table has one manifest, one transaction and a version hint in addition to
its data files. Only the manifest and dependencies enter the pinned read.

| Rows | Data files per format | Uncompressed Parquet bytes | Lance bytes |
| ---: | ---: | ---: | ---: |
| 100,000 | 10 | 310,133,190 | 307,723,349 |
| 10,000,000 | 1,000 | 31,013,319,000 | 30,789,173,166 |

Run on a shared Apple M5 Pro with 24 GiB RAM and local SSD. Timings include
loopback transport and, for Lance, starting a fresh sandbox. The object-store
counter wraps disk-backed LFS and in-memory metadata. It counts Crab storage
operations including Git and authorization metadata. The byte counts exclude
HTTP headers. These measurements do not include provider billing or WAN
latency.

Read triples below count **full GET / range GET / HEAD**. Origin bytes
sum successful object body ranges, including metadata. LIST counts refer
to local store calls. The fixture has no provider pagination. DELETE counts
individual keys. There were no multipart uploads or copies.

#### Publication and preparation

The fixture links existing objects, so these totals exclude client uploads.
Validation reads all paired objects plus the six versioned reference files.
Git receive then reads each new LFS object again, including the manifest.
Do not budget these reads as part of a page view. The Lance probe starts
with a declared inventory and needs no Parquet preparation.

| Rows | Step | Origin reads | Origin bytes | PUT | LIST |
| --- | --- | ---: | ---: | ---: | ---: |
| 100k | Validate both | 57 / 0 / 27 | 617,870,942 | 29 | 0 |
| 100k | Push Lance | 25 / 0 / 5 | 307,729,371 | 0 | 1 |
| 100k | Push Parquet | 17 / 0 / 5 | 310,152,914 | 2 | 0 |
| 100k | Prepare Parquet | 25 / 32 / 13 | 1,467,498 | 33 | 0 |
| 10M | Validate both | 4,014 / 0 / 2,007 | 61,802,409,861 | 2,007 | 0 |
| 10M | Push Lance | 1,093 / 7 / 6 | 30,789,754,159 | 4 | 8 |
| 10M | Push Parquet | 1,072 / 0 / 5 | 31,014,178,081 | 2 | 3 |
| 10M | Prepare Parquet | 2,096 / 3,009 / 1,009 | 146,383,430 | 3,091 | 10 |

Preparation wrote 33 and 3,065 derived dataset objects respectively.
The remaining PUTs and all LISTs were metadata operations. No keys were
deleted during setup.

#### First 25 rows, three scalar columns

Each cell uses ten sequential page requests. Cold evicts Crab's sharded
dataset cache before each request. Warm keeps it. Git and OS caches stay
live. The table reports the first request's counts, median latency and
nearest-rank p95 (the maximum of ten). Each Parquet request uses one rows
API call. Each Lance scan opens a new worker.

| Rows | Reader | Origin reads | Origin bytes | LFS bytes | p50 / p95 ms |
| --- | --- | ---: | ---: | ---: | ---: |
| 100k | Parquet cold | 8 / 1 / 5 | 248,136 | 240,231 | 10.7 / 34.8 |
| 100k | Parquet warm | 3 / 0 / 3 | 1,186 | 0 | 12.9 / 26.8 |
| 100k | Lance cold | 9 / 2 / 5 | 71,050 | 67,738 | 50.8 / 126.9 |
| 100k | Lance warm | 9 / 2 / 5 | 71,050 | 67,738 | 47.1 / 65.7 |
| 10M | Parquet cold | 12 / 5 / 5 | 273,471 | 240,231 | 10.5 / 55.9 |
| 10M | Parquet warm | 3 / 0 / 3 | 1,201 | 0 | 3.5 / 3.9 |
| 10M | Lance cold | 10 / 14 / 6 | 291,548 | 196,608 | 55.9 / 215.9 |
| 10M | Lance warm | 10 / 2 / 6 | 200,180 | 196,608 | 54.1 / 71.9 |

For the next nine cold 10M requests, Parquet used 8 / 1 / 5 reads and
264,353 bytes. Lance used 10 / 2 / 6 and 200,180 bytes. All paired cold
pages met the [twofold read and byte limits](#cost-and-performance-gates).
No sequential page downloaded a full data shard or issued a PUT, LIST or DELETE.

The broker combined eight native reads at 100k and ten at 10M into two
HTTP 206 responses per scan. At 100k it read the 2,202-byte manifest.
At 10M it read the last 131,072 bytes of the 175,336-byte manifest. Both read the
last 65,536 bytes of the first 30,763,764-byte fragment. Warm Parquet
avoided LFS entirely. Lance repeated both transfers and was slower.

In a separate local replay of the projected scans, a fresh Python parent
measured child peak RSS of 47.7 and 52.6 MiB using `getrusage(RUSAGE_CHILDREN)`.
Worker scratch held zero file bytes at each range request and at exit.
Sampling cannot exclude transient files between those observations.

#### 32 concurrent readers

One simultaneous group per case, with no client retries or cancellations.
Latency covers successful requests. Totals include partial reads before
an HTTP 429. No request listed or changed dataset objects. The 100k warm
Parquet group also recorded two metadata PUTs.

| Rows | Reader | HTTP 429 | p50 / p95 ms | Origin reads | Origin bytes |
| --- | --- | ---: | ---: | ---: | ---: |
| 100k | Parquet cold | 0 | 138.7 / 154.0 | 80 / 1 / 98 | 276,600 |
| 100k | Parquet warm | 0 | 42.1 / 57.6 | 64 / 0 / 96 | 39,266 |
| 100k | Lance cold | 5 | 260.2 / 274.8 | 243 / 55 / 147 | 1,920,304 |
| 100k | Lance warm | 7 | 335.4 / 353.3 | 229 / 54 / 147 | 1,786,350 |
| 10M | Parquet cold | 0 | 28.2 / 35.5 | 95 / 1 / 98 | 299,182 |
| 10M | Parquet warm | 0 | 19.0 / 31.9 | 90 / 0 / 96 | 36,030 |
| 10M | Lance cold | 4 | 241.3 / 249.9 | 278 / 56 / 176 | 5,604,054 |
| 10M | Lance warm | 3 | 216.5 / 219.7 | 301 / 59 / 183 | 5,940,340 |

Before offering native pages, bound simultaneous workers and share verified
reads without sharing authorization. Recheck admission and tail latency.

#### Private LanceDB import

The read-only token loaded every Parquet shard. Reopening the local table
and checking every ID proved source order at both sizes. Client GETs count
inventory pages. All content GETs used ranges. Import time includes
inventory, table creation and the template's row count. Peak Python RSS
includes the subsequent ID check and excludes the server and browser.

| Rows | Client reads | Origin reads | Origin bytes | Retained bytes | Seconds | Peak MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 100k | 1 / 20 / 10 | 58 / 20 / 92 | 310,153,548 | 307,703,536 | 3.18 | 428.0 |
| 10M | 32 / 2,000 / 1,000 | 11,105 / 4,916 / 9,064 | 31,131,745,656 | 30,786,591,615 | 140.41 | 515.8 |

Each shard cost one client HEAD, three LFS HEADs and two LFS ranges.
The client received 310,133,150 and 31,013,315,000 Parquet bytes respectively.
Neither import issued PUTs or listed or deleted dataset objects. At 10M
the server also recorded **5,832 metadata LISTs and two metadata DELETEs**.
At 100k both counts were zero. The counter identifies only the prefix class.
Trace this overhead on the shared external read path before
estimating cloud bills. A local copy remains readable after token revocation.

These tests use exact local neighbors without an index. Filtered recall,
approximate index costs and server search remain phase 4 gates.

## One search from selection to row

Suppose a reviewer opens `survey/train` on a branch, selects an image and
chooses **Find similar**. The split already contains image embeddings and a
writer has prepared a search index. The image itself stays in the repository.

```text
Data Studio → repository access → Git commit + configuration + split
                                      │
                  ┌───────────────────┴─────────────────┐
                  ▼                                     ▼
          source at commit                      matching receipt
          Parquet or Lance                      in Repository Cell
                  │                                     │
                  │                             verified index reads
                  │                                     ▼
                  │                              Lance decoder
                  │                                     │
                  └── rank stored fields ← verified vectors
                                  │
                         recheck access → row links
```

1. Resolve the branch once with the existing [snapshot path](../../../crates/crab-server/src/api/datasets/mod.rs).
   Return its full commit ID. Bind the selection, index lookup and row links
   to that ID even if the branch moves during the request.
2. Resolve the exact index receipt. Missing preparation leaves the ordinary
   row inspector usable. A read never schedules a build.
3. Verify each partition and its ordinal range. Read the selected vector
   from those partitions. Filter the stored scalar fields, exclude the
   selected row and rank the remaining vectors in the server.
4. Project the requested fields and recheck current access before delivery.
   Opening a result uses the existing row inspector at that commit. Load
   media on demand.

For example, if commit A selects Lance version 42 and commit B selects 43,
a search started at A can only return rows from 42. A README-only change
can retain version 42. Two branches may also contain different manifests
numbered 42. A version number alone is never a cache key.

## Dataset and storage contracts

### Bind a table explicitly

Use version 3 of `crab-datasets.json` for repositories that opt in.
A repository can adopt Lance one split at a time.

```json
{
  "version": 3,
  "configurations": [
    {
      "name": "survey",
      "splits": [
        {
          "name": "train",
          "format": "lance",
          "path": "data/train.lance",
          "table_version": "42"
        },
        {
          "name": "validation",
          "files": ["data/validation.parquet"]
        }
      ]
    }
  ]
}
```

Keep versions 1 and 2 unchanged. In version 3 accept exactly one of the
existing inline shape, the existing Parquet inventory shape or the Lance
shape per split. Reject ambiguous fields before deserializing the current
untagged source enum. Keep existing name, path, card and inventory limits.
Use canonical positive decimal strings for table versions to avoid JavaScript
integer rounding. Require an explicit version on the table's main lineage.
No implicit latest, branch aliases or recursive directory discovery.

The Git tree must contain a self-contained table. Resolve the requested
[Lance manifest](https://lance.org/format/table/) through the pinned reader
and verify its internal version, schema and [required reader features](https://lance.org/format/table/versioning/).
A fragment describes a group of rows and can reference several column files.
Honor deletion files and column backfills. Reject unsupported features,
external bases and external blobs. Defer native secondary index execution
until the corresponding index formats and access paths have been qualified.

| Identity | Contents | Used for |
| --- | --- | --- |
| Snapshot | Repository UUID, ownership epoch, placement generation, full Git commit, configuration, split | Authorization scope, jobs, lineage and links |
| Lance input | Snapshot plus table path, exact version and verified manifest digest | Table reads, profile and query binding |
| Search build | Snapshot plus source identity and canonical search specification digest | Idempotent preparation and receipt lookup |
| Physical artifact | Repository scope, format revision, content digest and byte length | Verified storage and cache reuse |

A manifest digest alone cannot prove that referenced bytes stayed unchanged
across commits. Initially build per snapshot. For later reuse compare the
complete input tree identity or verified ordered source and dependency digests,
schema and specification within one repository scope. Publish a new receipt
for each snapshot. Never reuse across grants by treating a receipt as authority.

### Read only the pinned tree

Keep repository policy in `crab-server`. Start beside the
[sharded source reader](../../../crates/crab-server/src/api/datasets/sharded/source.rs)
and [artifact cache](../../../crates/crab-server/src/api/datasets/sharded/store.rs).
Use the existing Git, Git LFS and Crab content readers. Never construct
physical bucket paths from client strings or pass origin credentials to Lance.

- Translate reader requests into table-relative paths and bounded byte ranges.
  Resolve every component inside the captured tree. Reject traversal, absolute
  paths, alternate schemes, symlinks, submodules and paths outside the table.
  Disable default cloud and local filesystem resolution, including for nested
  metadata. Test the [multiple-base storage model](https://lance.org/guide/object_store/).
- Bind reads to the captured object identity. Validate offsets, lengths and
  integrity with the owning reader. Verify derived objects by digest before
  use. For large artifacts use authenticated blocks with a verified root or
  a bounded fully verified local copy. A whole-file hash cannot verify a
  single arbitrary range in isolation.
- Preserve the sharded reader's admission order. Release the page permit
  before acquiring native projection capacity, then reacquire it. Otherwise
  concurrent requests can wait for one another indefinitely.
- Limit metadata bytes, fragment count, nesting, decoded batch size, concurrent
  ranges, elapsed time and total bytes per operation. Resolve exact paths on
  demand. Fail a missing dependency when touched. Full validation belongs in
  publication or an explicit verification job, outside the page request.
- Run decoders under resource limits. The server mediates access through
  bounded requests over a private pipe. Admit only known files and valid
  ranges. Cancel outstanding reads and release admission, local scratch and
  the pinned Git operation on timeout, disconnect, worker exit or error.

### Preserve row and SQL semantics

Define `row_idx` as the zero-based ordinal in the pinned split's unfiltered
live row order. For Lance, use manifest fragment order and physical row order
within each fragment, skipping deleted rows. Use live row counts and deletion
information to seek. If the reader cannot establish that mapping cheaply,
require an explicit preparation job for a compact ordinal map before random
seeks. Never expose a fragment address or search index offset as a row link.

Keep [row page limits and continuations](../../../crates/crab-server/docs/repository-apis.md#discover-and-query-datasets).
Project columns before decoding. Summarize vectors and binary fields in
the grid, with bounded detail on request. Record schema and live row count
separately from full profiles. Missing statistics mean unknown, never zero.
Only expose filters whose null, type and ordering semantics match Crab.

For server SQL, reuse the planner's read-only subset. Pass projection and
supported predicates to the Lance scan. Send bounded Arrow batches to the
[worker](../../../crates/crab-server/src/sql_worker/mod.rs) under a distinct
input type. Apply residual predicates in DataFusion before limits or aggregation.
The current [Parquet range reader](../../../crates/crab-server/src/sql_worker/ranges.rs)
decodes column chunks and cannot consume Lance files. Compare the
[upstream DataFusion integration](https://lance.org/integrations/datafusion/)
against the same admission and isolation requirements before adopting it.
Start with one local worker. Defer distributed scans and joins.

### HTTP and UI behavior

All paths below are relative to `/api/repos/{owner}/{name}/datasets`.
The API guide lists implemented operations and limits. Use the existing repository boundary,
current membership and private response policy on every path, including cache
hits. Require the existing browser mutation headers for authenticated POSTs.

| Surface | Proposed behavior |
| --- | --- |
| `GET /splits` | Return the resolved commit. Add Lance source, path, table version and available actions for Lance splits. Keep existing split responses stable |
| `GET /rows`, `/profile`, `/sql` | Resolve the same pinned source. Advertise each action only after its gate passes |
| `GET /source`, `/content/…`, `/parquet` | Keep Parquet semantics. Hide Parquet examples for native Lance and reject unsupported split exports |
| `POST /jobs` | Add a writer-only `prepare_search` operation with full revision, configuration, split, request UUID and validated specification |
| `GET /jobs/{job}`, `POST /jobs/{job}/cancel` | Reuse status, retry and cancellation rules. Keep ordinary preparation independent |
| `POST /retrieve` | New read operation for ranked results. Preserve current text `GET /search` and typed `GET /filter` |

Separate browse capability from automatic preparation. Today
[`discover_head`](../../../crates/crab-server/src/api/datasets/index/worker.rs)
queues default-branch splits with `viewer` set. Retain that behavior for
existing eligible sources only. Opening a Lance split must never enqueue
a conversion or search build. Have the [panel selector](../../../packages/ui/src/features/repository/datasets/index.tsx)
use the advertised actions instead of inferring SQL or edit support from
an empty file list.

Use the existing [job status contract](../../../crates/crab-server/docs/repository-apis.md#prepare-a-split)
for accepted jobs, retries and backpressure. For retrieval, return 400 for
invalid inputs, 409 for an absent or stale build, 422 for unsupported source
features and 429 for exhausted admission. Reuse repository denial and missing
resource responses. Surface integrity failures as errors. Never silently
search another commit or substitute an unbounded scan.

## Optional search indexes

### Build and publish

Start with user-supplied vectors. For Parquet, read physical columns in
inventory order, including prepared conversions. Bind display names to
physical fields before hashing the specification. For Lance, scan the selected
live rows. Store source ordinals, vectors and only the fields requested for
filters or full-text search in a derived Lance table. Leave media in place.

1. A writer selects the vector field, dimension, distance metric, model
   identity and revision, filter fields and optional text field. Include the
   tokenizer, index algorithm, parameters, format revision and engine version
   in the canonical specification. Check quotas before accepting the job.
2. Extend [job admission](../../../crates/crab-server/src/api/datasets/jobs.rs)
   and the Cell command together. Include operation and specification in a
   versioned search job key. Ordinary `prepare` receipts cannot satisfy it.
   Retrying the same UUID and body recovers the job. Changed inputs conflict.
3. The [preparation worker](../../../crates/crab-server/src/api/datasets/index/worker.rs)
   claims a renewable lease under the existing tenant limits. Stream bounded
   Arrow batches in source order. Reject null, non-finite, wrong-width or
   incompatible vectors, including zero norms for cosine distance. Report
   counts and offending ordinals without logging content.
4. Checkpoint sealed input partitions with their ordinal ranges and digests.
   Resume only verified partitions. Build the global index after checking
   coverage with no gaps or duplicates. Bound the final build by available
   memory, scratch and lease time. Reject oversize jobs until partitioned
   construction is qualified.
5. Reopen the sealed result. Check schema, live count, ordinal mapping,
   index coverage and sample searches. Publish a small receipt containing
   the binding, verified root digest, size and counts through the current
   Cell lease. Recheck scope and writer authority before publication.
   Cancellation, transfer or a newer attempt fences the old worker.

Keep a failed build invisible to readers. A replacement becomes visible
only after successful publication. Protect active attempts, published roots
and in-flight readers from cleanup. Reclaim abandoned staging after lease
expiry and the repository grace period. Evict rebuildable indexes under the
repository quota with explicit invalidation of their receipts. Do not run
Lance cleanup over Git-managed source data.

### Retrieve and evaluate

The first UI action uses a selected row. An API client can alternatively
provide a query vector in the same embedding space. An example request
body for `POST /retrieve` follows. The IDs illustrate a full Git revision
and a search specification digest.

```json
{
  "rev": "0123456789abcdef0123456789abcdef01234567",
  "config": "survey",
  "split": "train",
  "spec": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
  "query": { "row_idx": 17 },
  "k": 10,
  "conditions": [{ "column": "region", "op": "eq", "value": "west" }],
  "columns": ["id", "caption"]
}
```

Require exactly one vector input for similarity search. Validate dimensions,
metric, finite values, field allowlists and typed predicates before execution.
Start with 1–100 results and the viewer's 4 MiB page budget. Apply filters
before ranking. Reject unsupported predicates. Break equal scores by source
ordinal and return the binding, metric, exact or approximate mode, ranked
rows and distances. Never include the query vector in URLs, logs or receipts.

Qualify exact search on bounded small inputs first. For approximate nearest
neighbor search, compare top-k overlap with exhaustive results under the same
filters and metric. For [hybrid retrieval](https://docs.lancedb.com/oss/v0-42-1/search/hybrid-search),
require an indexed text field and both query text and a matching vector.
Label fused scores separately from distances. Use a fixed, versioned set of
relevance judgments to evaluate ranking. Text alone cannot produce a semantic
query without an embedding model.

## Catalog and coordinated writes

### Read-only catalog

Implement a narrow [Lance REST Catalog](https://lance.org/format/catalog/rest/)
surface only after native reads pass. Start with namespace and table listing,
describe and exact version resolution. Scope the endpoint to one authorized
repository revision. Map configuration to namespace and split to table.
Use repository UUID internally so renames cannot redirect a cached binding.

Return a commit-pinned account S3 location only where S3 policy permits it.
The client supplies its own account credentials. Never vend bucket secrets.
A location may contain newer manifests than the selected version. Qualify
clients that honor explicit version resolution or provide a view restricted
to the selected snapshot. Withhold access through this integration if neither
can preserve the binding. Test direct lookup and paginated listing separately.

### One publication per accepted table update

Ordinary [S3 writes](../../../crates/crab-server/docs/s3.md#write-objects)
can publish a commit per object. A Lance transaction can write many objects.
The separate coordinator accepts a frozen proposal from Data Studio or
the optional [Python writer](../../scripts/lance_commit.py). The REST
catalog continues to serve reads.

1. Resolve the exact Git parent and split under current write access. Record
   repository UUID, ownership epoch, placement generation and table version.
   In Data Studio the [preview endpoint](../../../crates/crab-server/src/api/datasets/lance/commit.rs)
   sends up to 100 changes to the isolated Rust worker over a private pipe.
   The worker reads selected live rows through Crab, validates the Arrow
   values and maps live ordinals through existing deletion vectors.
2. Copy the parent manifest and affected deletion files into a private
   in-memory Lance store. One transaction combines removed positions with
   newly written rows. Updated rows move to the end. Return the before and
   after values plus exactly the new immutable files, a request UUID and
   the target. The worker exits without changing Git. The browser keeps
   this proposal in memory and can save it for recovery. The optional
   Python path uses a private local checkout and writes a recovery file.
3. Before the commit POST, upload large data files to the repository LFS
   endpoint. Keep small files inline. Replace each uploaded file in the
   request with its SHA-256 and length. Require repository-local verified
   ranges for every such reference. Reject both forms of a pre-existing
   successor manifest. The isolated [validator](../../../crates/crab-server/lance-reader/src/transaction.rs)
   replays the transaction against its predecessor and checks the proposed
   manifest and fragments. Only the exact new dependency set can pass.
   The range broker serves staged bytes and authorized parent reads.
   Replay includes the parent's index metadata. Reject unsupported coverage,
   external bases, staged index files or changes to data files of retained
   indexed fragments. Deletions mask old addresses. New fragments stay
   outside the old index coverage until maintenance. Standard Lance queries
   scan these rows alongside index results. Index-only queries can miss them.
4. Submit create-only files and the declaration with its expected blob to
   the [file publisher](../../../crates/crab-server/src/api/contents/mod.rs).
   The server changes only the selected split's version. The existing command
   binds the actor, repository, branch, parent and change digest to the UUID.
   Normal branch rules, grants, ref serialization and expected-head checks
   apply. The single ref update makes every file visible together.
5. Replaying the saved request checks publication evidence before mutable
   head predicates. A confirmed stale writer must replan. Leave uncertain
   results for reconciliation. Unpublished uploads can consume LFS storage
   even when the branch is unchanged. They follow repository LFS retention.
   Keep prior versions reachable through Git.

**Cost budget.** Data Studio adds one single-row GET per opened update or
deletion, one preview POST per review and one publication POST. A receipt
can request the new row count once. Preview and publication each have
their own read budget. The Python path uses one metadata GET, one POST
and local Git reads plus any explicit fetches.
A small append introduces a data file, transaction, manifest and declaration.
The largest request has 64 additions plus the declaration, at most 4 MiB
decoded inline, and up to 1 GiB of verified LFS data. Account for one LFS
PUT per staged fragment per upload attempt and one GET per LFS file
hydrated by the optional Python writer. Git records pointers and attributes.
Each retry repeats validation. The server checks two possible
successor names and caps decoder traffic at 128 messages and 16 MiB.
These are application bounds. Measure origin GET, HEAD, LIST, PUT, DELETE,
retries and retained bytes separately on each deployment before rollout.
No idle polling is needed.

Start with one table per transaction. Concurrent changes to the same table
require an explicit rebase or new table build. Git file merges cannot establish
semantic compatibility between two Lance manifests. Do not automatically
mirror Git branches into Lance branches or promise cross-table transactions.
See [LanceDB transaction boundaries](https://docs.lancedb.com/oss/v0-41-0/basics/guarantees)
and Crab's [Iceberg publication design](iceberg-tables.md#commit-protocol).

## Delivery plan

Each phase can ship independently once its prerequisites and end-to-end gate
pass. The order below prioritizes a useful client workflow before server
dependencies. Phase 2 can run alongside phase 1. Phase 4 can start on Parquet
after phase 0. Native Lance search also needs phase 3.

### Phase 0 — Lock the compatibility and cost baseline

- Record client, Lance file and table versions, index types, Rust toolchain,
  platform, license, build size and dependency graph. Compare against the
  [server manifest](../../../crates/crab-server/Cargo.toml) and
  [workspace storage dependency](../../../Cargo.toml). Test minimal features
  and affected consumers. No dependency overrides.
- Prove the native reader consumes only Crab-mediated bytes. Deny direct
  network and host file access. Test compatibility of Arrow, DataFusion and the
  chosen Lance and LanceDB releases. If Rust types conflict, qualify an
  isolated executable exchanging Arrow IPC before adding another runtime.
- Generate paired Parquet and Lance fixtures with deterministic IDs, vectors,
  nulls, deletes, backfilled columns and two versions. Save reference rows
  from the upstream reader, exact neighbors and [baseline costs](#cost-and-performance-gates).

**Exit evidence.** See the [compatibility matrix](#initial-qualification),
[versioned reads](#private-repository-results) and
[cost measurements](#physical-scale-results). Keep the reader in qualification
until deployment isolation and concurrency limits are resolved. The Python
import runs independently.

### Phase 1 — Use with LanceDB

- Extend [Use with](../../../packages/ui/src/features/repository/datasets/use-with.tsx)
  and the [LanceDB template](../../../packages/ui/src/features/repository/datasets/python-lancedb.py).
  Offer external Python only. Use the existing authenticated inventory loop,
  verify the commit on every page and stream [Arrow batches into LanceDB](https://docs.lancedb.com/oss/v0-42-0/ingestion/insert).
- Create a fresh local table with an explicit schema. Preserve source order
  and save the repository, commit, configuration and split beside it. Never
  overwrite an existing table. Explain the local copy and disk requirement.
  Offer similarity search only for a compatible vector field.

**Exit evidence.** The [private repository run](#private-repository-results)
exercised the copied example across a branch update, reopening, neighbor
lookup, pending conversion and token revocation. The [reference run](#reference-results)
checked conflicting destinations. See the [browser test](../../../packages/ui/tests/browser/repository.e2e.ts)
and [private source tests](../../../crates/crab-server/src/api/datasets/tests.rs).

### Phase 2 — Qualify the account S3 listener

- Run the configured gateway fixture unchanged. Add a separate account test
  under [server S3 tests](../../../crates/crab-server/src/s3/tests/) using
  `s3://<owner>/<repository>/<ref>/<path>`. Exercise create, append, reopen,
  indexed search and exact commit reads from a fresh process.
- Count commits per operation, conditional writes, multipart requests and
  retries. Test concurrent append, interrupted writes, a protected branch,
  a read-only key, revocation and organization S3 disablement.

**Exit evidence.** Record pass or failure per client, listener and operation.
Compare the old commit with the new head after appends. Publish read-only
guidance if writes cannot preserve the client's required guarantees.

### Phase 3 — Browse native Lance, then enable SQL

- **3a.** Implement the version 3 parser and verified reader. Extend the
  [UI model](../../../packages/ui/src/features/repository/datasets/model.ts)
  and split selector. Ship schema, projected rows, seek and pinned row links.
- **3b.** Add profiles, typed filters and server SQL individually. Compare
  projected and filtered results with upstream Lance. Keep browser SQL and
  Parquet-specific actions hidden for unsupported sources.

**Exit evidence.** Push a two-version table through Git. Browse first, middle
and last live rows across fragment boundaries and deletions. Check row links
after branch movement, SQL counts, column backfill, revoked cached reads,
missing objects and unsupported flags. Repeat on Git, LFS and Crab storage.
Run the existing version 1, version 2 and Hugging Face suites unchanged.

### Phase 4 — Prepare and search embeddings

- Implement the Cell operation, isolated build and retrieval contract.
  Ship exact **Find similar** first. Add approximate indexes, full-text
  and hybrid search behind separate quality and cost gates.
- Update [worker recovery tests](../../../crates/crab-server/src/cells/repository/dataset_jobs_tests.rs)
  and [multi-replica tests](../../../crates/crab-server/src/server/peer_e2e_tests/datasets.rs).
  Test incompatible models, partial coverage, corrupt blocks and queue limits.

**Exit evidence.** A writer prepares an index, a reader opens a matching
source row, and a revoked reader loses access even with a warm cache.
Kill the worker mid-build, resume elsewhere, fence the old lease and verify
one receipt. Cancel a replacement and confirm the prior result stays usable.

### Phase 5 — Review changes and reuse unchanged work

- Extend [dataset comparison](../../../packages/ui/src/features/repository/datasets/comparison.tsx)
  and [lineage](../../../packages/ui/src/features/repository/datasets/lineage.tsx)
  with both bindings, schema deltas, vector coverage and evaluation results.
  Compare records only by a declared unique key verified on both sides.
  Without it, show aggregate changes. Surface incomparable models or metrics.
- Reuse verified partitions when inputs and specification match. Recompute
  source ordinals after reorder or deletion. Rebuild global index structures
  unless the selected engine proves safe incremental maintenance.

**Exit evidence.** A PR changing one shard produces the same rows and exact
neighbors as a clean rebuild. A documentation-only commit reuses verified
bytes. A model revision forces a rebuild. A release tag still opens the old
snapshot after compaction and cleanup.

### Phase 6 — Expose the catalog, then coordinate writes

- **6a.** After phases 2 and 3, pin the REST specification and publish a
  supported-operation matrix. Open a private split with an unmodified client
  and prove it sees the declared version even when later manifests exist.
- **6b.** Exercise the [bounded writer](../../scripts/e2e/qualify_lance_commit.py)
  with competing writers, replay, protected branches and private reads.
  Review mixed changes against the same Git parent in Data Studio. Reopen
  scalar and vector indexes and verify the next edit after an LFS upload.
  Test receipt read failures and ownership changes between preview and
  publication. Before rollout, interrupt a live replica on both sides of
  the ref update, race the transfer with the ref write and verify retained
  versions after deployment-specific cleanup.

**Exit evidence.** One accepted update yields one visible Git commit and
one recoverable receipt. A racing stale writer cannot publish. A reader can
still reopen the parent after a restart and a cleanup cycle. Keep catalog
writes disabled if an unmodified client cannot isolate staged objects.

## Cost and performance gates

The [initial qualification](#initial-qualification) compares the same rows
and three scalar columns with Crab's sharded Parquet path. Count all
operations and separate the LFS payload subset. When a new search artifact
prefix is introduced, extend [dataset qualification](../../../crates/crab-server/src/api/datasets/qualification/mod.rs)
to count it explicitly.

Measure two fixtures, 100,000 and 10 million rows. Use one 768-component
float32 vector and one 64-bit source ordinal per row. The raw derived columns
cost `rows × (768 × 4 + 8)` bytes before compression, metadata, indexes,
filters, text, staging and replication. Two retained independent builds
double those bytes. A local import also consumes client disk.

| Illustrative full build, no reuse | 100k rows | 10M rows |
| --- | ---: | ---: |
| Vector input, decimal bytes | 307.2 MB | 30.72 GB |
| Raw derived columns | 308 MB | 30.8 GB |
| 64 MiB payload objects, rounded up | 5 | 459 |
| Single PUT per object plus one root | 6 | 460 |
| Full verification GETs for payload objects | 5 | 459 |
| Individual DELETEs when all objects expire, including root | 6 | 460 |

The object counts assume a packed artifact. Measure the actual Lance layout.
For a scan of S input files with one footer and one vector range each,
add 2S range GETs before retries. For 10 and 1,000 files that adds 20 and
2,000 GETs. Account separately for Git metadata, pointer verification,
row groups, index training, index files, multipart operations and recovery.
Require an estimate of peak scratch and retained bytes before starting a build.

| Action | Initial acceptance budget on both fixtures |
| --- | --- |
| Idle, disabled or unrequested search | Zero additional object operations, timers or background scans |
| Open a declared split | No repository-wide LIST or per-fragment HEAD. Read bounded metadata only |
| Cold 25-row page, three scalar columns | At most twice the matched Parquet origin reads and response bytes. No media fetch or full data-file download for large objects |
| Warm approximate top 10, IDs only | At most 64 additional origin range GETs and 16 MiB fetched, no LIST, HEAD, PUT or DELETE for search artifacts |
| Exact search | Admit only if projected vector bytes fit the explicit scan budget. No automatic full scan on index failure |
| Repeated build with an existing valid receipt | Zero new payload PUTs and zero additional retained payload bytes |

Report cold and warm p50/p95 latency, peak memory, scratch, bytes transferred
and retained, requests by GET (full and range), HEAD, LIST including pages,
PUT and DELETE, retries and cancellations. Separate client requests from
origin operations. Include empty, selective and broad filters, one reader
and 32 concurrent readers. Compare recall@10 against exact filtered search
on a fixed query set. Start with a proposed floor of 0.95 per filter group.
Require exact results on the exact path. Record hardware and cache state.

Attach request-count regression tests to the phase that introduces each
operation. If a budget fails, keep that capability disabled and revisit the
layout, batching or verified reuse. Faster parallel fetches still incur the
same request charges.

## Rollout and recovery

1. Deploy readers and worker protocol support across the fleet before
   accepting new manifests, job records or receipts. Keep new operations
   disabled during mixed-version deployment. Verify existing Parquet and
   Hugging Face reads before inviting a pilot repository.
2. Enable capabilities in order for the pilot. Monitor admission waits,
   range and verification failures, lease losses, build time, index age,
   search latency and storage growth through [dataset metrics](../../../crates/crab-server/src/metrics/datasets.rs).
   Use bounded labels for operation, source type and outcome. Keep repository
   names, prompts, vectors, tokens and literal predicates out of telemetry.
3. Require end-to-end evidence for every advertised action and failure
   behavior for denied, corrupt and stale inputs. Record exact client and
   server revisions with the results. Update the [Data Studio guide](../../../crates/crab-server/docs/browser.md#data-studio),
   [API reference](../../../crates/crab-server/docs/repository-apis.md#discover-and-query-datasets)
   and [website dataset guide](../../../packages/web/content/docs/server/datasets.mdx)
   only for qualified capabilities.
4. To roll back, stop new writes and builds, reconcile accepted publications,
   drain or cancel leases, then hide affected actions. Keep version 3 readers
   and receipt decoders deployed while retained history depends on them.
   An older binary cannot open those manifests. Preserve Git history and
   original files. Remove only unreachable staged or derived bytes after
   the reachability and grace checks.
