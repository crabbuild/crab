# Capture a Git view

A **capture** fixes the ref heads and transaction decisions for one operation.
A later push is visible when you open a new capture. Changing how much
detail you load from the current capture keeps the same view.

```mermaid
sequenceDiagram
    participant Reader
    participant View as Capture
    participant Store as Repository
    Reader->>View: Open capture
    View->>Store: Resolve ref heads
    Store-->>View: main points to A
    Reader->>View: activity()
    Note over Store: A push advances main to B
    Reader->>View: git_view()
    View-->>Reader: main still points to A
    Reader->>Store: Open a fresh capture
    Store-->>Reader: main points to B
```

Start with [`CapsuleRepositoryCapture`](../src/capsule_protocol/mod.rs).
For checkpoint publication, a complete metadata view also carries bounded
provider receipts.

## Keep the capture alive

Serialization and gzip compression run on a blocking worker retaining only
immutable snapshot data, so cancellation cannot invalidate its input. Fetch-only
views do not encode a new cache. Physical checkpoint maintenance retains
existing receipts without recapturing mutable refs. Later discovery always
performs fresh inventory and activation checks.

## Bound frontier reads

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

## Resolve historical wants

| Fetch request | Evidence required |
| --- | --- |
| Historical, non-tip object | Complete visibility under the caller's policy |
| Advertised tip already in client haves | No history or remote object read for an empty delta. Missing history cannot prove another base. |
| Follow tags with advertised tags | Complete visibility for the annotated tag closure in classic and protocol v2 |
| Follow tags without advertised tags | Ordinary tip-bound admission |

Concurrency limits apply across per-ref histories. Full views retain admitted
metadata and payloads until the caller releases them.

## Share admission tables

Cloned views share immutable admission tables. Overlapping object-to-pack
memberships merge as sets. The remote reader orders the inventory and
verifies indexes and object bytes separately.

All views derive physical inventory, byte admission and snapshot identity
from authenticated pack-source descriptors. Before the first checkpoint,
a frontier-only control view can retain that inventory without materializing
capsules or hashing pack bodies again.

## Match objects to packs

An exact run-admission miss contributes no pack candidates: replacement closures
can include inherited objects stored in earlier runs or the checkpoint. Their
visibility keys remain present. Runs without exact admission retain their
coarse candidate sets; pack indexes and reconstructed bytes remain verified.

## Open a paged Git reader

`capsule_protocol::open_git_view_from_root` captures complete refs and catalog
lookup roots while keeping catalog bodies, frontier visibility and run OID
admission paged. It validates authenticated member counts and omits
placement-hint dictionaries. CLI reads, HTTP browse/projection and S3 gateway
reads use this view. Physical lookup uses the captured index.

Without that index, checkpoint dictionary pages select the authenticated pack
member before its index is read, keeping unrelated sources cold. Frontier and
physical delta dependencies retain their existing admission paths. Selected
indexes and reconstructed object bytes remain independently verified under the
operation's cancellation and byte budget.

Maintenance and writers requiring exact admission sets continue using the
complete metadata entry point. Opening its Git reader reuses checkpoint member
admission without reading historical pack sidecars. Frontier sidecars retain
opening admission. Selected historical reads still verify indexes, entry CRCs
and reconstructed object IDs; explicit physical-index construction and deep
integrity checks retain complete validation.

Checkpoint visibility, catalog and source/ref enumeration are still eager; total
bounded opening remains unqualified.

## Select ref controls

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

## Reconcile inherited visibility

Paged closure layers preserve
the inherited base when its source ref later moves, and dictionary retention
never supplies visibility for a new ref. Deletion-only capsules remove their
live ref closure even without an OID payload, in both full-body and control reads.

Captured layers query authenticated membership without building a global OID
dictionary. Expected-old links, new-tip membership, complete removal validation
and per-query page-byte admission remain required. Complete `GitVisibilityIndex`
construction owns the distinct-object dictionary limit; bulk readers and
checkpoint writers still enforce it before exposing a complete proof.

Each stored visibility section retains its byte/ref/object bounds and canonical
decoder.

`git_visibility_index` and `candidate_git_visibility` asynchronously materialize
captured controls for bulk inspection. `tip_bound_transitions` requires explicit
ref names and materializes only controls editing those refs, validating each
selected section completely. These methods do not recapture refs or switch origins.

## Pass catalog roots to readers

Metadata owns the stable ref capture, control selection, visibility reconciliation
and transaction ordering used by Git views and current-state catalog lookup.
Current-state file sessions capture their first root once and query selected
file/shard/xorb pages; they do not materialize the complete catalog or open
SlateDB under a v2 root. Full maintenance inspection remains explicit.

Pinned hydration and remote-mount setup pass captured paged catalog roots into
metadata's shared file lookup. A lookup loads only its selected file dependency
closure, preserving the captured publication order and immutable descriptor
checks. It never substitutes a later catalog or mutable file-index session.

## Select local staging

The opt-in `local-staging` feature enables `hydration` and supplies
`PointerReader` for writable mounts. Published files stay on their captured
remote catalog. Files outside that capture can read retained local recipes,
including committed versions not yet pushed. Range reads verify selected chunks
and coverage; full reconstruction also verifies the file hash.

Local recipe corruption remains an error, and staging admission cannot shadow a
file already owned by the captured catalog. This does not recapture catalogs
during refresh; the mount still owns coherent Git/catalog generation transitions
and the lifetime of captured roots.

`PointerReader::pin_file` applies that same source selection for open-file
lifetime. A staged source transfers a recipe pin without retaining staging's
global shared lock; a captured remote source needs no local pin. The caller
retains the returned pin until the open file closes or successfully acquires
native backing.

This local ownership does not retain remote objects against GC.
Cancellation-aware owners use `pin_file_with_cancel`. Chunk, range and complete
reads share cancellable staging admission, queuing behind a clean writer without
blocking the async runtime. Contention never selects a different source.

## Reuse installation candidates

`install_git_packs_with_candidates_from_store` combines a captured view's
origin-backed packs with verified candidate capsules. Candidates participate in
the same pack intake limit and the same search for delta bases, so protected receive can
use a paged view without materializing its catalog. The caller binds each
candidate to the captured root; installation does not grant visibility.

Resident pack-body intake is admitted for the whole batch before publishing
packs or maintenance kind sidecars. Exceeding that limit leaves existing files
intact. Maintenance installation retains each authenticated `.kinds` sidecar
beside its raw pack so checkpointing can preserve kinds without decoding
historical bodies.

The existing candidate-free installer delegates to this implementation and
retains its cold-clone proof and cache behavior.

## Capsule capture and read strategies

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

### Select data for fetch

For an ordinary fetch whose admitted capsule frontier totals at most 128 MiB,
the reader verifies each complete run once and reuses its resident pack and
index bytes. Larger frontiers retain bounded suffix and range reads; stable
checkpoint pack bodies stay cold in either case.

This is a read strategy, not a new format or an authorization shortcut.

Upload-pack graph selection defers content reads for non-root blob leaves only
after visibility admission and pinned locator proof of their resolved kind.
Size-independent filters already admit these leaves without inspecting bytes;
they still consume the operation's logical-object budget. Explicit blob roots,
missing kind proof, and size-dependent filters retain bounded reads.

Deferral changes selection work only: packed-entry verification, response limits, and
native Git installation checks remain mandatory.

### Capture pack identity

`CapsuleRepositoryView::git_snapshot` captures the same canonical pack inventory
and Git identity used by both capsule Git readers. It performs no storage I/O
and does not publish a v1 manifest. Its synthetic ETag covers the root and every
visible per-ref transaction; unchanged root generation is not sufficient for
snapshot equality.

The token is not a provider CAS token. Identical packs in multiple runs appear
once; conflicting metadata for one pack fails closed.

`with_browse_indexes` opt-in attaches only an exact-state derived record without
I/O. Such views require the origin-backed reader; the explicit private-memory
reader cannot resolve external index objects. Ordinary Git readers do not load
the record.

### Use transition hints

Fetch transition hints accept the same authenticated cross-ref closure reuse as
visibility application when creating a new branch; existing refs still require
an exact expected-old match. Hints retain immutable list, sparse or bitmap
memberships without decoding every ref's OIDs.

Both Git transports select the exact have-to-want chain before decoding its
additions and removals; malformed selected OIDs return the original metadata
error. The complete compressed history remains available when wants change
across protocol-v2 negotiation rounds.

For ordinary tip-bound Git negotiation, an exact chain from every advertised
want to a client have is a sufficient cut point. This proof does not establish
that a historical have remains visible, so the wire owner may send `ready`
without ACKing it.

The ordinary authorization, object budget, and complete pack plan still run
before any pack bytes are sent. Unknown, ambiguous, or incomplete chains
continue negotiation.

Publication must recheck Capsule activity against freshly loaded root/ref-head
authority. The removed manifest-ETag API cannot establish this freshness.

### Open the repository reader

`git_repository_from_store` retains the supplied origin before and after the
first checkpoint, so placement checks and derived-index readers share the
real repository store. Uncheckpointed pack-byte admission still precedes opening;
verified bodies already present in complete capsules are reused without another
origin read. Only the explicit `git_repository` embedded-pack helper uses a
private in-memory store.

## Targeted ref capture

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

`open_ref_view_from_root_for_push_discovery` serves Git `list for-push` and
native `--follow-tags` publication. It resolves individually observed,
current-epoch heads through fresh activation records without waiting for a
stable full inventory. It supplies no captured publication tokens: publishers
re-read edited heads and validate expected old OIDs before CAS.

This view cannot authorize fetches or read-only previews; those retain stable
capture APIs.

Layered pack inventory includes both checkpoint sources and newer frontier
sources, counting a repeated physical source only once. Pack counts, bytes,
declared object totals, and visibility identity use the same member inventory.
Concurrent source-range reads own their request descriptors before suspension,
so HTTP and background-maintenance tasks retain Tokio's `Send` contract.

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

[Back to `crab-read`](../README.md)
