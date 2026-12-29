# crab-remote-git reference

[Start with the crate README](README.md) for the usage path and ownership map.

`crab-remote-git` is the canonical filesystem-free read API for Git data stored
by Crab. It consumes caller-validated captured metadata and reads immutable pack
inventories, exact object locations, pack ranges, and typed Git objects from
`crab-storage`. It
does not clone a repository or create a local object database.

## Consistency model

A repository handle pins the caller's validated materialized Git state,
immutable inventory and authenticated lookup sources. A snapshot then pins a
reachable commit and root tree. Live root/ref-head capture, freshness checks and
remote retention belong to the product's crab-read Capsule owner. This crate
has no stored manifest/ref-journal opening handshake or manifest-ETag freshness
API. It never repairs or publishes metadata while opening a captured view.

The caller supplies `RepositoryIdentity`, including the current physical
placement generation. This identity scopes every shared cache and single-flight
key. A managed service must authorize and resolve the active placement before
constructing it.

## Public API

The supported entry points are:

- `RemoteGitRuntime`: process-wide bounded caches, origin/decode admission, and
  metrics;
- `RemoteGitRepository::from_snapshot`: immutable committed-journal repository
  view without locator publication, for callers that own retention and freshness;
- `RemoteGitRepository::from_snapshot_with_catalog_tail`: the same immutable
  view with opportunistic exact base-catalog lookup and journal-pack-first misses;
- `RemoteGitRepository::operation`: one typed operation kind,
  cancellation-aware locator session, protected correlation ID, and aggregate
  work budget;
- `RemoteGitRepository::{refs,resolve,snapshot}`: ref and reachable-revision
  selection;
- `RemoteGitRepository::{generate_pack,generate_pack_cached,generate_pack_request_cached}`:
  verified response packs, with immutable reuse after selection or before an
  exact request is planned;
- `RemoteGitSnapshot::{entry,list_directory,list_tree_blobs,list_tree_recursive,blob_metadata,read_blob}`:
  browser navigation, bounded metadata-only tree traversal, seekable recursive
  blob pages, and Git-representation content;
- `RemoteGitSnapshot::{history,path_history,merge_bases,compare,diff,blame}`: bounded Git
  semantics without a checkout;
- `RemoteGitSnapshot::{archive,archive_stream}`: bounded traversal, with the
  stream owning operation cleanup.

Paths and cursor payloads are opaque bytes. Callers must preserve `GitPath`
bytes at transport boundaries and must sign `PageCursor` values before exposing
them to untrusted clients.

Every operation must be finalized with `OperationContext::finish`. Streaming
archive traversal owns and finalizes the context itself. Dropping either uses a
tracked best-effort cleanup fallback, while explicit completion preserves close
errors. `OperationLimits::max_duration` bounds locator open and semantic work;
expiration cancels the operation and returns a typed timeout.

## Completing an operation

Keep the semantic result until `finish` has closed the locator session:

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

| Semantic result | Locator close | Returned result |
| --- | --- | --- |
| Success | Success | Value |
| Error | Success | Semantic error |
| Success | Error | Metadata close error |
| Error | Error | `CloseAfterFailure`, retaining both typed errors |

Deadline expiration converts success or cancellation into `Timeout` before
close-result selection. Other semantic errors retain their identity.

At service shutdown, stop admission and finish or drop live contexts before
awaiting `RemoteGitRuntime::shutdown`. Shutdown cancels work and waits for
tracked tasks and contexts; it cannot complete while its own caller holds an
unfinished context. Keep the Tokio runtime alive until cleanup finishes.

## Performance model

### Caches and aggregate budgets

Object storage is the correctness authority. Runtime cache maps are disposable
and bounded; their byte caps exclude caller-held results and active buffers.
Exact locators avoid pack scans, range reads avoid complete pack
downloads, immutable reads are single-flight, and object, parsed-object,
negative, blame-result, and pack-index caches are byte bounded. There are no
mutable-manifest or duplicate inventory caches in this runtime. Cached blame results remain subject to the current operation's
logical, traversal, history, blame, and response limits; a warm result cannot
bypass a stricter caller budget.

The separate resident owner admits buffer capacity, parsed indexes/commits/trees,
managed blame/comparison results and CPU working sets before allocation. Its cap
is existing cache byte caps plus twice the default maximum object size; the
default is 417 MiB. Returned managed results and bound `Bytes` retain charges
through their final owner, including after LRU eviction. Disposable caches are
evicted on admission pressure, including admissions made on blocking CPU
workers; remaining active ownership yields an immediate typed limit error.
Read-ahead windows and cache fills admit only spare capacity and never evict
other cached owners. Caller-owned DTO copies and dependency/process overhead remain
outside this envelope. Measure RSS separately instead of equating it to either
the resident counter or cache-map estimates.

A pack-index parse admits its retained arrays and external-base table at exact
sizes, plus the decoded sidecar records it holds while building that table. The
kind sidecar is admitted at its format maximum until the response reveals its
stored size. A parsed index then retains exactly the bytes its cache entry
charges, so the default envelope admits a load at the reader's maximum index
size.

`shared_blame` owns a complete semantic flight, with a separate producer context
and locator. Keys include snapshot/path/semantics and all immutable object limits.
All fourteen dimensions replay to late waiters; exhausted waiters detach without
constraining survivors or imposing the first waiter's/default limits. Maximum
depth never sums across joins. There are at most 256 live leases and distinct
retained budget ledgers per flight. Departed ledgers remain until retirement so
the same operation cannot double-pay work when it rejoins.

Immediate directory pages seek their exact pinned cursor in Git order and
materialize only the selected children. Entry admission counts returned children
and cursor/path comparisons, including cache hits; unused page capacity consumes
neither entry budget nor result allocation. Blob-size reads stay page bounded.

Shared base/index reads recheck their caches after admission: a caller that
missed before a previous producer finished must reuse its verified result.
Index-size producers publish their cache entry before retiring the shared task.
Object checksum/size checks and operation budgets still apply to late cache hits;
parsed indexes are reused only within the caller's source-byte limit.

Every retained-object hit still verifies its checksum. It leaves out the search
for SHA-1 collisions, which each object passed before it entered the cache.

Hashes and response pack writes of at least 64 KiB, Myers comparisons, packed
decoding and index parsing use the runtime's same bounded CPU admission and
tracked blocking work. The actual worker owns its permit and input buffers until
it exits, even if the awaiting caller drops. Cancellation stops pending
admission; runtime shutdown drains admitted workers.
The job count bounds concurrent work, not total RSS or caller-retained memory.

Point-read delta traversal uses an explicit bounded stack rather than recursively
polling child futures. Physical base selection, alternate-representation search,
depth limits, each encoded CRC and every reconstructed Git hash remain checked.

Batch scheduling is lazy. A batch reads as many ranges at once as the origin,
object-flight, logical-object, storage-request, fetched-byte and inflated-byte
limits all allow. The number of processors does not limit it, because these reads
wait for the origin and decoding has its own permits. Batched object reads fetch selected entries and their
delta dependencies together, then retain verified bases in the bounded object
cache so later history waves do not repeat the same locator and range reads.
Archive traversal produces one entry at a time; its pending tree work is bounded
by the verified tree-object limit.

Services may keep a bounded cache of cloned immutable repository handles.
The Capsule capture owner revalidates root/ref-head identity before reuse.
Captured snapshot digests isolate state-specific cache entries; changed metadata
requires a new immutable handle. Cached state never refreshes in place.
High-throughput services may use `from_snapshot_with_catalog_tail`. It
reads the immutable pack inventory named by the latest catalog checkpoint and
proves that inventory is a subset of the pinned snapshot. Object lookups use that
catalog and search only the remaining pack tail on a miss. If no checkpoint can
be proven as a subset or the derived catalog cannot open, the canonical complete
pack-index path remains; a miss in both the proven catalog and complete tail is
definitive.

Capsule readers use `from_snapshot_with_lookup_sources` with one owned
`SnapshotLookupSources`. Inline locators, preferred frontier indexes,
authenticated object-to-member admission, and non-canonical pack ranges share
this path. The caller authenticates them against its snapshot; opening validates
preferred inventory membership and source pack sizes. An explicitly empty
preferred index set remains distinct from an unspecified set. The canonical
snapshot and catalog-tail constructors retain their existing behavior. A caller
can forward opening read admission so derived graph loading shares the capsule
capture's request and byte limits. That admission ends with opening; retained
index origins and later Git operations use independently admitted reads.

Paged checkpoint member admission selects indexes without loading unrelated
packs or materializing the whole object dictionary. Each selected member must
match the pinned inventory; a missing admitted object is corruption. Page reads
retain operation cancellation and storage-byte admission, and selected indexes,
entry CRCs and reconstructed OIDs retain their normal verification.

A lookup asks for admission only about objects that no pack index in memory
settles. It searches the indexes of the 32 packs with the most objects first,
because one search of the checkpoint's pages costs as much as hundreds there. Only
the checkpoint can tell which copies never need each other, so an entry with a base
in another pack still goes through its pages.

### Generated response packs

Response packs can be persisted beneath the repository's immutable
`generated-packs/v1` namespace. Selection-bound keys cover physical repository
identity, manifest Git state, the visible authorization union, canonical
request semantics, output policy, and canonicalized object selection.

Request-bound keys let identical non-deepening shallow fetches acquire the
renewable cross-process producer lease before reachability planning; the
producer must return a verified self-contained pack. Both key forms include
the generated-pack descriptor format version, so stale derived descriptors
naturally miss after a format change. Complete pack bodies and descriptors are
verified on every read. Runtime single-flight and the renewable internal-lock
contract coalesce concurrent producers; cancelling one waiter does not cancel
work still needed by another process.

The runtime owner must still await shutdown before process exit: returning from
a cancelled waiter does not imply its shared producer has stopped. Lease-bound
work receives a child cancellation token. Renewal failure cancels that token,
awaits cleanup, then releases the lease and returns the lease error. Caller
cancellation also drains the work before release without cancelling the parent
token or replacing a real producer failure. Request-bound producer closures
must use the supplied token, not a separately captured caller token.

Catalog-exact dense filters (`blob:none` and `object:type`) can assemble a
large selected response directly from verified packed entries, preserving
delta payloads and materializing only bases omitted from the selection. The
assembler resolves locators once and orders proven selections by pack identity
and offset before bounded read batches. This prevents OID-ordered batches from
repeatedly fetching overlapping coalesced ranges. OID-based REF_DELTA links
preserve bases across batch boundaries; per-entry CRCs and aggregate byte limits
remain mandatory. Negotiated thin selections share this ordering; conservative
responses without a proven selected-base set retain dependency ordering. Every
batch is read in parts of at most one eighth of the resident envelope in packed
source bytes, so a part's range buffers are released before the next part reads.
A small delta can expand to a large object, so each part is then written in
slices whose materialized objects and their immediate delta bases, sized from
the delta headers, fit the same share; each slice is written before the next is
materialized. Conservative batches are sorted by pack position before
splitting, which keeps same-pack bases in the same or an earlier part. Shallow,
path-context, and other filters retain the conservative selected-repack path
until their reachability proofs can bound the same optimization. Repository
GC treats these objects as a soft acceleration cache: recent descriptors
retain their referenced artifacts through the configured grace period, after
which stale descriptor/artifact pairs become collectible.

GC resolves recent descriptors with bounded list-concurrency and streams
validated pairs, keeping response-cache cleanup from turning into an
unbounded read or memory wave as request history grows.

### Source pack reuse

Large response producers download committed source `.pack`, `.idx`, and `.rev`
artifacts. The pack body and both sidecars are validated against the pinned
inventory, then staged with hard links when the workspace permits it, avoiding
the CPU and I/O cost of rebuilding a source index. Shallow selection also keeps
the source installation bounded by skipping an OID enumeration that the
selection planner does not consume; exact response-set validation remains in
place.

Complete-inventory response generation compares the unique source OID union
with the authorized selection. Small overlap between self-contained packs
uses the shared structural assembler instead of native delta recompression;
unproven closure or a different selected set retains exact selected-object
generation. Duplicate removal does not authorize extra objects or bypass pack,
index, entry-CRC, response-size, or receiver integrity checks.

### Trees and history

Directory listing reads only the selected tree. `list_tree_blobs` binary-seeks
each visited Git tree from an exact byte prefix and exclusive continuation,
emits at most one lookahead beyond the requested page, and can collapse a
delimiter subtree into one common prefix. Its canonical depth-first order is
the bytewise order of complete paths, including the implicit `/` after a tree
name. It never reads blob bodies. `list_tree_recursive` remains the exhaustive
metadata traversal for callers that need a complete tree. Given a directory, it
reads only that subtree, so path-state construction lists a type-replaced
directory without the rest of the snapshot. Child sizes are
absent unless the caller requests bounded page-only metadata. Directory cursors
resume after an exact entry in the pinned tree, preserving Git order when files
and directories share a name prefix. Comparison prunes equal tree IDs and
normalizes its private entry vectors by exact raw path before matching them.
This preserves one type change when a name moves in Git order and avoids false
changes to unchanged prefix siblings. Sorting runs in the tracked blocking
worker; listing and prefix seeking retain canonical Git order. History,
diff, blame, archive, storage, inflation, and response work have independent
aggregate limits.

History remains authoritative over verified raw commit objects. New first-parent
history continuations carry the next verified raw parent, so resumed pages do
page-sized work without replaying newer commits. Page size may change between
requests. Version-1 history cursors from `v2.0.0-alpha.1` retain their offset
meaning, prefix traversal, and work charges. All-parent continuations retain
their existing traversal order and codec. New ahead-history ranges follow the
verified Git parent order depth-first, so a published or removed commit graph
cannot change the next offset. Their version-2 cursor binds that order and both
tips. Version-1 cursors from `v2.0.0-alpha.1` retain the tagged graph-dependent
ordering and continue issuing version-1 offsets. With a matching Capsule
commit graph, ahead history checks each visited commit against the
base's authenticated ancestor set. A shared commit and its parents are excluded
without decoding them as raw commits. The head walk still reads verified raw
commits and follows their parent links. Cross-repository comparisons use the
base operation for membership and the head operation for commit reads. Without
a graph, a short raw walk can prove that every topic path terminates at a shared
commit above every unexplored base path. That proof excludes unseen base
ancestors without reading them. If the proof is inconclusive, the existing
bounded base walk resumes from the verified frontier. Probe reads share the
operation budget, and the page reuses the topic commits they decoded.

Merge-base discovery retains the parent links it has already verified. Once a
common commit is known, it follows those links immediately to mark dominated
ancestors. This lets a recent shared commit stop a redundant parent path that
would otherwise keep walking back through a long shared history.

Authenticate imported cursors before using a resume OID: the public byte decoder
checks syntax only. The HTTP server issues UUID-bound signed envelopes; the SDK
retains private identity/generation/commit wrappers. A copied opaque cursor cannot
select an arbitrary new snapshot or mode at these boundaries. The released HTTP
envelope reader remains available for previously issued tokens. Replicas and
restarts use the existing shared authentication state-key file; rotation rejects
old signatures. Unconfigured loopback instances retain process-local keys.

When a matching graph is available, first-parent history groups bounded raw
commit reads and verifies every positional parent list and adjacent first parent.
Missing or inconsistent selected graph records fail explicitly. Without the
optional graph, raw first-parent reads still resume directly. Speculation obeys
page, object, and remaining response limits. Parsed commit batching retains the
same source-size checks as point reads; raw object cache hits still verify their
checksums. Verified parsed commits continue through their raw parents without
selecting graph records again; those hits still charge logical objects, history
commits and response bytes. First-parent path cursors also carry the next
verified raw parent.
The existing path/all-parent graph paths retain their raw-parent fallback when
acceleration is absent or inconsistent; this continuation change does not alter
their ordering or fallback policy.

The released version-1 manifest graph still bounds the complete graph to 128 MiB
and verifies descriptor/layer Blake3 identities, stable ordinals, parent closure,
corrected generations, and the exact generation/pack/digest tuple at open.

Capsule browse graph version 3 uses descriptor and dependency-page reads instead
of loading the complete graph. Its captured ref roots authorize exact ancestor-set
queries; physically retained records do not grant visibility. OID, parent and
generation access is batched and asynchronous. Required page corruption fails
explicitly. Path-state binds the immutable descriptor's verified positional digest
and validates consumed records through the graph reader. Complete recurrence and
physical coverage validation remain the publication/maintenance owner's obligation.
This removes the graph bitmap and full positional hashing from capsule foreground
reads; outer capsule control capture is a separate remaining opening cost.

All snapshot constructors use this same graph validation when their supplied
metadata names an index. Attribution captures the path-state descriptor and
graph identity, batches path prefixes, and fetches only required authenticated
pages. Verified page caching is bounded and private to that captured index;
every invocation wraps the same origin store with its current operation's
read admission. The cache retains no operation admission or cancellation token.
Descriptor/page reads obey aggregate request/byte admission, while entry, depth,
logical-object and response limits also apply to warm queries. Required missing
pages fail as corruption rather than becoming indexing readiness or path misses.
A cancelled waiter can abandon shared descriptor initialization; a successful
initializer retains only immutable metadata, so later operations remain usable.
A corrupt declared path index, or a missing graph needed to interpret it,
returns `Corrupt(PathState)` instead of fabricating attribution. A journal
overlay that changes the Git validation digest discards the base index pointers.
Absent or superseded indexes cause no index-origin reads. Graph opening obeys
request/byte budgets, the operation deadline, caller cancellation and runtime
shutdown. This reader contract does not publish or discover capsule browse
indexes; the maintenance owner must first bind them to the captured v2 state.

First-parent history and blame of a path go from one change to the next. With path state
they [read ahead](src/snapshot/path_changes.rs): they look up the next 8 changes, then 64,
then up to 256, and fetch the commits, trees and versions of all of them together. Each
such wave waits for storage once for the commits, once per directory level and once for
the versions, plus any delta bases that lie apart.

- A wave aims at a sixteenth of the object cache and of the remaining budget. A history
  page looks up no more changes than it can show. If the changes of a wave took many
  requests, the next wave is shorter, so that it takes about 256 of them.
- A wave can need more than it aims at, because older versions can be far larger than the
  current one. It ends before it takes more than a quarter of the remaining requests and
  bytes, or inflates more than a sixteenth of the memory that all reads share.
- Four waves of a process fetch at once, and others wait for their turn. A fetch fails if
  it does not find its memory, so all pages together leave most of it alone.
- Reads ahead count as requests and bytes. The walk still verifies and charges each object
  that it uses, so logical limits and blame results are the same as without them.
- A failed read ahead does not fail the walk, but nothing more is read ahead in it. The
  walk meets the error itself if it gets to that object. What a failed wave took stays
  charged, so a walk that needs over three quarters of its budget can run out of it.
- Without an object cache, nothing is read ahead.

When a server attaches [local copies](../crab-storage/docs/transport.md#keep-copies-on-the-local-disk)
to its store, the first use of path state loads its files, the object index and the packs
of a small repository there in the background.

`walk_root_entry_commits` attributes listed root entries without path state. It
reads first-parent waves of up to 256 graph-selected commits, confirms every raw
parent link, and batch-reads each wave's root trees. Only pending entries are
compared; a directory recurses until a file difference decides it. Rows follow
path-state semantics, including the parentless-commit fallback. It returns
`None` without a graph, or when a directory without files reappears: only path
state keeps that reset history. Operation limits bound the walk.

`with_commit_graph` attaches a newly durable graph to an immutable copy of a
pinned handle. It keeps authenticated pack lookup sources and runtime identity;
it clears old path attribution because graph ordinals may differ. Graph loading
selects known commit roots from the validated graph and supplied snapshot,
without requiring pack reads during opening. Unresolved tags use verified raw
peeling, so tags to trees or blobs do not disable commit acceleration. Root validation, graph
origin reads and reachability allocation share one operation budget. Standard
opening retains its aggregate handshake budget.

### Diagnostics and deployment

Each operation emits one structured span with only its bounded operation kind,
process-local correlation ID, outcome, and safe error category. Raw OIDs,
paths, content, provider endpoints, storage prefixes, and credentials are not
trace or metric fields. Integrity incidents use the same safe correlation ID
without formatting the source error into normal logs.

Deploy latency-sensitive services in the same region as the object store. A
local RustFS run proves protocol behavior and correctness, not production cloud
latency; cold/warm request counts, bytes, CPU, memory, and tail latency still
need measurement against a representative large repository.

Point reads and bulk traversal have different cost shapes. A deep path has one
dependent tree lookup per component on a cold runtime. Without path state, history
and blame can perform many small random reads, while an uncached archive may read
every tree and blob. Services should reserve separate admission for these expensive
operations and should not infer archive or blame latency from root-listing
latency.

Resolving a full commit ID uses the validated complete split graph to prove
reachability without object-store reads. When that acceleration is unavailable,
the reader walks verified raw commits breadth-first from the pinned refs, checking
nearby merge parents before older ancestry on either branch. That fallback remains
bounded by the operation's history and object budgets.

The graph computes one reachability map for the handle's pinned commit roots.
Full-OID resolution then performs an ordinal lookup, including exclusion of
retained commits outside those roots. Construction visits each graph edge once
on an admitted blocking worker and charges one byte per graph ordinal before
allocation. Queries against another explicit root set retain their own traversal;
the pinned proof cannot confer visibility from unrelated refs.

## Live qualification

### Command-line qualification

`qualify_remote` measures isolated capsule-v2 opening, ref resolution, commit,
directory, blob, point/batch object, history, attribution and blame queries. Each
workload gets a fresh runtime and runs cold/warm with opening reported separately:

```console
CARGO_TARGET_DIR=/Volumes/Workspace/crabbuild-target/crab-remote-qualification \
  cargo run -p crab-remote --features publication --release --example qualify_remote -- \
  <bucket> <repository-prefix> <text-path> [operation|all|build-indexes]
```

Use a unique target directory for your checkout on the mounted workspace volume.
`build-indexes` explicitly runs state-fenced background maintenance; normal
queries only consume published indexes and require attribution readiness.
The JSONL measurements include backend operation outcomes/consumed bytes,
locator-internal reads and graph/path-state decode counts. Backend invocations
are distinct from provider HTTP retries; the scaling harness meters HTTP and
process CPU/peak RSS separately. Oracle records verify Git content hashes and
complete supported blame origins. Archive qualification remains in
`qualify_browse`. See the [delivery and measurement contract](../../crab/docs/architecture/indexed-remote-reads.md).

## Browsing correctness against a real repository

`qualify_browse` emits JSONL evidence using only the remote storage API. It
paginates 1,000 first-parent commits and the complete HEAD tree, checks every directory entry attribution and selected file history/blame, reads 128
spread-out blob paths twice, and streams every HEAD blob through an independent
Git SHA-1 calculation. Paths and commit messages are emitted as byte arrays.
The run succeeds only when a final `complete` record is emitted.

A fresh push can precede object-catalog publication.
Run the explicit `qualify_remote ... build-indexes` operation after publishing
the capsule fixture to construct complete browse indexes. The direct reader
does not perform this write-side work; incomplete attribution remains indexing. See [metadata ownership](../../crab/docs/guides/metadb.md).

Run the built example from an empty directory with the local RustFS environment
configured as described in the [local development guide](../../crab/docs/guides/local-dev-rustfs.md):

```console
/path/to/qualify_browse <bucket> <repository-prefix> <text-path> > browse.jsonl
python3 crab/scripts/e2e/verify_remote_browse.py \
  /path/to/read-only/source-repository browse.jsonl --output report.json
```

The verifier expects the fixture to publish the source revision as `refs/heads/main`
with no other refs (`--revision` selects the source revision; default `HEAD`).
It compares every tree path, mode, and object ID, commit metadata and parent
order, sampled blob sizes, and all streamed content hashes
against native Git. Only the separate verifier accesses the source checkout;
the reader neither runs Git nor creates an object database. The explicit larger
archive budgets belong to this qualification workload, not service defaults.
This proves the uploaded HEAD snapshot and sampled history, not every historical
blob, every API, or production performance.

## Content representations

`read_blob` returns the exact Git blob representation. It classifies ordinary
Git blobs, Crab pointers, and Git LFS pointers but never materializes pointer
targets. Logical Crab content belongs to `crab-read`; verified LFS content
belongs to `crab-lfs`. Service composition decides whether those representations
are enabled.

Metadata and small pointer reads reuse the same identity/generation-scoped
object cache and verify its complete Git hash before returning. Metadata can
report a cached object's size above the caller's decoded-body limit without
reconstruction; pointer-body reads retain their existing size ceiling. A cold
metadata miss still verifies the selected encoded entries and delta sizes.

An unborn default branch does not imply an empty repository: `RepositoryRefs.head`
is `None` and `unborn_head` carries the symbolic branch name even when tags or other
branches exist. Explicit ref reads still resolve normally; a missing HEAD does not
silently resolve to another ref. Call `RepositoryRefs::is_empty()` to test whether
there are any refs.
