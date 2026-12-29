# Snapshot lookup and pack reads

[Back to crab-remote-git](../README.md)

```text
Pinned snapshot → resolve visible commit → locate object
                                             ↓
                              read pack range → verify object
```

## Pin the Git view

A repository handle pins caller-validated metadata. The ordinary snapshot pins
a reachable commit and its root tree. `snapshot_retained` reads a separate root
only when the caller has independent authority for that exact repository and
commit, such as the source of a completed merge.

This crate does not open a live
stored manifest/ref journal or infer current authority from a locator. Product
callers capture the Capsule view through crab-read and own freshness and remote
retention. Empty captures open, but selecting a snapshot returns `EmptyRepository`.

Call `RepositoryOptions::without_ref_namespace` before opening to omit a
reserved ref and its descendants from symbolic HEAD, ref listings and
ordinary revision resolution. Both indexed and graphless reads use the
filtered roots. The caller still controls retained reads and pack access.

Snapshot constructors retain explicitly supplied commit-graph/path-state indexes
only for their exact materialized Git state. Loading a graph shares the normal
identity, integrity and admission checks; a journal ref change discards stale
base indexes even when its generation is unchanged. Snapshots without indexes
make no additional index requests. Publication of capsule-bound browse indexes
is a separate maintenance responsibility, not part of opening or pushing.

## Resolve physical objects

Captured physical indexes resolve OIDs and both offset and reference delta
bases through authenticated pages. Reference membership searches stay within
the source pack's pages. Snapshot opening checks their state, origin and prefixes;
queries retain storage admission, encoded-work limits and cancellation.

Complete
index misses are definitive. Physical placement never assigns catalog ordinals
or authorizes ref visibility; ordinary unindexed snapshots retain their existing
pack-index inspection path until background readiness is published.

## Reuse pack windows and entries

Physical pack reads retain 4-KiB windows in the shared runtime. Serial delta
dependencies, neighbouring entries and batches inside one embedded pack reuse
encoded bytes an earlier read fetched instead of issuing one range request per
entry.

Their identity includes repository placement and immutable pack content, so
later views of the repository reuse them. Parsed pack indexes follow the same
rule. Captured member bounds, caller byte admission, CRCs and reconstructed object
hashes still apply. Cached bytes are raw input, not an object or visibility
proof. Corrupt entry bytes discard the windows and fail the current read
without retrying origin.

Windows and entries take an eighth of the object-cache byte budget, so the
resident envelope and callers' memory sizing are unchanged. An object cache
without entries or under 32 KiB retains none and reads exactly.

Every origin read up to
a quarter of the window capacity retains its complete windows; one larger entry
cannot displace the windows that concurrent walks share. A single-entry miss
widens to window edges only within its current byte budget, memory admission
and that bound.

A response can read an embedded pack of at most 4 KiB and its immediately
following index in one origin range. The selected object must have one
admitted placement. Both ranges must fit the read and memory budgets.
The reader verifies both BLAKE3 commitments and charges later window hits
separately. Index-only lookups, ambiguous placements and CDN reads keep
their existing ranges.

For exact pack reuse, a unique placement for the first selected object
moves that pack to the front of the search. The full object set and
external bases must still match. A complete cached pack goes through
the same stream checks as an origin download.

Outside a scan, multi-entry batches fetch their planned range exactly on a
miss. A read is served from cache only when every window it touches is
present.

Fetches of one repository send much of the same recent history. Its small
entries lie apart in their packs, so the ranges that hold them read many times
as much. The runtime therefore also retains each entry that a response pack
read, and the next response leaves it out of its ranges. A batch over the bound
of an origin read retains no entries and looks none up, because one large clone
would displace what small fetches share. A retained entry passes the same CRC,
header and delta base checks as one from the origin and costs the caller the same
bytes.

Retained partial windows and joined multi-window hits are copies under
their own reservations, so no window pins a larger read buffer; windows are
evicted on allocation pressure. The same holds for entries. Inline packs and
source ranges spanning multiple members keep their existing paths.

Account opening I/O separately and
publish read-ahead bytes alongside request savings; fewer requests do not imply
zero total I/O.

For directory entries without proven blob sizes, the reader sorts the
selected descriptors by pack offset. A miss can cover adjacent 4 KiB
windows needed by that page, up to the next 64 KiB boundary. An untouched
window or pack change ends the group. Each descriptor still requires
its own CRC check and delta validation. Proven sizes skip that work.

An operation that reads most of a pack can opt into 64 KiB alignment: a dense code
index scan, or a push whose plan follows a long history. Its batches align their
ranges as well, because the next batch wants the neighbours.
Concurrent requests for the same block in a scan share the first fill through
the ordinary 4 KiB window cache. Tight budgets still admit exact reads. The
alignment does not apply to foreground code search or shared delta flights.

## Locate a delta base

Delta reads retain the selected physical representation. OFS bases and in-pack
REF bases resolve inside their source pack. External REF lookup starts with
the snapshot's preferred representation.

If that physical walk cycles or exceeds
the depth bound, a bounded graph search selects an acyclic path through admitted
aliases without changing the requested entry. Point reads, metadata inspection
and batch materialization share this plan; CRC, hash and byte-admission failures
remain terminal.

Captured offset pages retain every physical alias, including
page-only snapshots without pack sidecars. Repacking materializes displaced
dependencies before combining representations, preventing valid source chains
from becoming response-pack cycles.

Lazy pack indexes and reverse indexes can use the selected CDN. Each consumed
slice must match the BLAKE3 digest in the captured descriptor. A coalesced
window needs one authenticated source length to check the edge's Content-Range.

Point reads and coalesced object batches can fetch packed entries from layered
sources with authenticated lengths. The reader verifies each Git object ID
after inflation and any delta reconstruction before returning or caching it.

A failed content check can restart the read at the selected origin within
the same deadline and read budget. An edge denial stops the read, including
when a parallel range returns a recoverable error.

Raw pack passthrough reads
its packed windows from origin.

Capsule graphs retain an immutable paged reader and captured commit roots;
membership reads exact ancestor sets rather than allocating a full reachability
bitmap. A full commit ID matching a verified captured root reuses that visibility
proof without rereading ancestry pages; other IDs still require exact membership.

Graph/OID/parent reads share operation admission and cancellation, including
warm queries. Released manifest graph version 1 retains complete graph validation.
`commits_reachable_from` is asynchronous and uses a metadata-admitted operation
without opening the object-locator database.

Without a commit graph, full commit-ID resolution checks matching ref tips
before traversing other roots. Matching annotated tags still require verified
peeling; non-tip commits retain bounded breadth-first reachability traversal.
