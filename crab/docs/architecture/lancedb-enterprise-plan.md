# Crab Server implementation plan for LanceDB Enterprise workloads

Follow the [managed serving plan](lance-managed-serving-plan.md) for the ten PRs after the initial merge.

**First release decision.** Can a private search team catch a relevance
regression in review, publish a large append once and undo a bad release
without rebuilding? Ship those capabilities in that order. Use the
[gap analysis](lancedb-enterprise.md#enterprise-gap-matrix) to track wider
Enterprise coverage. Its [scorecard](lancedb-enterprise.md#how-to-judge-the-result)
defines the proposed performance targets. Product owners must agree on
workload, price and service objectives before a pilot.

This plan extends [#1135](https://github.com/crabbuild/crab/pull/1135)
as merged in `a966c42bc9f`. The original assessment used `4399bf5ec86`.
This plan uses the five enterprise phases from the assessment.
The earlier [Data Studio roadmap](crab-datasets-lance.md#delivery-plan)
uses its own numbering. Here **each numbered item is a proposed PR**.
Dependencies are merge prerequisites. Parallel work may use fixtures before
its prerequisites land. Owners are proposed teams. No release or customer
commitment follows from an individual merge.

The [native suite and release pilot](../../../crates/crab-server/docs/checks.md#promote-and-roll-back-a-protected-lance-release)
uses one Git tree, one protected default branch and one evaluated split.
[Adaptive search measurements](crab-datasets-lance.md#native-indexed-retrieval)
cover synthetic workloads. Multi-shard readiness, managed index promotion
and the production rollout gates below remain open.

## What to review first

| Change in this stack | Evidence required before merge |
| --- | --- |
| 01 reconciles the staged JSONL editor with the Lance grid and preserves large IDs in ranked results. | Reproduce two adjacent IDs in Chromium. Review the exact value after following a result. Exercise both editors. |
| 02–04 verify the packaged sibling reader, negotiate a protocol, bound worker concurrency and record admission and decoding time. | Build and launch the release image. Qualify both sandboxes, cancellation and the full scale matrix. |
| 05 adds repository read-token access and opt-in whole-split key validation to exact retrieval. | Run the new Rust rank and private routing tests. Verify denial outside the repository and after revocation. |
| 06 adds the [trusted runner](../../../crates/crab-server/examples/ci/retrieval_checks.py), [HTTP tests](../../../crates/crab-server/examples/ci/test_retrieval_checks.py) and a [private integration scenario](../../scripts/e2e/qualify_dataset_lance_private.py). | Run both the standalone tests and the live fixture. A simulated HTTP response alone cannot clear this gate. |
| 07–08 bind [confirmation](../../../crates/crab-server/docs/checks.md#require-retrieval-evidence) to a trusted pipeline and display per-query scores and pinned hits in check details. | Demonstrate blocked merge, repair, queue promotion, revocation and policy rotation on the running service. |
| 09–12 add [managed snapshots](../../../crates/crab-server/docs/managed-lance.md), verified multipart uploads and one append over a Git parent. | Use the [two-writer fixture](../../scripts/e2e/managed_lance.py). Confirm receipt recovery, exact pins and no grant through a Git marker. |
| 13 keeps in-flight publication pinned and exposes bounded pre-publication reclamation. | Kill the owner at each transition. Restore the ledger, retry lost receipts and compare dry-run counts before deleting any bytes. |
| 14 adds [local inventory](../../../crates/crab-server/examples/lance_inventory.py) and exact read-only attachment. | Recheck source identity and the approved pin, then compare source and attached results under both principals. |

These entries describe the local implementation and remaining gates.
Keep enforcement and managed uploads out of production until the required
drills pass. The preview requires a separate writer for preparation. It
supports admin-controlled snapshots, named readers, chained appends and
manual pre-publication cleanup. The publication worker reconciles copied appends
on placement changes. Storage replication and general table grants remain
separate work.

### Follow-up stack in dependency order

| Change | Depends on | Required proof |
| --- | --- | --- |
| [Managed recovery](../../../crates/crab-server/docs/managed-lance.md) | 09–13 | Race two writers, abort the loser, restore both appends at a new prefix, withhold one part, then restore it. Verify the chain and grant reset. |
| [Retrieval enforcement](../../../crates/crab-server/docs/checks.md#require-retrieval-evidence) | 05–08 | Reject altered runner or policy, omitted judgments and wrong verdicts. Block a regression and merge a freshly tested repair. |
| [Remote QueryTable](../../../crates/crab-server/docs/repository-apis.md#read-only-lance-rest-catalog) | Pinned retrieval | Read via the Python namespace client using a repository read token alone. Validate Arrow keys and revocation. |
| [IVF-flat search](../../../crates/crab-server/docs/repository-apis.md#indexed-retrieval) | QueryTable | Count cold range reads for one probe and compare full probes to exact after a shard change. Measure recall and cost before selecting a default. |
| [Release manifests](../../../crates/crab-server/docs/repository-apis.md#protected-lance-releases) | All four | Promote two compatible releases. Reject stale generation and failed checks. Restore the original manifest and reject a stale reader. |
| [Replica serving](../../../crates/crab-server/docs/repository-apis.md#query-the-active-release-on-a-replica) | Release manifests | Race promotions, read each listener during cutover, withhold a warm rollback root and verify restored rows under a fresh activation. |

## Replica activation and verification

The owner commits a single decision for all replicas. Only the live query
route bypasses Git owner forwarding for this workflow. Every replica reads
the protected pointer from the Repository Cell and verifies the release
again after merging scores. There is no per-node mutable pointer to reconcile.

```text
Admin -> owner -> check shared files -> Cell compare-and-swap
Reader -> replica -> resolve release in Cell
                  -> route verified batches to scoring peers
                  -> recheck activation in Cell -> rows or conflict
```

For the [three-listener test](../../../crates/crab-server/src/api/integrations/pipelines/tests/policies.rs),
build the UI and [debug decoder](../../../crates/crab-server/docs/repository-apis.md#read-only-lance-rest-catalog).
Use Python 3.14 with Lance, Lance Namespace, LanceDB, PyArrow, Playwright
and requests. Put that Python and OpenSSL 3 on PATH for the peer TLS fixture.
Run from the repository root on macOS or Linux.

```sh
RUST_MIN_STACK=16777216 cargo test --locked -p crab-server --lib three_nodes_serve_lance_releases -- --ignored --nocapture
```

The default fixture uses in-memory object storage and local Cell persistence.
To exercise Fleet durability, set `CRAB_HTTP_CELL_TEST_ENDPOINT` to a loopback
RustFS URL, `CRAB_HTTP_CELL_TEST_BUCKET` to a disposable bucket and
`CRAB_HTTP_CELL_TEST_PREFIX` to a fresh prefix. Provide that instance's
`AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY`. Each run creates unique
storage prefixes. The fixture deliberately removes and restores a test root.

With the disposable RustFS settings above, run the owner-loss test. It starts
two [replica processes](../../../crates/crab-server/src/server/peer_e2e_tests/lance_fleet.rs)
with separate clients, caches, listeners and local directories. The harness
cancels the owning Cell node without a graceful transfer after rollback.
Survivors must serve the restored generation and reject stale pins. They
then submit the same rollback through both listeners and compare receipts.
The second command uses an in-process Fleet and requires no RustFS settings.

```sh
RUST_MIN_STACK=16777216 cargo test --locked -p crab-server --lib lance_release_survives_owner_loss_in_separate_processes -- --ignored --nocapture
RUST_MIN_STACK=16777216 cargo test --locked -p crab-server --lib ten_million_logical_vectors -- --ignored --nocapture
```

The private release cycle also pushes a native table of 8,161 vectors at
4,096 dimensions. It builds 33 scan windows across two checkpoints and
retrieves the last row by its original ordinal. Run it with the same Python
and decoder setup using the filter `private_lance_retrieval_release_cycle`.

The [routing test](../../../crates/crab-server/src/api/datasets/search/directory_tests.rs)
covers 10M logical ordinals at 768 dimensions with four distinct selected payloads
and repeated unselected windows.
It checks global ties, two peers and loss of a scoring reply. The coordinator
still reads and decodes selected postings. Workers receive vectors for
scoring only. One host cannot establish cross-host recovery time or zone
isolation. Full ingestion, recall, per-tenant load and cold and warm tail
latency on 10M distinct vectors remain production gates.

Run the [deployment drill](../../../crates/crab-server/docs/repository-apis.md#check-a-deployment-after-promotion-or-rollback)
on independent hosts before sending traffic to a new generation.

## Qualification record for the local stack

The following checks used the compiled `crab-server` library test harness,
its embedded UI, disposable private repositories and the isolated reader.
The [prepared release fixture](../../scripts/e2e/qualify_lance_releases.py)
and [native Git fixture](../../scripts/e2e/qualify_lance_release.py) used
the trusted runner with a local CI transport.

| Server test | Observed result |
| --- | --- |
| `private_lance_qualification` | Two writers raced. Git recorded one marker per successful append. A missing private part blocked recovery at the new prefix. Restoring the part let the worker recover both appends in order, clear reader grants and serve the last row at the original commit. |
| `private_lance_qualification` with cold caches | One probe used one root GET and one range GET across three sources. Full probing used four GETs and returned the same nearest row. A documentation change reused the partitions without fetching source data. |
| `three_nodes_serve_lance_releases` | Three listeners in one macOS process passed with both local persistence and RustFS Fleet durability. Only one competing promotion won. Each node returned keys 9, 11 and 9 at generations 1, 2 and 3. A missing root blocked rollback. Rotating the approval credential blocked serving. |
| `private_lance_retrieval_release_cycle` | A regression blocked merge and promotion. A tested repair passed. The fixture promoted twice, rejected stale generations, rolled back and queried the restored release through Lance Namespace. |
| `private_lance_release_requires_verified_promotion_and_rollback` | A green CI response could not override a failed judgment. Promotion and retry succeeded. A new commit restored the prior tree. |
| `lancedb_transaction_publishes_one_commit` | Chromium followed a changed ranking to the correct row, split and commit. |
| `private_lance_catalog_pins_the_declared_version` | The native client reopened three pinned commits after branch motion, preserved adjacent 64-bit keys and returned nearest keys 4, 5 and 4. Revoked access failed. |

For the four-row and five-row release fixture, each cold peer read one root
and one partition (2,821 and 2,868 bytes respectively). Repeating the query
used zero artifact reads. Promotion verification read 2,868 bytes in two GETs
and rollback verification read 2,821 bytes in two GETs. Each had zero HEADs
and range GETs. Counts cover instrumented dataset reads, excluding Cell
traffic, Git pinning and the losing concurrent request.

In three local RustFS runs, both surviving processes completed the generation
3 probe within 6.418, 6.378 and 6.428 seconds respectively. Timing starts
after owner cancellation and includes the pinned read, unpinned replay and
rejection of the previous UUID. Each pair of writes returned one identical
generation 4 receipt. Production recovery time still needs a deployment drill.

The 10M routing fixture used 10,000 windows of 1,000 rows. Four probes
read 9 whole objects and 4 ranges, 13,777,450 bytes with zero HEADs.
Both warm queries used zero storage reads. Dropping a scoring reply on
each peer in turn left the same ten global row positions. These figures
exclude peer transfer and the separate cost of preparing the directory.

The separate 100,000-row run covered 120 cold and warm request waves
with 1, 8 and 32 clients. Cold Parquet requests shared four derived GETs
per wave. A pinned Lance page read 67,738 payload bytes in two ranges.
The ten-shard import used 20 payload ranges and no whole-object payload GETs.

The Linux ARM64 reader ran separately as an unprivileged user on Debian 12.
Its seccomp probe passed, a missing handshake failed and two pinned versions
matched the reference rows. Indexed search covered a deletion and an unindexed
append with a key above the JavaScript safe integer range.

Both production phase gates remain open. Run the [image probe](../../scripts/e2e/check_lance_image.sh)
in the deployment image, repeat the private suite with the packaged reader,
and qualify independent hosts, owner loss during publication, grant revocation
during reads and the full scale matrix. Local results do not establish
service latency or durability guarantees.

## Dependency map

```text
#1135 → 01 → 02 → 03 → 04                 qualify the runtime
         ├─→ 05 → 06 → 07 → 08            review and enforce
         ├─→ 09 → 10 → 11 → 12 → 13       govern and publish
         └─→ 14                            inventory existing tables

04 + 08 + 13 + 14 → 15–23   private pilot
23                → 24–29   supported service
29                → 30–35   wider workloads and comparative proof
```

The map shows the main work streams. The dependencies below include
cross-team handoffs. A phase gate permits customer exposure. Early
implementation of the next phase can proceed behind that gate.

## Phase 0. Qualify the preview

### 01 · Reconcile the editor and preserve identity

**Depends on #1135. Data Studio.** Rebase on the current mainline. Keep
both sets of actions in [the grid](../../../packages/ui/src/features/repository/datasets/grid.tsx).
Use the existing lossless JSON decoder for successful retrieval replies in
[Find similar](../../../packages/ui/src/features/repository/datasets/similar.tsx).
Leave ordinary mutation decoding, request cancellation and error handling intact.

- **Accept** two adjacent values 9007199254740992 and 9007199254740993
  appear distinctly. Follow the second value to its original commit and
  confirm the inspector displays it. Preserve one-command JSONL staging,
  reviewed Lance edits and retry after a lost reply.
- **Proof** run the UI suite and the focused browser cases below. Repeat
  with a real large-key table before promoting the preview.

### 02 · Package the isolated reader

**Depends on 01. Release engineering.** Build the [reader](../../../crates/crab-server/lance-reader/Cargo.toml)
with its own lockfile. Install it beside `crab-server` in the
[server image](../../../crates/crab-server/deploy/Dockerfile) and release
archives. Linux needs the launcher expected by the
[broker](../../../crates/crab-server/src/api/datasets/lance/worker.rs).
Test unprivileged namespaces under actual deployment restrictions.

- **Accept** a clean release image opens one Git, LFS and Crab-backed table
  and executes one bounded query. Missing binary, unsupported sandbox or
  incompatible protocol returns an explicit capability error. No unsandboxed
  fallback. Verify a non-Lance repository with the capability unavailable.
- **Proof** retain platform, image and binary digests, runtime user, sandbox
  configuration and a reproducible packaged smoke test. Test production
  sibling discovery separately from the debug-only test path.

### 03 · Bound and isolate decoding

**Depends on 02. Runtime and storage.** Put hard resident memory, process,
CPU, wall-time and scratch limits around decode and unseal operations.
Measure actual scratch allocation. Reserve capacity before spawning.
Keep authorization and range reads in the broker.

- **Accept** memory pressure, full disk, malformed IPC, unsupported manifests,
  stalled workers and client cancellation yield a typed error, zero partial
  rows, zero surviving children and released permits. The next reader
  succeeds. Verify the worker has no credentials, network or unrelated files.
- **Proof** record high-water memory, scratch, range operations and active
  children for 1 and 32 readers. Test Linux production constraints and
  the supported macOS sandbox separately.

### 04 · Explain admission and establish the baseline

**Depends on 03. Server performance.** Instrument metadata admission,
page permits, worker slots, queue wait and storage latency separately.
Reproduce the [32-reader burst](crab-datasets-lance.md#32-concurrent-readers)
against the same Parquet control. Track throttles by cause without recording
vectors, row values or customer identifiers in metric labels.

- **Accept** ten cold and ten warm waves at 1, 8 and 32 clients on the 100k
  and 10M paging fixtures. Every rejection has an attributable limit.
  Zero unexplained timeouts or 429s within the declared capacity. At
  overload reject promptly and preserve a second tenant's admitted capacity.
- **Proof** rerun the [private fixture suite](crab-datasets-lance.md#qualification-commands),
  revocation, catalog, malformed inputs and both editors on the same build.
  Record successes and failures, p50/p95/p99, RSS, bytes and operation counts.
  Paging results cannot establish vector-search throughput.

**Exit and rollback.** Release engineering signs off the image and measured
capacity. If it fails, withdraw the capability and preserve pinned reads
through the last qualified binary. Do not relax the sandbox or raise
global limits to make the load test pass.

## Phase 1. Prove review and safe publication

### 05 · Give the evaluator a read-only query path

**Depends on 01. Dataset API and identity.** Limit token admission to the
existing exact `POST /datasets/retrieve` route at the
[HTTP boundary](../../../crates/crab-server/src/server/http/boundary.rs).
In [rank](../../../crates/crab-server/src/api/datasets/search/mod.rs), check
an optional projected key across every sealed partition before filtering.
Keep the existing commit, job specification and model bindings.

- **Accept** unique signed 64-bit integers or nonempty text. Reject missing,
  null, mixed, duplicate, floating and unprojected keys. A duplicate outside
  top k invalidates the entire comparison. An ordinary query can still
  display nonunique columns.
- **Proof** request with and without a read grant. Verify wrong repository,
  revoked grant, browser CSRF and UUID checks, stale spec, changed split,
  model and dimension. A read token cannot schedule preparation. Assert the
  key check introduces no storage calls. Keep all preview caps in force.

### 06 · Compare two exact rankings

**Depends on 05. Search quality.** Follow the
[runner contract](../../../crates/crab-server/docs/checks.md#compare-pinned-retrieval-results).
Use protected judgments with a stable business key and independent query
vectors per model revision. Record both commits, both preparation IDs, the
policy digest, scores and regressing query labels.

- **Accept** reordering rows preserves credit by key. Missing relevant hits
  lower binary nDCG@k. Enforce a candidate floor and maximum drop overall
  and per required slice. An improved slice cannot cancel another's failure.
  Invalid inputs, unavailable bindings and transport errors produce no verdict.
- **Proof** on native `train`, pin version 3, change to version 1 and then
  restore 3 in another commit. The query `[5,1]` should return judged key 4,
  then distractor 5, then 4. Require exit 2 then 0, with zero source payload
  reads or artifact writes during scoring. Recheck the first pin afterwards.

### 07 · Require a trusted verdict on the current candidate

**Depends on 06. Checks and branch protection.** Have an approved workflow
own preparation and dispatch. Give the evaluator only read access.
Bind results to repository UUID, base, candidate, both specs, policy and
runner revision. Store the attestation and redacted report as immutable
evidence. Restrict the reporting identity independently of the candidate.

- **Accept** a failed, missing, cancelled or incomplete evaluation blocks
  merge. A new head, changed base, changed policy or synthetic queue
  candidate invalidates previous success. Replaying a job is idempotent.
  A same-named status from another writer cannot satisfy the requirement.
- **Proof** open a failing PR, attempt merge, repair it and merge only the
  newly evaluated candidate. Replay on the merge queue and after base motion.
  Candidate-controlled code never receives evaluator credentials.

### 08 · Review changed queries in Data Studio

**Depends on 07. UI and checks.** Show score, rank and critical misses by
slice on the pull request. Resolve approved query labels to private
before/after results on demand. Link by commit plus key and show moved,
missing and replaced rows. Reauthorize both sides when opening the report.

- **Accept** keyboard review of a failed slice leads to both pinned rows
  after the branch moves. Large integers remain exact. Missing access shows
  an unavailable state without leaking snippets or model inputs. A stale
  report cannot enable merge.
- **Proof** browser cases for a deleted top hit, lost membership, changed
  embeddings, an unprepared revision and a successful repair.

### 09 · Define managed identity and protect every publication path

**Depends on 01. Repository and Git.** Store one opaque binding per managed
table. Use repository UUID, table UUID, parent commit, Lance version and
manifest digest. Define the canonical intent digest, revision token and
typed conflict outcomes before accepting any bytes. Add a single guard at
the ref publication boundary. Trace all paths that can advance or replace it.

The preview puts the authoritative binding in the repository Cell. A
file-command receipt is the only way to activate an append. Git contains
a review marker. Receive, ordinary uploads, PR merges, resets, imports
and S3 can copy the marker but cannot mint a binding. Reads require the
original repository, a verified placement, request ID, committed SHA and
a current grant. Existing Git-backed splits continue to use repository permissions.

- **Accept** Git receive, browser file commands, PR merge, ref reset, import
  and account S3 cannot introduce or modify a managed binding without a
  validated coordinator decision. Copying a binding between tenants fails.
  Rename, branch creation and retained history preserve identity.
- **Proof** table-driven tests for each path including a deletion and a
  forged binding. Allow normal Git content and existing unmanaged splits.
  No partially upgraded writer can bypass the guard.

### 10 · Enforce grants on physical data

**Depends on 09. Identity and object storage.** Partition managed bytes
outside cloneable history. Define read, write, maintenance, export and
compute grants. Bind short-lived worker grants to identity, operation,
table, snapshot, placement generation and expiry. Log the actor, decision
and resource without payloads.

- **Accept** an authorized reader can query without a raw storage grant.
  Deny raw downloads, listing, cache hits, stale credentials and direct S3
  access for restricted identities. Recheck on queue, resume and delivery.
  Do not promise narrower access over an existing cloneable history.
- **Proof** one repository with two principals, two tenants with identical
  object names, membership loss mid-request, owner transfer and audit export.

### 11 · Stage and abort one large append

**Depends on 10. Storage and Cellar.** Reserve an intent under the current
owner epoch. Track object length, checksum, immutable part IDs, quota and
expiry. Support resumable multipart transfer, seal, inspect and abort.
Use [table storage](../../../crates/crab-server/src/s3/tables.rs) for ownership
patterns. Validate Lance dependencies separately.

- **Accept** a 64 MiB append exceeds the inline path's cap without splitting
  publication into Git commits. Repeating the same part is idempotent.
  Different bytes under an existing ID, wrong length or quota exhaustion
  fails before seal. Unpublished bytes remain invisible on every read path.
- **Proof** interrupt a multipart upload, resume only missing parts, abort
  twice and expire a second intent. Verify retained bytes and quota return
  to baseline after grace. Keep staged data with uncertain publication.

### 12 · Publish one manifest and recover the receipt

**Depends on 11 and 03. Lance coordinator and repository owner.** Validate
one append against its exact parent, including schema, immutable fragments
and complete dependency closure. Reject unsupported deletions, indexes,
external bases and blobs until individually qualified. Flush payloads before
ref publication. Recheck authorization, epoch, parent and GC fence under
the ref lock. Persist enough intent to reconcile a lost response.

```text
reserved → uploading → sealed → validated → published → receipted
    └──────────────→ aborted or expired       └→ reconcile by intent
```

- **Accept** two writers using one parent yield one commit and one explicit
  conflict. Identical retry returns the original commit and version. Changed
  intent under the same ID fails. A receipt lookup on another owner resolves
  an uncertain result before any repeat publication.
- **Proof** lose a reply before and after publishing, revoke write access
  at seal and race a GC fence. Assert no leaked ref locks. An unmodified
  pinned client must reopen the parent and child and see the expected keys.

### 13 · Survive transfer and reclaim abandoned objects

**Depends on 12. Reliability and storage.** Extend the
[peer failure harness](../../../crates/crab-server/src/server/peer_e2e_tests/iceberg.rs)
with Lance-specific inputs. Keep reachable commits, tags, active readers,
proposals, jobs, receipts, releases and backups as roots. Sweep only the
repository's expired, unreachable objects after rechecking ownership.

- **Accept** kill the owner during upload, after validation, just after
  publication and before responding. The old owner cannot finalize after
  transfer. Zero acknowledged writes lost, duplicate commits or reachable
  objects removed. New owners can answer exact receipt lookups.
- **Proof** repeat with an unavailable replica, interrupted cleanup and a
  restore. Publish counts of recovered intents, pinned bytes, leaked bytes
  and time to read the last acknowledged revision. Require dry-run agreement
  before enabling deletion.

### 14 · Inventory and attach read-only

**Depends on 01 for inventory, 10 for attachment. Migration tooling.**
Inventory selected roots and exact versions, format flags, external bases,
deletions, blobs, indexes, row-ID modes, grants and writer authority.
Classify each as attachable, rewrite required or unsupported with a reason.

- **Accept** the dry run performs zero writes and returns a resumable,
  bounded report. Explicitly recover from a missing object. Refuse silent
  latest-version selection, cross-tenant dependencies and ambiguous ownership.
- **Proof** compare schema, row counts, sampled keys, content digests and
  judged queries against an unmodified client. Recheck the manifest digest
  after quiescing the old writer. Record a reversible cutover procedure.

**Exit and rollback.** Require 04, 08, 13 and 14. Demonstrate the failed PR
and repair, the same-parent append race, owner loss, client reopen and
read-only migration on the candidate build. On incident, stop reservations,
settle receipts, preserve retained manifests and verify all accepted deltas
before handing writer authority back. Never activate two publication owners.

## Phase 2. Run a private search pilot

Work may start with frozen fixtures. Require the Phase 1 exit before
allowing customer writes. Each row names one reviewable change.

| PR and owner | Depends on | Implementation and acceptance |
| --- | --- | --- |
| 15 · Python interoperability · API | 13, 14 | Extend the REST namespace to create, describe and open exact versions. Exercise pinned upstream Python clients with a private table. Require typed errors on unsupported operations and zero need for long-lived bucket credentials. |
| 16 · Remote writes · API | 15 | Route append through reservations. Add conditional update and delete with key preconditions. Retry lost acknowledgements and reject conflicting keys or schema changes. Reopen every accepted revision on another replica. |
| 17 · Single-worker query · Search | 05, 10, 15 | Implement remote `QueryTable` with projection, predicates, distance ordering and a versioned Arrow response. Compare IDs, distances, ties, nulls, empty and short results to exhaustive reference on 100k rows. |
| 18 · Immutable indexes · Search | 17 | Build one vector index and scalar prefilters through checkpointed jobs. Bind format, model, metric, dimensions and coverage to the root. Merge the unindexed tail. A fresh row must win immediately and deleted rows must stay absent. Verify recall under four selectivities. |
| 19 · Distributed serving · Runtime | 18, 04 | Pin one root per request. Fan out to bounded shard workers, merge top k deterministically, isolate tenant caches and cancel stragglers. Drop a worker and prove complete results or explicit failure. Meet the 10M vector target cold and warm as specified in the scorecard. |
| 20 · Text and hybrid · Relevance | 18, 06 | Build text and phrase search with pinned analyzers, fuse lexical and vector lists and version rerankers. Test eligibility before scoring, multilingual slices and missing modalities. Pass agreed nDCG and the hybrid latency target. |
| 21 · Maintenance · Storage | 16, 18 | Compact, refresh indexes and expire obsolete generations behind snapshot leases. Interrupt each operation. Reopen a pinned pre-compaction version, verify no missing keys and show work scales with changed fragments. |
| 22 · Protected releases · Checks | 08, 19, 20, 21 | Bind corpus, judgments, models and ready indexes in one release manifest. Compare-and-swap only approved candidates. During concurrent promotion and rollback expose one generation per request. No index rebuild, mixed generations or stale promotion. |
| 23 · Metered pilot · Platform | 22 | Record per-tenant storage, request mix, worker time, cache, failures and cost per successful query. Run the 24-hour mixed workload, 32-writer race, quota isolation, revocation, restore and release rollback. Reconcile usage to provider counts before billing. |

**Exit and rollback.** Start read-only shadow traffic with customer consent.
Run a single tenant canary. Retain the prior ready root through the rollback
window. Route to it on quality or availability failure. Freeze new writes
and reconcile receipts separately from reverting the read release.

## Phase 3. Operate a supported service

| PR and owner | Depends on | Implementation and acceptance |
| --- | --- | --- |
| 24 · Multi-zone durability · Reliability | 23 | Define recovery point and recovery time per provider. Lose one zone under writes. Validate acknowledged commits, grants, evidence and all payloads after failover and independent backup restore. Report recovery times separately. |
| 25 · Upgrades and placement · Fleet | 24 | Version wire and persisted formats. Test mixed-version reads, draining, placement change, key rotation and rollback. Reject a writer lacking a required feature. Close the [Cellar gates](../../../crates/crab-server/CELLAR.md#scope-and-release-gate) for the supported topology. |
| 26 · TypeScript and Rust clients · SDK | 16, 19, 23 | Replay the Python contract corpus on pinned client versions. Cover exact IDs, retry, nullable fields, cancellation, authorization and stale versions. Publish a per-operation compatibility matrix. |
| 27 · Flight SQL · Query | 19, 23 | Add authenticated streaming statements on one pinned table. Exercise cancellation, slow consumers, expiration, bounded spill and session revocation. Verify output against a reference query suite. |
| 28 · Multi-table plans · Query | 27, 22 | Resolve a release once for all inputs. Join Lance with supported repository tables. Verify independent grants, pushdown, scan budgets and deterministic snapshots under concurrent publication. |
| 29 · Administration and support · Operations | 25–28 | Ship tenant quotas, audit export, usage views, alerts, provider playbooks and escalation ownership. Run an operator-led incident and restore without engineering intervention. Publish tested limits and exclusions. |

**Exit and rollback.** Support only tested topology and client combinations.
Stop rollout on failed restores or a mixed-version write risk. Route back
to the prior compatible fleet and retain readers for every persisted format.

## Phase 4. Extend workload coverage

| PR and owner | Depends on | Implementation and acceptance |
| --- | --- | --- |
| 30 · Continuous ingest · Streaming | 16, 21, 24 | Deduplicate source offsets and expose acknowledged and searchable watermarks. At 1,000 upserts/s target p99 visibility within 250 ms. Kill and replay an ingester with zero missing acknowledged keys. |
| 31 · Durable checkpoints · Streaming | 30, 22 | Materialize an exact Git-pinned snapshot at a watermark. Rebuild after interruption. Verify matching counts, keys, deletes and ranked results at that watermark independent of later events. |
| 32 · Functions and refresh · ML | 21, 25 | Pin code, model, environment and source digests. Isolate execution and budget GPU time. Interrupt and resume a refresh. Identical deterministic inputs reuse verified outputs, changed inputs recompute only affected rows. |
| 33 · Curation and media · Data | 28, 32 | Add governed blob references, sampled review and label history. Validate range reads, revoked access, lineage, reproducible exports and retention during deletion. |
| 34 · Training and placement · ML platform | 31, 33 | Allocate data-local workers under tenant limits. Resume distributed sampling at a checkpoint. Match the declared sample order and measure throughput, GPU idle time and transferred bytes. |
| 35 · Competitive qualification · Performance | 29, 34 | Run the [matched scorecard](lancedb-enterprise.md#how-to-judge-the-result) against the customer's Enterprise stack. Publish workload definitions, failures, cost, recall and time to rollback. Require independent evidence for each competitive claim. |

**Exit and rollback.** Pause stream ingestion at a known watermark and
retain checkpoints, models and immutable training inputs. Keep the pinned
reader available independently of live ingest and scheduled computation.

## Request and cost gates

Count provider requests by method, range, pagination and retry. Record
metadata, payload, cache and client traffic separately. Measure cold and
warm behavior and retained bytes. Fail the change on work proportional to
unrelated tables. The estimates below are budgets to verify.

| Action | Small workload | Upper test workload |
| --- | --- | --- |
| Opt-in key validation | No extra object requests over an exact query. One in-memory set of borrowed keys. | At most 16,384 entries per query. No extra payload copy or retained bytes. |
| One judgment pair | Two HTTP posts. With one native partition on each side, at most four cold artifact GETs including roots. | With 32 parts per side, at most 66 cold artifact GETs. Up to 32 MiB sealed plus 64 KiB of roots. |
| Full advisory run | One pair per query. No polling, automatic retry or new artifacts. | 32 pairs give 64 posts and at most 2,112 cold artifact GETs, 1 GiB sealed plus 2 MiB of roots assuming every query misses. Never silently sample a larger policy. |
| Managed payload upload | 64 MiB as one immutable object. Budget one PUT and one verification GET. | 1 GiB as 16 such objects. Budget 16 PUTs and 16 verification GETs. Retry one part, then one DELETE per expired, unreferenced object. |
| Idle service | Zero requests for disabled jobs. Schedule expiry by due intent. | No per-table idle scan. Bound each cleanup pass by due records and eligible object count. |

For exact retrieval budget zero HEAD, LIST, PUT and DELETE on the artifact
path and zero source payload ranges. Cache reuse can reduce GETs. Meter
authorization, Git tree resolution and repository metadata separately.
For uploads count multipart control calls, manifest publication, receipts,
replication and metadata separately. Report request cost plus transfer,
retention, compute and operator cost using the pilot provider's rates.

## Reproduce the first changes

From the repository root, install UI dependencies and the Chromium version
used by the package. Follow the [shared host instructions](../../../AGENTS.md#rust-builds-across-worktrees)
before invoking Cargo. Use the [qualification Python environment](crab-datasets-lance.md#reproduce-the-measurements)
for live tests. Only `requests` is needed for the standalone runner.

```sh
npm ci --prefix packages/ui
npm run typecheck --prefix packages/ui
npm test --prefix packages/ui
npm run test:browser --prefix packages/ui -- -g 'Lance|staged JSONL|retrieval judgments|live head checks'
npm run build --prefix packages/ui
python -B -m unittest discover -s crates/crab-server/examples/ci -p 'test_retrieval_checks.py'
python -B -m unittest discover -s crates/crab-server/examples/ci -p 'test_lance_release.py'
RUST_MIN_STACK=16777216 cargo test -p crab-server --locked --lib private_lance_release_requires_verified_promotion_and_rollback -- --ignored --nocapture
python -B -m unittest discover -s crates/crab-server/examples -p 'test_lance_inventory.py'
python -B -m unittest discover -s crab/scripts/e2e -p 'test_lance_ranges.py'
cargo nextest run -p crab-server --locked dataset_read_token_can_query search::tests retrieval_ lance::tests lance::worker::tests
cargo build --locked --manifest-path crates/crab-server/lance-reader/Cargo.toml
```

Run the [private qualification commands](crab-datasets-lance.md#qualification-commands)
with a fresh small fixture. Inspect `private.json` under
`native.search.comparisons`. Require two reports in order, rejection then
acceptance, with the same base commit and distinct candidate commits. Check
origin counters and confirm the original pin still answers. The `managed`
record should show an append larger than 64 MiB, one publication and
an unchanged parent. Repeat on the
packaged binary before declaring Phase 0 complete.
