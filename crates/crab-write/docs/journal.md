# Retained journal operations

[Back to crab-write](../README.md)

```text
Active marker write has an uncertain reply
  ├─ Exact marker confirmed → commit proven
  └─ No direct proof → reconcile with retained evidence
                         └─ Still uncertain → do not replay
```

## Journal compaction

`journal::compact_for_owner` folds already committed ref transactions into the
manifest under its renewable lease. It waits up to two lease lifetimes for
handoff, then drains at most five waves before releasing ownership.

`journal::compact_for_reader` skips a busy lease and checks a half-TTL scheduling
budget between batches. These are scheduling bounds, not hard I/O deadlines.

Both use the metadata crate's conditional manifest publication, visibility
compaction and active-marker cleanup. Ref locks are released only when their
holder matches the committed transaction; a successor's lock survives cleanup.
Compacted generations use the shared RFC 3339 timestamp formatter.

Cancellation is checked before admission and between complete waves. Once a
wave starts, it finishes its CAS and cleanup before cancellation is observed.
Lease renewal failure signals cancellation and drains that operation.

Both entry
points await lease release on success and error; an operation error remains the
primary error when release also fails. A cancellation result does not roll back
transactions that were already committed.

## Journal commit

`journal::commit_edits` is a retained journal commit primitive. It validates a
complete batch and checks each expected old OID against a caller-supplied snapshot
before writing anything. It then reads per-ref causal parents and uses the metadata
journal's prepared heads and single atomic active marker.

The supplied snapshot
must be captured while holding every edited ref lease, with those leases retained
and renewed through completion; passing an earlier snapshot is not a concurrency
check. Existing committed journal edits count toward the old-value comparison,
even before generation compaction. The function preserves exact new OIDs, tag
peeling, HEAD changes, uploaded pack/shard references and visibility evidence.

`journal::commit_existing_ref_edit` is the bounded fast path for a caller that
retains one journal-backed existing ref's exact visible transaction together
with its old OID.

While holding that ref's lease, it verifies the small mutable
head and immutable parent transaction before publishing the update, so its work
is independent of repository pack count. A mismatch returns `RefChanged`. Ref
creation, deletion, multi-ref publication and namespace changes must use
`commit_edits` with a full coherent snapshot.

Latency-sensitive callers can instead retain the opaque state returned by
`capture_existing_ref_commit_base` and pass it to
`commit_captured_existing_ref_edit`. The caller-owned ref lease allows the ref
head and compacted manifest to be captured concurrently, so both manifest-only
and journal-backed existing refs use the bounded path. The final conditional
head write validates that capture without rereading it; the same ref lease must
span both calls.

Creations and deletions additionally hold the renewable `git-ref-namespace`
internal lease, reread the coherent repository snapshot, and validate the final
ref set. Independently locked `feature` and `feature/sub` cannot both commit.

An atomic delete of the parent and creation of its child remains valid. Updates
to existing refs bypass this gate. The CLI's initial-manifest fast path uses the
same gate and rechecks that no journal writer has published during its uploads.

Namespace contention retries stop after two lease lifetimes and observe
cancellation; in-flight storage calls still drain.

`with_ref_namespace` exposes that gate for the initial-manifest publisher. Its
callback must check the supplied cancellation token before publication and finish
commit-outcome recovery once publication is attempted.

The journal checks before
each prepared head and before its active marker: cancellation there rolls back
prepared heads. After the marker attempt it finishes recovery and promotion.

Late renewal/release errors cannot replace a known successful commit result.
Callers must retain and renew their edited-ref leases throughout this work.

## Caller responsibilities

Await journal lifecycle operations to completion; do not abort their task or drop their
future to enforce a deadline. They own stateful writes and lease cleanup. The
caller still owns the generation-owner election and any required GC fences.

For journal commit, callers also own write authorization, individual ref-name/policy and
graph/dependency validation, immutable uploads, visibility proof, and ref leases.

After a failed marker write, the metadata journal attempts bounded exact readback.
Matching marker bytes confirm commit and allow head cleanup to continue. An
absent marker is confirmed only when every edited ref's immutable compaction
frontier descends from the exact transaction ID.

If neither proof succeeds, or
the marker is different, oversized or unreadable, `RefJournalCommitUncertain`
retains the transaction ID, original write error and any readback error. No
prepared-head rollback follows a marker attempt.

Callers must reconcile an uncertain outcome before reporting failure. Successful journal commit
means refs are durable, not that the derived catalog is ready for reads.

Current ref values alone cannot establish the historical transaction outcome;
use its bound receipt or retained commit evidence. An unresolved outcome does
not authorize replay, even when the refs match the attempted update.

This crate does not yet own the complete generation service: receive-to-commit,
index receipts and restart repair still need a shared composing path before HTTP
push can acknowledge a fully readable generation.
