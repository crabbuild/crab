# Reading mounted files

Start by checking what the Git blob represents. A small pointer can
describe a much larger file. The mounted size for an LFS pointer comes
from its declared payload length.

```text
Captured snapshot
  ├─ Ordinary file or symlink → verify Git object ID
  ├─ Crab pointer             → reconstruct Xet chunks
  └─ Git LFS pointer          → verify SHA-256 and size
```

Snapshot walking and later blob classification use the same typed identity.
Even matching hash bytes cannot make a Crab BLAKE3 window satisfy an LFS
request. Git reads check the snapshot's grant and retention claim before
reading and again before delivery.

## Select and verify LFS content

Resolve Git's common directory and storage overrides before native callbacks.
Then follow the [hydration tests](../src/hydration_tests.rs) for each case.

| Local payload | Result |
| --- | --- |
| Present and valid | Use the local bytes after full SHA-256 and size verification. |
| Absent | Read the captured remote through `crab-read` and `crab-lfs`. Verify through end of stream before caching. |
| Present but corrupt or unreadable | Return an error even if the remote has a valid copy. |

Cached windows belong to a specific target and scope. Recheck the current
grant and catalog claim before delivery. Copy-on-write streams the same
verified windows to local backing storage. Drain LFS verification jobs
before releasing the cache.

LFS extensions require a smudge implementation and are rejected explicitly. Cold
local windows reuse session-owned block proofs after complete initial SHA-256
verification. Later ranges verify covered blocks through the retained file
descriptor, with at most 128 sources/8 MiB of block hashes per session. Selected
local corruption remains an error.

Remote partial reads can still hash the complete payload when no validator
receipt exists. Remote proof reuse, origin amplification, LFS refresh and
payload retirement remain qualification priorities. Git LFS `spec/v1` is a
current pointer format, independent of retired Crab pack-v1 storage authority.

## Chunk cache

The auxiliary chunk cache is optional: unsafe or unavailable storage yields a
non-storing handle, not a mount-startup failure or an alternative cache root.
`crab-cache` owns private directory creation and chunk-identity validation; bad
chunk records are removed before origin repair. The synchronous chunk adapter
bypasses current-thread Tokio runtimes, where `block_in_place` would panic.

Whole-pointer reconstruction continues through the configured `crab-read`
runtime and its decoded-range cache.

## Read windows

Read-window remote counters measure reconstruction through the configured store
runtime, which can itself use caches. They exclude local staged reconstruction;
actual origin traffic requires the storage-layer request/byte counters.

For readers configured with a store, `hydration.rs` retains verified
read-through windows as immutable owned bytes, with at most 64 MiB of payload
allocation and 128 entries per mount. Least recently used windows are evicted;
small replies copy only their requested bytes so they do not retain an evicted
window. Hits perform no filesystem I/O.

Persistent pointer caches stay in the canonical shared reader. Old VFS window
files carry no read authority and are neither opened nor migrated. Window hit
and miss counters describe this memory cache. The cap excludes admitted
reconstructions, active replies and lower-layer caches; it is not a
whole-process memory bound.

Native/provider performance and resource qualification remain open. Local
staging without a remote runtime keeps exact requested ranges and skips
remote-window prefetch, avoiding amplification of small local reads.

## Git blob cache

Ordinary Git blobs use `blob.rs`: decoded bytes are checked against their Git
object ID before serving or retaining them. A separate immutable memory cache
retains at most 128 MiB and 4,096 entries. Warm range replies copy only the
requested bytes; they do not read complete disk blobs or scan cache files.

Old VFS disk-blob files have no read authority. Native Git still retrieves
missing promisor objects, with replacement refs disabled and returned bytes
verified. Cold async reads run blocking decoding/fetching outside Tokio workers.
The retained-cache cap does not bound all upstream decoding allocations, active
responses, or total process memory; native Git fetch has no cancellation
deadline.

## Overlay promotion

Overlay promotion writes into a unique owned temporary file and installs it only
after reconstruction/copy completes. A cancelled writer cannot reuse a retry's
output path. Ordinary-blob copies retain the verified allocation throughout
writing; promotion never reopens an unchecked disk-blob cache entry.

## Protocol read leases

Linux FUSE mounts use two to eight callback threads, scaled to available CPUs.
A blocked remote read can overlap unrelated filesystem requests. Native teardown
joins every callback before releasing engine and cache ownership. Other platforms
retain fuser's single dispatcher.

FUSE and NFS WRITE callbacks retain shared engine admission before waiting for
inode/namespace ownership. Controls request client writeback, drain that admission,
then quiesce engine mutations. This ordering preserves pending mapped bytes while
letting entered WRITEs finish; taking the mutation gate first would deadlock them.

## Open FUSE descriptors

FUSE retains one shared content owner per open inode in `engine/open_file.rs`.
Base files keep their captured snapshot/catalog; overlay files keep native
descriptors rather than reopening names. Rename moves the inode's binding;
unlink/replacement detaches it. A detached write updates only retained content
and cannot recreate a former pathname.

Readers and writers of the same inode share copy-on-write promotion. Writable
mounts use direct I/O for readers too, so the kernel cannot retain base pages
after another descriptor promotes it. Linux requests `FUSE_DIRECT_IO_ALLOW_MMAP`
when the kernel advertises it; shared mmap of direct-I/O files otherwise returns
ENODEV. See the [kernel I/O
contract](https://kernel.org/doc/html/latest/filesystems/fuse/fuse-io.html).

Flush/fsync use the retained descriptor and propagate failures. Operation pins
outlive final release/forget until in-flight work finishes; closing the last
owner releases its native descriptors even if lookup references remain.

## Promotion after commit

Post-commit promotion retains the old native descriptors and publication binding
until reconstruction, backing installation and overlay registration succeed.
Failed promotion leaves existing reads and retry ownership intact. Access
upgrades use that same transition; opening another descriptor cannot discard
usable content before its replacement is ready.

Upgrading access after cleanup can therefore materialize a fresh backing file
even before the new descriptor writes.

## Namespace and content changes

Namespace mutation resolves parent paths under the adapter's namespace lock.
No-replace rename checks destination absence inside the engine's mutation/path
locks. Exchange and whiteout return EINVAL rather than performing an ordinary
rename. Content edits clear disposable base lineage, preserving unpublished
writes and truncation through reconciliation.

Active descriptors across commit cleanup/adoption, refresh and reset still
require lifecycle qualification.

Descriptor content changes and path truncation run through the overlay owner's
`mutate_content` boundary. Its shared publication lease covers native I/O and
metadata recording together; a frozen overlay rejects admission before bytes
change. Zero truncation of a base file records local ownership with its empty
promotion, without a separate metadata update window.

## Commit and refresh

Live NFS/coordinator commits use `commit_mount_runtime` and the publisher's
`CommitView` boundary. Authentication and view installation finish before
backing cleanup. Weak open-file bindings match the exact committed device/inode
to its new base content identity; subsequent writes promote matching content
through the current captured reader.

A clean push can retire local recipes without changing the file, so retaining
its pre-push catalog would break later promotion. Failed adoption preserves the
overlay for retry. Publication fingerprints hash file content, since matching
size/mtime cannot authorize discarding newer bytes. Directory records carry
namespace only; each tracked child owns its data.

Linux commit/reset/refresh/switch controls and automatic refresh drain the
client filesystem with
[`syncfs`](https://man7.org/linux/man-pages/man2/syncfs.2.html) before taking
the engine mutation gate, allowing mapped writeback callbacks to finish. The
synthetic `.git` file identifies that filesystem without enumerating the root
directory. macOS client-cache draining and other product-mode owners remain
qualification gates.

Path-based reads reacquire a lease invalidated before I/O; explicit lease
callers retain their stale-lease result.

## NFS read leases

NFS has no file-open/file-close lifecycle, so `ReadLeasePool` retains bounded
leases between READ requests. A pin protects its cached entry from ordinary
budget eviction while a request uses it. Refresh and mutations may explicitly
invalidate entries; existing reads keep their owned lease until completion.

Pins identify an entry lifetime as well as a file ID, so a late release cannot
unpin a replacement inserted after invalidation.

The macOS native smoke requests uncached sequential reads with `F_NOCACHE`
and records `client_cache: disabled` in its benchmark artifact. This exercises
server lease reuse even when kernel read-ahead could fetch the fixture at once.
Its throughput is not directly comparable with older kernel-cached runs.

## Captured literal Git intent

Root format 2 authenticates exact pointer-shaped ordinary Git blob OIDs and byte
lengths. A snapshot generation and its `PointerReader` must come from the same
captured catalog. Ordinary reports keep their Git OID, raw byte length and
bytes; managed native files still require verified payload closure.

Classification uses complete Git bytes and the shared Git cutoff, including the
ordinary 1024-byte boundary, before logical-size gates or native reconstruction.

Source adapters written against `v2.0.0-alpha.1` must supply the captured reader
to `SnapshotStore::publish_generation_from_git`, `update_node_from_blob` and
`publish::commit_overlay`. These source signatures change because the old
syntax-only calls cannot safely interpret Root2 content. The blob-update owner
derives exact identity from bytes; callers cannot supply a literal boolean.
`None` is valid only for an explicitly non-catalog source.

A configured capture failure must stop the operation, rather than selecting
syntax-only behavior. The CLI offline commit callers resolve the recorded source
before commit/push, hold its capture through snapshot installation and drain it
on success or failure. Live generation publication retains the existing
mount-owned capture.

This contract does not claim complete writable mount, kernel or cross-platform
qualification; those gates remain described above.

[Back to `crab-vfs`](../README.md)
