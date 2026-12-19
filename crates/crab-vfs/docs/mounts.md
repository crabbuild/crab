# Mount preparation and publication

A local directory and a remote URL take different routes to a Git tree.
From that point, both use [`MountPipelineBuilder::execute`](../src/pipeline.rs).

Remote URLs can use `crab://`, `s3://`, `gs://` or `az://`.

```text
Local Git directory ─┐
                     ├─ Resolve ref → SQLite snapshot + overlay
Remote Git clone ────┘                       ↓
                                  Resolver → engine → FUSE or NFS
```

1. Prepare or reuse a Git source and resolve the selected branch or tag.
2. Reconcile the overlay with the snapshot. Populate the mount's own index.
3. Build the hydrator and shared chunk cache for on-demand reads.
4. Connect the resolver and engine. Start workers only after preparation
   succeeds and return the service that owns them.

When changing the order, check [pipeline tests](../src/pipeline_tests.rs)
and [shutdown responsibilities](lifecycle.md).

## Select the Git source

`repository` owns Git clone/ref preparation for the pipeline, daemon and control
operations. Cached clones fetch newly selected refs; reconciliation preserves
unpublished branch commits and retains annotated-tag object identities
separately from their peeled snapshot commits. Fresh clones prepare in an owned
temporary directory and publish only after success.

A failed clone never recursively removes an existing destination.
Clone/discovery commands clear ambient repository context.

Foreground FUSE/NFS, managed FUSE and saved controls select the same Git
metadata owner within a remote mount cache. Fresh caches use `.git`; an existing
bare root retains its unpublished refs and derived staging namespace. Selection
runs under cache admission, and mixed root/`.git` owners fail without replacing
either history.

The daemon uses its separate named-repository cache with explicit `.git`
ownership. These Git directory locations do not select a stored payload format.

## Own the Git directory

`PipelineConfig.git_metadata` declares whether metadata is borrowed or owned by
the mount. Borrowed repositories preserve their index and HEAD, even when the
read context uses a remote data origin. Owned clones fetch refs and populate
their own index, including clones of local sources. Missing borrowed metadata is
an error; preparation never replaces it with a clone.

Snapshot and blob reads use linked worktrees' common object directory; local
polling follows selected, packed, linked or detached refs through `crab-git`.
Client-relative source paths are normalized before crossing IPC. Remote-helper
fetches install into that common directory too, including lazy policy-blob
fetches from the linked worktree used by overlay publication.

Mounting and refresh are lifecycle operations performed outside the pipeline so a
daemon, coordinator, or foreground CLI can own cancellation.

## Retain remote catalogs

The CLI registers each immutable remote catalog under repository and global GC
barriers before exposing it. Snapshot readers and open files retain that claim;
engine teardown drains hydration and the catalog's retention session after
native requests stop. A configured remote's authentication or retention failure
aborts preparation. Only absent local project configuration selects ordinary Git
reads.

Linux RustFS NFS/FUSE qualification covers cold reads across history pruning and
GC, renewal, teardown and post-release reclamation. Managed Hydrate credentials
still need the scoped read-retention capability from their issuer; other
providers and platforms require their own qualification.

Mounted publication passes explicit Git-directory authority to the normal
remote helper. Helper configuration, metrics and audit output follow that
selected repository, including when a FUSE coordinator runs from `/`. Relative
performance paths use its shared state root; absolute overrides remain explicit.
Unrelated working-directory project files cannot override repository settings.

## Register the serving process

CLI NFS mounts register their serving process in both foreground and helper
mode. Registration uses the session's actual endpoint, including its TCP token.
The background launcher waits for that owner and attaches logs conditionally; it
never publishes a second owner. Failed registration drains the native session.

The serving CLI removes only its own record after detachment and engine drain,
while it still holds the cache lease.

Foreground FUSE keeps the serving CLI's PID and prepared pipeline in a private
coordinator. Its registered socket uses the same IPC controls, publication and
kernel invalidation as background FUSE, sharing the pipeline's existing chunk
cache. Readiness requires a bound socket and successful registry admission;
registration failure drains the session.

The CLI and legacy exported foreground helper use this owner. Known endpoint
failures propagate without selecting saved state. Cleanup joins accepted
handlers/replies, drains engine controls while WRITE callbacks remain available,
then detaches and releases read/cache owners. Daemon/private discovery and
all-mode native qualification remain separate gates.

## Pin a snapshot

The resolver captures one retained snapshot view for lookup, attributes and
directory paging. Generation, commit timestamp, selected ref and captured
pointer reader install together. Base read leases and copy-on-write work retain
that view, and late Git blob classification updates the captured generation
rather than whichever generation is current.

Both adapters obtain exact attributes through the engine; NFS directory listing
can still omit attributes for an unknown blob instead of hydrating it eagerly.

Snapshot pruning skips pinned generations and reclaims them on a later
publication after their final owner exits. Pins coordinate callers sharing one
`SnapshotStore`; every live publisher must use the mount owner's store. The NFS
and coordinator commit controls do this.

Direct/offline publication routing, startup Git/Capsule capture and remote
GC-root retention remain separate hardening gates; local snapshot pins do not
prove those contracts. Runtime transitions capture the next catalog before
publishing the tree. A failed capture leaves the live view unchanged.

In-flight reads retain their captured reader; starting a new read on an older
protocol lease still returns the generation-stale error. FUSE open inodes
separately retain captured content for their descriptor lifetime.

## Serialize view changes

Manual and automatic transitions share one per-mount control admission boundary.
An admitted task owns its reset guard and blocking jobs even if its caller stops
waiting. Shutdown closes admission and drains control tasks before read
resources. Queued automatic polls verify that their starting view is still
current before publication.

Manual branch selection therefore cannot be undone by an older poll. Hydration
services for successive views share caches, admission and shutdown; capturing a
new catalog does not create an independent resource budget.

## Inspect a live overlay

Live overlay inspection uses the current helper/coordinator's overlay and mode.
Read-only mounts have no live overlay: inspection and overlay export reject
them, without reading or changing a retained writable cache. Linux flushes
mapped client writes before quiescing engine mutations; a process-spanning
overlay freeze then protects the metadata read.

Inspection preserves reader epochs and leases and performs no WAL checkpoint. A
known owner disappearing must return an error, rather than redirecting the
command to private saved state. The CLI no longer polls repeated equal summaries
as a substitute for owning this read boundary.

## Export overlay files

Export requires a new destination directory with an existing parent, outside
the mounted view and private cache. Canonical parent checks reject symlink
aliases before locking or writing; existing output trees cannot overwrite
unpublished backing bytes.

Live export is one owned control operation. The helper validates its actual
cache/mount boundaries, runs the platform writeback step, then holds mutation
exclusion and the process-spanning freeze through materialization. Linux waits
for syncfs. Native macOS NFS qualification confirms that the current global sync
request can leave a client's dirty shared mapping outside the overlay.

Neither `fsync_volume_np(..., SYNC_VOLUME_WAIT)` nor per-file fsync drained that
mapping; explicit `msync(MS_SYNC)` did. Applications must synchronize writable
mappings before live controls until a drain that retains file identity is
qualified. Metadata-only renames read captured engine leases directly; they
never re-enter the mounted filesystem.

Pointer copies retain a whole-file staging pin, shared with FUSE descriptor
opens, until copying finishes. Inspection/export preserve reader epochs and open
leases. Caller cancellation cannot release their owned blocking work. Saved
backing-file export requires exclusive cache admission and rejects metadata-only
renames that need an active engine; a known owner's failed request never selects
that path.

## Discover mounts for batch unmount

Batch unmount discovers both persisted helpers and coordinator-owned FUSE mounts
through `mount_control::control_targets`. Inventory discovery is strict:
rejected or incomplete coordinator lists are errors, while missing/refused
coordinator connections permit absence. Optional status fields are gathered only
for display; batch unmount does not issue NFS status requests. A discovered live
owner disappearing cannot authorize PID cleanup.

Conflicting backend ownership, changed registry identity, or a live registered
process without control returns an error. Stale cleanup requires the same
recorded owner and a confirmed dead PID. This covers registered helpers and the
coordinator; daemon/private owners and native admission racing stale force
cleanup require separate qualification.

On Unix, either backend enables `ipc_client` and the unchanged `ipc_protocol`
wire types. An NFS-only main CLI can control an existing FUSE coordinator without
linking its server. Coordinator bootstrap and server ownership require `fuse`.
Missing/refused coordinator sockets permit absence; other exchange failures
propagate and must not redirect live mutations to offline publication.

## Choose paths for publication

Publication applies Git ignore selection once, before ordinary, Crab or LFS
staging. Ignored files retain their overlay records and backing bytes, including
open descriptors and remounts; Git-tracked edits still publish. Empty
directories remain local because Git has no directory objects. Overlay
`.gitignore` edits participate in the same selection, so newly included content
can publish later.

Adoption and cleanup receive only the committed path scope. Recovery binds that
scope to the entire frozen mutation set and content; changed writes cannot be
acknowledged as an older commit. `overlay_cleaned` remains false while retained
records exist. Explicit reset continues to discard all overlay changes.

## Publish LFS files

Writable LFS publication resolves effective Git attributes from the prepared
index, including nested rules and attribute edits. It streams LFS backing bytes
directly through `crab-lfs::local::ObjectWriter` and installs the payload before
writing its pointer into the Git index. Mount-owned clones need no configured
LFS filter executable, and publication does not alter user filter settings.

No-push commits retain canonical local payloads for adoption/remount; the normal
push pipeline uploads introduced LFS dependencies before exposing refs.
Configured LFS extensions fail publication before ref/overlay changes because
VFS cannot smudge transformed content. CLI extension support is unchanged.

## Keep unpublished versions readable

Writable publication flushes local staging before writing pointer blobs and
publishes distinct history owners for unpushed versions. The shared
`crab-read::PointerReader` reads those retained recipes after overlay cleanup,
including after remount without a remote read context. Copy-on-write uses the
same verified local source. Published files use their captured remote catalog;
unavailable staging cannot shadow that publication.

The pointer-write boundary still omits optional shard hints because it has no
resolved storage identity. It never consults another bucket or managed view's
hint cache row. An open FUSE base pointer outside its captured remote catalog
retains a local recipe pin. Confirmed push may retire published path leases
while that pin preserves readable bytes.

The pin releases after successful native promotion or the last open/in-flight
inode owner; failed promotion retains it. Pins hold metadata ownership rather
than global staging admission, allowing later writes. Physical payload
reclamation remains deferred to staging maintenance. The publisher and remote
helper derive local staging from the selected common Git directory.

Push state shares that owner even when a helper starts from an unrelated
repository with only GIT_DIR set.

[Back to `crab-vfs`](../README.md)
