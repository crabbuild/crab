# Admission and active-active commits

[Back to crab-coordination](../README.md)

## Bound concurrent writes

`PushAdmissionTicket` bounds expensive single-repository push pipelines with a
fixed number of reusable CAS lease slots. Waiting writers own no object and
probe slots in rotating order, so admission work and stored coordination state
remain bounded independently of queue depth. Slot expiry uses backend-authored
object time from one reusable clock key; admission is best-effort fair rather
than FIFO.

A direct CLI publication already owns the repository and global GC
writer fences, so its capacity ticket reuses those claims instead of acquiring
a duplicate fence pair. Standalone admission tickets continue to acquire and
release their own GC fences.

## Fence writes and garbage collection

`WriteCoordinator` exposes health, begin/upload/commit/materialize/abort,
ref lookup, GC safety snapshots, repair snapshots, and write fencing. The
provider-specific DynamoDB, Spanner, and Cosmos DB implementations share the
same CAS-backed state contract.

Write fencing closes new transaction admission, not repair of committed
authority. Repair snapshots and materialization acknowledgements remain
available while fenced, including for transactions committed in an earlier
epoch. Acknowledgements still require committed state and a valid target region;
callers must finish durable regional publication first.

Neither repair operation
resumes writes or changes the fence epoch/reason. Provider topology admission,
state decoding and backend read/CAS failures still fail closed.

Repo GC uses `acquire_gc_fence` to capture protected objects and close write
admission in one atomic state mutation. A pre-existing fence is rejected
unchanged. After deletion work drains, `release_gc_fence` releases only the
acquired epoch.

Every operator fence advances the epoch, even when already
fenced, so GC cleanup cannot resume a later operator fence. Epoch exhaustion
fails without mutation. Advisory GC snapshots do not grant deletion authority.

A process lost after GC admission leaves writes fenced; there is no automatic
expiry or reset. Operator resume remains an explicit recovery override under
the existing `--repair-verified` contract.

Before using it, stop and drain all
GC runs for the repository as well as verifying provider failover, object
replication and coordinator-backed repair. Resume during an active sweep
invalidates its exclusion guarantee. Automatic GC cleanup never uses this
administrative override.

## Publish and recover a transaction

For production publication, use `commit_uploaded_push_refs` after uploading
immutable objects, then materialize the exact v2 Capsule transaction before
calling `mark_region_materialized`. Requests and repair gaps require an exact
Capsule descriptor; no manifest-generation planner or projection path remains:

```text
upload objects → commit_uploaded_push_refs → persist regional authority
                                                 → mark_region_materialized
```

Protocol-v2 requests carry the exact base-root, transaction, activation, capsule-run
hash, and run size. Coordinator outcomes assign a monotonic commit sequence so repair
replays regional gaps in consensus order rather than operation-ID order.

Stored coordinator state declares `format: "capsule_v2"`. Unversioned state,
missing Capsule descriptors, retired manifest-generation fields and force-CAS
bypasses are rejected. DynamoDB, Spanner and Cosmos DB decode the whole state
before returning refs, repair gaps or GC protection; invalid state is an error,
never an empty protection set. This includes unversioned records containing
refs after their transaction history has been compacted.

There is no automatic conversion or compatibility reader. Clearing rejected
state would discard in-flight protection and is not a repair. New native
repositories use fresh coordinator authority. The CAS record version remains
separate from this format discriminator.

The coordinator always compares exact old refs; Git force policy is evaluated
before the native transaction is prepared. `CommitOutcome` and CLI audit metadata
report `commit_sequence` when available.

The shipped managed API v1 has no
sequence field, so its client metadata leaves the sequence absent instead of
inventing one; its retained diagnostic wire field does not authorize v1 data.
Direct commit replay
validates the exact request before returning an existing outcome.

Only the caller
that has completed regional publication may mark that region materialized;
the old combined commit/materialize helper is removed.
