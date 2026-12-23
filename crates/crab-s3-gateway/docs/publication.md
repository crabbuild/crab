# How S3 writes become Git history

[Back to crab-s3-gateway](../README.md)

![A write publishes a new Git commit while earlier versions remain in history.](../../../diagram/crab-s3-gateway/02-s3-write-becomes-history.svg)

## Namespace and Git behavior

One configured repository is one logical bucket. Its backing provider bucket
and prefix are never returned to clients.

The first key component selects a ref:

| Key | Meaning | Writable |
| --- | --- | --- |
| `main/path/file` | Branch `refs/heads/main` | Yes, unless protected |
| `feature%2Fdata/path/file` | Branch `refs/heads/feature/data` | Yes, unless protected |
| `refs%2Ftags%2Fv1/path/file` | Tag `refs/tags/v1` | No |
| `<40-hex-commit>/path/file` | Exact Git commit | No |

An empty listing prefix returns the authorized branch prefixes. Reads pin one
commit for a consistent view.

A verified capsule-protocol root is required for reads and writes. Missing or
corrupt Capsule authority fails closed; stored Crab pack-v1 repositories are not
served or converted. The explicit initializer accepts empty prefixes and
idempotently adopts an existing Capsule root.

Each native read rechecks the root and visible ref transactions before reusing
its validated immutable view. Stable reads avoid downloading capsule payloads
again; external ref updates remain visible without a freshness TTL.

S3 mutations of v2 repositories publish the generated Git pack, all four pack components,
and exact visibility delta as one immutable capsule before the independently
mutable ref-head CAS.

Generated packs declare bounded cross-pack tree delta bases,
matching native Git publication; shared readers and checkpoints resolve those bases
from the pinned view. Planned multipart retries resolve the v2 plan receipt,
and idle maintenance compacts the capsule frontier through the shared verified
checkpoint path.

A busy ref checkpoints synchronously after the native 500-transaction roll-up
window, or when its physical run frontier reaches 1 GiB. The native writer
compacts runs within the unchanged 64-segment/512-transaction-per-run limits;
those segment counts are distinct from original transaction counts.

Publication
charges the exact prepared frontier bytes and rejects a successor above the
2 GiB read budget before its ref CAS. Cold captures after restart or cache eviction
use the same checkpoint admission as warm branches.

### Mutation batching and publication

Each successful state-changing
PUT, COPY, single DELETE, or completed multipart upload owns one commit.

Compatible same-branch
requests wait up to 10 ms for a bounded batch of at most 32 requests or 32 MiB
of Git payload. Their conditions are evaluated in FIFO order, their commits form
one parent chain, and their Git objects share one pack and publication.

Independent append-only leaf updates may prepare collision-checked blob and
tree identities concurrently, bounded by available CPUs across the process.
Reuse requires the original blob buffer or the exact tree base and suffix;
FIFO conditions and edits remain serialized, and unused results expire with
the batch.

Cold preparation pins one repository view and gives each mutation its own
read-operation budget. An over-budget request returns `SlowDown` without spending
its neighbors' allowances; failed reads publish no commit. Locator close or
deadline failures after tree construction abort the batch before publication.

One ref worker may retain the global and repository GC-writer
fences for at most eight consecutive ordinary batches. Every batch still owns
its own ref lease, parent revalidation, pack, commit chain, and protocol-native
transaction; multipart completion releases the shared fences before its
isolated publication plan executes. The cap amortizes object-store fence
round trips without allowing a busy branch to exclude GC indefinitely.

### Generated packs

Trusted generated objects retain their bounded, already-owned decoded buffers
through canonical pack and sidecar preparation. Preparation reuses an identity
only while the original immutable buffer and length match; other inputs are
hashed without writing and rereading a decoded scratch copy.

Untrusted
wire packs retain the shared quarantine spool and verification path.
The canonical writer uses fast zlib compression for trees to reduce growing
directory latency; blobs retain default compression and all output limits apply.

Immutable attribute uploads run concurrently with pack preparation. Publication
waits for both branches to succeed; failures drain both branches before releasing
the writer fences and scratch ownership.
Shutdown cancels admission and drains admitted mutation workers, their catalog
and readability maintenance, and attribute checkpoints before closing the read
runtime.

Acknowledging a batch does not transfer its cleanup to runtime teardown.

Warm directories retain canonical encoded bytes and entry offsets. Path edits
copy unchanged byte ranges and encode only changed entries, while complete tree
identities remain collision checked and prepared pack checksums remain verified.
The encoded bytes and offsets count toward the existing warm-state memory limit.

Caller-proven predecessor relationships delta-compress
successive generated tree versions inside a batch. Across packs, warm state
retains a verified full-tree anchor by immutable Git object ID, so successive
batches do not extend the previous batch's delta chain.

Each anchor's first
refresh happens after a stable 1-to-64-batch phase derived from its object ID,
so directories do not all re-encode their full anchors together; later refreshes
stay 64 batches apart. This bounds entries retransmitted since an increasingly
stale base while spreading refresh work across writes.

Anchor bytes count toward
the warm-state budget. A cold process, a missing anchor, depth eight within a
batch, or a target that is already an ancestor of the proposed base emits a new
full base.

The checksummed kind sidecar records
each external base so catalog and fallback readers select an acyclic physical
representation when the same Git object exists in more than one pack.

Pack offsets and entry CRCs are collected during that write, so preparation can emit standard
Git indexes without decoding every growing tree a second time; checksum,
inventory, locator, repack, GC-retention, fetch-materialization, and native-Git
tests guard compatibility.

Generated packs through 8 MiB use one idempotent exact
backend PUT; larger packs retain bounded, retryable multipart streaming. A
single larger request runs alone. Multipart completion also runs
alone so its durable exactly-once receipt cannot be coupled to another request.

Once drained, a gateway-owned worker retains the batch even if an originating
HTTP connection closes; one disconnected client cannot cancel peer mutations.
Ref/GC renewal failure cancels only the owning write worker. Later requests and
other queues remain usable after backend recovery; service shutdown still cancels
every worker.
Multi-delete retains one result and commit per successful entry; grouping never
makes the whole request atomic.

### Warm state and attribute checkpoints

A process-local, 128 MiB warm-state budget may
retain the exact-tip Git directories and S3 attribute manifest between batches.
The cached parent is revalidated while holding the object-store ref lease before
publishing a commit or returning a prepared no-op or precondition result.

It is
discarded on a tip mismatch, restart, or memory-pressure
eviction; idle branch state remains reusable below the shared watermark.
After native checkpointing, an exact-tip control capture refreshes the cached
transaction position, transaction count, and physical frontier bytes.

Logical directories and attributes
remain reusable; physical tree anchors and ancestry are discarded because
consolidation can change their pack representations.

Object storage remains the authority and a cold request reconstructs the same state from
immutable repository objects.

Unborn branches skip catalog access and recheck
absence under their ref lease before publication.

The first cold publication and every 64 subsequent publication batches mark a commit for one
bounded attribute-checkpoint slot per branch.

Journal publication remains the
acknowledgement point; a bounded background scheduler receives the exact
committed in-memory manifest, coalesces newer work for the same ref, serializes
outside the async runtime, and uses conditional replacement plus ancestry checks
so an older worker cannot displace a newer checkpoint.

It does not reread 64
deltas to prepare derived state.

Queued and serializing checkpoint manifests share a separate 128 MiB process
pool, charged using the maintained decoded-size estimate before copying. Each
job reserves at least 512 KiB, bounding even empty jobs to 256. Full copies and
retirement run outside the scheduler's queue lock.

The blocking serializer owns
its charge until it drops the decoded manifest, including during cancellation.
Pool exhaustion skips this derived checkpoint and increments
`crab_s3_gateway_attribute_checkpoints_skipped_total`; committed attribute deltas
remain readable and the next normal checkpoint interval can try again.

This pool
bounds estimated manifest retention, separately from warm state, compressed
checkpoint output, and total process RSS.

During one process lineage, the scheduler
carries the manifest's proven predecessor; when the branch slot still names that
predecessor, one ETag-guarded replacement also avoids replaying those deltas
during publication.

A competing writer or divergent Git history falls back to canonical ancestry validation. A missing,
delayed, failed, or superseded slot
falls back to the immutable delta chain.

Checkpoint markers remain optional in
the existing version-2 delta format. Checkpoint serialization uses a bounded
64 KiB buffer before compression to avoid per-field compressor work.
Eligible checkpoints are gzip encoded and
retain the existing 32 MiB stored-object bound; readers also accept earlier
plain JSON checkpoints.

If the manifest's maintained decoded-size estimate
exceeds 128 MiB, publication keeps the delta chain authoritative and
skips the checkpoint before cloning or serializing the manifest. Eligibility is
rechecked after each later batch, so deletion can make a checkpoint possible
again without adding repository-sized work to oversized writes. The optimization
cannot reject an otherwise valid mutation.

### Listing and catalog acceleration

When the delta ancestry proves that the branch began empty and every
commit came from the gateway, the checkpoint is also a complete sorted S3
namespace index. `ListObjects` binds it to the current durable ref and pages it
with only the newer per-commit deltas since the last successful checkpoint,
without opening SlateDB or walking Git trees.

A missing delta, legacy checkpoint,
or Git-authored ancestor keeps canonical Git tree listing, so the accelerator
cannot hide Git-written objects.
An exact-tip warm manifest that is already known to be partial selects Git
listing immediately, without replaying attribute history merely to rediscover
that the namespace index is incomplete.

The Capsule root, per-ref heads and authenticated pack inventories own read
coverage. The gateway does not maintain a v1 manifest or SlateDB object catalog.
Foreground writers checkpoint at the native roll-up window or physical-frontier
byte limit before appending; this applies to cold and warm writers alike.

That checkpoint merges the new commits with each other. Larger merges go to a
background job, which is queued only when packs are due and scratch has room.
Jobs run one at a time, each on the newest checkpoint.
See [merge sizes](../../crab-remote/docs/checkpoints.md#choose-a-merge-size).

After a five-second local quiet window, one background owner performs shared
root-pinned checkpoint and physical pack maintenance. New writes cancel only a
scheduled pass; an admitted pass drains before the next owner starts.

### Key validation

Keys must be valid UTF-8 paths that Git trees can represent without loss. The
gateway rejects ambiguous or unsafe components such as empty segments, `.`,
`..`, and `.git`. Empty trailing-slash PUT and DELETE requests are accepted as
virtual directory hints but are not stored as marker objects.
