# Inspect and query catalogs

To open one file, start with a [binding lookup](#look-up-a-binding).
For garbage collection or a replica check, inspect the complete capture.
A successful point lookup says nothing about unrelated files.

```text
File hash → catalog binding → shard with reconstruction recipe
                                   ├─ chunk in xorb A
                                   ├─ chunk in xorb B
                                   └─ chunk in xorb A again
```

A **shard** describes how to reconstruct files. A **xorb** stores chunks.
The recipe must keep repeated chunks in order even when a lookup shares
the underlying pages.

## Budget an inspection

| Resource | Limit |
| --- | --- |
| Encoded pages | One byte budget across the checkpoint and all selected runs, including cache hits |
| Expanded recipes and results | Four times the encoded ceiling |
| Live scratch files | Four times the encoded ceiling under the configured temporary directory |
| Decoded cache | Separate resident limit |

[Inspection](../src/capsule_protocol/pointer/inspection/) visits each
authenticated page once. It sorts batches on local disk to check dependencies
and reverse mappings without a separate remote query per row.

Reverse mappings choose the lowest xorb and first occurrence. Shared pages
keep their earliest canonical owner. Inconsistent references fail.

Workers own scratch files through cancellation. Drain them before cleanup
on success or error. Inspection writes no catalog or cache objects.
Explicit full-catalog callers still load the entire catalog into memory.

## Inspect a complete capture

`inspect_pointer_catalog` reduces a complete captured checkpoint and selected
deltas through private spill, resolves file-binding precedence and validates the
final dependency closure before returning `PointerCatalogInspection`. GC collects
shard identities from this owner; replica readiness streams full shard/xorb
descriptors without a joined catalog in memory.

The cursor retains the normalized
run until `finish` drains workers and removes it, preserving the operation's primary
error if cleanup also fails. A cancelled pending read can resume at the same
object.

Complete cardinalities remain bound to the proof even after cursor
consumption; sampled physical checks cannot stand in for these counts. The
cursor also retains the checked encoded-byte total of distinct shard/xorb
bodies. This is metadata accounting; physical verification remains required.

Physical page identities, spill handles and the largest recipe still
consume memory; each packed delta retains its format-bounded decoder. Logical
reduction has a live disk ceiling of sixteen times the admitted catalog limit;
normal lookup and materialization budgets remain unchanged.

## Group descriptors by shard

`PointerCatalogInspection::group_by_shard` consumes the complete verified
capture, including rows already visited by its object cursor. It reorders only
private spill blocks: xorbs first, then each shard and its final file bindings.
The same disk ceiling and cleanup owner apply; the original run retires before
the grouped cursor returns.

Ordinary GC/readiness consumers do not pay this extra reduction.

Fsck consumes bounded file-binding batches while retaining one shard body and its
xorb metadata, rather than a complete file map or a scan of every file per shard.

GC traverses catalog pages from current, historical and retained browse roots.
Protected keys and authenticated closure traversal are tracked separately.

## Share visibility proofs

Complete checkpoint visibility proofs are authenticated once and shared across
immutable checkpoint clones. Building a checkpoint retains its validated proof;
control-only readers keep the visibility body cold. Checkpoint visibility uses
one version-1 page descriptor.

Ordinary checkpoints use direct sets; large repeated memberships use a shared
dictionary, interned bitmap chunks and sparse sets with 4 KiB leaves and 32 KiB
directories. Each ref has its own authenticated root; dictionary retention
grants no ref access. Source/member ordinal chunks require exact coverage and
final-chunk length.

Complete decoding reconstructs the canonical layout, with the same 512 MiB proof
ceiling, source/member bindings and checkpoint CAS. In-memory snapshots retain
sparse closures or bitmaps through ordinal remapping and restoration, instead of
expanding every membership into a separate u32. Ordinary in-memory OID lists
also share immutable storage when cloned; empty lists allocate no shared buffer.

Their JSON arrays and validation rules are unchanged. Binary membership
iteration applies the canonical SHA-1 decoder to exact set members, excluding
unselected dictionary entries.

## Retain checkpoint history

Checkpoint footer history projects its recent suffix from validated ordinals
without rebuilding the complete visibility index. Hints consume only the bytes
remaining after required control metadata within the 8 MiB footer bound. Large
transitions remain complete in authenticated visibility pages; missing hints use
the existing verified Git traversal.

Hints are optional. They save requests for a client that reads the repository
itself. Crab Server opens checkpoints for all of its clients and looks into the
visibility pages, so it writes checkpoints without hints.

A checkpoint can also record how a ref grew before its first recorded push. See
`GitVisibilityIndex::record_earlier_steps`.

Required metadata that cannot fit returns `CheckpointFooterSize` so the
publication owner can consolidate physical sources.

Retained browse record format 1 carries the complete checkpoint pointer and
catalog identity; loading authenticates the footer and rejects omitted or
mismatched catalog/source dependencies.

## Look up a binding

`LayeredCheckpoint::pointer_catalog_lookup` captures these roots;
`PointerCatalogLookup` batches file/chunk/xorb keys through one bounded page
cache and byte budget. Its `dependencies` query selects files plus explicit
shard/xorb identities in one aggregate budget, including complete dependency
closure. Missing candidate identities remain misses; missing referenced
artifacts and conflicting visible descriptors fail. Full inspection remains
an explicit maintenance operation.

`SharedFileIndexLookup::for_pointer_catalog`
accepts captured lookup roots and resolves requested files with their authenticated
shard/xorb closure. Point and batch calls share the page cache and retain the
session read guard through I/O, so close waits for active reads. Missing catalog
pages remain errors rather than reopening the mutable file-index database.

## Bound the session cache

A session caches at most 4,096 verified catalog bindings or authenticated misses,
using the same result-cache owner as canonical shard lookup. Cold queries still
validate the full selected dependency closure before publishing cache entries;
errors are never cached as absence. Cached inputs retain the original admission
charge.

Catalog cache locks cover memory work only, so unrelated warm lookups can finish
while a cold origin read is paused. Retention counts distinct file identities;
duplicate occurrences do not consume additional entries or prevent caching.

The current-state opener also captures authenticated catalog roots and leaves
catalog bodies cold. Explicitly pinned callers pass their existing capture, while
current-state sessions bind once to the first root they open. Catalog and Git
views share stable ref capture, ref-frontier selection, visibility reconciliation
and transaction ordering; neither path invents a separate precedence policy.

Experimental fixtures require a fresh bucket; no fallback reader or automatic
authoritative conversion is provided. Old measurements remain tied to their
original binaries and do not establish current-format performance.

## Share the page budget

Checkpoint and selected run catalog roots share one lookup budget and page
cache. CLI and shared capsule-publication preparation use these captured
queries. Protected receive selects from separately authorized source/filtered
captures. Captured revision, remote-mount and current-state hydration use the
shared paged lookup.

Control capture and selected closure queries are measured separately; complete
opening and history-amplification qualification remain required.

Current-state catalog capture coalesces small single-ref leaf visibility bodies
within the remaining control-intake byte budget. Reads exclude Git/file payloads
and duplicate descriptor bytes; each selected page still authenticates against
its captured roots. Compacted histories and Git views retain selected paging.

Selected leaf scalar proofs load in bounded concurrent waves before ordered
reconciliation, avoiding one serial network round trip per leaf. Compacted
members retain demand paging rather than speculative cache fills.

Ref deletion removes its live visibility closure even when the capsule has no
visibility payload. Retained dictionary objects cannot supply a new ref's base;
complete and paged reconciliation enforce the same deletion boundary. Bulk
visibility-set inspection uses a scan-owned fork of the reader's warm cache and
read-ahead boundaries.

Full scans do not seed long-lived per-ref caches with complete replacement sets;
point lookups keep their existing resident limits.

## External pointer catalogs

External pointer catalogs use `CRBPCP01` authenticated pages. A bounded
descriptor commits file, shard, xorb and reverse-chunk directories; nested shard
closures and ordered xorb chunk lists are paged too. Keys preserve canonical
lowercase Xet hex ordering, including the previous lowest-xorb/first-occurrence
placement rule. Complete inspection verifies the body hash, complete dependency
closure and canonical page layout.

Delta inspection defers base-owned closure to `apply`, which retains later file
bindings at equal size and rejects immutable shard/xorb conflicts.

Full inspection of a captured visible set uses `PointerCatalogAssembly`: binding
order need not be dependency order across independent refs. Rows and immutable
conflicts are checked while collecting deltas, then the complete closure is
checked before returning the catalog. Publication-time `PointerCatalog::apply`
still requires each delta's dependencies to exist in its base.

Encoded catalogs are limited to 2 GiB and descriptors to 4 KiB.
The retired monolithic JSON encoding was absent from all 19 audited release tags
and is rejected.

Shared file lookup uses paged capture for pinned and current-state sessions.
Complete catalog inspection remains explicit; consumer, historical amplification
and lifecycle qualification must not be inferred from the page representation.

## Paged run catalogs and visibility

Run footer version 1 includes the embedded `CRBRCG01` catalog index. Its four
paged key directories retain exact capsule occurrences and group equal immutable
values by a semantic commitment that excludes physical page offsets. Full run
verification rebuilds the index from nested capsules, so re-signed membership
changes cannot invent catalog authority.

Footer-only reads admit the index region and source spans without fetching its
body. Captured run sources feed batched file, shard, xorb and reverse-chunk
lookup through the checkpoint reader's shared cache and aggregate budget. Exact
selected capsule ordering controls file precedence; unselected occurrences
cannot introduce conflicts.

Independent run queries overlap in at most 32 lanes while results retain source
order. Large key sets reduce that concurrency to bound transient vectors. All
lanes share one admission state for encoded pages, object identities and decoded
copies; warm pages consume the same query budget as cold pages.

Admission guards are released before storage I/O, so concurrency does not reset
a source's budget or hold a synchronous lock through an await.

### Elect a checkpoint owner

The captured lookup reports its uncheckpointed logical capsule count. Direct CLI
Xet pushes use that count to elect one foreground checkpoint owner once the
suffix reaches 128 capsules, amortizing the pass across four ordinary per-ref
tiers.

The owner retains GC admission and uses the existing exact-root/ref-position
checkpoint CAS; losing election or failing maintenance cannot revoke the already
committed ref. Protected staging and replicated publication retain their
existing publication owners: a local root CAS cannot certify their new
checkpoint objects.

### Check the current root

Current-state lookup uses `load_current_pointer_catalog_lookup`: it checks the
root again after capture and retries a same-epoch checkpoint replacement, with
32 attempts and capped backoff. Repository/epoch changes fail; missing or
corrupt dependencies under an unchanged root remain errors. CLI planning,
add-time chunk verification, current file lookup and binding diagnosis share
this owner.

`load_pointer_catalog_lookup_from_root` retains explicit snapshot semantics:
checkpointed file precedence must not silently replace the supplied replay base.

### Probe before publication

Publication uses `load_current_publication_catalog`. It captures the same stable
epoch-filtered heads, fresh activations, checkpoint and authenticated run
controls. An advisory file/chunk/xorb probe includes every physical member, so
unselected or checkpointed rows can cause extra hits but cannot hide a selected
value.

Queries share the normal key/page admission; missing or corrupt required pages
are errors, including under warm caches. Absence returns no catalog values or
Git visibility authority. The CLI still verifies recipes, payloads and
independent origin proofs before publication.

Any hit completes ordinary visibility, ref ordering and closure reconciliation
against the same captured sources before returning values. This includes the
final xorb query after residual packing. Probe and authorized query share one
admission state; warm pages do not reset it. Successful reconciliation is shared
by concurrent queries.

Cancellation/error leaves the immutable capture intact and permits another
initialization attempt, with no partially admitted authority. Ordinary readers,
inspection, GC and checkpoint builders retain complete capture. Root replacement
uses the same identity/epoch checks and bounded recapture; this adds no
persisted format or compatibility path.

### Share overlapping memberships

Checkpoint visibility shares heavily overlapping ref memberships long before the
512 MiB format ceiling becomes a concern. More than four memberships per
retained OID, spanning at least two ordinary page bodies, or direct sets past 64
MiB select shared dictionary/bitmap encoding. All checkpoint visibility
descriptors use version 1.

Shared leaves use 4 KiB pages and 32 KiB directories; sparse checkpoints use
ordinary object sets. Complete validation rebuilds the canonical layout selected
by the data.

Nested recipes retain authenticated page references into their original catalog
sections and must match the aggregate's logical-value commitment.

Git controls retain catalog section commitments and captured origins rather
than loading catalog bytes. Full maintenance inspection materializes those
captured sections explicitly. Run footers contain catalog roots, never inline
catalog bodies. This reader wiring is under qualification; it does not establish
the complete history-scaling, lifecycle or 10 GiB acceptance gates.

### Cache compacted runs

Compacted runs also concatenate copies of their visibility sections after the
Git index pool. The footer binds the pool's span and digest; full verification
checks each copy against its original capsule section.

Logical controls share one cache of decoded pages and 64 KiB proof blocks, bounded to 8 MiB and 256
entries per physical run. Read-ahead stays inside the visibility pool, never
crossing Git payloads, and charges the complete fetched blocks on cold and warm
queries. Every requested page still authenticates against its capsule's roots.

Expected-old checks, captured prior closures, canonical transaction ordering and
the distinct-object proof limit remain unchanged. This reduces per-edit network
round trips; logical replay and distinct historical-object growth remain open
qualification gates.

Crab's product version and individual capsule format versions are independent.
Root/catalog version2 retains the explicit tagged version1 read/upgrade boundary
described above. Other retired development encodings remain unsupported; never
relabel existing bytes or select a fallback reader.

[Back to `crab-metadata`](../README.md)
