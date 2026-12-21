# Capsule Publication Protocol

**Format scope.** Checkpoint format 1 (`CRBCKP01`) supports bounded ref-head
receipts, paged catalogs and authenticated visibility. The [root and catalog rules](../../../crates/crab-metadata/docs/roots.md#upgrade-a-format-1-root)
default to format 2 and retain reads of tagged format 1.

Standalone CLI test repositories can [upgrade offline to root format 3](../../../crates/crab-cli/docs/storage.md#defer-compaction-on-a-standalone-test-remote).
The [linked ref history](../../../crates/crab-metadata/docs/roots.md#capture-linked-ref-history)
keeps new heads within 4 KiB. Run `crab repack` independently. Other
experimental layouts require republishing to fresh storage with a matching
client. The recorded results do not qualify a newer build. Git wire and
Xet/LFS formats have independent versions.

For a single-ref push, follow the [writer](#7-push-protocol) and then
the [reader](#10-clone-and-read-protocol). A missing reply requires
[outcome recovery](#9-failure-and-concurrency-behavior).

![The writer verifies Git and file dependencies before attempting a conditional ref update. A conflicting tip requires reconciliation.](../../../diagram/crab-write/conditional-ref.svg)

## Document metadata

| Field | Value |
| --- | --- |
| Project | Crab |
| Scope | Push, clone/read, recovery, and garbage collection |
| Status | Protocol-v2 ordinary Git/server paths implemented; full v1 parity and current-format qualification open |
| Priority | Correctness, then request latency, throughput, and transferred bytes |
| Replaces | The v1 multi-object publication layout after an explicit cutover |
| Companion | [Protocol v2 Stable Layered Packs](capsule-layered-packs.md), [Protocol v2 Xorb and Shard Integration](capsule-xorbs-shards.md), [Push Pipeline Deep Dive](push.md), [Canonical Object Storage Layout V1](../architecture/object-storage-layout.md) |

### Implementation status

The implemented checkpoint is metadata-only `CRBCKP01`. Its ordered source
directory binds immutable `CRBRUN01` capsule runs and `CRBPKL01` pack layers;
canonical xorbs and shards remain external. The [stable layered-pack
design](capsule-layered-packs.md) is the detailed read, maintenance, and
qualification contract. It supersedes the measured `CRBCKP03` complete-pack
design, not the durable-before-visible, authorization, CAS, or GC invariants.

The outer run format has been reset to `CRBRUN01` with footer version 1,
retaining the latest layout and 500-capsule rollup behavior.

Full and suffix
readers reject retired formats, including `CRBRUN07`; readers and writers must
deploy together, and old runs require republishing into a fresh repository
prefix. There is no compatibility reader or automatic migration. Historical
qualification records below retain the format measured before this reset.

Do not close the design or retire v1 yet. The latest complete
[5,000-commit Kubernetes replay](../benchmarks/capsule-v2-kubernetes-5000-rustfs-ga.md#october-3-final-runtime-replay)
used published runtime `18e7d618`, not the current PR head `822e88a`. It passed
all push/fetch correctness, strict Git/Crab fsck, sampled-byte, and exact-tip
checks.

Fetch p95 was 8.581 seconds with one new pack per interval and no
stable-pack rereads; fetch request counts are diagnostic, not an acceptance
gate. Five of ten 500-push windows still miss the one-second p95 target, and
cold/warm clone took 53.724/20.008 seconds. The current PR head has not had its
own full replay, and no matched v1 performance comparison exists.

A RustFS 1.0.0 GA 100 GiB Xet run passed 4,207/4,207 checks with zero proxy
errors, but its frozen binary came from dirty source revision `c7c88bfd`, not
the current PR head. It does not qualify `822e88a`.

Current-head CI also has a
failed Compose crash/restart qualification; 25 checks pass and 10 optional or
provider/platform scenarios are skipped. Current-head replay, Xet, push-tail
and clone-throughput qualification, hosted-provider/product parity, paired v1
performance, and green CI remain release blockers.

The October 2 [bounded Xorb rewrite probe](../benchmarks/capsule-v2-kubernetes-5000-rustfs-ga.md#october-2-bounded-xorb-rewrite-reconciliation-failed-closed)
failed closed before checkpoint publication; the published root remained
byte-identical. The shared loader now verifies complete mapped-source coverage
instead of rejecting valid merged destinations, and the journal commits shared
source pages atomically.

All 64 focused Xorb tests and the separate October 3
[49-check real RustFS regression](../benchmarks/capsule-v2-kubernetes-5000-rustfs-ga.md#october-3-bounded-xorb-rewrite-fixed-and-live-verified)
pass, including exact cold hydration, retained-history integrity, restore,
and republishing. This bounded proof does not qualify the 100 GiB workload,
live crash/concurrency/GC matrix, or recovery of older partial-page journals.

The hard-cutover implementation is wired to the user-facing ordinary Git path:

- `crab-metadata::capsule_protocol` owns bounded, versioned, checksum-bearing
  repository-root, capsule, ref-transaction, and checkpoint-pointer contracts;
- `crab-write::capsule_protocol` initializes and opens a repository root,
  uploads and independently verifies a capsule, and publishes through one root
  or ref-head CAS according to the authority being changed;
- `crab-read::capsule_protocol` loads the root and its bounded capsule frontier
  concurrently, verifying every size, content, transaction, and base binding;
- checkpoint format `CRBCKP01` binds the immutable source directory, pointer
  catalog, paged visibility closures, and bounded transition evidence.
  Ordinary incremental reads authenticate its footer range without transferring
  the complete visibility body or stable pack bodies. Selected source ranges
  retain Git pack checksum, entry CRC/delta, and reconstructed-object checks;
- terminal unfiltered thin-pack fetches retain only delta bases covered by the
  complete authenticated common-have set. OFS deltas are rewritten to
  REF_DELTA without a full dependency sort; filtered, shallow, deepen, and
  incomplete negotiations retain the self-contained conservative path;
- `crab init`, native and remote-helper push, full and filtered
  clone/fetch/pull, `crab repack`, and repository GC use protocol v2 without
  a v1 fallback;
- capsule and checkpoint records persist ref-keyed Git visibility closures;
  upload-pack authenticates those closures before reading embedded packs and
  uses embedded locator metadata for exact filtered-object selection;
- foreground per-ref publication appends one leaf capsule and folds 32-run
  equal-level suffixes in a bounded read wave. At 500 capsules it rolls only
  that newest window into one CRBRUN01 run, preserving prior run identities;
  server maintenance checkpoints after 32 visible capsules and writers discard
  the exact checkpointed prefix;
- CLI and remote-helper push admission use a payload-free ref view; checkpoint
  and capsule payloads remain exclusive to Git transfer, pointer-catalog, and
  maintenance consumers, so foreground pointer-free push traffic is flat over
  immutable history;
- executable writer tests prove four successful checksum-qualified operations
  for first-ref creation and five for an existing ref, with one additional
  capsule readback on unqualified stores; the final root GET proves the ref
  authority epoch did not change around the ref-head CAS; end-to-end counters
  must also include not-found attempts, ref discovery, leases, and namespace
  gates;
- the companion xorb/shard path is live-qualified on RustFS with ten 512 MiB
  files across a seed and ten edits, independent clone/hydration, and 9.30%
  retained xorb bytes versus logical history;
- the earlier checksum-qualified AWS S3 test proved the superseded
  three-operation path; the four-operation authority-confirming path requires
  hosted requalification, while custom S3 endpoints and other providers retain
  mandatory readback;
- the executable one-capsule read test proves exactly two object-store
  operations: root GET and capsule-run GET;
- the RustFS protocol-v2 partial-clone smoke passes 92 checks; hidden,
  dangling, and unknown wants read zero pack bytes, while full and filtered
  clones complete from the same authenticated capsule view;
- the former 500-push binary-run model proved 1,994 qualified object-store
  operations, but it predates leaf publication and is retained only as a
  superseded baseline;
- CAS-loser, expected-old mismatch, payload corruption, and lost-root-response
  tests fail closed or reconcile through exact transaction identity;
- protected capsule pushes carrying a mirror-plan identity use the same
  authenticated transaction-scoped plan receipt as direct capsule publication;
- the earlier release-mode Kubernetes qualification replayed 5,000 first-parent
  commits with a fetch and checkpoint every 500 pushes. All fetches, the final
  independent clone, and full `git fsck` passed. RustFS measured 24,940
  requests, or 4.988 per incremental push: p50 4, p95 8, p99 10, maximum 12
  at binary carry boundaries. Incremental latency was p50 273 ms, p95 545 ms,
  and p99 927 ms. Those results do not qualify the current batched-run
  implementation or layered read path; they cannot replace the later
  current-runtime replay and its measured latency failure.

The hard cutover never falls back after a v2 root is selected. Direct
active-active pushes place the linearizable coordinator between immutable
capsule preparation and regional per-ref materialization; repair replays the
exact coordinator-bound capsule in commit-sequence order.

Mirror-plan intent travels with the coordinator-protected object set, and a repair that must use a
fresh regional activation publishes a terminal receipt naming that committed
activation. The remote
helper still recognizes a separately initialized canonical-v1 repository at
admission for current SDK read interoperability; it does not combine formats
or redirect v1 writes into v2.

Major terminal Git, HTTP, protected/app, mirror,
import, migration, and large-file paths now use v2. Active-active external
consensus, S3 gateway, migration/history recovery qualification, and the
remaining parity inventory in the companion design stay release blockers. No
unsupported operation may
reinterpret a v2 repository as v1 or publish partial state.

## 1. Decision summary

Crab should introduce a hard-cutover protocol that publishes one immutable,
self-contained **capsule** for an ordinary Git transaction and then atomically
advances the affected per-ref heads. The repository root remains bounded
checkpoint, HEAD, GC, and maintenance authority rather than a foreground
same-repository mutex.

Pointer pushes keep xorb and shard payloads in their
canonical external objects and use the capsule to authenticate their dependency
closure, as specified by the companion xorb/shard design. The writer-core
pointer-free small-push budget after a root/view is already captured is:

| Capability | Complete push | After Git advertisement |
| --- | ---: | ---: |
| Provider validates a qualified cryptographic upload checksum | **4 requests** | **4 requests** |
| Crab must independently stream the uploaded capsule back | **5 requests** | **5 requests** |

The four-request path is:

1. `GET {repo}/v2/refs/heads/{ref-key}` for the selected ref and CAS version.
2. Conditional `PUT {repo}/v2/capsules/{fanout}/{capsule-hash}`.
3. Conditional `PUT {repo}/v2/refs/heads/{ref-key}` against that version.
4. `GET {repo}/v2/root` to prove the ref authority epoch did not rotate across
   the ref-head commit.

Advertisement separately captures the root and visible ref heads. The writer
rechecks the selected head at commitment so it has the exact CAS token. Commit
count does not affect the request count; every commit included in one push
shares the same capsule and ref transition.

This is the minimum production design for ordinary S3, GCS, and Azure object
semantics. A single mutable object could theoretically combine data and
publication, but it would require portable access to historical object
versions, rewrite or strand repository data, and turn every repository into
one unbounded hot object. Per-ref heads avoid both that repository-wide hot key
and cross-branch writer contention.

## 2. Motivation

Crab's v1 layout separates Git packs, `.idx`, `.rev`, kind evidence, pack
metadata, origin receipts, xorb bodies, shards, segmented indexes, SlateDB
state, ref-journal records, locks, admission slots, GC fences, and manifest
history. Each object has a valid local responsibility, but a high-latency
remote store charges at least one network round trip for every responsibility.

A current optimized-v1 single-writer RustFS measurement of one small
same-branch push recorded 69 transport attempts: 37 GETs, 2 LIST pages, 5
HEADs, and 25 PUTs.
There were no 5xx responses or SDK retries, so the remaining amplification is
structural rather than provider instability. V1 cannot coalesce those objects
without changing read, recovery, and GC contracts.

For remote stores, elapsed time is approximately:

```text
push latency = sequential request waves × remote RTT
             + transferred bytes / available bandwidth
             + local pack, hash, and compression work
             + retries and contention
```

Concurrency hides independent transfers, but it cannot hide a long chain of
dependent metadata requests. The new protocol minimizes both total requests
and sequential request waves.

## 3. Goals

The protocol MUST:

1. Keep every newly visible ref reconstructable from durable, verified bytes.
2. Give readers one coherent repository generation.
3. Reject lost updates and invalid same-ref races.
4. Remain safe if a client, process, machine, or request fails at any point.
5. Prevent GC from deleting data required by a committed or in-flight push.
6. Preserve byte-identical Git and file reconstruction or return an error.
7. Use four requests for an uncontended small push on a checksum-qualified
   provider after root/view capture, including post-publication ref-epoch
   confirmation; use five when independent capsule readback is required.
   Advertisement, product admission, compaction, and retries are separately
   counted in end-to-end measurements.
8. Add no foreground `HEAD`, `LIST`, lease, heartbeat, admission, journal, or
   GC-fence requests on that path.
9. Bound cold-clone metadata amplification through immutable checkpoints.
10. Scale pointer-free request count by capsules or multipart parts, not
    commits, files, refs, or metadata record count. Pointer pushes additionally
    scale with newly required external xorbs and shards.
11. Continue serving standard Git packfile responses for full clone, fetch,
    pull, shallow and partial fetch, and lazy-object recovery. Unsupported
    selector forms must fail before mutating local or remote state.

## 4. Non-goals

This design does not attempt to:

- preserve the v1 repository metadata layout or support dual v1/v2 reads and
  writes; canonical external xorb and shard identities are deliberately
  retained by the companion design;
- guarantee that concurrent losing writers upload zero redundant bytes;
- retain cross-repository deduplication when proving it would require remote
  point lookups in the foreground push;
- make retries, multipart parts, or provider throttling disappear;
- replace the external consensus authority required by active-active mode;
- count IAM, credential discovery, DNS, TLS setup, or non-object-store service
  calls as object requests.

## 5. Request accounting

A logical object-store request is one attempted provider operation. Every
retry counts again. Multipart initiation, every part upload, completion,
abort, range GET, full GET, HEAD, LIST page, DELETE, and conditional write are
separate requests.

Budgets describe an uncontended attempt with no transient failure. They MUST
be enforced by transport-level counters, not inferred from application cache
hits. A provider SDK that internally emits multiple HTTP operations must
report those operations separately.

### Standalone format-3 budget

After grant registration, each eligible single-part Git fast-forward uses two
GETs (root and ref) and two PUTs (immutable leaf and conditional ref). A live
stream can omit the GETs after an acknowledged CAS. These counts assume
verified upload receipts, an unchanged checkpoint and no retries. There is
no idle polling. See the [writer rules](../../../crates/crab-write/docs/publication.md#defer-historical-work-in-format-3).

Cold reconstruction and maintenance pay for history reads. With no checkpoint,
100 leaves on a branch need 33 predecessor range GETs, and 5,000 need 1,666,
in addition to normal data reads. Each fetch covers the authenticated control
suffix up to the run footer limit. Ref advertisement skips these pages.
Repacking cuts future walks at the captured position. Historical runs remain
subject to history retention and GC grace.

### 5.1 Pointer-free foreground budgets

| Operation | Qualified checksum | Independent readback | Notes |
| --- | ---: | ---: | --- |
| No-op after advertisement | 0 | 0 | The advertised root already proves the result |
| No-op including advertisement | 1 | 1 | Root GET only |
| Ref-only update | 4 | 5 | A small capsule preserves transaction history and recovery evidence, then confirms the root epoch |
| New small capsule after root/view capture | 4 | 5 | Ref-head GET, leaf PUT, optional leaf readback, ref-head CAS, root-epoch GET |
| Incremental capsule at any frontier depth | 4 | 5 | Foreground publication never reads or rewrites prior capsules |
| Existing verified capsule | 5 | 5 | Create conflict requires body verification before reuse |
| New multipart capsule with `P` parts | `P + 5` | `P + 6` | Ref-head GET, initiate, parts, complete, optional GET, ref-head CAS, root-epoch GET |
| Ref-head CAS conflict | `+2` per retry | `+2` per retry | Refresh head, revalidate, retry CAS |
| Uncertain ref-head CAS response | `+1` | `+1` | Read the head and classify the exact attempted transition |

The budget is per push, not per commit. A push containing one thousand commits
still uses one capsule upload if it fits the selected upload mechanism.

### 5.2 Latency waves

The checksum-qualified writer-core path has four ordered waves after root/view
capture, including authority confirmation:

```text
client                         object store
  |---- GET selected ref head ------>|  exact ref value and CAS base
  |<--- state + version --------------|
  |---- PUT capsule, create-only --->|  durable verified bytes
  |<--- checksum/version ------------|
  |---- PUT ref head, if-match ----->|  single-ref publication point
  |<--- new version -----------------|
  |---- GET root ------------------->|  confirm unchanged ref-authority epoch
  |<--- authenticated root ----------|
```

Local capsule construction may overlap advertisement. The data PUT cannot be
skipped, and the ref-head CAS cannot start until capsule durability is proven.
Success also requires the final epoch confirmation or exact recovery of the
attempted transaction. Those dependencies define the writer-core critical path
on an object store with no multi-object transaction.

## 6. Storage layout

Protocol v2 partitions foreground authority by ref and keeps payload objects
immutable:

```text
{global_prefix}/
├── xorbs/{first-two-hex}/{blake3}
├── shards/{first-two-hex}/{blake3}
└── ref-registry/...

{repo_prefix}/v2/
├── root
├── refs/heads/{encoded-ref}.json
├── transactions/{activation-id}.json
├── transactions/committed/{activation-id}.json
├── capsules/{first-two-hex}/{blake3}
├── checkpoints/{first-two-hex}/{blake3}
├── pack-layers/{first-two-hex}/{blake3}
└── gc/runs/{run-id}/...
```

Per-ref heads are the ordinary mutable publication authorities. The root is
mutable only for checkpoint, symbolic HEAD, GC, and maintenance transitions.
Capsules, committed markers, and checkpoints are immutable and use create-only
writes. GC state is maintenance-only and MUST NOT be touched by a normal push.

Pointer-free pushes have no foreground dependency on bucket-global xorbs,
shards, indexes, or a ref registry. Pointer pushes retain canonical external
xorbs and shards plus pre-publication registry protection; their complete
protocol and additional request budget are defined in
[Protocol v2 Xorb and Shard Integration](capsule-xorbs-shards.md).

### 6.1 Root

The root is a bounded, checksummed binary record containing at least:

```text
format_version
repository_id
generation
parent_generation_digest
refs[]                    // checkpointed name, object ID, peeled ID baseline
compacted_ref_positions[] // last transaction folded into each ref
capsule_frontier[]        // legacy/root-owned maintenance transactions only
checkpoint                // hash, size, covered generation
delta_depth
capabilities
root_digest
```

The root carries the compacted ref baseline. Advertisement overlays the
independently mutable ref heads captured by a stable double collection, so
large branch populations do not rewrite or contend on the root. Implementations
MUST bound the root, number and size of ref heads, and captured frontier bytes.

The root's object-store ETag and version are CAS tokens, not content hashes.
The encoded `root_digest` detects body corruption independently of provider
version metadata.

The development codec uses an eight-byte `CRBROOT1` magic, a big-endian format
version and payload length, a deterministic JSON payload containing only
ordered maps and integer/string fields, and a trailing BLAKE3 digest over the
envelope and payload. Readers reject oversized, non-canonical, truncated,
extended, or digest-mismatched records before trusting any referenced object.

### 6.2 Capsule

Protocol v2 removes standalone object-store keys for packs and their sidecars;
it does not remove the Git pack format. Git clients consume packfiles, and the
remote helper's protocol-v2 upload-pack boundary must continue producing one
valid Git packfile response. A capsule is the storage container for those Git
bytes and their evidence.

A capsule contains every new authoritative Git artifact and authenticated
external dependency descriptor for one push:

- Git pack bytes;
- Git object offsets, CRCs, reverse indexes, kinds, and delta-base evidence;
- newly required xorb and shard identities, sizes, and format versions;
- file-to-shard and xorb-location catalog deltas;
- ref transaction and fast-forward evidence;
- catalog and visibility deltas;
- base generation, base root digest, and base capsule frontier;
- a fixed-size footer locating every section;
- per-section and whole-capsule cryptographic hashes.

The pack, `.idx`, `.rev`, metadata, receipts, and catalog deltas are sections
of one object rather than separate object keys. Xorb and shard payload bytes
remain independent content-addressed objects. Readers validate capsule sections
and every external object through its bound content identity.

The development capsule codec concatenates non-empty sections, followed by a
bounded deterministic footer, footer length, footer BLAKE3, and `CRBCAPS1`
magic. The first section is always the canonical ref transaction. Its BLAKE3
must equal the footer transaction identity, and its base-root digest must equal
the footer base.

Every section has a contiguous offset, length, kind, and
BLAKE3 entry; gaps, overlaps, duplicate transaction sections, and corrupt
ranges fail closed. Each Git pack descriptor binds exactly one pack section,
standard `.idx`, deterministic `.rev`, and checksummed object kind/delta
locator, plus the Git trailer checksum and object count. Git evidence cannot
appear outside a descriptor or be shared across descriptors.

A push capsule's pack section may use `REF_DELTA` bases reachable from its
declared base root. It is therefore not automatically a valid response for a
fresh client.

`OFS_DELTA` bases remain inside the same pack section because
their identity is a pack-relative byte distance. The footer records enough
information to resolve every `REF_DELTA` base through the pinned repository
view and to reject a missing or unauthorized base.

A capsule MUST be self-contained relative to the root generation on which it
is based:

- dependencies reachable from the base root may be referenced;
- every dependency not reachable from the base root MUST be uploaded or fully
  verified and protected before root publication;
- a force-push that resurrects old, currently unreachable content MUST treat
  that content as a new external dependency even when its canonical global
  object already exists.

This rule permits lock-free GC safety for base-reachable and newly created
dependencies. Reuse of an old canonical object outside the base additionally
requires the external-dependency GC publication guard. A cache or
probabilistic filter may prove that data should be uploaded, but it MUST NOT be
the sole proof that data may be omitted.

### 6.3 Checkpoints

Capsules form immutable per-ref histories. Each ref head carries its bounded
post-checkpoint frontier, so disjoint branch writers never update one shared
mutable object. Reading unbounded frontiers would move request amplification
from push to clone, so a checkpoint periodically materializes a complete
repository view. A `CRBCKP05` checkpoint contains:

- the ordered immutable capsule-run and standalone-layer source descriptors;
- source/member identities and commitments to their Git pack/index/locator
  ranges, checksums, object counts, and external delta bases;
- the pointer catalog authenticating external shard/xorb reconstruction;
- source-bound ordinal visibility, complete transition history, and a bounded
  recent transition suffix in the footer;
- the generation and exact root digest it covers.

Git pack bodies and sidecars remain in their immutable sources. The root
pointer authenticates checkpoint identity, size, coverage, and footer range;
the footer authenticates the source directory and metadata section hashes.

A control-only open verifies that footer without reading the complete
visibility/catalog body or source payloads. Consumers needing those sections
load and authenticate them explicitly; a footer-only handle cannot synthesize
the omitted catalog or full visibility proof.

Logical checkpointing preserves existing source descriptors and admits newly
stable capsule-run descriptors without copying Git bodies. Physical maintenance
selects a weighted geometric or member-heavy suffix, publishes verified
replacement layers, and leaves the stable prefix unchanged. Only exceeding
the hard 64-source format bound makes admission consolidation a
logical-publication prerequisite.

That forced work uses the compressed-byte
geometric cut within its 512 MiB budget, so continuous writes do not repeatedly
rewrite an ever-growing tail behind a fixed prefix. Above the budget, only the
minimum admission suffix is consolidated. Neither ordinary checkpointing nor repack
implicitly rewrites the complete repository.

The source-local locator binds Git IDs to authenticated member ranges, entry
CRCs, kinds, and delta-base evidence. Physical reads add the source's pack-section
base while retaining pack-relative offsets for `OFS_DELTA` validation. Selected
entries require reconstructed-object-ID proof; complete downloads additionally
verify bound body hashes and Git pack checksums. Missing or corrupt controls,
members, or delta dependencies fail closed.

A pack set is a storage optimization, not an authorization bypass. Direct
source installation or streaming requires the caller's complete object-set and
dependency proof. Hidden refs, filters, shallow boundaries, or smaller selections
must not expose unselected objects. See the companion design's clone/fetch
contract for direct-install and generated-response selection.

Each ref head points to a bounded frontier of post-checkpoint capsule runs.
The coordinator-bound leaf is always written unchanged. Once 32 equal-level
suffix runs accumulate, the writer reads the older 31 runs concurrently,
folds them with the in-memory leaf, consumes any higher-level carries already
named by the head in the same read wave, and writes one immutable support run.

At 500 capsules, it separately coalesces only the newest bounded window into
one CRBRUN01 run; earlier rollup identities remain stable. The published ref
head replaces only the selected suffix. The 500-boundary write amplification
and tail latency remain qualification gates; no amortized performance claim is
made from the focused in-memory tests.

Server maintenance captures a complete view after 32 visible capsules and
publishes one checkpoint root CAS. A later writer rebases the head onto that
checkpoint, drops the exact compacted prefix, and retains capsules committed
after the maintenance snapshot. A checkpoint may split a compacted run:
readers authenticate the complete run and ignore capsules through the exact
compacted transaction before replaying its suffix.

This makes compaction safe
when it races a checkpoint snapshot. Runs contain at most 512 capsules and a
ref head retains at most 64 run segments, so stalled maintenance still fails
closed instead of creating an unbounded read contract. Server receive forces a
synchronous checkpoint at 56 visible capsules, before that segment bound can
be approached.

Checkpoint construction is background maintenance and is not part of the
clean push budget. A checkpoint becomes visible through the same root CAS and
must preserve an equivalent ref state.

The maximum delta depth is a protocol constant chosen from live clone and
push measurements. Background construction should normally publish a new
checkpoint before the bound is reached.

If maintenance falls behind, the next
push MUST wait for or synchronously construct a checkpoint before publishing a
root that would exceed the bound. That exceptional push has a higher request
and byte budget; the implementation must report it separately. The bound must
not become an unbounded configuration surface.

## 7. Push protocol

### 7.1 Prepare locally

Before remote mutation, the client:

1. parses and validates requested ref edits;
2. constructs all new Git and file data;
3. builds the capsule and its footer;
4. computes every section hash and the capsule BLAKE3 identity;
5. verifies the complete local capsule once.

Local failures produce no remote state.

### 7.2 Read the publication base

The remote helper captures `v2/root` and the selected ref heads. Before upload
it verifies:

- root format, identity, bounds, and digest;
- every expected-old ref value from the stable view;
- fast-forward policy;
- that every omitted dependency is reachable from this root.

The writer re-GETs only the selected ref heads to obtain current CAS tokens.
The final head CAS detects a same-ref stale base without serializing unrelated
branches.

### 7.3 Upload the capsule

The client performs a create-only PUT at the BLAKE3-derived key. It sends a
provider-qualified cryptographic checksum when supported.

A successful response is sufficient only when provider qualification proves
that the endpoint validates that checksum before acknowledging durability.
Crab MUST NOT treat an ETag as a content checksum.

The current `object_store`
contract exposes atomic create/update and ETag/version tokens, but its common
put result does not expose one portable verified checksum. The v2 storage
adapter therefore needs an explicit verified-put capability; otherwise it
performs one full streamed readback.

If create reports that the key already exists, Crab streams and verifies the
existing capsule before referencing it. A hash-shaped key alone is not proof
that the stored bytes are correct.

### 7.4 Publish ref state

After capsule durability is proven, a single-ref push constructs the successor
head and conditionally updates that ref-head object. A multi-ref push first
writes prepared two-version heads, then commits one transaction record and
immutable committed marker referenced by those heads.

The single-ref CAS or multi-ref transaction-record CAS is the linearization
point:

- success makes the selected ref edit, or all edits in one multi-ref batch,
  visible together;
- precondition failure makes none of this attempt visible;
- readers can observe the old root or the new root, never an intermediate
  combination.

The product may retain same-ref leases for policy and work admission, but
correctness comes from conditional heads and activation records. A same-ref
loser refreshes that head and fails the expected-old check. Disjoint refs have
no common mutable foreground object.

### 7.5 Reconcile uncertainty

If a ref-head or transaction-record CAS response is lost or indeterminate, the
client reads the exact head, activation record, committed marker, or durable
plan receipt named by that attempt:

- an exact transaction identity is committed success;
- the unchanged base is safe to retry;
- any other state is an indeterminate error requiring explicit recovery.

Current refs alone are not sufficient proof because another writer could have
produced the same ref values.

Ref-head recovery compares complete encoded bodies, retaining the original
conditional token for bounded transient retries. Readback admits the larger
of the original and candidate heads because compaction can shrink the latter.
Matching candidate bytes prove success; an unreadable head remains uncertain.
Single- and multi-ref publication use the same head-recovery path; activation
commit-vs-abort records retain their separate decision protocol.

## 8. Correctness argument

### 8.1 Durable-before-visible

A ref head cannot reference a capsule or its external dependencies until every
required PUT, verification, and GC-protection operation completes. A crash
before the publication CAS leaves only unreachable immutable data and
conservative protection metadata. A crash after a successful CAS leaves a
fully verified reachable dependency closure.

### 8.2 Atomic ref updates

Single-ref pushes commit through one conditional head update. Multi-ref pushes
prepare each affected head while retaining its old visible state, then one
activation-record CAS changes every prepared head from old to new visibility.
There is no authorized view in which only part of a batch is visible.

### 8.3 Lost-update prevention

Every ref mutation is conditional on the exact head version read during
commit preparation. At most one writer can replace a given head version.
Losers re-evaluate semantic ref rules against the winner.

### 8.4 Snapshot reads

A reader validates one root, double-collects ref-head versions, resolves only
activation records named by those heads, and pins that complete view. All
capsules and checkpoints referenced by it are immutable. Later root or head
CAS operations cannot change the pinned view.

### 8.5 Reconstruction integrity

The root authenticates capsule identity and size. The capsule footer
authenticates section locations, hashes, and external xorb/shard descriptors.
Git objects retain Git object and pack validation; file data retains shard,
xorb, chunk, and reconstructed-file hashes. Any missing, short, oversized,
reordered, or corrupt object or range fails closed.

### 8.6 GC safety

Normal GC reads a root snapshot and traces every retained checkpoint, capsule,
shard, xorb, and conservative pre-publication registry root. It may delete an
unreachable object only when all of these hold:

1. the object is older than the mandatory grace period;
2. it is unreachable from the GC root snapshot and retained history;
3. it is not part of a retained incomplete multipart session;
4. the deletion policy does not bypass concurrent-publication safety.

Age is evaluated against one provider-backed cutoff captured at the start of
the run. GC never advances that cutoff while scanning or deleting, so an
object created after the snapshot remains protected even when a long run
crosses the nominal grace duration.

A concurrent push can reference old data without new protection only when that
data was reachable from its base root; GC's snapshot therefore marks it. Data
that was not reachable from the base must be uploaded or independently
verified while holding the external-dependency GC publication guard, then
entered into the monotonic pre-publication registry before ref publication.

New objects are protected by age grace. A concurrent force-push may make old roots
unreachable, but that only causes conservative retention in the active GC run.

Forced GC that bypasses grace MUST acquire a maintenance generation through
the root CAS and block publication until it releases that generation. This is
an exceptional maintenance cost, not a normal push request.

## 9. Failure and concurrency behavior

| Failure point | Visible result | Recovery |
| --- | --- | --- |
| Before capsule PUT | No change | Return error |
| During single or multipart upload | No change | Abort if possible; lifecycle cleanup otherwise |
| After capsule PUT, before ref-head CAS | Orphan capsule only | Reuse on retry or collect after grace |
| Ref-head CAS conflict | No change from loser | GET that head, revalidate, retry or reject |
| Publication CAS succeeded, response lost | New transaction may be visible | Resolve exact head/activation/receipt identity |
| Reader sees corrupt root | No usable snapshot | Fail closed; recover from retained root/capsule evidence |
| Reader sees missing/corrupt capsule | Root is damaged | Fail closed; repair from replica or retained source |
| Client dies after success | Complete new generation | No lease expiry or cleanup required |

The protocol deliberately accepts speculative upload waste under contention.
Adding remote admission or locks would improve wasted-byte behavior by
increasing the clean request budget and latency. Clients instead use bounded
local concurrency, randomized CAS backoff, and reuse already-uploaded
capsules.

## 10. Clone and read protocol

Capsules are an object-store layout. The Git-facing protocol remains standard
upload-pack: advertisement and negotiation select objects, then Crab emits one
valid packfile stream. Multiple capsule bodies are never concatenated or sent
as multiple packs. Protocol v2 does not depend on Git `packfile-uris`.

### 10.1 Open and advertise

Every clone, fetch, pull, shallow fetch, partial clone, and lazy object request
first opens one immutable repository view:

1. GET and validate `v2/root` once;
2. double-collect the ref-head listing and object versions, resolving only
   activation records still named by captured heads;
3. pin the root generation, compacted refs, visible heads, checkpoint, and
   bounded per-ref frontiers;
4. range-load the checkpoint's authenticated control suffix and bounded
   post-checkpoint metadata without reading stable source pack payloads;
5. validate that the combined locator, catalog, and visibility proof cover the
   exact pinned generation;
6. advertise refs from the pinned view, applying hidden-ref policy.

No later root or ref head is mixed into the operation. Later publication
creates another view; it cannot change the pinned one.

### 10.2 Fresh full clone

A fresh clone has wants and no haves. Crab:

1. authorizes the requested advertised refs and computes their complete
   reachable Git object closure;
2. binds that selection to the immutable source/member catalog;
3. reuses verified local packs by their authenticated body identity, independent
   of checkpoint generation;
4. for a complete authorized inventory, downloads and verifies eligible source
   packs concurrently; the classic helper may directly install the bounded
   inventory, while upload-pack still emits one Git response pack;
5. otherwise reads only selected entries and required delta bases and generates
   one self-contained response;
6. verifies exact object coverage, pack identities, and successful installation
   before reporting fetch completion.

Direct inventory reuse is forbidden when hidden refs, authorization, filters,
or shallow boundaries reduce the selection. A storage capsule is never installed
as a Git pack, and multiple source bodies cannot be concatenated without
rebuilding a valid pack and proving its exact object set.

### 10.3 Incremental fetch and pull

For an incremental fetch, Crab validates wants and client haves against the
pinned visibility proof, computes objects reachable from wants but not from
common haves, and resolves the selected object IDs through the capsule-aware
locator. Adjacent encoded entries are combined into bounded range reads.

Every selected object is reconstructed and Git-object-ID verified. Delta bases
are recursively read from the pinned view unless the response is thin and the
base is a client-proven common have. Crab then writes one response pack:

- a self-contained pack when thin-pack negotiation is absent;
- a thin pack only when every omitted base is a proven common have.

Checkpoint visibility snapshots retain the complete incremental transition
history needed to prove an exact prior tip-to-current-tip object delta.
Checkpoint publication MUST NOT collapse that
proof to final ref closures: doing so forces an incremental fetch to walk the
complete reachable graph and turns one small fetch into per-object pack-range
reads.

The checkpoint snapshot is authenticated with the checkpoint and is
rebound to the current pack identity only after its history and final closures
validate.

`git pull` adds no remote storage protocol. It performs this fetch and then Git
merges or rebases locally.

Protocol-v2 negotiation is multi-round: Git may send `have` lines in several
requests and omit them from the terminal request carrying `done`. The server
retains a deduplicated, bounded union of those haves and gives that union to
the tip-bound transition planner.

Dropping earlier rounds silently turns an
incremental fetch into a full authenticated graph walk; retaining them keeps
the planner on the exact transition delta while rejecting an unbounded
negotiation rather than dropping proof inputs.

RustFS qualification on the Kubernetes repository demonstrated the effect:
the fresh base-to-tip fetch carried 17 negotiation rounds and 140,589 haves,
but the authenticated transition selected 778 objects, generated a 1.48 MiB
pack in 38 ms, and used two remote object reads (1.52 MiB fetched inside the
remote-Git operation).

End-to-end Git time was 5.91 s and connectivity fsck
passed; the remaining wall time was local Git negotiation/indexing, not a
repository-wide object-store walk. A true full clone, shallow/deepen request,
filter, or incomplete transition proof still uses its strict bounded fallback.

#### Shared transaction visibility sets

Visibility schema 4 represents large multi-ref changes with one sorted OID
dictionary, a canonical pool of 1,024-bit membership chunks, and exact set roots
for each ref's added and removed objects. Small sets use sparse ordinals.

The forward and reverse dictionary pages bind each ordinal to exactly one OID;
point reads check both directions before using a membership bit. Set identity
includes the dictionary and chunk-pool roots, so equal local chunk numbers in
different capsules cannot authorize the same objects implicitly.

Complete decoding checks counts, padding, ordering, disjoint changes and new-tip
membership, then requires canonical re-encoding. Dictionaries, chunks and
repeated sets share immutable ownership. Sparse sets remain sparse when decoded.
Both cold and cached point reads charge the same bounded page-work budget and
preserve absent-ref results, OID misses, request order and duplicates.

The existing schema-3 encoder and its expanded-work bound remain in place for
list-based changes. Shared changes select schema 4; both readers enforce the
same 512 MiB encoded ceiling, which fits the 10M-object dictionary limit at
48 bytes per object.

The retained `git/git` fixture covers 4,380 refs
and 854,492 distinct objects. Its complete transaction visibility section is
126,570,956 bytes and round-trips every canonical OID in every ref closure.

Bulk captured reconciliation admits the complete shared proof once through the
same canonical decoder, then reuses its immutable memberships. It accounts for
the union dictionary once per proof, while still checking each edit's old tip,
new tip and removals against that ref's captured closure.

Retained dictionary objects never grant ref membership, including after removal or ref deletion.
Preparing pending controls caches only retention from the pinned checkpoint;
unapplied controls cannot supply new bases. Ordinary point queries continue to
use bounded pages without downloading the complete proof.

Native push prepares multiple complete replacement closures with one bounded
physical Git graph. It verifies structural checksums, handles nested tags and
non-commit roots, excludes gitlinks and preserves physical ancestry despite
local replacements, grafts or shallow markers.

It transposes memberships
in blocks into exact pooled chunks without expanding per-ref OID strings. The
single-ref pack-member and fast-forward delta paths remain available. Preparation
runs on a blocking worker with cancellation checks so runtime supervision can
continue. Pack admission still verifies the blob payloads.

The retained fixture's production graph matches every OID and every membership
bit from the independently native-qualified archive. This qualifies graph
preparation, the transaction codec, point reads and bulk reconciliation.
Layered checkpoint sharing, complete-index bulk import and the actual RustFS
all-ref push still require integration and qualification.

### 10.4 Shallow, partial, and lazy fetch

Shallow fetch applies Git's requested history boundaries before pack
generation. Partial clone applies the negotiated object filter before reading
payloads. A later lazy fetch of a promised object repeats authorization for the
exact object ID, locates and verifies its capsule range and required delta
bases, and returns a small valid Git pack. None of these paths installs raw
capsule bytes into Git's object database.

### 10.5 Checkout and file hydration

Git pack transfer reconstructs the committed Git objects, including Crab
pointer objects. Checkout, hydrate, mount, repository browsing, and remote
`download`/`export` resolve file recipes through the pinned checkpoint plus
frontier, load independently addressed shards and xorbs through the pinned
catalog, validate shard, xorb, chunk, and file hashes, and either reproduce the
exact file bytes or return an error.

Remote snapshot reads use the authenticated
control suffix and selective checkpoint ranges, while their snapshot handle
retains the captured file-to-shard catalog. Native LFS traffic remains outside
these budgets until section 18's LFS protocol decision is closed.

### 10.6 Read request budgets

The layered protocol has no universal three-read clone budget. Count transport
attempts in disjoint groups:

- `H`: root/ref capture, activation resolution, routing, and read admission;
- `C`: checkpoint footer and any additional metadata sections actually required;
- `S`: selected source control/index reads not supplied by a full source download;
- `P`: pack-body or selected-entry range reads, including required delta bases.

The total is `H + C + S + P`, with retries counted again. A full-object read
that supplies control and payload counts once, not in both `S` and `P`.
Verified immutable cache hits can remove origin reads, never authorization or
integrity requirements. Many-ref capture and read-admission traffic are not
hidden inside payload budgets.

Cold clone transfers every required missing source. Incremental fetch reuses
stable local pack identities and targets the exact wants-minus-haves selection;
an older or incomplete transition proof requires the bounded authenticated
planner. Source count, fragmentation, and delta dependencies govern reads,
not the number of new commits alone. Hydration and LFS add their own reads.

The current-runtime Kubernetes replay measured 9–11 requests per 500-commit
fetch, one new installed pack, and no seed-capsule or standalone-layer reads.
These counts are diagnostic. The unchanged exact-tip, one-pack,
no-fetch-repack, and p95-latency gates still apply; its 32.567-second fetch p95
failed. A request reduction alone does not qualify the reader.

Logical checkpoints do not copy stable Git bodies. Physical repack amortizes
suffix consolidation rather than publishing a complete pack with every push.
Measure source/member count, copied bytes, checkpoint metadata growth, clone
throughput, and boundary-push tails on the final binary and provider.

Protocol-v2 multi-member clones first open complete authenticated metadata,
then reuse a cached response pack or download the required source packs. Large
source and response packs use bounded parallel ranges; cache lookup does not
require retaining complete capsule payloads.

Whole-capsule verification callers
still materialize and authenticate the complete body. Partial clone, mount,
and sparse hydration prefer coalesced ranges based on authenticated locators.
The range planner MUST merge adjacent sections only up to a bounded overfetch
ratio so request savings do not create uncontrolled byte waste.

Local caches are keyed by immutable capsule hash and section range. They may
remove repeated remote reads but never replace root, authorization, section,
pack, object, chunk, or file validation.

## 11. Throughput and contention

Per-ref heads partition foreground serialization. Same-ref writers serialize
at one small CAS; different-ref writers share no mutable publication key.
Multi-ref batches coordinate only their selected heads through a unique
activation record. The implementation must measure:

- ref-head and activation-record CAS attempts and conflicts per committed push;
- uploaded bytes from losing writers;
- time from capsule durability to root commitment;
- root, ref-head, and activation-record size and per-key throttling;
- delta depth and checkpoint publication rate.

If one branch is legitimately hot, its ref head remains intentionally
serialized. A coordinator may batch same-ref transitions only as a separately
specified authority; the protocol does not reintroduce a repository-wide
fallback mutex.

## 12. Byte/request tradeoff

The new priority order is:

1. correctness;
2. foreground request count and sequential latency;
3. aggregate throughput;
4. transferred and stored bytes.

Remote dedup is used only when the client already has authoritative local
knowledge from its pinned base. A cold client uploads uncertain content as
canonical external xorbs instead of probing the object store per chunk. It may
reuse an old object outside the base only through independently verified,
GC-protected publication. This may duplicate temporary transfer work, but it
cannot create missing data.

Checkpointing, repacking, and background dedup may recover storage efficiency
without becoming pointer-free publication dependencies. Pointer-aware
checkpoints compact file, shard, and xorb catalogs but do not rewrite canonical
xorb or shard payloads. Derived checkpoint state is published only through a
root CAS, and old capsules remain until normal GC proves them unreachable.

## 13. Provider contract

Every advertised v2 provider must prove:

- strongly consistent GET after acknowledged PUT;
- atomic create-if-absent;
- atomic update against ETag/version;
- stable version identity sufficient for CAS;
- exact and suffix range reads;
- cryptographic request-checksum validation, or the readback fallback;
- multipart create, part upload, complete, abort, and uncertainty recovery;
- provider timestamps suitable for conservative grace filtering;
- error classification for not found, conflict, authentication, throttling,
  timeout, and indeterminate completion.

A successful basic PUT is not qualification. Endpoint behavior is tested
against the actual S3-compatible service because compatibility labels do not
prove conditional-write or checksum semantics.

## 14. Observability and release gates

### 14.1 Required metrics

- `object_requests_total{operation,phase,outcome}`;
- `object_request_latency_seconds{operation,phase}`;
- `push_request_count` and `push_sequential_waves`;
- `push_capsule_bytes` and `push_redundant_bytes`;
- `push_root_cas_conflicts` and `push_reconciliation_reads`;
- `capsule_read_ranges`, requested bytes, and overfetch bytes;
- checkpoint delta depth, checkpoint construction lag, and forced foreground
  checkpoint count;
- clone/fetch source capsules, response-pack strategy, pack-generation time,
  and cold-clone request count;
- orphan capsules created and collected.

Metrics count transport attempts, including retries. They must never include
object keys, credentials, or repository secrets in labels.

### 14.2 Regression gates

The release must include deterministic tests proving:

- exact four-request clean push on a checksum-qualified fake provider;
- exact five-request clean push on a readback-required provider;
- no HEAD, LIST, lock, admission, heartbeat, journal, or fence operation on a
  pointer-free clean push;
- one capsule for a multi-commit, multi-ref transaction;
- CAS losers cannot publish stale or non-fast-forward refs;
- disjoint ref edits merge without re-uploading their capsules;
- every crash point leaves either the old complete root or the new complete
  root;
- uncertain ref-head or activation-record CAS is classified from exact
  transaction identity;
- concurrent normal GC cannot delete base-reachable or recent capsule data;
- force-push resurrection uploads or independently verifies and protects every
  dependency absent from the base root;
- fresh clone at checkpoint generation directly streams only an exact,
  fully-authorized checkpoint catalog;
- fresh clone at maximum delta depth produces one self-contained Git pack;
- incremental fetch and pull transfer wants minus common haves and update the
  expected worktree without exposing hidden objects;
- thin responses omit only client-proven common bases;
- shallow, partial, and lazy fetch return exact Git-compatible selections;
- strict Git fsck, hydrate, and byte-digest comparison succeed after every
  clone/fetch mode;
- corrupt root, footer, index, range, Git object, and file data fail closed.

### 14.3 Live qualification

RustFS is the deterministic race/crash baseline. Every supported hosted
provider then runs isolated-prefix qualification with:

- tiny and multipart pushes;
- warm and cold clients;
- same-ref and disjoint-ref concurrency;
- injected timeouts before and after every mutation;
- fresh full and partial clones;
- concurrent normal GC and exclusive forced GC;
- request, latency, throughput, byte, and integrity reports.

A provider may advertise the four-request path only when its checksum gate
passes. Otherwise it advertises and enforces the five-request path.

## 15. Hard cutover

Protocol v2 has no dual reader, dual writer, fallback, alias, or automatic
translation from v1. The cutover procedure is:

1. stop every writer for the selected repository scope;
2. retain or export the authoritative source repository;
3. install a v2-only Crab release;
4. initialize `v2/root` and publish one verified checkpoint capsule;
5. fresh-clone through v2, run strict Git fsck, hydrate, and compare file
   digests;
6. enable v2 writers;
7. remove obsolete v1 repository metadata only through a separately reviewed,
   exact-scope cleanup; retain every canonical xorb and shard still reachable
   from a v2 root, checkpoint, capsule, or registry record.

A v2 client encountering v1-only state fails with an explicit unsupported
layout error. A v1 client does not recognize `v2/root` and must not be allowed
to write during or after cutover.

## 16. Rejected alternatives

### 16.1 One versioned mutable repository object

Embedding both new data and refs in a conditional update could reduce the
complete budget to two requests, or one after advertisement. It is rejected
because it depends on portable historical-version reads, makes one object
grow or strands prior data, creates a bandwidth-heavy hot key, and makes
range access, compaction, and GC provider-specific.

### 16.2 One custom transactional service request

A service could receive data and atomically publish refs in one API call. That
is not an object-store capsule-protocol protocol; it introduces a Crab data
server and moves the multi-object transaction behind that service.

### 16.3 Preserve separate sidecars and batch requests

Concurrent or batched `.pack`, `.idx`, `.rev`, metadata, and receipt writes
reduce elapsed time but not provider request count. Many providers do not
offer atomic heterogeneous batch PUT, and partial batches retain the current
recovery complexity.

### 16.4 Keep foreground locks and GC fences

Leases avoid some speculative work but require acquire, clock, heartbeat, and
release traffic. Root CAS already prevents lost publication, while capsule
self-containment plus grace provides normal-GC safety. Remote leases remain
appropriate only for exceptional maintenance that bypasses those rules.

### 16.5 Probabilistic dedup as omission proof

Bloom or cache hits may be stale or false positive. They may guide redundant
upload avoidance only when followed by an authoritative proof. The
capsule-protocol path instead uploads uncertain data, because extra bytes are
safe while omitted required bytes violate reconstruction.

## 17. Implementation sequence

1. **Implemented:** bounded, versioned root, capsule, Git pack, layered
   checkpoint, locator, checksum, visibility, fence, and error contracts.
   Release acceptance remains contingent on the qualification gates.
2. **Complete:** build deterministic writers/readers and a corruption corpus.
   CRBCKP05 footer-only opens and source-backed selected-range readers are
   implemented; deep integrity checks remain distinct from checkpointing.
3. **Complete:** enforce exact transport-level request budgets for qualified
   checksum and mandatory-readback stores.
4. **Complete:** qualify official AWS S3 checksum responses explicitly; custom
   S3 endpoints and unqualified providers retain mandatory readback.
5. **Complete:** publish ordinary native and remote-helper pushes with capsule
   upload plus per-ref heads and activation records.
6. **Complete for the ordinary read path:** checkpoint and capsule packs carry
   authenticated indexes, reverse indexes, object locators, and visibility
   closures. CRBCKP05 binds the immutable source set and metadata; incremental
   reads range-load its footer and select admitted source members. They do not
   materialize stable bodies merely because the checkpoint changed.
   Current-runtime latency and hosted qualification remain open.
7. **Complete for ordinary full, shallow, and filtered clone/fetch/pull and
   raw lazy-object recovery:** remove their v1 runtime path. A later promisor
   request re-enters the line-oriented helper, pins one authenticated capsule
   view, authorizes the raw OID against its visible closure, and atomically
   installs only the generated promisor pack.
8. **Complete in the HTTP server:** append leaf capsules with bounded batched
   run compaction, checkpoint after 32 visible capsules, and force a
   foreground checkpoint at 56. Background, foreground, and manual checkpoints
   use the same layered owner: foreground admission publishes a logical
   checkpoint, background maintenance independently consolidates a geometric
   suffix, and interactive repack commits both in one exact-root CAS. Long-run
   hosted qualification remains open.
9. **Complete:** fence repository GC with one root transition, recheck object
   identity before delete, and release through another root transition.
10. **Correctness passed; performance failed on the latest RustFS replay:**
    the fresh-source 5,000-push run completed ten fetch-before-repack intervals,
    independent cold/warm clones, strict Git/Crab fsck, and sampled-byte checks.
    Every fetch installed one new pack without reading stable bodies. Every
    push-window p95 and the fetch p95 missed their latency gates. Final-runtime
    performance, hosted-provider, injected-failure, and concurrency
    qualification remain release gates; an earlier source's faster replay
    cannot replace this result.
11. **Earlier focused RustFS proof; current-scale qualification open:** external
    xorbs and shards were exercised with ten
    non-zero 512 MiB files, ten versioned edits, cold cross-repository reuse,
    independent clone, two hydrate/dehydrate cycles, byte-digest comparison,
    and strict Git fsck. See the companion design's section 17.1 for metrics.
12. **Complete for the ordinary Git path:** v2 is canonical and v1 fallback is
    absent. Extended v1-only workflows are rejected rather than invoked.

Each step must keep one canonical implementation. Temporary development code
may exist on a branch, but the released binary must not retain v1 fallback
paths after the cutover.

## 18. Acceptance decision

The implementation may proceed behind an unreachable development module, but
production wiring and format freeze require these decisions to be closed:

- **Decided:** independent readback is the safe baseline; the four-request
  path is enabled only for a provider/endpoint that passes cryptographic
  verified-PUT qualification;
- **Partly decided:** roots are capped at 8 MiB. Repositories whose complete
  ref map cannot fit require a separately designed protocol and cannot use v2;
- **Decided for Crab-built S3 providers:** create-only bodies at least 32 MiB
  use 16 MiB multipart parts with four active parts per built store. Part sizes
  grow when required by the 10,000-part ceiling. Retries preserve explicit part
  indices; completion uses `If-None-Match: *` before immutable verification and
  ref publication. Small creates and mutable CAS retain conditional single PUTs.
  See `crates/crab-storage/src/s3_upload.rs` and the storage crate README;
  provider and end-to-end performance qualification remain required.
- **Decided for foreground publication:** per-ref heads append leaf capsules,
  fold 32 equal-level suffix runs in one bounded parallel wave, and roll each
  newest 500-capsule window into CRBRUN01. Maintenance starts at 32 visible
  capsules, receive forces a checkpoint at 56, runs cap at 512 capsules, and
  the hard frontier limit is 64 run segments. Foreground compaction additionally
  uses a 64 MiB input-byte budget and preserves large historical run identities.
  Two inputs may exceed the soft budget; at the hard segment ceiling, merge
  the eligible adjacent pair with the fewest bytes or require a checkpoint.
  Checkpoint positions may split a
  run and readers replay only its authenticated suffix. Current-format tail
  latency and byte amplification remain qualification gates.
  This keeps pointer-free request means history-flat without depending on a
  hot repository root. Metadata-only checkpoints retain stable sources;
  geometric maintenance rewrites only selected suffixes. Current push/fetch
  tail latency and clone throughput have not passed final-runtime release
  qualification;
- whether native LFS bodies are capsule sections or retain a separately
  counted protocol;
- the exact active-active boundary, which cannot use one object-store root as
  cross-region consensus.

The final acceptance criterion is not merely lower request count. The new
protocol must demonstrate better p50/p95/p99 push latency, aggregate concurrent
throughput, and cold/warm clone latency while passing every integrity, crash,
CAS-race, GC, and reconstruction gate above.
