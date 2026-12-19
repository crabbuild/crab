# Reconstruct and stream content

Hydration turns a file pointer into bytes. Suppose a four-chunk file
contains `abcdefghijklmnop`. Each chunk in this example holds four bytes.

```text
Offset       0    4    8    12   16
File         abcd efgh ijkl mnop
Read [6,10)         gh ij
Result       ghij
```

The end offset is exclusive. Verify the full chunks `efgh` and `ijkl`,
then return four bytes. This checks the range without proving the entire
file hash. See [range tests](../src/hydrator/range_tests.rs).

## Keep data available during a read

A read pin keeps the captured data available to background workers. If the
caller cancels, workers retain the pin until they finish. An expired or
closed claim rejects new reads, even on cache hits. Preserve provider errors.

| Operation | Responsibility |
| --- | --- |
| `retain_pointer_catalog` | Register the catalog and claim under both GC barriers using the authorized native store. |
| `acquire_pointer_retention` | Return the exact view digest and native claim for a lease that the issuer renews across requests. |
| `load_retained_pointer_catalog` | Hold a pin while comparing the locally opened catalog with the issuer's digest. |

Keep the session alive through reader shutdown. `ArtifactPointer` binds
the file hash and logical size to a catalog. `CapturedArtifact` uses private
staging for metadata. Release staging only after the worker closes its
lookup and finishes the transfer.

## Inspect chunk metadata

`ShardHydrator::chunk_page` inspects bounded ordered chunk metadata through an
explicit or runtime-bound captured catalog. Pointer hints do not select its
authority. Pages retain repeated occurrences, validate file byte coverage and
expand actual chunk identities without reconstructing payloads.
`PointerReader::chunk_page` uses retained local recipe pages for unpublished
content and the same captured remote owner for published content.

Local recipe inspection leaves published xorb placement unknown.

## Reconstruction and range streaming

`ShardHydrator` provides memory, file, and half-open byte-range reconstruction.
Before full-file reconstruction it checks that the pointer's shard terms are
covered; after reconstruction it verifies the requested file hash. A shared
adaptive concurrency controller limits parallel downloads. In-memory outputs
use checked, fallible reservation and cannot grow beyond the declared size;
short or overlong results fail.

This is not configured memory admission:
large representable outputs, caller-retained results, and transient decode
still need resource bounds. Cache capacity is not a whole-read memory bound.

### Stream byte ranges

`reconstruct_range_to_writer_with_cancel` streams an exact range into a
caller-provided writer and accepts the caller's cancellation token and lookup
session. It checks range bounds before I/O and verifies chunk integrity and the
exact output length without allocating a range-sized result. The caller must
bound the writer and unblock it on cancellation.

The existing in-memory range API retains its clamping behavior and delegates to
this writer path.

`reconstruct_range_stream` owns a one-chunk asynchronous backpressure channel
for protocol adapters that do not need a file-index lookup session. Dropping
the stream cancels pending source work; successful completion still requires
consuming it through EOF, where late source and integrity errors surface.
Range verification does not establish the whole-file BLAKE3 hash.

### Keep projection reads alive

`ProjectionSession` keeps one retained catalog and hydrator for projections
across files in a bounded operation. Bind each authorized pointer to that
catalog before reading it. Each range verifies chunks and its result length
through EOF and closes its own lookup. The caller holds transfer admission and
private metadata staging until all range workers finish.

Independent sessions can use a common `VerifiedXorbCache` with an
authority-specific namespace. Catalog authorization, retention, and range
verification remain part of every session.

The operation token also reaches download admission, availability checks and
chunk transport. Xet waits for source futures during its final writer join;
these reads must observe cancellation for destination cleanup to finish.

### Cache decoded ranges

`ReadRuntimeBuilder` attaches the decoded-range cache using the object cache's
resolved root and budget. A zero-byte disk budget leaves that cache unopened.
Unavailable or unsafe cache storage degrades to verified origin reads.

StoreClient reads and fills the decoded-range cache while holding the term's
download permit and reconstruction buffer admission. It caches each requested
range independently and finishes fills before returning decoded bytes. Xet is
not given a cache, so it cannot retain data in detached cache-write tasks.

### Share term fetches

Store clients of one hydrator share term fetches. Each caller checks the
decoded-range cache, read authority and availability itself, then joins a
running fetch of the same xorb ranges and read mode, or starts one. Waiters
return once that fetch has filled the decoded-range cache.

A failed or cancelled fetch passes to the next waiter, which fetches with its
own client.

Reconstructions query their terms in Xet's largest blocks, 8 GB by default, so a
read up to that size is one block. Xet splits a term that crosses a block
boundary, and each part of a whole-xorb read downloads the complete xorb.

Blocks stay within that maximum: a block keeps each downloaded xorb range in
memory until the last of its terms that reads the range is written.

Cache write errors remain best-effort and cannot replace valid origin output.
Cancellation/drop stops pending write attempts. This is not a persistence
promise when caching is unavailable, over budget, or concurrently evicted,
nor an aggregate filesystem-latency bound.

### Verify local LFS reads

`PointerReader` also accepts a resolved local LFS storage directory. Its LFS
range API uses session-owned verified local sources and the captured remote
runtime only when opening the local object reports absence. Corruption,
configuration and I/O errors remain failures. Extensions requiring smudge are
unsupported. Resolve Git settings outside filesystem callbacks; reads never
spawn Git.

Remote reads share reconstruction buffer/download admission and consume
canonical verified streams through EOF. Callers supply an `LfsReadSession` and
drain it after outstanding read futures finish or drop. The session retains
bounded opened files and block proofs only after complete SHA-256/size
verification. Later ranges verify covered blocks; replacement paths and
timestamps cannot authorize cached bytes.

## Errors and output ownership

`ReadError::Reconstruction` retains Xet's failure and the operation's first
terminal read and writer failures. Crab records typed adapter errors before
passing them to Xet, preserving their sources even when Xet reports a secondary
channel error. Recovered hint/cache failures do not become the operation's
cause.

Consumers can walk the standard source chain to distinguish origin integrity,
availability hooks, and writer I/O.

A completed writer failure takes precedence over read failure or cancellation.
Otherwise, caller-token and source-reported cancellation return
`ReadError::Cancelled`. The output owner closes the writer before taking the
failure snapshot, preventing late writes from changing it. Runtime initialization
errors also retain their source.

CLI/server adapters own user-facing classification. They must preserve this
chain; converting only its display text loses recovery information. The CLI
atomic-output adapter, not the shared writer API, owns publishing verified
temporary files and leaving an existing destination untouched on failure.

## Choose a reconstruction API

Use `reconstruct_range_from_pointer` for bounded in-memory partial reads,
`reconstruct_range_to_path` for large partial reads, and `reconstruct_to_path`
for complete large files. Range reconstruction limits the recipe to the Xet
chunks overlapping the selected byte interval. Terms with the same xorb and
start chunk share the longest required fetch and retain their recipe order.

The path API makes cold, low-coverage reads with bounded xorb requests.
High-coverage reads may cache a complete verified xorb. The in-memory API
retains its non-installing whole-xorb source read so VFS windows preserve
one-request fetch and decoded-range reuse.

With a retained view, reconstruction checks the claim before opening a file
destination and holds it through worker completion. Range streams recheck the
claim and any bound online grant before delivering queued bytes or returning
successful EOF. Claim loss cancels the producer while it waits for space in the
output queue.

The pointer and metadata remain the source of truth; caches only change where
immutable bytes are fetched from.

## Cancel a writer

Use `reconstruct_to_writer` with a sink for verification or cache warming that
does not need to retain the file. Success verifies actual whole-file hash and
size, but a writer can receive bytes before final verification; consumers must
keep output private until success.

Streaming the output does not by itself bound decoding, downstream retention, or
total process memory.

Dropping reconstruction signals child cancellation and closes its owned
buffer/destination even if upstream writer handles remain. This is not a join of
all background work or a latency guarantee for an arbitrary blocking writer.
Size violations are integrity errors; other source failures are preserved rather
than relabeled as short output.

Partial-range success checks the exact clamped length and underlying xorb/chunk
integrity, not the whole-file hash.

## Hydrator admission and lookup

`ShardHydrator::with_read_admission` scopes GET/HEAD origin admission to a cloned
hydrator while retaining its shared cache, download concurrency and decoded
buffer controls. Shard-hint and bloom-prefilter failures caused by admission
are terminal, so index fallback cannot replace a budget error with not-found.

`ShardHydrator::file_index_lookup` composes a pinned, write-free lazy lookup with
its existing metadata cache. Callers pass that handle to reconstruction and
close it afterward. Unknown reconstruction recipes retain `ReadError::NotFound`
through Xet; a shard missing its indexed file retains a typed corruption error.

The shared runtime defaults to 128 MiB of decoded-output admission. Compressed
fetch buffers and cache I/O coexist with that output, so this is not a total RSS
cap. Explicit caller buffer budgets remain supported. Large-file qualification
tracks physical memory separately from this admission limit.

## Diff term resolution

`TermResolver` serves diff callers that need reconstruction terms or ordered
chunk sequences rather than file output. `TermResolver::new` returns a
configuration error for zero concurrency or values above Tokio's maximum permit
count.

One semaphore limits admitted metadata work across this resolver's
concurrent batches. Each batch also retains at most that many worker tasks,
reaping whichever finishes first before scheduling another input. Input and
result collections still scale with batch size; this is not total memory admission.

| API | Per-file resolution failure |
| --- | --- |
| `resolve_batch` | Log and omit the unresolved file. |
| `resolve_sequences_batch` | Log and omit the unresolved file. |
| `resolve_sequences_batch_strict` | Return the first worker error after draining the batch. |

## Close the shared lookup

Term batches reuse metadata's `SharedFileIndexLookup`, the same session
owner used by hydration. Each batch binds the handle to its origin and
repository prefix, retaining scoped read behavior. Close works even if unused
clones remain.

Cancellation stops admission and drains workers before closing the shared
file-index lookup session. Workers waiting for a concurrency permit observe the
cancellation token; already admitted metadata reads finish before cleanup.

## Handle cancellation

Dropping the batch cancels its own admission waiters without cancelling the
caller's token or sibling batches. A per-batch cleanup task waits for admission
to end and tracked workers to release their state, then closes the session.

Normal completion awaits that same task. Dropping the batch during cleanup
does not interrupt it, but shutting down the runtime can: await the batch
through cancellation before stopping Tokio. Admitted origin reads still need
their own transport deadlines.

Strict batches retain worker join failures as `ReadError::ResolutionTask`.
Its error source is Tokio's `JoinError`, so diagnostic consumers can distinguish
worker panic from task cancellation without parsing log text. The CLI preserves
that source while retaining its internal-error diagnostic classification.

[Back to `crab-read`](../README.md)
