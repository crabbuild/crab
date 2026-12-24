# Capsule roots and catalogs

A branch update can change what readers see without rewriting every
branch. The root points to shared history. Ref heads select newer changes.

```text
Checkpoint         main → A       docs → A
New run            main → B
Captured result    main → B       docs → A
```

If the same transaction updates both refs, checkpoint history may retain
it in two runs. Recovery keeps both runs and counts the transaction once.
See [root validation](../src/capsule_protocol/root.rs) and
[ref capture tests](../src/capsule_protocol/store_ref_capture_tests.rs).

## Bound a full decode

- Storage can transfer a large seed capsule in concurrent ranges. Full
  decoding still holds the whole body and checks every pointer commitment.
- Complete runs, run controls, checkpoints and selected bulk visibility
  decodes share four blocking slots per process.
- Cancellation leaves immutable inputs and permits with the workers.
  Workers keep no store, publication fence or lookup session. They perform
  canonical re-encoding and validation off the async executor.

## Upgrade a format-1 root

New native repository roots and pointer catalogs write format **2**. Tagged
format-1 roots, checkpoint catalogs and run catalogs remain readable. Reading
and re-encoding a format-1 root preserves its exact bytes and digest. Ordinary
writers refuse format-1 roots; upgrade explicitly with all writers stopped,
using `crab_remote::checkpoint::upgrade_repository_format`.

The upgrade shares exclusive GC admission and checkpoint/history publication,
installs a fresh ref epoch with one root CAS, and preserves refs and immutable
Git objects. A paused old writer's previous-epoch head cannot become visible
afterward. Retry observes the committed format-2 root; serving never performs
migration or resets data.

## Capture linked ref history

The `CRBROOT2` envelope distinguishes linked format 2 from unpublished
development layouts. The tagged `CRBROOT1` envelope is valid only for format 1.

[Root format 2](../../crab-cli/docs/storage.md#linked-history-in-root-format-2)
keeps the newest run pointers in each committed or prepared state. Once a state
lists three, the next run stores that full page under the ref name in its
authenticated footer. The head records how many older publications precede its
inline pointers. Both states, the grant and the ref identity share one 64 KiB
encoded limit.

| Writer | Run of one publication | Page |
| --- | --- | --- |
| Direct push | A leaf | Every third leaf carries one |
| Crab Server's push log | Up to 64 successive publications of the same refs | The run that follows a full state carries it |
| Crab Server, leaf above 1 MiB | A leaf stored before the log took it | It carries none, so a state can list up to 32 runs until a later run does |

A server's log shows accepted pushes before the origin has them.
`CapsuleRefHead::accepted` builds those heads. They name each publication by its
own leaf, which may only ever be stored inside a run, so they never leave the
log's owner.

A stable capture resolves the activation first. It follows only the visible
state, verifying footer hashes, run identities and transaction order back to
the checkpoint. A checkpoint can split a page. The selected suffix excludes
the checkpointed prefix, including after the next append. Missing pages,
repeated transactions and inconsistent checkpoint positions fail closed.
Resolved pointers stay out of serialized heads and checkpoint caches.

Each page names the one before it, so a ref waits for one read per page. A
capture follows up to 32 refs at once. Refs that move together find their pages
in the same runs, and the capture reads each of these runs once.

GC marks the same physical runs as the captured Git and pointer views.
Each page lives inside its successor run. A checkpoint retains the previous
sources through its immutable history segment before replacing the root by CAS.

## Verify optional run bundles

A linked leaf can carry a Zstandard frame between the capsule body and
admission data. The optional `bundle` entry in the run footer commits to
its offset, length and BLAKE3 digest. Original single-leaf run encoding stays
unchanged when the entry is absent. Expanded records contain a four-byte
big-endian length followed by that many bytes of a complete predecessor run.

The writer selects predecessor hashes through authenticated pages. A cached
footer alone can locate earlier pages but cannot supply a copy. The fetch
reader keys each copy by its computed digest and still resolves the original
pointer, transaction order and visibility. Copies confer no ref authority,
do not enter pack admission and cannot replace the primary run for GC or
maintenance. See [run bundle verification](../src/capsule_protocol/run/bundle.rs).

## Classify literal Git blobs

Format 2 authenticates ordinary pointer-shaped Git blobs by exact SHA-1 OID and
Git byte length. External import/mirror inspects committed root and nested Git
attributes across source history, including macros and overrides. Any occurrence
selected by `filter=crab` refuses literal classification.

One OID has one meaning within an authenticated capture; retained literal rows
survive ref deletion and checkpointing. Metadata-aware merges and logical
restore refuse a counterpart-visible OID without matching exact literal
evidence, including prior symlink-only use. This conservative boundary preserves
both captures without inferring intent from physical pack presence.

Reusing an authenticated literal as managed content fails before publication.
Native pointers without attributes remain managed when catalog-backed; missing
native or LFS payloads never become ordinary content.

## Match version numbers to objects

| Object | Write version | Read versions |
| --- | --- | --- |
| Root envelope | 2 (`CRBROOT2`) | 1 (`CRBROOT1`) and 2 (`CRBROOT2`) |
| Pointer catalog (`CRBCAT01`) | 2 | 1 and 2 |
| Run catalog directories | 2 | Tagged 1 and current 2 |
| Capsules (`CRBCAPS1`), checkpoints (`CRBCKP01`) and runs (`CRBRUN01`) | 1 | 1 |
| Transactions, ref heads, history, admission and visibility | 1 | 1 |
| Browse readiness, retention, path-state and paged graphs | 1 | 1 |

Crab Server's push log writes three things that release v2.0.0-alpha.2 refuses,
under the same version numbers: a run of several publications in a ref head, a
head above 4 KiB, and evidence that [borrows a closure](visibility.md#start-from-another-refs-closure).
Everything that this release wrote stays readable.

Mixed old checkpoints and new deltas retain native closure and literal evidence.
Old readers refuse root version 2. Unknown versions, relabeled data and
malformed or noncanonical layouts fail closed. Protocol v2, the `v2/` namespace
and product versions remain independent of these serialized schema versions.

No bucket reset is required for this upgrade; collectors retain captured-reader
dependencies.

## Record a read capture

`store_read_capture` records a view's checkpoint, exact run pointers and
selected catalog-member ranks in private immutable pages. It uses the same
captured `PointerCatalogLookup` without loading catalog bodies or payloads. The
paired `RetainedReadCapture` authenticates the complete page chain for
repository GC and replays only selected logical members for shared-payload GC.

Physical run order never replaces captured file precedence. A descriptor is a
lifetime root, not visibility authority; callers must register and maintain its
conditional claim before admitting reads.

Run construction reuses verified immutable capsule descriptors. Compaction checks
byte-for-byte equality when moving capsules into its new buffer, releases the old
buffers, and hashes the completed run once. Downloaded runs still pass full capsule,
section, pooled index, catalog, and admission verification; the wire format is unchanged.

## Publish advisory chunk hints

`capsule_protocol::CapsuleChunkIndex` reads paged global advisory chunk heads
and exact placement IDs without opening the released manifest receipt database.
`write_capsule_chunk_candidates` publishes packed immutable sorted runs after
ref visibility, under caller-held global GC writer admission. Unchanged rows are
omitted from new runs. Size-tiered compaction uploads only the final merged run
before one root CAS.

Per-row publication sequences preserve head precedence across mixed-size
compaction and CAS retries; exact placement identities and source anchors remain
immutable. Publication retries retain bounded page caches for unchanged run
descriptors; replacing a tier's run resets its cache and page-admission identity
together. Authenticated blocked Bloom pages skip absent keys without opening
unrelated record pages.

Missing or corrupt filter pages are errors, never negative hints. Readers need
no write grant and retain aggregate read/materialization bounds. Hints still
require current source-catalog and canonical-origin proof.
`CapsuleChunkIndex::objects` verifies every live run, its pages, and its filter
contents before GC; hints do not become authoritative payload roots.

## Read the hint root

The version-1 hint root contains packed immutable runs and their publication
sequence. Prior experimental paged/packed roots are unsupported. There is no
`doctor --migrate-chunk-index` command or runtime fallback. Fresh repositories
publish only the canonical packed layout; exact placement identities and source
anchors retain their integrity checks.

## Resolve pointer catalogs

Pointer catalogs keep shard/xorb payloads
external while authenticating their identities and reconstruction closure.
Readers that already loaded and verified a root use
`load_pointer_catalog_from_root`; this preserves the same catalog validation
without issuing a second mutable-root request.

Catalog readers resolve only ref heads in that root's authority epoch, before
loading multi-ref activation records. Restore can leave retired heads in storage;
their checkpoint positions and dependencies must not enter the restored catalog.
Current-epoch activation and checkpoint-chain errors still fail closed.

`capture_ref_heads` and `resolve_referenced_activations` own that stable capture
for metadata and read orchestration. Transactionless heads must match the
compacted root; selected-ref capture reuses the same activation validator while
keeping its targeted ETag probes. Contended full-inventory retries use capped
Tokio timer backoff, retaining the same attempt bound and complete stability
checks.

Selected-ref reads probe only their target keys, so unrelated branch updates do
not widen that retry window. Current-state catalog lookups reuse that owner
together with the shared control-selection and visibility machinery; full
maintenance materialization remains explicit.

## Discover heads for a push

`load_ref_heads_for_push` performs one inventory for write-only discovery. It
returns individually observed heads, not a stable reader snapshot. Callers
resolve fresh activation records; publication re-reads edited heads, validates
expected old OIDs and uses conditional writes. Unrelated ref movement therefore
does not restart push discovery. Fetch and other reads retain stable captures.

A service store with verified read retention can reuse small ref-head bodies
across captures, including before the first checkpoint. Each listed key must
match the retained GET's size and all listed provider tokens, including a strong
ETag or non-null version. Hits recheck read authority, canonical head encoding
and the ref-name key.

The scope binds the repository and restore epoch. A warm stable capture still
lists twice and resolves activations each time. Push discovery keeps its single
inventory. Bounded diagnostics and edited-head CAS reads always bypass this
retention.

## Reuse checkpoint receipts

Checkpoint format 1 (`CRBCKP01`) includes an optional authenticated ref-head
cache inside the existing checkpoint body. `capture_ref_head_snapshot` retains
the exact committed/prepared heads and provider tokens for complete-view owners;
the `capture_ref_heads` tuple API shares the same capture loop.

Cache encoding admits at most 16,384 heads and 8 MiB of canonical JSON, stored
as one gzip member with separate 8 MiB encoded and decoded limits. Decoding
verifies the checksum and complete member, rejects trailing data and additional
members, then validates canonical records.

Publication omits the cache when it would exceed the caller's aggregate metadata
budget. Root pointers and footers bind the same contiguous range and hash. No
separate object namespace or GC root is introduced; physical maintenance retains
the captured receipts.

Writers require at least two identified heads: caching one head cannot save a
request and would add a read after that head changes.

Reuse requires the same resolved transport, ref prefix, repository and epoch,
and fresh matching strong ETags or non-null versions. Stable reader captures
also verify before/after LISTs; write-only discovery does not establish a
snapshot. Scoped read/staging routes without prefix-wide target proof disable
reuse. Activations are always read afresh, including for unchanged prepared
heads.

Selected missing/corrupt cache bytes remain errors. Restore filters retired
heads before activation resolution. All experimental checkpoint formats are
unsupported. Full team-scale performance and lifecycle qualification of the new
version-1 baseline remain pending; old-format receipts do not qualify it.

## Coalesce visibility reads

Catalog capture coalesces single-ref visibility bodies up to 16 KiB, excluding
payloads and duplicate descriptor bytes. Larger edits retain selected-page reads
instead of transferring unrelated changes for every captured tip. The existing
aggregate control-byte bound admits read-ahead before I/O. Paged readers still
validate every selected page and ref transition. Compacted histories keep
selected-member paging.

Catalog capture fetches mandatory scalar and new-tip point proofs in bounded
concurrent waves for both leaves and selected compacted members. Ordered
reconciliation still validates prior closures, removed objects and resulting tip
membership. Unselected members and payloads remain cold. This changes neither
catalog precedence nor GC authority.

Git snapshot reconciliation groups tip reads for a shared visibility body on a
publication leaf with at least 16 live refs. The body must fit both 8 MiB and
three 8 KiB leaves per ref. The first missing proof reads that range once for
the scan.

Each selected page still passes the usual hash, admission and membership checks.
The scan releases its buffer before later point lookups. Sparse, compacted and
catalog reads keep their own paging. Ref-head capture and publication are
unchanged.

## Cache immutable run controls

Service stores with a `VerifiedReadCache` let later captures reuse run controls,
trailers, catalog and visibility sections, checkpoint ref-head caches and pages
that an earlier capture verified. Exact, grouped and read-ahead transfers retain
each page separately, so a later wave with different groups still reuses them.
Every reuse repeats the page or section hash check.

Prefetched control bodies stay private to their capture; the control suffix they
came from is retained whole.

Shared and multi-ref capsule visibility uses 8 KiB leaves and 32 KiB
directories. Non-shared singleton visibility uses 4 KiB leaves/directories and
at most 4 KiB of authenticated inline routing roots per direction. These are
canonical layouts of one version-1 schema, selected from the data rather than
version switches.

Full decoding rebuilds that layout and rejects noncanonical geometry. Page
hashes, scalar bindings, set membership and complete canonical reconstruction
remain required.

## Locate packs within a run

Run controls retain each capsule's own pack directory in capsule-relative
coordinates. The run directory keeps physical transport coordinates separately.
Logical capsule equality compares authenticated visibility section identities
and page roots rather than cache state or transport origin.

Identical shared capsules can therefore appear in differently compacted ref
frontiers without inflating pack counts or appearing to conflict; differing
payload commitments remain rejected.

## Merge catalog roots

Checkpoint format 1 commits to a small catalog descriptor and immutable
content-addressed pages under `v2/catalogs/<partition>/<hash>`. Descriptor
version 2 (`CRBCAT01`) authenticates the roots of file bindings, shards, xorbs,
reverse chunk placements and immutable literal-blob evidence. Tagged descriptor
version 1 reads as an empty literal set.

Internal directories and nested recipes use independent pages (`CRABOP01`);
unchanged subtrees retain their identities across checkpoint publication. New
pages and the descriptor are verified before checkpoint/history writes and root
CAS. Ref-only publication and physical repacking reuse the existing commitment
without catalog object I/O.

`load_pointer_catalog_and_visibility_from_root` returns literal/dependency
lookup and reconciled Git visibility from one immutable control capture.
`VisibilityReconciliation::contains_any` batches exact OID queries over current
ref closures; deleted refs and physical dictionary entries grant no membership.
The caller retains captured sources against GC and owns cancellation. Output
admission and individual paged queries preserve metadata byte bounds.

A catalog delta resolves its selected dependency closure and rewrites affected
paths, preserving ordered file bindings and immutable descriptor conflicts.

`merge_checkpoint_catalogs` unions durable roots without retaining logical
recipe maps. Complete input proofs and merge batches share one encoded-page
budget. It retains newer file bindings, checks immutable descriptors and file
sizes, chooses canonical reverse placements, and verifies immutable writes.

Callers hold GC admission through publication and separately prove external
payloads and final file bytes. Unchanged subtrees retain their identities.

[Back to `crab-metadata`](../README.md)
