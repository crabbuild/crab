# Coordination & Consistency

## Overview

Two writers want to update `main`. The [ref lease](../../../crates/crab-coordination/README.md)
serializes the writers. A conditional write checks that the expected state
still holds when the writer publishes.

![The writer verifies Git and file dependencies before attempting a conditional ref update. A conflicting tip requires reconciliation.](../../../diagram/crab-write/conditional-ref.svg)

Follow [current Capsule publication](../../../crates/crab-write/docs/publication.md).
The pipelined manifest example below describes the separate manifest path.

## Design Principle: Immutable Data, Mutable Pointers

Every byte of content is content-addressed and write-once. Only a small set of
pointer objects mutate (refs, manifests, locks), and those mutations use CAS.
This confines all concurrency complexity to a handful of tiny objects.

## S3 Conditional Write Primitives

AWS S3 supports two conditional write headers:

| Header | Behavior | Use Case |
|--------|----------|----------|
| `If-None-Match: *` | Succeed only if object does not exist | Lock creation |
| `If-Match: <etag>` | Succeed only if current ETag matches | Atomic updates |

Both return HTTP 412 Precondition Failed on mismatch. The `object_store` crate
abstracts these as `PutMode::Create` and `PutMode::Update(UpdateVersion)`.

## Push Locks

Push locks serialize concurrent pushes with overlapping destination refs. They
are short-TTL leases stored in the configured object store:

The key grammar and shipped-client transition are normative in
[Canonical Object Storage Layout V1](object-storage-layout.md#lock-namespaces).

```text
Path:    {repo_prefix}/locks/{full_ref}/lock
Content: { "holder": "pid-{pid}-{nanos}-{seq}", "expires_at": <unix_timestamp> }
```

For `refs/heads/main`, the canonical relative path is
`locks/refs/heads/main/lock`. Duplicated `locks/refs/refs/...` keys are retired
and ignored after the hard cutover.

### Lock Lifecycle

```text
1. Acquire:
   PUT locks/refs/heads/main/lock (PutMode::Create)
   Body: { "holder": "pid-123-1714000000000000000-0", "expires_at": now + TTL }

   If object exists and not expired → CasConflict (another push in progress)
   If object exists and expired → CAS-update the same object to the new holder

2. Hold:
   Heartbeat task renews the lock periodically (see below)

3. Release:
   CAS-update locks/refs/heads/main/lock to { holder, expires_at: 0 }
   only if the holder still matches

4. Crash recovery:
   Before the ref-journal active marker, the lock expires after TTL.
   After that marker, the visible journal edit proves the holder finished its
   ref-critical work; the next pusher releases that exact holder by CAS.

5. Marker write ambiguity:
   A failure before storage commit leaves the ref invisible and releases the
   holder on the normal failure path. If the immutable marker was stored but
   the response was lost, an exact-byte create retry treats the matching
   object as success; a different object remains a conflict.
```

### Lock TTL

Default: `operation_timeout` from config (typically 5 minutes). The TTL must
be long enough to cover the upload phase but short enough to bound recovery
from a crash before ref visibility. A crash after visibility does not wait for
TTL because the committed transaction carries holder-specific release proof.

Source: `crates/crab-coordination/src/push_lock.rs`

## Heartbeat

The heartbeat module renews push locks periodically to prevent expiry during
long uploads:

```text
Every {interval} seconds:
  GET lock → verify holder matches our UUID
  PUT lock with extended expires_at (CAS via If-Match)

  If holder doesn't match → lock was stolen → abort push
```

The heartbeat interval is computed as a fraction of the lock TTL:
- Minimum: 5 seconds
- Maximum: TTL / 3
- If TTL is too short for meaningful heartbeat → no heartbeat (rely on TTL)

Source: `crates/crab-cli/src/coordination/heartbeat.rs`

## CAS (Compare-and-Swap) Loop

The generic CAS loop is used for all mutable object updates (manifests, refs):

```text
for attempt in 0..MAX_ATTEMPTS:
  1. GET {path} → (current_value, etag)
     (or default if not found)

  2. mutate(&mut current_value)

  3. Conditional PUT with If-Match: {etag}
     ├── 200 OK → done
     └── 412 Precondition Failed (CAS conflict)
         → jittered backoff (50ms base, 500ms cap)
         → retry from step 1

After MAX_ATTEMPTS → return CasConflict error
```

### CAS Parameters

| Parameter | Default | Description |
|-----------|---------|-------------|
| Max attempts | 10 | Maximum retry count |
| Base delay | 50ms | Initial backoff delay |
| Max delay | 500ms | Backoff cap |
| Jitter | Random | Prevents thundering herd |

Source: `crates/crab-cli/src/coordination/cas.rs`

## Pipelined Commit

The pipelined commit module orchestrates the atomic commit phase of a push:

```text
1. CAS update pack-list manifest (add new pack entry)
2. CAS update shard-list manifest (add new shard entry)
3. CAS update commit-graph summary (append new commits)
4. Acquire push locks for the sorted destination-ref set
5. CAS update each ref (fast-forward check)
6. Release push locks
```

Steps 1-3 can be retried independently (manifests are append-only). Steps 4-6
are serialized per ref via the push lock.

### Failure Handling

| Failure Point | Recovery |
|---------------|----------|
| Manifest CAS conflict | Retry with fresh read |
| Lock acquisition fails | Return error to user (another push in progress) |
| Ref CAS fails (non-fast-forward) | Return error to user |
| Ref CAS fails (stale ETag) | Retry with fresh read |
| Crash after manifest update, before ref update | Orphaned manifest entries (harmless, cleaned by GC) |
| Crash after ref update | Success (data is durable) |

Source: `crates/crab-cli/src/coordination/pipelined_commit.rs`

## Concurrency Scenarios

### Two Pushers to the Same Ref

```text
Pusher A                    S3                    Pusher B
─────────                   ──                    ─────────
Upload xorbs ──────────►                          Upload xorbs ──────────►
Upload shard ──────────►                          Upload shard ──────────►
Acquire lock ──────────►  lock created
                                                  Acquire lock ──────────►
                                                  ◄── CAS conflict (locked)
CAS ref ───────────────►  ref updated
Release lock ──────────►  lock expired if holder still matches
                                                  Retry acquire ─────────►
                                                  lock CAS-updated
                                                  CAS ref (fast-forward check)
                                                  ├── fast-forward OK → success
                                                  └── non-fast-forward → error
```

### Push to Different Refs (No Contention)

Pushes to different refs use different lock paths and never contend. Manifest
CAS may conflict (both append to pack-list), but the retry loop handles this
transparently.

### Pusher Crashes Mid-Upload

Orphaned xorbs and shards are left in the store. The push lock expires after
TTL. The next pusher can proceed. GC cleans up orphaned objects after the
grace period.
