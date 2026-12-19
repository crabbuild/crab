# crab-remote-git

Read Git objects from object storage without a local clone. The caller
authorizes the request and pins repository metadata before opening a
[remote Git repository](src/repository.rs).

## Read path

```text
Caller → authorize and capture a repository view
  ↓
Open RemoteGitRepository with the captured sources
  ↓
OperationContext → resolve revision → tree, blob, history or diff
  ↓
finish → return the result and close the locator
```

Try resolving `main` during a push. The reader stays on its captured
commit. Check [snapshot tests](src/repository_tests.rs) and
[index binding tests](src/repository_snapshot_indexes_tests.rs).

For physical reads and visibility checks, see [snapshot lookup](docs/lookup.md).
For shared caching and history, see [SDK reads and blame](docs/sdk-reads.md).

## Choose an entry point

| Need | API | Contract |
| --- | --- | --- |
| Shared admission and caches | `RemoteGitRuntime` | Process-wide; shut down after active contexts finish or drop |
| Open a captured Git view | `RemoteGitRepository::from_snapshot` | Caller supplies a validated snapshot, retention, and freshness policy; no catalog required |
| Open authenticated capsule sources | `RemoteGitRepository::from_snapshot_with_lookup_sources` | `SnapshotLookupSources` carries validated locators, source ranges, preferred indexes and object-to-member admission; snapshot identity and inventory checks remain mandatory |
| Accelerate a committed snapshot | `RemoteGitRepository::from_snapshot_with_catalog_tail` | Any available catalog whose immutable pack inventory is a subset of the snapshot combines with the remaining pack tail; unavailable or unproven catalogs fall back to all pinned pack indexes |
| Reuse a handle | Caller-held Capsule capture | Revalidate root and ref-head authority in the capture owner; never infer freshness from a legacy manifest ETag |
| Select a revision | `refs`, `resolve`, `snapshot` | Selection stays within pinned visible refs |
| Browse content | `entry`, `list_directory`, `list_tree_blobs`, `list_tree_recursive`, `read_blob` | Paths are opaque `GitPath` bytes; bounded blob pages seek by prefix/continuation without reading bodies |
| Directory content | `list_directory_content` | Pinned directory ID, ordered immediate entries, logical sizes and pointer classifications. Only small candidates need reconstructed bodies. |
| Inspect changes | `history`, `path_history`, `merge_bases`, `compare`, `diff`, `blame` | Aggregate work limits apply, including cache hits |
| Stream an archive | `archive_stream` | Transfers operation cleanup ownership to the stream |
| Generate a response pack | `generate_pack` and cached variants | Verified output; reuse requires matching identity and request policy |

See [public API contracts](REFERENCE.md#public-api) and the
[exported types](src/lib.rs). Sign page cursors before exposing them to
untrusted clients; preserve path bytes at transport boundaries.

## Complete every operation

For an already opened repository, retain the semantic result until `finish`
closes the locator session. Propagating the snapshot error first would skip
explicit cleanup and its close-error reporting.

```rust
use crab_remote_git::{OperationKind, RemoteGitRepository, RemoteGitSnapshot, Result, Revision};
use tokio_util::sync::CancellationToken;

async fn snapshot(
    repository: &RemoteGitRepository,
    revision: &Revision,
    cancel: &CancellationToken,
) -> Result<RemoteGitSnapshot> {
    let operation = repository.operation(OperationKind::Snapshot, cancel).await?;
    let result = repository.snapshot(revision, &operation).await;
    operation.finish(result).await
}
```

Archive streams own this completion step. Drop cleanup is best effort; explicit
completion preserves close errors. At service shutdown, stop admission, finish
or drop live contexts, then await `RemoteGitRuntime::shutdown` while Tokio is
still running. See [result and close-error precedence](REFERENCE.md#completing-an-operation).

### Cancel pack production

Generated-pack producers may outlive an individual cache waiter. Their runtime
owner must therefore await shutdown even after a cancelled request has returned.
Lease cancellation and renewal failure signal a work-owned child token and
drain that work before releasing its lease; request-bound producer closures
must observe the supplied token and complete their cleanup before returning.

Pack-inventory downloads cancel only their operation's child token on a source
failure, drain started body/sidecar writers, and skip queued work. Canonical,
embedded and inline pack bodies share the same length/hash verifier and flush
pending file writes before returning, including on cancellation or stream
failure.

### Bound large reads

Large canonical, capsule-backed and cached response packs use the storage
owner's ordered concurrent range stream. Four range requests are shared across
store clones, including concurrent source packs; complete pack SHA-1/BLAKE3
verification and request/byte admission remain mandatory. Small artifacts keep
a single GET. Pack/sidecar writes and response-pack file reads use 1 MiB buffers.

Cached and source packs share the authenticated writer and drain pending writes on every returned
exit. Pack generation passes that semantic result to explicit session
closure. Callers must await cancellation cleanup before deleting destinations;
abandoning the future is not a synchronous drain guarantee.

## Choose the content representation

| Returned blob | Content owner |
| --- | --- |
| Ordinary Git blob | This crate returns its bytes |
| Crab pointer | `crab-read` hydrates logical content |
| Git LFS pointer | `crab-lfs` verifies and reads the target |

`read_blob` classifies pointers but does not materialize their targets.
Callers that already proved an object's visibility can use
`OperationContext::read_object_at_most` to skip larger logical objects. It
checks the packed root and decodes eligible content from the same bytes.

The cap applies to the requested result. Delta dependencies still use the
ordinary read limits.
An unborn HEAD can coexist with other refs; use `RepositoryRefs::is_empty()`
to test whether the repository has any refs.

## Performance and qualification

Point and batch reads reuse verified decoded delta bases from the same bounded
runtime cache. Batch dependency discovery stops at a cached base after checking
its object identity and size, avoiding repeated origin reads across batches.

Point reads, history, blame, and archives have different costs. A successful
local fixture does not establish production cloud latency or full API coverage.

| Topic | Read next |
| --- | --- |
| Cache identity, single-flight, and aggregate budgets | [Performance model](REFERENCE.md#performance-model) |
| Generated packs and source pack reuse | [Response packs](REFERENCE.md#generated-response-packs) |
| Tree traversal and verified commit-graph acceleration | [Trees and history](REFERENCE.md#trees-and-history) |
| Safe telemetry and deployment measurements | [Diagnostics and deployment](REFERENCE.md#diagnostics-and-deployment) |
| Cold/warm API measurement | [Run `qualify_remote`](REFERENCE.md#command-line-qualification) |
| Compare remote browsing with native Git | [Run `qualify_browse`](REFERENCE.md#browsing-correctness-against-a-real-repository) |

## Working on this crate

- [AGENTS.md](AGENTS.md): source map, invariants, and focused verification routes.
- [Cargo.toml](Cargo.toml): internal workspace package; no declared Cargo features.
- [Repository tests](tests/remote_repository.rs): real Git fixture behavior.
- [Reference](REFERENCE.md): complete consistency, lifecycle, performance, and qualification details.
