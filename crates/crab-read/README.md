# crab-read

`crab-read` is Crab's canonical read and hydration orchestration layer. It
turns a Git/Xet pointer into verified bytes by combining manifest metadata,
replica selection, cache-aware storage, shard coverage checks, and Xet file
reconstruction.

`ShardHydrator::chunk_page` inspects bounded ordered chunk metadata through an
explicit or runtime-bound captured catalog. Pointer hints do not select its
authority. Pages retain repeated occurrences, validate file byte coverage and
expand actual chunk identities without reconstructing payloads.
`PointerReader::chunk_page` uses retained local recipe pages for unpublished
content and the same captured remote owner for published content. Local recipe
inspection leaves published xorb placement unknown.

## Feature boundaries

The default `hydration` feature supplies verified content reconstruction,
cache integration, dependency proofs, and fetch orchestration. Workspace
consumers select it explicitly. Without default features, the crate exposes
capsule metadata capture and Git repository views without the hydration/cache
stack. The SDK's `remote` feature uses that metadata-only path; its `content`
and `write` features enable hydration.

Hydration can carry a caller-registered retained capture. Its read pin follows
the shared Xet client through background source tasks, so cancellation cannot
release remote dependencies while a worker still needs them. Closed or expired
retention rejects new reconstruction, including warm cache hits; provider failures
remain typed errors. `retain_pointer_catalog` registers the catalog and claim
under both GC barriers. Callers supply the authorized native store and keep the
retention session alive through reader teardown.
`acquire_pointer_retention` shares the capture path for issuer-owned leases
that must renew across requests. It returns the exact view digest and native
claim after the same barrier checks. `load_retained_pointer_catalog` holds a read
pin while verifying that the locally opened catalog matches the issuer's digest.

`ArtifactPointer` binds a selected Git pointer's hash and logical size to a
captured catalog. `CapturedArtifact` prepares its retained stream using private
staging for metadata. The caller keeps staging alive until the worker closes the
lookup and releases the transfer.

## Why it exists

Several product surfaces need the same read guarantees: fetch, hydrate, path
views, and the virtual filesystem. They must all reject unauthorized fetch
wants, select a readable replica, fetch every shard term, and verify the final
file hash. Centralizing that path prevents a surface-specific shortcut from
returning incomplete or unverified content.

## Architecture

```text
Git fetch wants
      │ manifest + admission policy
      ▼
fetch admission and hidden-ref filtering
      │
      ▼
replica readiness / routing policy
      │
      ▼
StoreClient + CachingStore
      │ manifest → file index → shard/xorb objects
      ▼
ShardHydrator → Xet reconstruction → whole-file BLAKE3 verification
```

`FetchAdmissionPolicy` defaults to allowing ref tips while rejecting arbitrary
object wants. It can also admit reachable objects and hide configured refs.
Replica selection reports readiness, generations, fallbacks, and routing
choices so callers can distinguish an unavailable replica from a corrupt
object.

Replica readiness requires authenticated Capsule roots and matching captured
views. A manifest-only Crab pack v1 repository cannot supply readiness authority;
there is no legacy manifest/index probe. An initialized empty Capsule repository
remains a valid view. Deep checks verify the external payloads named by its
captured catalog before selecting the replica.

### Captured Git views

`CapsuleRepositoryCapture` retains metadata's ref-head snapshot when changing
read detail. A caller that checks `activity()` and then opens `git_view()`
uses the same verified heads and activation decisions, even if a transaction
commits between those calls. A new capture observes later changes.
Complete metadata views carry bounded provider receipts into
checkpoint publication. Serialization and gzip compression run on a blocking
worker retaining only immutable snapshot data, so cancellation cannot invalidate
its input. Fetch-only views do not encode a new cache. Physical
checkpoint maintenance retains existing receipts without recapturing mutable
refs. Later discovery always performs fresh inventory and activation checks.

Complete and control-only views load at most 32 frontier runs concurrently.
Paged transition materialization uses the same bound and preserves input order.
Fetch callers expand transitions only for the planner's requested visible refs;
unrelated transaction histories stay cold. Protocol-v2 negotiation adds new
wanted refs from the same capture and retains already loaded transitions.
Warm classic and protocol-v2 fetch opening authenticate paged ref headers and
pack-member counts without loading complete visibility, catalogs or placement
dictionaries. Selected transition sets retain complete hash and object-set
verification. Cold streaming and classic installation retain complete member
admission; only maintenance retains small complete run bodies. Repository-wide
ref-head capture remains required by all these views.
Historical non-tip wants require complete visibility under the caller's policy;
their ordinary wire shape does not make them advertised tips.
An advertised tip already present in client haves needs no transition history
to prove an empty delta. Missing history still cannot prove any different base.
Classic follow-tags fetches use complete visibility when tags are advertised,
matching the protocol-v2 policy, and retain annotated-tag object installation.
This limits active work across the union of per-ref histories; full views still
retain their admitted decoded metadata and payloads until the caller releases them.
Captured views share immutable admission tables when cloned. Overlapping
object-to-pack memberships merge as sets; the remote reader separately orders
the selected inventory and verifies its indexes and object bytes.
All view modes derive physical Git inventory, byte admission and snapshot
identity from authenticated pack-source descriptors. A frontier-only control
view therefore retains the same inventory before its first checkpoint without
materializing capsules or hashing their pack bodies again.
An advertised tip already present at the client needs no transition history or
remote object reads. Classic follow-tags requests with advertised tags use
complete visibility to include their tag-object closure; tag-free requests keep
ordinary tip-bound admission.
An exact run-admission miss contributes no pack candidates: replacement closures
can include inherited objects stored in earlier runs or the checkpoint. Their
visibility keys remain present. Runs without exact admission retain their
coarse candidate sets; pack indexes and reconstructed bytes remain verified.

`capsule_protocol::open_git_view_from_root` captures complete refs and catalog
lookup roots while keeping catalog bodies, frontier visibility and run OID
admission paged. It validates
authenticated member counts and omits placement-hint dictionaries. CLI reads,
HTTP browse/projection and S3 gateway reads use this view. Physical lookup uses
the captured index. Without that index, checkpoint dictionary pages select the
authenticated pack member before its index is read, keeping unrelated sources
cold. Frontier and physical delta dependencies retain their existing admission
paths. Selected indexes and reconstructed object bytes remain independently
verified under the operation's cancellation and byte budget.
Maintenance and writers requiring exact admission sets continue using the
complete metadata entry point. Opening its Git reader reuses checkpoint member
admission without reading historical pack sidecars. Frontier sidecars retain
opening admission. Selected historical reads still verify indexes, entry CRCs
and reconstructed object IDs; explicit physical-index construction and deep
integrity checks retain complete validation.
Checkpoint visibility, catalog and source/ref enumeration are still eager;
total bounded opening remains unqualified.

Selected-ref control reads retain only their bounded in-flight names and return
`Send` futures for multithreaded callers. They do not fetch capsule payloads.

Complete metadata and full-capsule views retain the visibility proof produced
by transaction ordering. Checkpoint publication reuses that reconciled proof;
returned indexes remain independent and bound to the captured Git identity.

Maintenance thresholds and activity counts use distinct uncheckpointed
transactions from the captured ref-head positions. Physical runs can retain a
covered prefix; their complete source admission stays unchanged. Foreground
checkpointing checks this logical count before opening bulk metadata and reuses
the same captured authority when the threshold is met.

Full-capsule and control-only views share borrowed visibility readiness/application
checks. Canonical transaction decoding guarantees unique ref names; matched-row
counts reject extra evidence without copying the per-object edit lists.

Full and paged controls use one ref-ordering loop and preserve capsule identity
across compaction origins: logical pack metadata is
capsule-relative, while transport ranges stay on the captured run. Shared
transactions deduplicate without discarding conflicting content evidence.

Paged closure layers preserve
the inherited base when its source ref later moves, and dictionary retention
never supplies visibility for a new ref. Deletion-only capsules remove their
live ref closure even without an OID payload, in both full-body and control reads.

Captured layers query authenticated membership without building a global OID
dictionary. Expected-old links, new-tip membership, complete removal validation
and per-query page-byte admission remain required. Complete
`GitVisibilityIndex` construction owns the distinct-object dictionary limit;
bulk readers and checkpoint writers still enforce it before exposing a complete
proof. Each stored visibility section retains its byte/ref/object bounds and
canonical decoder.

`git_visibility_index` and `candidate_git_visibility` asynchronously materialize
captured controls for bulk inspection. `tip_bound_transitions` requires explicit
ref names and materializes only controls editing those refs, validating each
selected section completely. These methods do not recapture refs or switch origins.

Metadata owns the stable ref capture, control selection, visibility reconciliation
and transaction ordering used by Git views and current-state catalog lookup.
Current-state file sessions capture their first root once and query selected
file/shard/xorb pages; they do not materialize the complete catalog or open
SlateDB under a v2 root. Full maintenance inspection remains explicit.

Pinned hydration and remote-mount setup pass captured paged catalog roots into
metadata's shared file lookup. A lookup loads only its selected file dependency
closure, preserving the captured publication order and immutable descriptor
checks. It never substitutes a later catalog or mutable file-index session.

The opt-in `local-staging` feature enables `hydration` and supplies `PointerReader`
for writable mounts.
Published files stay on their captured remote catalog. Files outside that
capture can read retained local recipes, including committed versions not yet
pushed. Range reads verify selected chunks and coverage; full reconstruction
also verifies the file hash. Local recipe corruption remains an error, and
staging admission cannot shadow a file already owned by the captured catalog.
This does not recapture catalogs during refresh; the mount still owns coherent
Git/catalog generation transitions and the lifetime of captured roots.

`PointerReader::pin_file` applies that same source selection for open-file
lifetime. A staged source transfers a recipe pin without retaining staging's
global shared lock; a captured remote source needs no local pin. The caller
retains the returned pin until the open file closes or successfully acquires
native backing. This local ownership does not retain remote objects against GC.
Cancellation-aware owners use `pin_file_with_cancel`. Chunk, range and complete
reads share cancellable staging admission, queuing behind a clean writer without
blocking the async runtime. Contention never selects a different source.

`install_git_packs_with_candidates_from_store` combines a captured view's
origin-backed packs with verified candidate capsules. Candidates participate
in the same pack intake limit and external-delta ordering, so protected receive
can use a paged view without materializing its catalog. The caller binds each
candidate to the captured root; installation does not grant visibility.
Resident pack-body intake is admitted for the whole batch before publishing
packs or maintenance kind sidecars. Exceeding that limit leaves existing files intact.
Maintenance installation retains each authenticated `.kinds` sidecar beside its
raw pack so checkpointing can preserve kinds without decoding historical bodies.

The existing candidate-free installer delegates to this implementation and
retains its cold-clone proof and cache behavior.

### Reconstruction and range streaming

`ShardHydrator` provides memory, file, and half-open byte-range reconstruction.
Before full-file reconstruction it checks that the pointer's shard terms are
covered; after reconstruction it verifies the requested file hash. A shared
adaptive concurrency controller limits parallel downloads. In-memory outputs
use checked, fallible reservation and cannot grow beyond the declared size;
short or overlong results fail.

This is not configured memory admission:
large representable outputs, caller-retained results, and transient decode
still need resource bounds. Cache capacity is not a whole-read memory bound.

`reconstruct_range_to_writer_with_cancel` streams an exact range into a
caller-provided writer and accepts the caller's cancellation token and lookup
session. It checks range bounds before I/O and verifies chunk integrity and
the exact output length without allocating a range-sized result. The caller
must bound the writer and unblock it on cancellation. The existing in-memory
range API retains its clamping behavior and delegates to this writer path.

`reconstruct_range_stream` owns a one-chunk asynchronous backpressure channel
for protocol adapters that do not need a file-index lookup session. Dropping
the stream cancels pending source work; successful completion still requires
consuming it through EOF, where late source and integrity errors surface.
Range verification does not establish the whole-file BLAKE3 hash.

`ProjectionSession` keeps one retained catalog and hydrator for projections
across files in a bounded operation. Bind each authorized pointer to that
catalog before reading it. Each range verifies chunks and its result length
through EOF and closes its own lookup. The caller holds transfer admission and
private metadata staging until all range workers finish. Independent sessions
can use a common `VerifiedXorbCache` with an authority-specific namespace.
Catalog authorization, retention, and range verification remain part of every
session.

The operation token also reaches download admission, availability checks and
chunk transport. Xet waits for source futures during its final writer join;
these reads must observe cancellation for destination cleanup to finish.

`ReadRuntimeBuilder` attaches the decoded-range cache using the object cache's
resolved root and budget. A zero-byte disk budget leaves that cache unopened.
Unavailable or unsafe cache storage degrades to verified origin reads.

StoreClient reads and fills the decoded-range cache while holding the term's
download permit and reconstruction buffer admission. It caches each requested
range independently and finishes fills before returning decoded bytes. Xet is
not given a cache, so it cannot retain data in detached cache-write tasks.

Store clients of one hydrator share term fetches. Each caller checks the
decoded-range cache, read authority and availability itself, then joins a
running fetch of the same xorb ranges and read mode, or starts one. Waiters
return once that fetch has filled the decoded-range cache. A failed or
cancelled fetch passes to the next waiter, which fetches with its own client.

Reconstructions query their terms in Xet's largest blocks, 8 GB by default, so
a read up to that size is one block. Xet splits a term that crosses a block
boundary, and each part of a whole-xorb read downloads the complete xorb.
Blocks stay within that maximum: a block keeps each downloaded xorb range in
memory until the last of its terms that reads the range is written.

Cache write errors remain best-effort and cannot replace valid origin output.
Cancellation/drop stops pending write attempts. This is not a persistence
promise when caching is unavailable, over budget, or concurrently evicted,
nor an aggregate filesystem-latency bound.

`PointerReader` also accepts a resolved local LFS storage directory. Its LFS
range API uses session-owned verified local sources and the captured
remote runtime only when opening the local object reports absence. Corruption,
configuration and I/O errors remain failures. Extensions requiring smudge are
unsupported. Resolve Git settings outside filesystem callbacks; reads never
spawn Git. Remote reads share reconstruction buffer/download admission and
consume canonical verified streams through EOF. Callers supply an
`LfsReadSession` and drain it after outstanding read futures finish or drop.
The session retains bounded opened files and block proofs only after complete
SHA-256/size verification. Later ranges verify covered blocks; replacement
paths and timestamps cannot authorize cached bytes.

### Errors and output ownership

`ReadError::Reconstruction` retains Xet's failure and the operation's first
terminal read and writer failures. Crab records typed adapter errors before
passing them to Xet, preserving their sources even when Xet reports a secondary
channel error. Recovered hint/cache failures do not become the operation's cause.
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

## Usage

Wrap the origin in the cache adapter, create the repository layout, and reuse
one hydrator for a read session:

```rust
use crab_auth::CloudCredentials;
use crab_auth_store::build_store_from_credentials;
use crab_cache_store::{CacheConfig, CachingStore};
use crab_read::{ReadRuntimeBuilder, ReadStoreLayout};
use crab_types::storage::StorageProviderKind;

async fn example(pointer_bytes: &[u8]) -> Result<(), Box<dyn std::error::Error>> {
    let origin = build_store_from_credentials(
        "bucket",
        CloudCredentials::StaticEnv {
            provider: StorageProviderKind::S3,
        },
    )?;
    let cached = CachingStore::new(origin.clone(), CacheConfig::default())?;
    let layout = ReadStoreLayout::new(origin, "repositories/team/project".to_owned());
    let hydrator = ReadRuntimeBuilder::new(cached, layout, 16).build()?;
    let bytes = hydrator.reconstruct_from_pointer(pointer_bytes).await?;
    println!("read {} bytes", bytes.len());
    Ok(())
}
```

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
successful EOF. Claim loss cancels the producer while it waits for space in
the output queue.

The pointer and metadata remain the source of truth; caches only change where
immutable bytes are fetched from.

Use `reconstruct_to_writer` with a sink for verification or cache warming that
does not need to retain the file. Success verifies actual whole-file hash and
size, but a writer can receive bytes before final verification; consumers must
keep output private until success. Streaming the output does not by itself
bound decoding, downstream retention, or total process memory.

Dropping reconstruction signals child cancellation and closes its owned
buffer/destination even if upstream writer handles remain. This is not a join
of all background work or a latency guarantee for an arbitrary blocking writer.
Size violations are integrity errors; other source failures are preserved
rather than relabeled as short output. Partial-range success checks the exact
clamped length and underlying xorb/chunk integrity, not the whole-file hash.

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

Term batches reuse metadata's `SharedFileIndexLookup`, the same session
owner used by hydration. Each batch binds the handle to its origin and
repository prefix, retaining scoped read behavior. Close works even if unused
clones remain.

Cancellation stops admission and drains workers before closing the shared
file-index lookup session. Workers waiting for a concurrency permit observe the
cancellation token; already admitted metadata reads finish before cleanup.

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

### Replica readiness

Replica readiness compares the exact authenticated capsule view and completes
catalog conflict/dependency validation before checking any payload. It owns a
`PointerCatalogInspection` cursor and verifies one shard/xorb descriptor at a time.
Full probes validate every cataloged body; sampled probes preserve canonical
shard-before-xorb order and stop at their existing limit. The complete metadata
proof is required even for a zero-object sample.

Every returned path finishes the
cursor, including missing bodies, errors and early sample limits; abandonment
retains local cleanup behind blocking workers.

Large-body hashing and parsing run outside the async executor; worker failures
remain typed as `ReadError::ReadinessTask`. Streamed recipes move into that worker;
already-built publication catalogs clone borrowed recipes only at the worker
boundary. Both inputs share the physical body verifiers.

Product caches may skip
repeated immutable-body validation, but must recheck the replica's authenticated
view digest before selection; a sampled probe does not publish full-readiness
cache state.

## Boundaries

Dependency preflight consumes `crab-git`'s validated pointer contracts and
delegates LFS integrity to `crab-lfs`; both are lower-level dependencies. Server
authentication, authorization, writer coordination and publication remain with
their composing owners.

`dependency_proof::verify_dependencies` consumes the pointer list produced by
`crab-git::receive_plan::validate`. It binds Crab shard selection to the same
captured repository snapshot, then verifies Crab and LFS payloads at origin.

It checks count, individual size, conflicting declarations and total unique
file bytes before I/O; duplicate content is verified once. The batch deadline
covers selection, admission waits and content verification. Its successful body
traffic is bounded by the lookup budget plus pointer count times the per-content
read limit, excluding transport retries.

Pass an origin-only layout. LFS verification ignores receipts and replica
fallback; extension transforms stay with the client, as the primary OID/size
identify the stored bytes. Verification writes no durable evidence and is not
publication authority. A publisher must hold GC fences and recheck the exact
base before exposing refs. Native HTTP receive/publication remains unfinished.

Complete capsule and strict source verification reads use storage's bounded
immutable materialization path. Large bodies download in concurrent ranges,
while full-body hash and source/member commitments remain mandatory. The
returned body remains resident; this does not bound total clone memory.

### Capsule capture and read strategies

`capsule_protocol::open_view` loads the v2 checkpoint root, double-collects
complete per-ref-head object metadata around concurrent head reads, and retries
a changing snapshot. It resolves each activation record still referenced by a
prepared head exactly once; committed selects all prepared states for that
activation, while preparing or aborted selects every predecessor.

It then loads the checkpoint and reachable capsule runs with caller-supplied individual and
aggregate byte limits. Exact size, provider version, BLAKE3 identity,
transaction identity, base-root binding, and materialized refs are verified
before the view is returned. Git clone/fetch, pointer catalog lookup, checkout,
and hydration consume this same view.

Checkpoints use the layered source directory exclusively. Ordinary fetch uses
`open_view_from_root_with_layered_control` to keep catalog and visibility bodies
cold; `open_view_from_root_with_control` loads those bodies before the first
checkpoint for consumers that need embedded pack bytes. These entry points differ in read
requirements, not storage-format compatibility.

`open_view_from_root_with_metadata` captures the complete visibility and pointer
catalog controls while leaving Git pack bodies cold, including before the first
checkpoint. Background index builders use this complete path; browsing uses the
Git view with the origin-backed Git reader. Metadata capture still verifies transaction ordering,
activations and exact resulting refs; it is not footer-only fetch admission.

Pack installation from metadata views also requires the origin layout and consumes
authenticated source ranges. The embedded-pack reader and candidate installers
retain complete body views. Control directories and ref capture remain separate
indexing work; this change does not make their historical decoding constant-cost.

For an ordinary fetch whose admitted capsule frontier totals at most 128 MiB,
the reader verifies each complete run once and reuses its resident pack and
index bytes. Larger frontiers retain bounded suffix and range reads; stable
checkpoint pack bodies stay cold in either case. This is a read strategy, not
a new format or an authorization shortcut.

Upload-pack graph selection defers content reads for non-root blob leaves only
after visibility admission and pinned locator proof of their resolved kind.
Size-independent filters already admit these leaves without inspecting bytes;
they still consume the operation's logical-object budget. Explicit blob roots,
missing kind proof, and size-dependent filters retain bounded reads.

Deferral changes selection work only: packed-entry verification, response limits, and
native Git installation checks remain mandatory.

`CapsuleRepositoryView::git_snapshot` captures the same canonical pack inventory
and Git identity used by both capsule Git readers. It performs no storage I/O
and does not publish a v1 manifest. Its synthetic ETag covers the root and every
visible per-ref transaction; unchanged root generation is not sufficient for
snapshot equality. The token is not a provider CAS token. Identical packs in
multiple runs appear once; conflicting metadata for one pack fails closed.

`with_browse_indexes` opt-in attaches only an exact-state derived record without
I/O. Such views require the origin-backed reader; the explicit private-memory
reader cannot resolve external index objects. Ordinary Git readers do not load
the record.

Fetch transition hints accept the same authenticated cross-ref
closure reuse as visibility application when creating a new branch; existing
refs still require an exact expected-old match.
Hints retain immutable list, sparse or bitmap memberships without decoding every
ref's OIDs. Both Git transports select the exact have-to-want chain before
decoding its additions and removals; malformed selected OIDs return the original
metadata error. The complete compressed history remains available when wants
change across protocol-v2 negotiation rounds.

For ordinary tip-bound Git negotiation, an exact chain from every advertised
want to a client have is a sufficient cut point. This proof does not establish
that a historical have remains visible, so the wire owner may send `ready`
without ACKing it. The ordinary authorization, object budget, and complete
pack plan still run before any pack bytes are sent. Unknown, ambiguous, or
incomplete chains continue negotiation.

Publication must recheck Capsule activity against freshly loaded root/ref-head
authority. The removed manifest-ETag API cannot establish this freshness.

`git_repository_from_store` retains the supplied origin before and after the
first checkpoint, so placement checks and derived-index readers share the
real repository store. Uncheckpointed pack-byte admission still precedes opening;
verified bodies already present in complete capsules are reused without another
origin read. Only the explicit `git_repository` embedded-pack helper uses a
private in-memory store.

### Targeted ref capture

`capsule_protocol::open_ref_view_from_root_for_refs` is the explicit-push
variant. It double-reads only the requested deterministic head keys without
loading checkpoint or capsule payloads, avoiding repository-wide LIST,
unrelated-head GET, and immutable-history GET requests. Its non-selected ref
values are not authoritative; complete advertisement uses
`open_ref_view_from_root`, while Git transfer and cross-ref pointer catalogs
must continue to use `open_view`.

Protected-push admission uses the narrower
`read_visible_refs_from_root_for_refs`, which retains the same stable-head and
atomic-activation checks but returns only requested refs and fetches no capsule
or checkpoint payloads.

`open_ref_view_from_root_for_push_discovery` serves Git `list for-push` and native
`--follow-tags` publication. It resolves individually observed, current-epoch
heads through fresh activation records without waiting for a stable full
inventory. It supplies no captured publication tokens: publishers re-read edited
heads and validate expected old OIDs before CAS. This view cannot authorize
fetches or read-only previews; those retain stable capture APIs.

Layered pack inventory includes both checkpoint sources and newer frontier
sources, counting a repeated physical source only once. Pack counts, bytes,
declared object totals, and visibility identity use the same member inventory.
Concurrent source-range reads own their request descriptors before suspension,
so HTTP and background-maintenance tasks retain Tokio's `Send` contract.

### Pack installation

Captured `CRBRUN01` frontier controls supply contiguous lookup-index ranges for
compacted runs. The shared Git reader still validates each original index hash,
checksum and inventory under its existing request/byte limits. Canonical pack
and sidecar ranges remain authoritative for installation and maintenance; the
lookup pool neither changes visibility nor adds eager stable-source reads.

Exact run-member admission is verified in the same control-suffix read, rather
than fetched separately. The caller's frontier byte admission still bounds the
whole source; combining these already-required bytes does not skip admission.

The layered reader also uses the complete authenticated run-member OID map as
physical placement hints for delta bases absent from visibility additions.
These hints avoid unrelated index scans after cache eviction; they do not
authorize fetch wants or establish client ownership of thin-pack bases.

Cold layered installation stages and authenticates every pack and sidecar
before publishing pack files. Body and sidecar ranges share one pre-I/O byte
budget. Its result reports complete visibility only after the downloaded index
OID union exactly matches the authenticated closure and includes every captured
ref/peeled tip; metadata alone is not installation proof.

Historical, incremental, and maintenance range reads stream selected pack sections
into private files and authenticate every section before installation. Sidecars
remain resident; body memory no longer grows with the total selected pack bytes.
The existing storage stream bounds large-range transfer buffers separately.
Source sizes, exact ranges, complete stream EOF, hashes, and the aggregate intake
budget are still checked. Resident Capsule bodies supplied by a caller retain
that caller's memory cost.

These reads use storage's streaming retry contract: opening a request is
retryable; a body failure after delivery fails the operation, drains private
writes, and permits a fresh caller retry. Large parallel ranges retry their
complete bounded buffers before delivery. They do not use the collected-range
signed-download accelerator. Explicit cancellation drains active workers before
returning. If the installer future is abandoned, its workers retain staging
until they drain; keep Tokio alive and the destination intact through cleanup.

Duplicate pack bodies are installed once, including repeated members in one compacted run. Native
installation and remote object reads use metadata's content comparison to reject
conflicting commitments while retaining authenticated physical member positions.

A newer per-ref frontier disqualifies checkpoint-only
installation; physical packs with extra objects still require caller-owned
connectivity checks. Hidden-ref/filter/shallow selection remains caller policy
and must use the authorized selected-object path rather than copying all packs.

Cold installation can retain native pack bodies through an optional
`CachingStore`. A hit is length/BLAKE3-verified into a private file; the selected
origin still supplies sidecars, and index/locator checks and the complete
visibility proof still precede publication. Cache corruption uses the canonical
origin path; destination I/O failures remain terminal. The same aggregate byte
admission applies before cache or origin I/O. Strict administrative verification
passes no cache. Filtered, shallow, and incremental selected-object paths do not
inherit complete-pack cache admission.

The selected `StoreLayout` owns both paths and origin for these installers;
there is no independent store argument that can disagree with its authority.

Native and incremental installers take the operation token. They cancel source
waits and await local/blocking work before returning, so the caller can release
reader admission and remove staging afterwards. Do not implement cancellation
by dropping the enclosing installer future. This does not add cancellation to
older administrative entry points that do not accept an operation token.

Native installation and maintenance have different pack contracts. Maintenance
preserves authenticated thin source bytes and their identities. Complete native
installation orders source members by their declared base dependencies, rejects
missing or cyclic dependencies, and repairs only thin packs with Git.

Repair must produce exactly the source OIDs plus declared bases before its files are
installed under their repaired content hash. Self-contained sources keep their
original bytes.

Repeated installation verifies existing bodies and sidecars;
corrupt local artifacts are errors, not cache hits. Thin-source installation
does not claim the self-contained cold path's complete-visibility proof.

### Historical and administrative verification

Historical verification uses that native installer directly from its retained
layered checkpoint, without constructing a synthetic current-root snapshot.

Physical maintenance can bind a retained complete checkpoint to its exact
root with `compacted_view_from_checkpoint`. It checks the same pointer identity,
size ceiling, visibility and transition metadata as the stored compacted reader,
rejects footer-only input, and excludes newer ref heads. The stored compacted
reader uses this same constructor after loading its checkpoint.

Strict fsck and recovery share full immutable-source validation, including the
retained capsule-run transaction/base binding. Source/member hashes remain
mandatory. Recovery currently reads complete sources for this strict proof and
reads member ranges again for native installation; this is not a request-minimal
history-verification claim.

`verify_installed_catalog_dependencies` binds an installed Git database and
its authenticated refs directly to one durable catalog root. Historical checks
and restore's final merged catalog use this owner without constructing another
checkpoint footer or materializing recipes. Callers still authenticate and retain
Git sources separately; an immutable catalog root does not authorize Git objects.

Current-view and historical integrity checks share the installed-database
dependency verifier. It validates external catalog bodies, looks up Crab file
identities in canonical Xet MerkleHash encoding, and verifies whole-file bytes
at origin for both Crab and LFS pointers.

Distinct pointer blobs sharing a file
identity reuse its content proof only after every declared size is validated.
Its scan worker drains on cooperative cancellation before the caller may
release the temporary Git database.

Deep metadata diagnosis, rebuild, HTTP adoption and background integrity consume
this same proof after layered installation, without repacking the repository.

Current-view administrative verification also authenticates complete immutable
sources, including framing outside member ranges. It admits the deduplicated
source inventory before the first source read, and bounds source verification
and pack installation separately under the caller's Git byte ceiling. These
strict checks read source bodies and then member ranges; ordinary push/fetch
does not inherit those extra reads.

Token cancellation drains native installation
before releasing its temporary database, as it already does for the Git scan.

Rebuild verifies the reachable Git/Xet/LFS closure before publishing a new
checkpoint or claiming a no-op.

Catalog-read statistics count logical shard/xorb verification reads, separately
from file reconstruction and transport retries.

`verify_catalog_file_recipe` shares the CLI's catalog-selected shard and
origin-reconstruction proof. It ignores pointer shard hints, bounds each shard
by the existing 512 MiB format limit, authenticates the selected recipe, and
uses `verify_origin_recipe` to stream its ordered chunks and prove the final
file hash/size. Reconstruction retains at most one bounded xorb and one decoded
chunk.

This deep administrative check rereads selected shard/xorb bodies after
catalog verification; it is not a foreground-request optimization. Live
historical Xet restoration and the complete qualification matrix remain required.

### Incremental installation

Incremental installation revalidates existing pack, index, and reverse-index
hashes before treating a member as local. An entirely local selection returns
an empty installed-path list with a successful admission proof and makes no
origin reads; it does not attempt to consume absent download windows. Local
corruption remains an error, not a reason to skip verification or silently
replace files.

Cold installation resolves source/member iterator closures before awaiting I/O,
keeping its future usable in spawned server integrity tasks. Checkpoint fixtures
exercise that same task boundary as well as pack bytes and visibility proofs.

### Crate ownership

- [`crab-metadata`](../crab-metadata/README.md) defines manifests, file
  indexes, and shard metadata; this crate consumes them.
- [`crab-cache-store`](../crab-cache-store/README.md) supplies cache-aware
  object access and origin fallback.
- [`crab-xet`](../crab-xet/README.md) owns pointer/chunk/shard mechanics; this
  crate owns the end-to-end read order and verification.
- [`crab-vfs`](../crab-vfs/README.md) and
  [`crab-auth-server`](../crab-auth-server/README.md) are callers, not
  alternate reconstruction implementations.

### Hydrator admission and lookup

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

## Captured capsule catalogs and visibility

Git views capture footer-rooted checkpoint visibility readers and load requested
membership pages separately from retained-object presence. Complete visibility
inspection is an explicit async operation. `CapsuleRepositoryView::pointer_catalog`
is also async: explicit bulk maintenance materializes the complete catalog from
the captured checkpoint. Publication preparation and hydration use selected
lookups; complete fsck streams its catalog proof.

`CapsuleRepositoryView::pointer_catalog_lookup` captures the checkpoint's paged
catalog together with authenticated run roots and exactly the selected
publication-ordered capsule occurrences. File
bindings retain later-wins precedence with equal sizes; selected shard/xorb
identities retain conflict checks across sources. Queries do not read a newer
root.

Checkpoint and run catalog pages stay cold during lookup construction and
share one cache and aggregate query budget. The complete catalog API remains
for explicit maintenance and integrity inspection.

Fetch-only captures lack reconciled logical delta state; both catalog APIs return
`ReadError::IncompleteCatalogView` before I/O rather than treating that state
as an authenticated miss. A complete capture with an empty suffix can still
return a legitimate miss.

Deep `capsule_protocol::verify_reachable_dependencies` streams the complete
captured catalog proof and physical descriptor verification, then resolves
reachable pointer bindings in batches of 64 from those same roots. Catalog
cardinalities come from the completed metadata reduction.

Recovery's assembled replacement catalogs share the Git scan and whole-file/LFS proof in
`capsule_protocol/dependency.rs`; binding source selection does not change the
integrity checks.

Fsck composes its stronger decoded-chunk and cross-recipe proof
with `verify_captured_installed_pointer_bytes`, the same canonical Git scan and
whole-file/LFS byte phase. That API validates selected dependency closures only;
it does not certify unrelated catalog health. Complete fsck must first finish
its full catalog/object proof against the same captured sources.

Historical verification uses `verify_installed_checkpoint_dependencies` after
source authentication, pack installation and ref-visibility validation. It
streams the full checkpoint catalog, resolves reachable file bindings from
that same immutable checkpoint and shares the Git/whole-file/LFS byte proof.
Proof counts include the encoded bytes of distinct verified shard/xorb bodies;
logical recipe occurrences and repeated references do not increase that total.


### Inspect a captured Capsule repository

`cargo run --locked -p crab-read --example inspect_remote -- <bucket> <prefix> <path>...`
opens the native Capsule view, reads selected Git paths with bounded operations,
and drains the owned runtime on success or failure. The example lives with the
capture owner; crab-remote-git no longer provides a live stored-manifest opener.
