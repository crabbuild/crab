# Checkpoint publication and maintenance

[Back to crab-remote](../README.md)

`checkpoint::prepare_capsule_catalog_from_view` prepares durable catalog pages
without making a checkpoint visible. Checkpoint publication and historical
restore use this same captured-delta folding owner under caller-held GC admission.
Ref-only preparation retains the existing root without catalog I/O.

`publish_capsule_checkpoint_with_catalog_root_from_view` consumes that prepared
root through the same publication owner, avoiding duplicate delta preparation.

## Upgrade the repository

`checkpoint::upgrade_repository_format` explicitly upgrades a tagged format-1
repository while all serving/direct/coordinated writers are stopped. It uses the
existing exclusive GC fence, authenticated capture and checkpoint/history owner;
one root CAS installs format 2 and a fresh ref epoch.

Unborn repositories use the
same fenced root transition without manufacturing Git history. Existing refs,
Git bytes, visibility and catalog bindings remain intact; stale epoch heads are
ignored. A lost reply can be reconciled or retried without resetting storage.

Ordinary format-1 writes refuse until this operator action completes.

All format-2 roots use [linked refs](../../crab-metadata/docs/roots.md#capture-linked-ref-history).
Normal checkpoint, GC and restore operations preserve the selected format.

## Check the footer budget

`checkpoint` separates metadata-first logical publication from physical pack
maintenance using the layered format only. Foreground admission checkpoints the
authenticated source directory; the hard 64-source or 8 MiB footer limit can
force it to merge packs first.

Member-heavy runs can exhaust footer bytes before the
source-count limit. Every publication path admits the required source metadata
before its root CAS, retaining physical work accounting across consolidation.

When removing the entire singleton tail cannot free enough footer bytes,
footer admission includes that tail with the newest member-heavy run within the
existing 512 MiB suffix budget, avoiding repeated small roll-ups and delta-base
reads.

The footer also names every object that a source needs from another one. Pushes that change
very many files can fill it with these names, and a merge of their packs can keep them all.
If the names take half of the room, the sources that name the most are written again, each
by itself and with full copies of those objects. The footer then has room for later
checkpoints too, and the large packs that hold the objects stay as they are.

## Choose a merge size

Only neighbouring sources merge. A delta's base is in its own source or an
earlier one, and replacing neighbours in place keeps that order for readers.

A view lists the pushes since the last checkpoint by ref and not by time. So a
checkpoint first puts each push behind those that hold its delta bases. Otherwise two
merges could keep only deltas that build on each other, and lose both objects.

Each merge must fit the caller's memory and scratch disk.

| Limit | Largest merge input |
| --- | --- |
| Memory, because publication holds the merged pack twice | Half of `maximum_bytes` |
| Scratch, for the packs, the merged one, and full copies | A quarter of `maximum_scratch_bytes`, after 32 MiB of fixed overhead |

The S3 gateway passes the free space it measured. Crab Server and the CLI do
not measure their disk, so only memory limits their merges.

A small delta can stand for a large object, so the input doesn't tell how much the
objects take that a merge stores in full. They may use what three times the input leaves,
and they need their space twice. If that is too little, a background merge stops and
leaves its packs as they are. A checkpoint that can't do without the merge fails with
`CheckpointError::ScratchLimit`.

Only merges that shrink an oversized footer may exceed these limits, because no
checkpoint can be published without them.

### During a checkpoint

A checkpoint that would list more than 64 sources merges in this order:

1. New pushes merge with each other in groups of up to 512 MiB. Packs from the
   previous checkpoint stay as they are.
2. While more than 64 sources remain, the two neighbours with the least to copy
   merge. Neighbours within four times each other's size go first.

No pack therefore grows with every checkpoint.

### In the background

Each pass merges one group. It first keeps the newest packs in size tiers,
reading up to 512 MiB. When they need no work, it merges older neighbours of
similar size until 32 sources remain. A waiting write then rarely has to copy an
older pack.

### When nothing fits

`CheckpointError::Capacity` means that more than 64 sources remain and no two
neighbours fit one merge. Nothing is published, and a retry fails the same way
until the caller has more scratch or memory.

Stored packs must first exceed about 32 times the merge limit. That is 32 GiB
for a 2 GiB `maximum_bytes` with enough scratch, or about 3 GiB on an empty
512 MiB gateway scratch disk.

## Keep the place of objects that no ref shows

A checkpoint records which pack has each object that any ref ever showed. Do not
drop the entry of an object when its last ref moves on. A push can start while a
branch shows an object, reuse it without packing it again, and commit after a
checkpoint that saw it in no ref. The next checkpoint then needs that entry.

## Decide whether anything is due

A background pass reads the root and the ref heads, which name every pending
run and its size. If too few runs and bytes wait for a checkpoint, the pass
reads the checkpoint's footer and asks which packs it would merge.

It opens the object lists of the checkpoint and the run controls only for work.
So a pass without work costs the same however much the repository holds.

## Pin the published checkpoint

Background owners then pin the published checkpoint and merge its packs without folding
newer per-ref heads. The shared maintenance pass retains the successful root-CAS
receipt and complete checkpoint between phases; it does not reread its own
publication. The metadata owner and HTTP server use this two-phase pass, with
separate CAS and cancellation boundaries.

Cancellation during pack intake returns `CheckpointError::Cancelled`, as do
phase-boundary checks; already-completed logical publication remains visible.

## Repack from the CLI

Explicit CLI repack merges the newest packs into size tiers and checkpoints its
pinned view with one root CAS. If more than 64 sources would remain, it merges
what a checkpoint would. It does not merge older packs to make extra room.

Small frontiers reuse already authenticated capsule bodies; large frontiers retain
bounded control and range reads.

A stale root loses its CAS without changing visible refs or
history. Installation is restricted to the selected sources. Descriptors and
member positions of the other sources remain unchanged, even when a selected
source contains identical pack bytes.

A merge copies compressed entries. It reads objects from the pinned view in two cases
only, in groups that it drops again:

- It stores some objects in full, so that
  [chains of deltas stay short](../../crab-git/docs/receive.md#keep-chains-of-deltas-short)
  and the footer has room to name the others.
- It checks the outside bases that no checkpoint vouches for, and those whose packs
  would take more reads than the merge.

It has 417 MiB of memory for that. If one object doesn't fit with everything that it is
built from, the merge fails, and so does the next one. That can happen to a file of
about 100 MiB that changes often, unless Git LFS or Crab stores it outside of Git.

## Verify replacement metadata

Replacement
kind metadata comes from the authenticated source sidecars retained by the
installer. This avoids reinflating historical objects just to query their kinds;
conflicting kinds fail publication. A merge stores only objects in full that the
repository holds already, so the published object universe stays the same.

If logical publication loses its CAS, maintenance stops without attempting a
physical rewrite of that known-stale root. Already-completed logical work stays
accounted. Physical debt below the logical threshold still runs against its
captured checkpoint, excluding newer ref heads.

## Interpret maintenance counters

Maintenance returns publication status separately from logical pack-body work.
The input count is the deduplicated merge input, not the whole inventory;
the output count is the replacement body submitted to verified immutable
publication, excluding its sidecars and envelope. A losing root CAS retains
both counts. Retrying the same source can repeat this work even when the
immutable output already exists.

These are not transport counters: readback,
retries, external-base resolution, metadata and range overread are separate.

Metadata-only and no-op passes return zero body work. Callers combine logical
and physical outcomes, so merges that the source limit forced are included.

The pinned-view outcome also reports the last inventory published by that pass,
or the input inventory if neither phase published. It deliberately excludes
later ref-head updates instead of rescanning them for CLI statistics.
