# Conditional publication

[Back to crab-write](../README.md)

```text
Prepare → write head conditionally
            ├─ Confirmed → report commit
            └─ Reply lost → compare stored bytes with candidate
```

## Prepare immutable inputs

Callers with cancellation-sensitive immutable preparation can use
`prepare_publication` then `publish_prepared`, checking their lease token between
them. Publication must be awaited through outcome resolution, even if renewal
fails after that boundary.

Server callers with a live admission check can use
`publish_prepared_checked`. The check runs before the single-ref CAS or the
multi-ref activation CAS. A rejected check aborts and rolls back prepared heads.

Preparation consumes its verified capsule so a leaf run can extend the owned
payload allocation instead of retaining another full copy. Callers retaining a
separate immutable snapshot clone explicitly; that snapshot stays unchanged.
The capsule prefix identity, admission indexes and canonical run bytes remain
verified before immutable upload and conditional publication.

`PreparedCapsulePublication::ref_frontier_bytes` reports the exact physical run
bytes in a prepared ref successor, after native compaction. Product callers can
enforce their read budget before publication without estimating append sizes.

## Publish one or more refs

A single-ref push commits by conditionally replacing only that ref head.

A multi-ref push creates a unique preparing transaction record, conditionally
prepares each edited head, wins a commit-vs-abort CAS on that record, and
creates an immutable committed marker. A competing writer may abort a still
preparing attempt, but cannot abort a committed one; a committed record with a
missing marker is repaired before its prepared state is used.

An exclusive initial import can install its verified run and complete ref map
in the pristine root with one conditional write. The caller must prove that
the destination is private and has no per-ref heads. After cutover, only
checkpoint and maintenance work changes the root. Distinct existing refs
have independent visibility writes. The first direct writer after a sweep
also advances [GC history](../../crab-coordination/docs/leases.md#direct-git-publication).

Ref-name creation/deletion acquires independent conflict-domain leases with at
most 32 admission requests in flight. Each successful claim starts renewal
immediately. Contention and cancellation drain outstanding claims and release
the partial set before returning or retrying, preventing cyclic batch ownership.
Per-domain acquisition contexts retain their backend-clock and existing-key
proof across retries. Final namespace validation still runs under every lease.

## Resolve an uncertain response

After a failed per-ref conditional write, v2 reads back the exact candidate.
Matching bytes confirm commit even if a lost create reply retried into an
already-exists error.

An unchanged original head permits bounded retry of a
transient failure with the original conditional token; this also protects a
late first request from overwriting another writer. Readback allows the larger
of the original and candidate bodies because compaction can shrink the head.

A conflict plus a different readable head confirms a competing writer;
an unreadable result remains uncertain rather than being reported as stale.

Single- and multi-ref publication share this ref-head recovery. Transaction
commit-vs-abort records, root maintenance and rollback keep their own protocols.

## Defer historical work in format 3

Standalone writers append one new leaf. When the inline page fills, the next
leaf also carries [the previous page](../../crab-metadata/docs/roots.md#capture-linked-ref-history).
There is no additional immutable PUT, retention write or old pack download.
A grant-backed push normally needs two GETs and two PUTs. A live stream can
reuse the last acknowledged head and CAS token until admission expires.
Unverified uploads still require readback. A concurrent checkpoint can require
a page walk to establish the new base.

Run `crab repack` independently to consolidate packs and publish a checkpoint.
Storage admission based on a prepared frontier, coordinated replay and
pre-encoded streamed server imports require format 2.

## Compact the format-2 ref frontier

For managed branch moves, `prepare_group_member` appends the new leaf and
leaves optional folding to background checkpoints. A full frontier still
requires foreground compaction and retention of the replaced sources.
Standalone pushes and coordinated repair retain their ordinary fold policy.

Ref-frontier compaction gathers one selected contiguous window, then
performs one final `CapsuleRun::compact` on a blocking worker. Ordinary push and
coordinated repair share this path. Four equal-level tail runs can fold early
when their combined input is at most 1 MiB.

For consecutive updates under one live direct pin, the CLI can consume
the previous confirmed head and provider token. A new ref CAS must use
that exact token. A repeated tip needs a fresh read. An uncertain commit
prevents further publication and preserves the pin for quarantine.

A stream with recent verified leaves uses a 16-way early fold. It keeps
at most 15 previous leaves with at most 1 MiB of encoded data for that
fold, keyed by exact run hash. Other inputs come from storage. This
reduces retention writes during bursts at the cost of more individual
runs for readers between folds.

An ordinary CLI push with a worktree Git directory also uses a 16-way
early fold. The CLI reads the root and selected head concurrently under
a fresh pin. Only confirmed immutable leaves enter the checkout cache
after pin retirement. Each of 15 positions holds up to 64 KiB. A cache
hit must match the current authenticated pointer, including the full
digest. Eviction, a concurrent writer or damaged bytes can add an origin
read. No admission or mutable head survives process exit in this cache.

With [branch grants](../../crab-coordination/docs/leases.md#revocable-branch-grants)
enabled, the head and root come from origin on each invocation. Only
the exact predecessor token can publish a successor. A compaction
also takes a transient pin and rechecks the head before recording retention.
Shared content still requires regular writer admission. A conditional
single PUT to a custom S3 endpoint can prove the upload with a matching
full-object SHA-256 receipt. Without proof the writer verifies the bytes
by reading them back before the ref CAS.

Every older carry must fit the 1 MiB input budget, so small appends do not repeatedly copy large historical runs. Larger
inputs retain the ordinary 32-way tier boundaries, accounting for the level of
early compacted segments instead of waiting for 32 of those segments.

Completing
a tier with small inputs retains the 1 MiB carry limit. The normal count target
rolls each newest 500-capsule window into one CRBRUN01 run.

A 64 MiB input-byte budget also triggers prefix compaction;
large historical runs remain stable so appending small commits does not rewrite
repository-sized payloads. The smallest useful merge may contain two inputs
above that soft budget.

If a new leaf would exceed the persisted 64-segment
ceiling, the writer merges the eligible adjacent pair with the fewest bytes.
Every resulting run still contains at most 512 capsules; a frontier with no
eligible pair requires a checkpoint.

For a pinned direct Git push, `PinnedGitRoot::publish` checks the resulting
frontier. If the compacted run includes the new leaf, only the compacted
run needs uploading. A merge of an older prefix can leave the new leaf
separate. In that case both runs must be stored. Coordinated publication
always retains the standalone leaf because its repair descriptor names it.

The direct writer records retention for retired sources while it uploads
and verifies the new runs. Both operations must succeed before the
conditional ref update. A failure can leave an unreferenced immutable
object, which remains subject to normal GC. Cancellation before the
visibility write leaves the old ref intact.

Historical restore publishes a layered checkpoint against the exact fenced
root. Visibility must authenticate every restored ref and peeled tip. Source
validation and protection remain caller responsibilities; the writer retains
the ref-authority epoch, conditional publication and uncertain-outcome checks.
It does not rewrite source packs or publish an embedded checkpoint.
