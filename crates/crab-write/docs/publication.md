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
bytes in a prepared ref successor, including authenticated predecessor pages. Product callers can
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
of the original and candidate bodies because a full page moves into the next leaf.

A conflict plus a different readable head confirms a competing writer;
an unreadable result remains uncertain rather than being reported as stale.

Single- and multi-ref publication share this ref-head recovery. Transaction
commit-vs-abort records, root maintenance and rollback keep their own protocols.

## Defer historical work in format 2

Writers append one new leaf. When the inline page fills, the next
leaf also carries [the previous page](../../crab-metadata/docs/roots.md#capture-linked-ref-history).
There is no additional immutable PUT, retention write or old pack download.
A grant-backed push normally needs two GETs and two PUTs. A live stream can
reuse the last acknowledged head and CAS token until admission expires.
Unverified uploads still require readback. A concurrent checkpoint can require
a page walk to establish the new base.

Run `crab repack` independently to consolidate packs and publish a checkpoint.
Managed group members use the same linked pages. Each decision records
the immutable leaf before publishing the group through one activation.
Repair verifies the original page bindings before preparing missing heads.

Streamed imports capture predecessor pages with `streamed_history` before
sealing the run. Publication verifies the pages against the current ref heads.
Coordinated repair reuses the exact authorized run.

With [branch grants](../../crab-coordination/docs/leases.md#revocable-branch-grants)
enabled, the head and root come from origin on each invocation. Only
the exact predecessor token can publish a successor.
Shared content still requires regular writer admission. A conditional
single PUT to a custom S3 endpoint can prove the upload with a matching
full-object SHA-256 receipt. Without proof the writer verifies the bytes
by reading them back before the ref CAS.
