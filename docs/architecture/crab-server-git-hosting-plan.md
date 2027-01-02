# Scaling Git hosting on Crab Server

**Proposed implementation plan.** Start with [M1](#m1-prove-publication-before-git-success)
and [M3](#m3-delegate-verified-pack-assembly). M1 makes a successful push
recoverable by the standalone Crab CLI after loss of every server disk.
M3 moves expensive pack assembly off a busy repository's owner. Each can
start with one failing test while [M0](#m0-establish-the-comparison) collects
the baseline. All numeric gates below are proposed qualification targets.

## Delivery order

| Priority | Milestone | First deliverable | Depends on |
| --- | --- | --- | --- |
| P0 | [M1](#m1-prove-publication-before-git-success) | Hold a ref write and observe the Git client | Existing push log |
| P0 | [M3](#m3-delegate-verified-pack-assembly) | Repeat one authorized selection on a peer | Existing immutable captures |
| P0 | [M0](#m0-establish-the-comparison) | Reproducible GitLab and Crab controls | Run alongside M1 and M3 |
| P1 | [M2](#m2-reduce-durable-push-latency) | Group publications under load | M0, M1 |
| P1 | [M4](#m4-distribute-delivery) | Serve verified packs from ingress | M0, M3 |
| P1 | [M5](#m5-reuse-packs-across-the-fleet) | Share popular immutable packs | M0, M3 |
| P1 | [M6](#m6-protect-unrelated-repositories) | Enforce fair admission under load | M0, repeat after M2–M5 |
| Release | [M7](#m7-qualify-and-roll-out) | Recovery and performance evidence | M0–M6 |

### What belongs in a Cell

Keep one Repository Cell per stable repository UUID. The owner checks
access with the catalog, Directory and Organization Cells, orders ref
decisions and fences old owners. Preserve atomic multi-ref updates, ref
namespace checks and expected old object IDs (OIDs) in this boundary.
For logged pushes, keep receipts, webhook reservations, pull request
updates and other transactional effects in the same append.

Cellule owns routing, leases, persistence and durable replies. Crab owns Git
policy and publication. Run network I/O and pack work outside the Cell
transaction. Workers have no authority to move refs, issue grants or update
the catalog. Use existing server processes for workers. Keep indexes, packs
generated for clients and local caches disposable.

Read the [Cell ownership map](../../server/docs/cellar-architecture.md#which-cell-owns-each-entity),
[push log design](../../server/DESIGN.md#log-branch-and-tag-pushes-in-the-cell)
and [Git performance investigation](crab-server-git-performance.md).
Code owners below are modules. Short server paths are relative to
[`server/src/`](../../server/src/).

## M1. Prove publication before Git success

**Contract.** Once Git reports a successful ref update, a clean direct
reader can reconstruct the committed ref state and reachable bytes from
object storage alone. Later legitimate updates may supersede that state.
A force push or deletion need not retain abandoned commits forever.

**Implementation in progress.** The original path could report success on
the Repository Cell append alone. A direct reader sees the capsule repository
and has no access to the owner's in-memory view. The receive path now waits
for installation through the accepted sequence. Replays settle the log.
Qualification still requires the fault matrix and seeded crash runs below.

Use **Bucket durability** for qualification. Fleet can acknowledge Cell
transactions before bucket persistence. Report Fleet results separately. Require the Git publication proof on every managed Git
success path regardless of Cell durability. Restoring a complete service also
requires the catalog, Cellule state, configuration and keys.

```text
Git push -> validate objects and dependencies -> Cell decision
                                                    |
        client may disconnect here                  v
                                      install ordered capsule batch
                                                    |
Git success <- prove this transaction <-------------+
```

### M1.1. Reproduce the gap

**Owners** · [peer push tests](../../server/src/server/peer_e2e_tests/push_log.rs),
[request controls](../../server/src/tests/requests.rs),
[receive faults](../../server/src/git/receive/tests/faults.rs).

- [ ] Seed a repository, warm the session and hold the next canonical head
  write. Use a real Git child process on a second branch. Observe the Cell
  decision and read the old tip through an independent storage client.
- [ ] Assert the client cannot finish successfully while publication is
  held. Allow transport headers and keepalives. Release the write, then
  fetch immediately from a clean client with no server cache.
- [ ] Inventory tests that currently wait for Git success before releasing
  blocked storage. Move their synchronization point to observed Cell acceptance.
  Retain coverage of owner loss, live reads, batching and request counts.

**Pass** when the test exposes early success on the baseline and proves the
new boundary without sleeps. Include sideband, plain status and requests
without report-status. Test no-op deletion separately.

### M1.2. Carry the decision to the reply

**Owners** · [receive publication](../../server/src/git/receive/publish.rs),
[log session](../../server/src/git/receive/push_log/mod.rs),
[Repository Cell log](../../server/src/cells/repository/git_log/mod.rs).

- [ ] Trace `receive` → `run_request` → `publish_attempt` → `commit_authorized`
  → `Turn::append`. Preserve the transaction ID and accepted sequence that
  currently collapse into `Commit::Accepted`. Bind the wait to the repository,
  placement, owner epoch and log session. Prefer an in-process handle.
- [ ] Audit every route to `report_committed` and `report_success`, including
  repeated plans, recovered appends and deletion retries. A live view or
  a matching tip alone cannot prove which transaction published.
- [ ] In particular, `committed_request` accepts a hit from `find_request`.
  The Cell's `FindRequest` searches pending and filed records. Preserve the
  transaction identity through this branch and require the same installation
  proof on replay. Test a second identical request during the held write.
- [ ] Wait outside the Cell transaction, append group and scarce preparation
  slots. Release local preparation locks as soon as the decision permits.
  Keep the session's publication and garbage collection (GC) pins until
  installation or fenced recovery takes responsibility.
- [ ] Keep direct, grouped and imported publications on their existing
  proof paths. Verify [the publication fence](../../server/src/git/receive/fence.rs)
  still orders merges, browser edits, ref APIs, S3 and Hub writes after the log.

**Pass** when an unrelated branch can prepare during a held installation,
a conflicting old OID fails, and a retry cannot duplicate a ref transition
or its transactional effects. No new on-disk format or CLI log reader.

### M1.3. Prove installation and handle uncertainty

**Owners** · [installer](../../server/src/git/receive/push_log/worker.rs),
[`crab-write` logged publication](../../crates/crab-write/src/capsule_protocol/logged/mod.rs)
and [dependency ordering](../../crates/crab-write/src/capsule_protocol/logged/order.rs).

- [ ] Wake the installer when a session records an accepted entry. Batch ready
  work. Reuse `install_logged` and its expected predecessor checks, immutable
  runs and multi-ref activation. Validate pointer dependencies before commit.
- [ ] Complete a wait only after its own installation is proven. Start with
  the contiguous `applied` position in the same session. Test out-of-order
  completions and gaps. A later sequence, a closed channel or the current
  `flushed()` return value alone gives insufficient evidence.
- [ ] On takeover or lost replies, recover all pending pages under the new
  epoch and resolve the exact transaction against the installed history.
  Reconcile ambiguous provider writes before retrying. Preserve an unexpected
  head and stop publication until reconciled.
- [ ] Keep the owner's read-after-decision behavior. A managed read may
  observe a decided update before the original pusher receives its reply.
  Test that a second push based on that read cannot receive success ahead
  of its dependency. Deliver each reserved effect under its existing rules.
- [ ] Bound client waiting by the receive deadline. Keep accepted work
  recoverable after cancellation. Return an uncertain transport outcome if
  proof is unavailable. Never issue success, roll back a committed decision
  or retry through the direct path solely because a wait expired.

| Injected interruption | Required observation |
| --- | --- |
| Before decision | No new visible ref or success |
| After append, before installation | No success yet. Replacement owner finishes once |
| After a subset of multi-ref writes | Direct capture shows all old or all new refs |
| After activation, before reply | Retry resolves the same transaction |
| Session replacement or stale owner | No old waiter accepts a reused position |
| Storage outage or disconnect | No false rejection of decided work. Recovery resumes |
| Concurrent GC, compaction or handoff | No referenced bytes lost or second writer admitted |

**Pass** when the fault matrix succeeds on both logged and applicable direct
paths. Verify the healthy path uses installer completion without extra
per-ref polling, inventory scans or a second publication journal.

### M1.4. Recover without a server

**Owners** · [node-loss harness](../../scripts/e2e/hosted_node_loss.py),
[storage interoperability](../../scripts/e2e/hosted_interop.py),
[CLI clone](../../cli/src/cmd/clone.rs) and
[shared hydration](../../crates/crab-read/src/hydrator/).

Run only on disposable, isolated storage. Retain the complete storage root
and a client-side record of attempts outside the server failure domain.

1. Exercise branch creation, fast-forward, authorized replacement, deletion
   and recreation, annotated tags, atomic pushes, shared bases, large leaves,
   historical LFS and native Xet content. Record expected old and new OIDs,
   symbolic HEAD, object hashes, client results and ordering constraints.
2. Kill every server immediately on selected successful replies. Discard all
   server disks. Stop writers and GC. Start the direct reader **before** any
   server restart, log replay, adoption or repair.
3. Resolve the physical repository prefix. Use a cold CLI home, operator
   storage access and no hosted credentials. Verify refs, peeled tags,
   deletions, `crab clone --no-lazy`, `git fsck --strict` and payload hashes
   across history. If shared roots differ, exercise the documented
   [offline content copy](../../cli/docs/storage.md#move-large-files-between-storage-roots)
   on an isolated recovery copy. Record every prerequisite and copied byte.
4. Compare against a legal transaction order. Every acknowledged change must
   be represented or superseded. An unanswered operation may have committed.
   A rejected operation cannot appear. Check unique witness refs as well as
   contended branches so later overwrites cannot hide missing updates.
5. Separately restore fresh servers from the complete root. Verify grants,
   receipts, pending decisions and subsequent pushes. Test stale writer
   rejection and the [live transfer](../../cli/docs/storage.md#hand-off-a-live-repository)
   before permitting standalone writes. Git recovery confers no write authority.

**M1 exit** · Zero missing acknowledged transitions, partial batches,
incorrect payloads or duplicate effects across the deterministic matrix and
100 seeded crash runs. Include a missing historical dependency that must fail
verification. Publish seeds, failure points, counts, recovery time and bytes.
Update [Git storage and recovery](../../server/docs/git.md#git-storage-and-recovery)
and the write design when the new guarantee passes.

## M3. Delegate verified pack assembly

**Contract.** The owner decides exactly what a client may receive. A peer
can assemble those objects from a pinned, published snapshot. M3 keeps
delivery and final verification on the owner. M4 addresses owner bandwidth.

```text
owner    authorize -> negotiate -> select -> pin
                                            |
worker             assemble <- bounded plan +
                      |
owner    verify <-----+ -> deliver -> release
```

### M3.1. Measure and select eligible work

**Owners** · [Git transport](../../server/src/git/mod.rs),
[clone sharing](../../server/src/git/clones.rs) and
[Git metrics](../../server/src/metrics/git.rs).

- [ ] Trace `upload_pack_read` → `fetch` → `select` → `generate`. Separate
  negotiation, selection, cache wait, CPU, disk, verification and transfer
  time. Measure local and relayed requests with identical Git histories.
- [ ] Count `FetchSelection::Planned` and `FetchSelection::Native` separately.
  First delegate a complete, unfiltered plan with explicit `object_ids`
  and no external delta bases. Keep native paths that lack an exact list
  local. Confirm the fixture actually reaches the planned path without
  disabling a faster native path to manufacture a gain.
- [ ] Keep negotiations, shallow boundaries, hidden refs, pending leaves,
  uninstalled dependencies and unsupported forms on the owner. Preserve
  the listed-tip grace period and per-request authorization on cache hits.
  Dispatch only the producer when equivalent requests already share a pack.

**Pass** when a trace identifies a CPU-bound workload, the exact eligible
fraction, one producer per shared request and a reason for each local case.
If the bottleneck is delivery, prioritize M4 design over expanding eligibility.

#### Measure local pack generation

The [classifier](../../server/src/git/assembly.rs) runs when
the elected producer starts generating a pack. Default builds keep pack
generation on the owner. Tracing adds no object-store requests or Cell writes.

| Metric | Interpretation |
| --- | --- |
| `crab_git_pack_producers_total` | Generation attempts by route, selection and class. A retry counts again. A waiter or retained pack hit adds nothing. |
| `crab_git_fetch_phase_seconds` | Elapsed intervals by route and phase, including interrupted work. A follower can wait both before and after planning. |

Run a separate diagnostic with the RustFS prerequisites below. Use the
repository root and both freshly built binaries. Keep the same fixture
when changing the node count.

```sh
python3 -B scripts/e2e/benchmark_forgemark.py --targets crab \
  --strategy fetch --writers 1 4 16 --read-rounds 20 --nodes 3 --trace-fetch
```

Read `fetch_trace` separately for `local` and `forwarded`. Fetch and pull
exclude setup clones and the first burst. For clone and session, use
`--warmup 0` and `--clone-depth 0` to measure full histories. Phase entries
contain sample counts and p50, p95 and p99 in milliseconds. Short diagnostic
runs cannot qualify p99.

- `open` starts after transfer admission and includes view opening, visibility
  checks for shared clones and lookup. `negotiate` and `select` cover
  negotiation and plan construction. `shared_wait` measures follower waits.
- `generate` includes pack reuse, storage, disk and CPU. `write` measures
  owner response preparation and writes. It can overlap generation and ends
  before the client necessarily receives the last byte. Profile CPU, disk
  and verification separately before choosing a workload.
- `generated` counts successful pack builds, objects and pack bytes. The
  forwarded route also reports `small_replies` with staged and reused
  counts and framed bytes. These omit large streams, TLS and HTTP overhead.
  `relay_wait` measures ingress wait time. `wait_found`, `wait_miss` and
  `wait_timeout` describe the lookup. Only the owner can confirm reuse.
- `candidate_fraction` divides candidate attempts by all producer attempts
  on that route. It is null for a route with only consumers. Native selection
  takes precedence. Planned work must have an owner, no restricted scope,
  import or pending overlay, a completed negotiation, no shallow or filter
  constraints, and no external delta bases. The initial estimate allows
  1–16,384 objects and 512 KiB of raw SHA-1 IDs including version pairs.
  A candidate still needs a settled capture, encodable selection and retained
  dependencies before dispatch.

### M3.2. Pin the authorized selection

**Owners** · [server views](../../server/src/repository/views.rs),
[capture](../../crates/crab-metadata/src/capsule_protocol/store.rs),
[committed frontier](../../crates/crab-read/src/capsule_protocol/mod.rs),
[claim transfer](../../crates/crab-coordination/src/read_retention.rs) and
[pack generation](../../crates/crab-remote-git/src/pack.rs).

**Default build.** With `--trace-fetch`, each elected candidate runs
the [selection codec](../../server/src/git/assembly.rs)
against the original plan. This adds no storage requests or Cell writes.
The owner still builds from its original selection. The preflight cannot
grant access, retain sources or count as a remote completion.

| ForgeMark field | Interpretation |
| --- | --- |
| `preflight.encoded` | The ordered objects and version pairs survived encoding and decoding. |
| `preflight.capture` | No settled capture. Includes weak identities, undecided activations, missing Git heads or a GC fence. Overlays already fail classification. |
| `preflight.selection` | An invalid object list or a version hint outside the selection requires local generation. |
| `preflight.mismatch`, `preflight.task` | Stop qualification and investigate a codec or execution failure. |
| `phases.preflight` | Local check time, separate from generation. Disable tracing for baseline timing. |
| `selection_cost` | Compare `selection_bytes` and `pack_bytes` for the same completed builds. Excludes the snapshot frame, TLS and retries. |

The 40-byte header binds the full, self-contained pack mode, repository
UUID, placement generation, owner epoch and capture. The capture digest
combines the root with the existing settled ref listing. An open activation
can change visibility without rewriting a ref head and gets no digest.
Each object uses 20 bytes. Each version pair uses two 16-bit indices into
that selection. The [tests](../../server/src/git/assembly_tests.rs)
cover stale bindings, exact order, malformed payloads and the size boundary.

#### Qualify retained assembly locally

The opt-in `git-assembly-qualification` Cargo feature runs a
[retained build](../../server/src/git/retention.rs) for
eligible full clones. An eligible peer builds once and the owner verifies
the result as described in M3.3 and M3.4. It writes private reader records.
Use an isolated qualification store. Incremental fetches, edge readers,
native selections and unsupported captures keep the ordinary builder.
Only the elected producer can register a claim or ask for reuse. Workers
run outside Cell transactions.

1. Check the selection binding, current placement and Repository Cell owner.
   Observe the repository and global GC barriers. A sweep may have finished
   since the client listed its tip. Recheck the original root and complete
   settled listing within those barriers. Decline a changed capture or more
   than 256 listed heads or 64 runs. Never replace the selected view.
2. On a cold attempt, register the original checkpoint and run inventory with the existing
   [reader claim](../../crates/crab-metadata/src/capsule_protocol/read_capture.rs).
   Validate both barriers after registration. A crossing sweep fails the
   attempt before worker reads. A later sweep marks the claim's sources.
3. Encode a [private frame](../../server/src/git/snapshot.rs)
   with an 8-byte prefix, at most 16 KiB of metadata and a 2 MiB body.
   Carry the original root and provider observation, committed visible heads
   without direct grants, and the exact selection. Oversized bodies stay
   local. Bind the claim revision, issuing node and incarnation, catalog
   epoch and physical inventory to the digest of the complete frame.
4. The worker resolves the repository through its own catalog and verifies
   the issuer through the Repository Cell. It conditionally renews the
   issued revision using provider time. Only one worker can adopt it.
   The issuer has no renewal task that could release a successor's claim.
   A reuse request instead takes a reference to the already adopted lease
   after checking the exact sources and prior claim on that worker.
5. Pin the worker claim before reopening immutable sources. Resolve linked
   history without consulting current heads, activations or the live root.
   Check the state digest and ordered run hashes before generation.
   A changed issuer invalidates the result even when the pin remains valid.
   The owner checks again before sharing and each waiter checks before delivery.
6. On disconnect, shutdown, lost retention or a 120-second execution deadline,
   cancel and drain reads before release. The owner starts its deadline
   before issuing a claim. Cleanup can take longer. A crash or abandoned transfer leaves the claim
   to expire under the existing provider TTL and GC quarantine.

**Bursts against one snapshot.** A worker can hold up to 16 successful
adoptions for eight seconds each. Hits never extend that window. Each
job pins its own read through cancellation and drain, even if the cache
entry expires. Shutdown and lease loss invalidate outstanding pins.

The owner tracks at most 16 registrations keyed by repository, placement,
Cell epoch, settled capture and Fleet worker identity and generation.
Concurrent producers for one key wait up to one second for the first
verified result before issuing independent checkpoints. Cancellation or
failure releases the slot without a hint. A full table allows independent
registration. No peer execution slot is held while waiting.

Only exact verification publishes a claim hint, valid for seven seconds
from dispatch without extension. Producers reuse only the registration.
Each checks both GC barriers, the current root and settled listing,
the Repository Cell and its own grant.
The worker matches the full header including issuer incarnation, placement,
catalog epoch, revision and inventory, plus a digest of the encoded root
and heads. A new nonce binds every reuse to a fresh single-use confirmation.
The selected objects can differ and always require independent verification.

Only an unconfirmed HTTP 412 on reuse permits one fresh checkpoint and
offer for the same selection. A mismatch, lost pin or failed verification
fails closed. A local build cannot adopt a reused revision. On refusal or
definite transport loss it needs its own fresh claim.

The [one-run test](../../server/src/git/retention_tests.rs)
budgets 8 GETs, 1 HEAD, 1 LIST and 6 PUTs through release in memory.
Compared with a local claim, transfer adds a claim GET, a reusable clock
PUT and HEAD, and a conditional renewal PUT. The existing page covers up
to 64 runs. Zero runs omit the page. Excludes immutable source and pack
reads, Cell lookups, pagination, retries and periodic renewals. No idle
repository polling. Reuse keeps the barrier and freshness reads and skips
reader-record writes and provider clock probing. For four simultaneous
selections of one run, a single registration budgets 6 lifecycle PUTs
instead of 24. Each waiter still checks both GC domains and the current
view. A miss can repeat those reads once. Compare `frame_bytes` with `bytes` in the
`Git retained assembly completed` trace.

**Process qualification.** Use the isolated loopback RustFS Fleet fixture
and its `CRAB_HTTP_CELL_TEST_*` settings. From the repository root, after
building the embedded UI, run the
[issuer crash test](../../server/src/git/retention_process_tests.rs).

```sh
RUST_MIN_STACK=8388608 cargo test -p crab-server --lib --locked --features git-assembly-qualification \
  rustfs_worker_keeps_sources_but_rejects_output_after_issuer_death -- --ignored
```

Require the worker to adopt the claim before killing the issuer, observe a
different Cell epoch, repack, reopen the old run and discard the old result.
The GC preview must exclude the run until release and include it afterwards.
The preview uses a synthetic unreferenced root and never deletes data.

- [ ] Bind one request to repository UUID, placement generation, owner epoch,
  root, exact ref heads and activations, visibility scope, selected OIDs,
  version data, pack options, deadline and resource limits. A root hash
  alone misses ref movement between checkpoints.
- [ ] Reuse capture and retention primitives. Prove the worker can reopen
  immutable sources without reading newer mutable refs. Pin all input
  dependencies across concurrent GC, repack, branch deletion and handoff.
  Keep work local if the capture cannot provide this guarantee.
- [ ] Bound the encoded job by bytes and object count. Measure plan transfer
  cost against pack size. Start with a bounded list and leave larger jobs
  local until paged selection preserves the same exact membership proof.
  Keep transport types private to the server.

**Pass** when changing refs under an unchanged root cannot change a job's
selection. A stale placement, expired job or missing dependency cannot
silently select another snapshot. After cancellation all pins are released.

### M3.3. Execute on an authenticated peer

**Owners** · [owner routing](../../server/src/server/http/owner.rs),
[private peer transport](../../server/src/peer/mod.rs),
[transfer admission](../../server/src/transfer_admission.rs)
and [disk reservations](../../server/src/local_disk.rs).

#### Qualify authenticated dispatch

Enable `git-assembly-qualification` on both nodes in an isolated deployment.
The [private routes](../../server/src/git/dispatch.rs) exist
only on the management listener. Default builds omit the routes and worker
state. The Repository Cell proves ownership. It stores no transient pack
jobs, permits or completion records.

1. The elected owner chooses one peer from the existing Fleet observation
   of live leases, protocol compatibility, pressure and memory use. A
   billed deployment, unavailable delegation or no candidate keeps the
   build local without creating a transferable claim or reading fresh refs.
   The owner reserves a slot for verification before dispatch.
2. POST the retained frame to `/internal/git/assembly/v2` over mutual TLS.
   The 40-byte prefix carries an absolute expiry and a job digest binding
   the full frame, including its unique claim revision, to the worker name
   and process generation. No public request headers travel with the frame.
3. The worker checks local health and immediately reserves a CPU and memory
   slot and a transfer permit. It validates the destination, expiry, catalog
   placement and current issuing Cell owner, then reserves scratch space.
   The pack builder accounts for growing output separately through `PackSpace`.
4. Fleet peers can share certificates. The worker POSTs the digest to
   `/internal/git/assembly/v2/confirm` on the owner proven by the Cell.
   The owner's in-memory registration is consumed once and withdrawn on
   disconnect. A refusal with HTTP 429 permits local adoption only while
   confirmation is unconsumed. After confirmation the worker checks the
   issuer again, adopts the claim and builds without further delegation.
5. A disconnected handler signals cancellation. The worker retains
   reservations and its pin through drain. A 120-second owner deadline
   includes dispatch, verification and any retry. The peer rejects expired
   jobs and windows above 120 seconds. Synchronize the clocks on both hosts.
6. The peer rechecks the issuing owner and streams the pack with its job ID,
   BLAKE3 digest and length. A two-chunk queue bounds read-ahead. The worker
   holds its transfer permit and disk reservation while reading the file.
   The owner [verifies the staged pack](#m34-verify-before-releasing-bytes)
   before allowing any client to consume it.

For one successful remote job with one run, budget 8 GETs, 1 HEAD, 1 LIST,
6 PUTs and no DELETEs for one claim lifetime. Add immutable source reads for
one build, Fleet and Cell lookups, retries and renewals. Verification does
no object-store I/O. A lost connection can leave an expiring claim and
cost one additional claim and build. The offer adds 40 bytes to the frame.
The confirmation sends 32 bytes. The response carries one pack plus HTTP
and TLS overhead. No idle polling.

From the repository root, use the isolated RustFS settings from M3.2.
The [two-process test](../../server/src/git/retention_process_tests.rs)
requires a consumed claim and a remote pack accepted by `git index-pack --strict`.
The local two-node test checks capacity refusal and cancellation while
storage reads are held.

```sh
RUST_MIN_STACK=8388608 cargo test -p crab-server --lib --locked --features git-assembly-qualification \
  peer_refusal_keeps_local_admission_and_disconnect_drains_storage
RUST_MIN_STACK=8388608 cargo test -p crab-server --lib --locked --features git-assembly-qualification \
  rustfs_peer_executes_an_owner_job_over_mutual_tls -- --ignored
```

#### Remaining qualification gates

Local waiters can leave before or during a shared build. A waiter that
takes over production must drain its storage work on cancellation. Preserve
both cases when testing peer loss and job cancellation.

- [ ] Add a bounded internal operation over existing private mutual TLS.
  Bind it to the requesting owner, destination worker and one job ID.
  Reject stale or replayed jobs, unknown fields that change semantics,
  unrelated repositories and expired deadlines. Send no client credentials.
- [ ] Choose an available peer using observed capacity. Reserve worker CPU,
  memory, scratch disk and transfer capacity before accepting. Use the
  existing verified Git reader and pack builder. Workers cannot delegate
  again or change the selected object set.
- [ ] Propagate client cancellation and deadline expiry. Release worker
  permits and temporary files on every exit. Keep source retention until
  worker reads finish or are fenced. Bound orphan lifetime after owner loss.
  Treat capacity refusal before dispatch as local admission.

**Pass** when a real second process builds the pack, saturation has bounded
queueing, and peer death or client disconnect leaves no leaked reservation.
Measure peer traffic and owner CPU including the cost of verification.

### M3.4. Verify before releasing bytes

**Owners** · [response handling](../../server/src/git/replies.rs),
[clone tests](../../server/src/git/clones_tests.rs),
[peer tests](../../server/src/server/peer_e2e_tests/) and
[remote Git integration tests](../../crates/crab-remote-git/tests/remote_repository.rs).

#### Opt-in implementation

The [owner verifier](../../crates/crab-remote-git/src/pack.rs) reserves
the declared response size and holds that charge until the last reader
drops the file. It groups short peer reads into blocks of at most 256 KiB,
requires EOF at the declared boundary and checks the complete BLAKE3 digest.

The [Git decoder](../../crates/crab-git/src/incoming_pack/mod.rs) hashes
the staged file while parsing it once. Its bounded reader excludes the
20-byte trailer. The owner compares that trailer with the computed Git
checksum before comparing object IDs. A push still checks its checksum
before inflation.

For a pack of whole objects that fits in the inflated memory buffer, the
owner hashes the decoded slices directly with their Git type and size.
Any delta or spill uses the full resolver, including forward references,
without external bases. Both paths require the exact raw count and consume
each selected ID once. No pack bytes reach a waiter before verification.
The shared delivery path reads the verified file without rebuilding it.

The staging ledger charges buffered bytes too. The inflated spool and,
when needed, the resolver's decoded spool each hold up to 16 MiB in memory
and spill larger inputs to the staging volume.

| Qualification bound | Limit |
| --- | --- |
| Compressed response | 256 MiB |
| Object count | 16,384, subject to the selection byte limit |
| One inflated object or delta program | 32 MiB |
| Aggregate inflation work | 1 GiB |
| Delta depth | 50 |

Cache keys separate qualified captures and Cell epochs. Every waiter checks
its own credential, current repository grant and owner proof before delivery.
A definite connection loss before response headers allows one local attempt
under a new claim for the same capture. Invalid headers, short bodies,
verification failures, exceeded limits and failed authorization end the job.
No retry can splice a second pack into a client response.

Inspect the counter `crab_git_assembly_events_total` by
`event`. Expect `offered`, `accepted` and
`completed_remote` for a delegated success. Admission refusal
increments `refused`. A successful retry after connection loss
increments `rebuilt_local`. Completion counts verified builds,
independent of how many clients finish downloading. The worker counts
`worker_cancelled` when it observes a stop during generation. This
precedes draining reads and releasing the claim. A cancellation count
alone does not prove cleanup.

#### Profile peer assembly

In the [RustFS comparison](../benchmarks/git-assembly-rustfs.md), 22
four-client bursts after expiry required 22 checkpoints, down from 88.
The untraced forwarded completion p95 fell from 867 to 747 ms. Local
generation took 59 ms. Owner CPU and latency still exceeded the M3
limits on both routes. Keep peer assembly opt-in.

With `--trace-fetch`, read `assembly_phases` for the count and p50, p95 and
p99 milliseconds across both nodes. Background requests and worker retries
can change the sample count. Do not sum overlapping intervals.

| Field | What it measures |
| --- | --- |
| `registration_wait` | Wait for a matching opener before retention, outside the peer execution permit. |
| `retention` | Owner snapshot checks and any registration. Fresh registrations also report `barriers`, `freshness` and `checkpoint`. |
| `placement`, `dispatch` | Peer discovery, then time from offer to response headers. Dispatch includes the worker phases. |
| `admission`, `confirm` | Worker decode and admission, then the single-use owner callback. |
| `worker_proof`, `adopt` or `reuse`, `reopen`, `pack`, `worker_recheck` | Authority, retention, pinned source opening, generation and the final worker authority check. |
| `transfer`, `verify` | Response staging and digest check, then staged file validation through exact ID comparison. |
| `stage_create`, `stage_write`, `peer_read` | Within transfer, elapsed time creating the private file, writing buffered data and reading response blocks. These include scheduling delays. Writes can complete before device flush. |

#### Prove remote execution

Run from the repository root with isolated RustFS, ForgeMark, the CLI and a
server built with the qualification feature. Each invocation starts a fresh
fixture. Use a single concurrency level so another level cannot warm its cache.

```sh
python3 -B scripts/e2e/benchmark_forgemark.py --targets crab --nodes 2 \
  --strategy clone --clone-depth 0 --warmup 0 --writers 4 \
  --seed-files 100 --seed-bytes 102400 --require-remote-assembly
```

The flag enables fetch tracing. The runner compares the counts of offers,
acceptances and verified completions with the total producers, candidates,
encoded selections and generated packs across both routes. It rejects an
empty sample, refusals, worker cancellations, local builds and incomplete
attempts. Waiters can share a single producer. The counts cover the measurement window and do
not identify individual clients. Keep the regular client success and
mirror integrity checks. Measure performance separately without tracing.

Run the [two-node Git tests](../../server/src/server/peer_e2e_tests/push_log_assembly.rs)
from the repository root after building the UI. These use two native
Cellule nodes, real HTTP and private mutual TLS in one process, a local
Cell bucket and an in-memory Git object store. Use the same 8 MiB worker
stack as the [server runtime](../../server/src/main.rs) and CI. The default
test stack can overflow during native Git publication.

```sh
RUST_MIN_STACK=8388608 cargo nextest run -p crab-server --locked --lib --features git-assembly-qualification \
  --test-threads 1 -E 'test(peer_e2e_tests::push_log::assembly::)'
```

| Case | Required evidence |
| --- | --- |
| Direct and relayed clone, then incremental fetch | One verified worker build for both clones. The incremental fetch advances the tip locally. Stock Git passes strict integrity checks. |
| Revoke the credential during a worker read | One verified completion, fatal sideband, no pack bytes and a rejected follow-up request. |
| Client disconnect | Both nodes observe the stop before storage resumes. The worker releases its claim, disk and transfer capacity. A fresh request completes remotely. |
| Owner handoff during a worker read | The peer takes a different Repository Cell epoch while the claim stays live. The old response carries a fatal sideband and no pack bytes. The new owner serves a strict, tip-matching clone. |

Run the separate RustFS process tests in M3.2 and M3.3 for abrupt
issuer death, repacking, GC protection and cross-process dispatch.

#### Verification gates

- [ ] Stage the initial delegated result within the disk budget. Verify
  pack integrity and reconstructed OIDs against the owner's exact selection,
  including count, duplicates and delta bases. A matching worker-supplied
  checksum cannot rule out extra objects. Exclude thin packs initially.
- [ ] Recheck delivery authority and the bound request before any pack bytes
  leave the owner. Cache only verified results. Preserve local streaming,
  sideband, keepalives and shared-pack waiter cancellation semantics.
- [ ] On worker loss before emitting pack bytes, permit at most one local
  rebuild with valid authority, pinned inputs and remaining budget. Fail
  closed on integrity or authorization failure. Abort a partial stream.
- [ ] Compare local and delegated clone and incremental fetch results using
  stock Git. Exercise revocation, owner change, stale views, hidden objects,
  corrupt or truncated packs, additional valid objects, changed haves,
  cancellation, slow readers and eviction during transfer.
- [ ] Add separate counters for jobs offered, accepted, completed remotely,
  rebuilt locally and refused. Require evidence of a remote completion in
  each delegated test. Measure cold, distinct selections for the CPU gate
  and repeated selections for cache behavior.

**M3 exit** · Identical authorized object sets and refs, strict Git integrity
checks, zero unauthorized bytes and no leaked resources. On the M3.1 workload,
reduce owner CPU per successful operation by at least 25% including validation,
with p95 completion and first pack byte each within 10% of local execution.
Record cold and warm results separately. If verification consumes the gain,
keep assembly local and revisit the selection and verification cost.

## M0. Establish the comparison

**Owners** · [ForgeMark runner](../../scripts/e2e/benchmark_forgemark.py),
[qualification scorer](../../scripts/e2e/qualify_forgemark.py),
[harness tests](../../scripts/e2e/test_benchmark_forgemark.py) and
[`metrics/git.rs`](../../server/src/metrics/git.rs).

- [ ] Keep the existing [Git and Enroute results](../benchmarks/forgemark-cellule-f104f938-rustfs.md)
  as historical evidence. Add authenticated GitLab HTTPS targets for
  single-node Gitaly and three-replica [Praefect](https://docs.gitlab.com/administration/gitaly/praefect/).
  Compare single-node and three-node Crab Bucket deployments separately.
  Record replication, fsync, pack cache, authentication and proxy settings.
  Explain differences in acknowledgment guarantees.
- [ ] Pin release binaries, client versions, seed hashes, region, CPU, RAM,
  disk, NIC and storage latency. Record total resources including proxies
  and databases. Use separate client hosts. Alternate control order across
  five paired runs. Reset repositories between runs. Split cold, warm,
  post-push and owner-change measurements.
- [ ] Start with 1, 4, 16 and 64 clients. Run a 60-second warmup and
  ten measured minutes for sustained tests. Measure cold first access
  separately. Extend short runs to obtain at least 1,000 completions for
  p99 or label that percentile unqualified. Retain failed trials.
- [ ] Measure successful operations/s, transferred bytes/s, first pack byte,
  completion p50/p95/p99, errors and retries. Split queue, authorization,
  negotiation, assembly, relay, Cell append, installation and client time.
  Record CPU, peak RSS, disk, network, Cell log bytes and storage costs.
  Keep repository identifiers out of metric labels.

| Fixture | Operations to score |
| --- | --- |
| 10 MB code, 1 KiB change | Ref discovery, no-op fetch, incremental fetch, pull, durable push |
| 1 GB deep history | Full, shallow and filtered clones, fetch after branch movement |
| 10 GB and 100 GB monorepos | Wide trees, many refs, distinct wants and haves, concurrent writes |
| 1 TB logical LFS and Xet | Historical reads, verified hydration, interrupted transfers |
| One hot repository | Repeated and distinct clones, same and independent branch pushes |
| 10,000 repositories | Mixed idle, interactive and background traffic during one CI burst |

**M0 exit** · Reproduce the small and 1 GB controls from a clean deployment.
Reject invalid timing windows, missing clients, incorrect refs, incomplete
packs and workload mismatches in the scorer. Publish raw results and a
reproduction command per configuration in [benchmarks](../benchmarks/).
Large and provider-specific runs belong to M7.

### Proposed performance gates

Use same-region, warm 10 MB fixtures at four clients for absolute latency.
Report network and storage latency alongside each result. For throughput,
compare the median of paired ratios at equal concurrency. Score CI bursts
and sustained writes separately. Use goodput (verified successful transfers
per second) so fast refusals cannot improve the score.

| Operation | Target |
| --- | --- |
| Ref discovery / no-op fetch | Client p95 ≤20 ms / ≤50 ms |
| Incremental fetch | Client p95 ≤100 ms |
| Durable push | Client p95 ≤150 ms and p99 ≤300 ms |
| Full clone, incremental fetch, independent pushes | Each ≥1.0× matched GitLab goodput at 16 and 64 clients |
| Competitive tail latency | Each p95 and p99 ≤1.10× matched GitLab at those levels |
| Single hot repository, compute-bound reads | ≥2×, ≥4×, ≥7× single-node goodput at 3, 6, 12 nodes |
| Other repositories under load | ≤20% p95 increase versus the same load without the burst |

Require zero unexpected failures at scored loads. Report expected conflicts
and intentional overload refusals independently. A missed target remains
open. Never combine Bucket and replicated-disk results into one score.

### Storage cost gates

Measure the whole operation through background settlement and a matched
idle window. Separate Git origin, Cellule, retention and cache traffic.
Count GET, range GET, HEAD, paginated LIST, PUT, POST and DELETE, including
retries. Report bytes read, written, retained and sent across nodes. Apply
the measured provider's request, transfer and storage prices per 1,000
successful operations and per idle hour.

| Workload | Initial incremental Git-origin budget |
| --- | --- |
| Open view, warm ref discovery | Zero requests for refs or packs |
| Identical warm clone / no-op fetch | Zero pack reads |
| Small single-branch batch fitting one run | One run PUT and one head PUT, no new proof GET or LIST |
| Several independently updated branches | At most one run and head per branch per fitting batch |
| Atomic multi-ref push fitting one run | One run, one activation and one head per changed ref |
| Incremental fetch | No scan of unrelated refs or packs added by delegation |
| Idle repository without work | No new per-repository polling |

Use [installation limits](../../server/DESIGN.md#share-storage-writes)
for fitting batches. For example, 32 small updates fitting one branch run
budget two Git PUTs in total. One update on each of 32 independent branches
budgets 64. Both exclude Cellule writes, which must be reported alongside.
Compare the same edit at 10 MB and 100 GB. Test
separate budgets for large leaves, compaction, failed writes and retries.
Track batch size as well as requests per batch so smaller groups cannot
hide a higher cost per push. Add request-count assertions at the owning layer.

## M2. Reduce durable push latency

**Owners** · [append queue](../../server/src/git/receive/push_log/appends.rs),
[Repository log](../../server/src/cells/repository/git_log/mod.rs),
[installer](../../server/src/git/receive/push_log/worker.rs)
and [origin write admission](../../crates/crab-write/src/capsule_protocol/logged/writes.rs).

The worker now drains accepted entries on the existing session notification.
Arrivals during a write form the next batch. The installation proof still
requires the contiguous applied sequence. ForgeMark separates group sender
queue time, Cell command time, origin batch duration and individual waits
for confirmation. Unconfirmed waits have their own samples. Compare the
batch sizes and PUTs per push after removing the gathering delay.

For groups with accepted pushes, compare `committed_group_sizes` (submitted)
with `log_appends` (accepted). `log_fallbacks` counts decisions to leave
the log path, without claiming direct publication succeeded. A wrong reply
count, duplicate accepted sequence or sequence at or below the submitter's
observed position sends the group through transaction recovery.

- [ ] Split queue age, remaining grant lifetime, batch fill, durability wait,
  installation time and direct publication reasons. Compare M1 with the
  original baseline using identical inputs.
- [ ] Reserve capacity before acquiring short-lived authority. Revalidate
  owner, permissions and policy after a stall. Test revocation during queueing.
  Preserve expiration bounds and recheck expected old OIDs.
- [ ] Sweep bounded gathering times and group sizes. Wake promptly for a
  waiting client. Overlap immutable uploads for independent updates while
  preserving base dependencies, ordered head changes and atomic activation.
- [ ] Run same-branch races, disjoint updates, large packs and maintenance
  together. Preserve push slots and capacity for lease renewals.

**M2 exit** · Pass durable-push latency, throughput and request budgets,
repeat M1 under load and show zero incorrect conflict outcomes. Record
grant expirations and direct-path frequency. Revert scheduling changes
that regress recovery or cost while keeping the M1 proof.

## M4. Distribute delivery

**Owners** · [HTTP owner dispatch](../../server/src/server/http/owner.rs),
[peer transport](../../server/src/peer/mod.rs) and
[Git replies](../../server/src/git/replies.rs).

The first [relay checks](../../server/src/git/replies_tests.rs)
cover staged small replies. The owner approves their framed bytes on each
request. This only avoids repeat transfers. A fresh pack still crosses the
owner, and no peer has independent delivery authority.

Concurrent fetches at one ingress can wait once for a verified copy.
The owner separately coordinates framing of identical shared packs with
the same response prefix. Each process tracks up to 256 in-flight keys
across both stages. The provisional wait budget is 10 ms per stage.
Compare p95 and p99 with and without the wait on cold, hot and streamed
fetches before adopting this budget for production.

- [ ] Measure owner NIC saturation after M3. Specify a single-use delivery
  authorization bound to ingress, repository, owner epoch, request, verified
  pack identity and expiry. Keep the public Git endpoint unchanged.
- [ ] Have ingress verify the staged payload against the owner-approved
  identity before delivery. Account for every copy including bytes sent to
  the owner for M3 verification. If full verification still requires owner
  transit, first prove equivalent independent verification at ingress.
- [ ] Exercise revocation before delivery, replay, expiry, wrong ingress,
  worker loss, handoff, backpressure and cancelled streams. Retain owner
  delivery for requests outside the verified protocol.

**M4 exit** · At three nodes meet the 2× hot-read target on distinct jobs.
Show at least 50% lower owner network bytes per delivered GiB than M3 on
relayed clones. No second payload through the owner, unauthorized response
or partial pack reported as complete.

## M5. Reuse packs across the fleet

**Owners** · [server clone cache](../../server/src/git/clones.rs),
[`crab-remote-git` pack cache](../../crates/crab-remote-git/src/pack.rs)
and [cache integration tests](../../crates/crab-remote-git/tests/remote_repository.rs).

The current server shares local builds through `Clones` and retains small
replies through `Replies`. It calls `generate_pack_with_bases` or
`generate_native_fetch_pack` directly. Neither path acquires a fleet lease.
Scoped requests and pinned imports bypass sharing. Update keys include the
captured repository identity. The five-minute reply reuse limit requires
no idle polling or object-store calls.

- [ ] Evaluate `generate_pack_cached` and `generate_pack_request_cached`
  against the existing shared builder. Reuse keys and leases where the
  selection and authorization contracts match. Include
  authorization scope, repository identity, object selection, pack mode
  and dependencies. Reauthorize every requester.
- [ ] Bound retention by bytes, age and tenant. Coordinate concurrent misses,
  release abandoned builders and evict corrupt entries. Measure duplicate
  work, disk writes and cache pollution on one-off fetches.
- [ ] Evaluate bundle URI for repeated CI clones only after measuring
  generation, retention, egress, access control and incremental fetch costs.
  Keep it a separate decision with its own protocol tests.

**M5 exit** · On 64 identical cold requests across three nodes with healthy
peers, build one eligible pack. Warm repeats meet the pack-read budget.
Eviction, corrupt data, producer loss and revocation preserve M3 correctness.
Retain fleet caching only where total cost per successful clone improves.

## M6. Protect unrelated repositories

**Owners** · [transfer limits](../../server/src/transfer_admission.rs),
[disk accounting](../../server/src/local_disk.rs),
[maintenance](../../server/src/repository/maintenance.rs)
and [server metrics](../../server/src/metrics/).

- [ ] Account for active and queued work by repository and operation inside
  existing node budgets. Split slow downloads from pack production. Reserve
  capacity for interactive reads, writes, recovery and lease renewals.
- [ ] Adjust admission using queue age, CPU, RSS, available scratch space,
  publication backlog and origin latency. Set bounded waits, floors and
  ceilings. Test slow clients, storage throttling and cancellation.
- [ ] Compare a fixed background mix with and without a 64–512 client burst.
  Check overload responses, recovery after load drops and maintenance progress.

**M6 exit** · Meet the unrelated-repository latency gate. No starvation,
budget overruns or lease losses under the scored load. After overload ends,
queues drain and reservations return to baseline within two admission windows.

## M7. Qualify and roll out

**Owners** · [qualification harness](../../scripts/e2e/qualify_forgemark.py),
[process tests](../../server/tests/qualify_cellar_process.py),
[Kubernetes tests](../../server/tests/qualify_cellar_kubernetes.py)
and [operations guide](../../server/deploy/operations.md).

1. Run M1 and M3 on isolated RustFS, then repeat on each claimed provider
   (S3, GCS and Azure). Include storage throttling, process loss, simultaneous
   disk loss, stale ownership, cold activation and a decision interrupted
   during handoff. Record recovery time to first correct read and next push.
2. Complete the M0 matrix on isolated hosts. Test 1, 3, 6 and 12 nodes,
   with 128 and 512 clients for pressure tests. Run a 24-hour mixed soak
   across checkpoints, GC, lease renewal, cache churn and owner movement.
3. Rehearse with a fresh qualification fleet, then an isolated canary fleet.
   Keep peer and durability versions uniform. Stop expansion on any integrity,
   access, recovery or cost failure. Drain delegated jobs and resume local
   execution. Preserve decided pushes, pins and the M1 acknowledgment rule.
   Stop writes if the available build cannot honor it.
4. Attach machine-readable trials, client ledgers, storage counts, binary
   hashes, deployment topology, failed runs and operator recovery steps.
   Record unsupported combinations and outstanding
   [native release gates](../../server/CELLAR.md#scope-and-release-gate).

**M7 exit** · Every advertised combination passes the correctness, cost,
latency, throughput and isolation gates. Require an independent operator to
reproduce CLI recovery and managed restart from the recorded instructions.
Limit performance claims to the tested workloads and topology.

## Focused checks for implementers

Run from the repository root after the [server build prerequisites](../../server/docs/development.md#meet-the-prerequisites).
On the shared Mac, follow the [workspace build rules](../../AGENTS.md#rust-builds-across-worktrees)
and keep scratch data on the mounted volume.

```sh
npm ci --prefix packages/ui
npm run build --prefix packages/ui
export RUST_MIN_STACK=8388608
cargo nextest run -p crab-server --locked --lib \
  -E 'test(peer_e2e_tests::push_log::) | test(git::receive::tests::) | test(git_log::tests::) | test(logged_pushes::) | test(git::receive::push_log::)'
cargo nextest run -p crab-server --locked --lib \
  -E 'test(git::assembly::tests::) | test(git::replies::tests::) | test(git::clones::tests::) | test(git::shallow_fetch_tests::) | test(metrics::tests::fetch_metrics)'
cargo nextest run -p crab-server --locked --lib --features git-assembly-qualification \
  -E 'test(git::retention::tests::) | test(git::dispatch::tests::) | test(git::keepalive::tests::) | test(git::assembly::tests::) | test(git::clones::tests::) | test(metrics::tests::delegated_assembly) | test(peer_e2e_tests::push_log::assembly::)'
cargo nextest run -p crab-remote-git --locked --lib \
  -E 'test(verified_response_keeps) | test(a_matching_peer_digest) | test(response_staging_rejects)'
cargo nextest run -p crab-metadata --locked --lib --features storage \
  -E 'test(ref_capture_tests::)'
cargo nextest run -p crab-read --locked --lib \
  -E 'test(git_view_reports_an_attached_overlay) | test(git_capture_digest) | test(git_view_keeps_the_probed_activation) | test(a_capture_shares_only_the_refs)'
cargo nextest run -p crab-remote-git --locked --test remote_repository
python3 -B -m unittest discover -s scripts/e2e -p test_benchmark_forgemark.py
python3 -B -m unittest discover -s scripts/e2e -p test_hosted_recovery.py
```

With both debug binaries built and the isolated RustFS prerequisites in
[Git recovery](../../server/docs/git.md#recovering-large-files),
run the existing interoperability and node-loss scenarios.

```sh
python3 -B scripts/e2e/run_serverless_git_rustfs.py \
  target/debug/crab target/debug/crab-server --interop
python3 -B scripts/e2e/run_serverless_git_rustfs.py \
  target/debug/crab target/debug/crab-server --node-loss
```

The interoperability drill kills the server after a successful atomic push
and checks a cold CLI clone before restarting. The node-loss drill exercises
hosted failover. Neither alone covers the full M1 matrix. Add peer execution
tests for M3.

### Seeded local RustFS qualification

Run the [crash harness](../../scripts/e2e/hosted_recovery.py) from the root
after building the UI. Use the same prerequisites as the interoperability
drill. The following commands use the shared Mac's mounted workspace.

```sh
cargo build -p crab-cli -p crab-server --locked
export TMPDIR="$(mktemp -d "$HOME/Workspace/CrabBuild/recovery.XXXXXXXX")"
python3 -B scripts/e2e/hosted_recovery.py \
  target/debug/crab target/debug/crab-server "$TMPDIR/seeds.jsonl" \
  --first 0 --runs 100
```

Each seed starts a private RustFS instance, a fresh Bucket owner and an
authenticated Git client. A seed selects the final push and payload bytes.
The five cases cover atomic branch and annotated tag creation with deletion,
fast-forward, deletion, authorized replacement and recreation. Every
eleventh seed with a final commit sends a payload larger than 1 MiB.

The client sends SIGKILL immediately after Git returns success. The check
quarantines the server disk and runs a fresh direct CLI clone using the
catalog placement in the same bucket. It verifies exact refs, symbolic HEAD,
tag targets, all reachable commits, payload hashes and strict Git integrity.
No server restarts during this check.

Require 100 distinct recorded crashes, 320 acknowledged pushes and a clean
exit. Retain the JSONL file and the final summary with binary hashes.
Recovery times include process exit and verification. The byte count covers
logical payloads across checked commits. Measure provider traffic separately.
To reproduce a failure, use its seed with `--first`, `--runs 1` and a new
output path. The harness stops on the first failure. The separate interop
drill covers Xet, historical LFS and rejection of incomplete history.
