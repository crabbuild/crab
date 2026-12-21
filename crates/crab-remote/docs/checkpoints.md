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

`checkpoint::upgrade_linked_refs` reuses the same barrier for the experimental
[standalone format-2 to format-3 transition](../../crab-cli/docs/storage.md#defer-compaction-on-a-standalone-test-remote).
Normal checkpoint, GC and restore operations preserve the selected format.

## Check the footer budget

`checkpoint` separates metadata-first logical publication from physical pack
maintenance using the layered format only. Foreground admission checkpoints the
authenticated source directory; the hard 64-source or 8 MiB footer limit can
force a suffix roll-up.

Member-heavy runs can exhaust footer bytes before the
source-count limit. Every publication path admits the required source metadata
before its root CAS, retaining physical work accounting across consolidation.

When removing the entire singleton tail cannot free enough footer bytes,
footer admission includes that tail with the newest member-heavy run within the
existing 512 MiB suffix budget, avoiding repeated small roll-ups and delta-base
reads.

## Choose a merge size

Other candidates retain minimal footer admission; larger
merges remain background work. Source-count admission uses the compressed-byte
geometric cut to amortize work across later checkpoints. Keeping a fixed
63-source prefix would repeatedly rewrite the growing tail during continuous
writes.

The existing 512 MiB suffix budget still defers a larger geometric
merge in favor of the minimum consolidation required for format admission.

## Pin the published checkpoint

Background owners then pin the published checkpoint for geometric repacking without folding
newer per-ref heads. The shared maintenance pass retains the successful root-CAS
receipt and complete checkpoint between phases; it does not reread its own
publication. The metadata owner and HTTP server use this two-phase pass, with
separate CAS and cancellation boundaries.

Cancellation during pack intake returns `CheckpointError::Cancelled`, as do
phase-boundary checks; already-completed logical publication remains visible.

## Repack from the CLI

Explicit CLI repack consolidates the
selected suffix and checkpoints its pinned view with one root CAS. Small
frontiers reuse already authenticated capsule bodies; large frontiers retain
bounded control and range reads.

A stale root loses its CAS without changing visible refs or
history. Suffix installation is restricted to selected physical sources, and
stable-prefix descriptors and member positions remain unchanged even when the
suffix contains identical pack bytes.

Bases already present in the selected pack inventory remain compressed in
those bodies. Only outside bases and the additional REF bases required by an
overlapping or cyclic alias rewrite are reconstructed from the pinned view.

## Verify replacement metadata

Replacement
kind metadata comes from the authenticated source sidecars retained by the
installer. This avoids reinflating historical objects just to query their kinds;
conflicting kinds fail publication. Temporary external bases never enter the
selected or published object universe.

If logical publication loses its CAS, maintenance stops without attempting a
physical rewrite of that known-stale root. Already-completed logical work stays
accounted. Physical debt below the logical threshold still runs against its
captured checkpoint, excluding newer ref heads.

## Interpret maintenance counters

Maintenance returns publication status separately from logical pack-body work.
The input count is the deduplicated installed suffix, not the whole inventory;
the output count is the replacement body submitted to verified immutable
publication, excluding its sidecars and envelope. A losing root CAS retains
both counts. Retrying the same source can repeat this work even when the
immutable output already exists.

These are not transport counters: readback,
retries, external-base resolution, metadata and range overread are separate.

Metadata-only and no-op passes return zero body work. Callers combine logical
and physical outcomes so a forced source-limit roll-up is not omitted.

The pinned-view outcome also reports the last inventory published by that pass,
or the input inventory if neither phase published. It deliberately excludes
later ref-head updates instead of rescanning them for CLI statistics.
