# Checkpoint and run visibility

Two branches can share a pack without sharing every object. Before reading
an object for a ref, check membership in that ref's history.

```text
Stored objects     A   B   C
main               A   B
experiment         A       C
```

For a request limited to `main`, the location of C cannot establish
permission to read it. A is shared. Follow [captured visibility](../src/capsule_protocol/captured_visibility.rs)
and [its tests](../src/capsule_protocol/captured_visibility_tests.rs)
to see how Crab keeps these decisions separate.

## Checkpoint membership

Layered checkpoint visibility uses authenticated dictionary, ref-closure and
transition pages, shared by readers and recovery. Checkpoint pointers require
explicit format 1 (`CRBCKP01`); missing and unsupported formats are rejected.

Footer roots bind the visibility section, retained-object count and ordered
source-catalog digest. `LayeredVisibilityReader` loads only pages needed for
requested ref membership and physical pack-member selection; dictionary
retention never authorizes visibility. Member selection preserves request order
and misses, checks source bounds, and shares the authenticated page cache.

Listing what some refs hold together reads the pages of their closures and of the
dictionary, in ranges of up to 1 MiB. Its cost grows with the listed objects and
not with the number of other refs. The listing proves the object count of each
closure that it reads.

Loaded source/member positions are checked against checkpoint-owned sources,
before newer frontier sources are appended. Explicit bulk materialization
verifies the complete section hash and canonical encoding against captured
roots.

### Replay paged controls

Paged control replay retains captured ref layers and reads selected membership
pages. It keeps ref ordering, prior closures, removals and new-tip checks
without scanning unrelated additions to maintain a temporary global dictionary.
Complete visibility materialization owns dictionary union and its existing
object limit. Retained dictionary presence never supplies visibility for a new
ref.

Absolute and shared-ordinal delta formats use this same paged owner; shared
dictionaries are not materialized merely to account for unrelated additions.
Both formats admit logical lookup output before allocation, including repeated
OIDs that collapse to one authenticated page key.

### Start from another ref's closure

Evidence names the tip whose closure it changes. A new branch then stores only
how it differs from the branch it starts from.

| Evidence | `old_oid` | `borrows` |
| --- | --- | --- |
| Every object of the new closure | Old tip of the ref, if any | Absent |
| Changes to the ref's own closure | Old tip of the ref | Absent |
| Changes to another ref's closure | Tip of that ref | `true` |

A closure belongs to its tip, so readers use the closure of exactly that tip,
also after its ref has moved on. Another ref of the same push can supply it.

Release v2.0.0-alpha.2 would start from any closure that contains the named tip.
It refuses the unknown `borrows` field instead. Evidence without the field keeps
the bytes of that release.

### Read a checkpoint without control sections

Footer-only checkpoints have control offset zero when both optional catalog and
visibility sections are absent. The storage reader accepts that canonical range
while retaining footer-hash, pointer identity, source and size validation.
Full reads, footer-only reads and retained maintenance checkpoints share one
complete pointer-identity comparison, including counts and covered-root binding.

### Bind history to authenticated pointers

History segments retain a checkpoint and the transactions folded into it.
Metadata-only publication may fold zero new transactions: its checkpoint still
owns the complete pack-source closure. Zero-transaction segments retain exact
refs and compacted positions and participate in the same authenticated history
chain; GC must traverse their checkpoint sources even without capsule runs.

Root, history and per-ref head admission share the same pointer validators.
They check the stored checkpoint format and capsule count directly, including
prepared heads and before following history dependencies; rebuilding a pointer
would hide those malformed fields.

Run pointers require explicit control offsets, lengths and footer hashes; the
unshipped offset-discovery shape is rejected. Full and control-only storage
reads validate descriptors before I/O and bind the loaded run to the same
control boundary and footer hash. This does not change the v1 manifest reader.

### Reuse verified controls

An already verified complete run can yield the same authenticated control
view, including detached visibility/catalog sections, from its resident bytes;
consumers need not reread its control suffix. Run clones and derived controls
share the immutable exact admission table without decoding it again. Compaction
owns its merged table and preserves the member ordinals of retained controls.

## Compacted runs and admission

Run compaction preserves exact Git object-to-member admission across ref-only
runs. Their authenticated empty pack directory proves an empty contribution;
a pack-bearing run without admission still prevents a complete merged proof.

`CapsuleRun::compact` consumes ordered runs with a bounded total of at most 512
capsules and encodes/authenticates the final run once. Run level is the
`ceil(log2(count))` size class; the authenticated capsule count remains exact.
Mixed-level carries retain canonical capsule bytes and member ordinals without
encoding discarded intermediate runs; complete capsule verification remains
mandatory.

The native baseline uses `CRBRUN01` with footer version 1 and version-1
root/history/ref-head records. There is no reader fallback.

### Distinguish repeated packs

Runs may contain byte-identical packs from different transactions. Their source
directories retain every physical member and ordinal; identical content is
deduplicated only by readers. Source validation and readers share the same
content comparison, rejecting conflicting range lengths/hashes, sidecars, Git
checksums, object counts or external delta bases without comparing offsets.

`CRBRUN01` compacted runs also concatenate copies of their Git indexes into an
authenticated lookup pool. Original capsules and canonical member ranges stay
unchanged for recovery, installation and repack. Control-only readers derive
pool ranges in member order with the original index hashes; full decoding checks
the pool and every copied index. Leaves do not duplicate indexes.

The run's authenticated control suffix covers its exact member-admission bytes together
with the footer. Complete control loading verifies the entire admission hash
and exact suffix boundary before exposing placement hints.

### Read member counts

Git control loading authenticates the footer and reads member-count pages while keeping the OID
directory cold. Payload bytes and the lookup pool remain outside the
suffix.

Detached large visibility/catalog sections retain their separate bounded
reads. The unshipped `CRBRUN04`/`CRBRUN05`/`CRBRUN06`/`CRBRUN07` formats are
rejected, not read through a compatibility path; readers and writers must cut
over together.

Run footers and admission both use version 1; other versions are rejected. Exact
admission uses authenticated OID-to-member pages and dense per-member count
pages. Their roots are committed by the footer; complete readers verify both
directories and canonical body bytes before exposing admission.

Page kind codes are explicit, so payload-only and storage-enabled producers
share one wire format.

### Inspect complete admission

The layout retains 500-capsule rollups and pooled indexes. Repositories
containing retired runs must be republished into a fresh repository prefix;
no automatic migration is provided.

`load_capsule_run_git_control` preserves complete reference controls and
verifies counts against the pack directory. Publication-leaf control suffixes up
to 64 KiB share one read with their small admission region. Admission trees
remain undecoded; larger regions and compacted histories keep paged opening.

Runs load concurrently, and a Git view reads the edit headers of each run with
it, because ordering the pending transactions needs them. A run of one
publication supplies a section of up to 16 KiB whole. Larger sections stay cold
until selected transitions or membership are requested.

Its paged admission reader returns authenticated misses and preserves request
order and duplicates; cached and fetched pages share one encoded-work budget.

Complete inspection still scans both admission trees. Complete visibility and
catalog decoding and source/ref capture remain separate opening costs.

## Visibility deltas

Visibility delta version 1 uses authenticated ref headers and separate
added/removed OID trees. Ref directories and object sets page their internal
routing. Empty sets have no root; shared immutable sets may reuse pages.
Complete delta decoding checks body identity, both sets, edit invariants and
canonical bytes.

The existing visibility proof byte/ref/object bounds also admit this encoding
and prevent repeated roots from expanding into unbounded logical work during
complete inspection.

Run footers commit each visibility descriptor, and full control readers compare
it against the capsule section. Visibility OID tables are always detached from
the footer. `CapsuleRunControl::visibility_reader` opens authenticated batched
changes for one captured capsule, preserving duplicates and input order. A
missing ref, an unchanged OID and a missing/corrupt page have distinct results.

Replacement edits must admit their new tip; queried OIDs cannot belong to both
change sets. These changes alone never authorize a ref or object want.

### Choose the visibility layout

Single-ref, non-shared visibility uses version 1 with 4 KiB leaf and directory
targets. The authenticated ref header carries directory-root bytes up to 4 KiB
per direction. They pass the same page hash, kind, bounds, ancestry and coverage
decoder before entering the existing bounded cache.

Point queries still admit every root and child, including warm or inline pages.
This pays for the smaller directory fan-out without an additional origin
request.

Shared and multi-ref layouts use 8 KiB leaves and 32 KiB directories in the
same version-1 schema. Complete validation rebuilds the canonical layout;
changing the version or geometry cannot reinterpret authenticated bytes.

The capsule delta's retired JSON shape has no reader or serialization alias;
retired run prefixes require republishing. Released v1 visibility index and
manifest/catalog formats are unchanged.

Git control capture retains explicit
paged evidence; `visibility_delta` returns an error for unloaded data rather
than treating it as absence.

### Share proof blocks

Bulk materialization shares encoded run proof blocks with point readers. Each
section still passes its complete hash, descriptor and canonical-delta checks.
Large ranges reuse a completely warm span; a cold large range uses one transfer
without filling or evicting the point cache.

Point caches give an entry hit since it last reached the eviction front one more
pass, so upper pages shared by every lookup stay warm while single-use pages
leave in arrival order. Read-ahead stays inside the caller's byte ceiling; tight
ceilings select exact ranges, with the same planning rule for cold and warm
caches.

Scalar header reads and actual-set inspection share
the pager's encoded-work admission. Complete materialization verifies the captured
section hash and descriptor and checks canonical delta bytes. A server can keep
readers for a long time, so a reader keeps only a small result. Callers that need the
index of a large checkpoint at the same time share it, and it leaves memory with the
last of them.

Metadata owns shared lazy closure reconciliation for catalog and Git captures. A
many-ref Git control reads its tips' edit evidence concurrently, at most 16 at
once, and checks closures in edit order, so errors keep sequential precedence. A
complete index loads up to 32 sections at once and applies them in order.
Complete metadata capture remains available for maintenance and publication.

Native Xet preparation captures catalog roots directly; shared/protected
publishers keep the lookup from their already authorized captured view.

[Back to `crab-metadata`](../README.md)
