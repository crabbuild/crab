# SDK reads and blame

[Back to crab-remote-git](../README.md)

```text
Open archive reader
  ├─ Read to EOF → finalize the operation
  ├─ Stop early  → await close and handle errors
  └─ Read fails  → finalize with the failure
```

## SDK read composition

`archive_reader` exposes the same incremental traversal as `archive_stream`,
with explicit `close().await` for consumers stopping before EOF. Closing does
not read remaining entries or claim their integrity. EOF and traversal errors
finalize the operation; drop retains the operation's tracked cleanup behavior.

Callers whose own read policy fails after session acquisition pass
`Error::Consumer` to `OperationContext::finish`. The boxed source remains typed;
the canonical finalizer records failure and preserves a simultaneous locator
close failure. Do not finalize such a read as successful and report policy
failure afterward.

`OperationContext::read_admission` shares cancellation and the aggregate budget
with additional object-body owners such as hydration. Do not attach it around
Git reads that already charge the context, which would double-count those
requests. It admits storage requests and reserves fetched bytes before bodies
are consumed; the storage hook documents its transport boundary.

## Account for opening and read budgets

Repository opening uses a separate aggregate budget for metadata GET/HEAD,
listing invocations and locator acquisition, including Store retries. Optional
commit-graph and shallow-closure acceleration cannot suppress admission errors.
The admitted store is temporary: returned handles retain the original store,
and later operations allocate their own budgets. Git-reader charge sites and
provider-internal pagination/retries still require complete transport accounting.

Each semantic operation opens its locator through that operation's admission,
covering checkpoint acquisition and subsequent catalog page reads. Catalog
lookups no longer charge a synthetic storage request. Shallow-closure entry
reads also use admission so Store retries consume the same aggregate budget.

The opening scope also enforces the configured operation duration across the
whole handshake, including pending listings. Caller cancellation, runtime
shutdown and timeout cancel the handshake and await its completion; no separate
timer task is left behind. Wrapped cancellation becomes the scope's terminal
reason while real operation failures and typed close errors remain available.

Repository handles retain their immutable shard-index root alongside the Git
catalog identity. `shard_index_hash` exposes that captured root to content
owners without loading shard metadata into metadata-only reads. Refresh
captures a separate root; it does not mutate existing handles.

Pack and sidecar downloads attach the operation admission policy to the Store
stream. Response headers reserve actual advertised bytes, and facade retries
consume new request admission. Pack inventory size is a preflight bound and an
integrity check, not the byte-accounting authority. These stream paths retain
backpressure and verification before returning the completed artifact.

## Stream packs to Git

Complete-inventory clone transfer starts after the catalog visibility bitmap
proves every catalog ordinal is visible. Pack bodies use a locator-free transfer
operation while a separate operation scans the pinned catalog concurrently;
the downloaded pack indexes must still cover that exact OID set before the
inventory is returned. Partial visibility keeps the normal planned-pack path.

Generated response packs retain Git's sideband packet limits while batching
wire writes in at most 1 MiB. The same writer serves CLI and HTTP callers;
the HTTP duplex still applies backpressure. Success explicitly flushes the
batch before response-end framing. Write/flush errors remain typed and pending
writes or flushes remain cancellable, so dropping a batch cannot silently
complete a truncated response.

Operation-owned coalesced ranges and packed-entry metadata reads use the same
admission boundary: failed headers charge a request but no advertised body,
and each facade retry reserves its own request and response bytes. An early
range-size check rejects work that already exceeds the remaining byte budget.

### Shared immutable-read work

Packed-entry, pack-index body and index-size producers share one immutable-read
flight implementation with independent participant budgets. Request attempts and
advertised responses are admitted for each participating operation; packed-entry
allocations are additionally admitted before decode.

Rejection reaches only the affected participant. Late
joiners reserve prior work once per operation.

When no participant can admit
further work, the producer retires and fresh callers can start new work without
inheriting a retired caller's budget failure. Successful callers still share
one origin read and one decode; cancellation of one operation does not cancel
another participant's work.

Each waiter holds a lease on the producer. Releasing
its last lease atomically closes admission and cancels a child runtime token;
explicit cancellation joins producer cleanup before returning. Dropped waiters
signal cancellation through the same lease, with runtime shutdown retaining the
join obligation.

Departed participants stop accumulating charges; rejoining the
same operation reserves work performed while it was absent without charging
previously admitted work twice.

Batch locator reads coalesce nearby lazy pack indexes within one immutable
source. Windows retain the source-range and overread bounds and at most 256
indexes; each index still passes its descriptor hash, Git checksum, and inventory
checks before the batch enters the existing parsed-index cache.

Identical windows share a budget-participating producer. Standalone, inline, and single-index reads
retain their existing path. This reduces index requests, not the number of
physical capsule objects or the payload requests needed to fetch them.

Batch index matching sorts requested OIDs once while retaining caller order and
duplicates. Each verified index probes the smaller side, avoiding a complete
request-set scan per small frontier member or an index scan per point read.
Self-contained matches remain preferred over external deltas. This bounds CPU
lookup work; it does not change source-range admission or reduce origin requests.

### Indexed history and blame

First-parent path history and blame use captured path-state change points when
an index is available. History verifies each candidate against raw first-parent
commit/tree entries, including deletion, mode changes and covering type resets.
Continuations resume from the candidate's parent without rewalking unrelated
commits.

Blame preserves line comparison and deletion boundaries while jumping
between relevant versions. Root-path and all-parent history retain their existing
raw traversal; index absence retains the ordinary Git read path. Missing or
corrupt advertised pages are errors, not a reason to switch traversal.

Snapshot constructors treat supplied graph readiness as required metadata: a
missing, corrupt or retired advertised graph fails opening. Index absence still
permits ordinary raw reads. The manifest-based `open` retains its release-tagged
optional-graph policy; cancellation and admission failures are never suppressed.

Operation finalization normalizes wrapped cancellation only when its own scope
was interrupted, preserving real failures and typed locator-close errors.

## Blame comparison reuse

First-parent blame retains verified line mappings by repository identity, ordered
parent/current blob IDs and a fixed algorithm/semantics version. Complete blame
results retain their commit, raw-path and generation identity. Both entry kinds
share the existing blame cache's entry and byte limits; no additional cache
configuration is introduced.

Blob verification, comparison-budget charging and
cancellation checks happen before consuming a retained line map. A cached map
never authorizes a commit or substitutes for fetching an unverified blob.

Identical complete attribution reads share a runtime-owned producer and locator
session. `shared_blame` returns `SharedBlame`, retaining one immutable result;
the existing `blame` returns a caller-owned copy. Flights include the complete
immutable `ObjectLimits` profile. Each waiter independently pays prior and new
work across all budget dimensions; depth remains a maximum.

Expiration or
cancellation removes only that waiter. The last departure cancels production,
and runtime shutdown drains its admitted work. Each flight bounds both live
waiters and retained participant ledgers to 256.

Runtime byte admission covers encoded/inflated buffers, parsed indexes and
commits/trees, comparison working sets, managed attribution results, and explicit
response reservations. `reserve_bytes` admits before allocation and `bind`
retains its charge through the last `Bytes` clone or slice.

Cache eviction
releases only map ownership. Active owners remain charged, and pressure rejects
immediately after disposable-cache eviction rather than waiting for an output
the caller might still hold. The default envelope is the sum of existing cache
byte caps plus 128 MiB transient capacity (417 MiB at defaults).

This is an allocation-capacity envelope, not a process RSS limit. Database and
transport internals, supplied capture metadata, and explicit caller-owned DTO
copies have separate owners. `RuntimeSnapshot` reports admitted bytes, capacity,
CPU/origin occupancy and attribution waiters separately from cache-map estimates.
`run_cpu` retains worker admission and tracked lifetime even if its waiter drops.
