# Pointer discovery and checkout

[Back to crab-git](../README.md)

```text
Select a ref → walk reachable objects with a budget
  ├─ Small blob → check for a pointer
  └─ Unchecked large blob → keep the header for later verification
```

## Bounded pointer discovery

`walk::scan_pointers` uses the same traversal with explicit distinct-object,
lookup-work and Gitoxide single-allocation limits. It consumes one ref closure
at a time and returns unique pointer candidates plus outstanding large-blob
headers, instead of retaining a full closure for every ref.

Shared history consumes lookup work even when its objects are
already in the distinct-object union. Cancellation is cooperative between
object reads; callers must await their worker before releasing its local ODB.

Tags are resolved from the captured OIDs, including chains ending in commits,
trees or blobs; this does not extend the product's publication support profile.

Pointer discovery reads blob headers before bodies. Large ordinary blobs are
not inflated just to classify them. Missing/unreadable/wrong-kind blob objects
fail the shared walker; small candidate bodies must match their Git checksum.
The bounded scanner additionally verifies decoded commit/tree/tag checksums and
passes its allocation ceiling to the ODB for loose objects and packed deltas.

The returned `unchecked_blobs` are required work, not verified non-pointers.

## Verify and copy blobs

`batch::verify_blob_batch` verifies native Git's ordered raw `cat-file --batch`
response against their captured OIDs, kinds and sizes, hashing bodies through a
64 KiB buffer with Git-compatible collision detection. Missing, reordered,
truncated, extra and checksum-invalid responses fail.

`batch::open_loose_blob` locates a regular object in the selected physical
database or its alternates, preserving native path bytes and Git's quoting,
relative roots, duplicate suppression and depth limit. Alternate metadata and
retained paths share an 8 MiB budget.

Opening is not verification:
`batch::copy_loose_blob` streams the zlib file through the same body/checksum
owner as batch reads, with fixed 64 KiB buffers. It requires the exact loose
header, declared body, zlib end marker and input EOF.

Failed output remains
untrusted. Callers own cancellation, joined I/O and physical-source selection.

`batch::copy_packed_blob` uses direct index windows and physical zlib reads for
local SHA-1/SHA-256 packs, including version 1/2 indexes and large offsets.
Delta ancestry is collected iteratively; one anonymous file holds the programs,
and seekable bases/results share `ScratchSpace` growth admission.

Deep chains do
not multiply stack frames or file descriptors. Reference bases prefer their own
pack before external stores; alternate lookup uses the same physical database
rules as loose objects. Full target checksums remain the delivery authority.

Callers provide the private scratch root/capacity and supervise blocked I/O.

`batch::copy_local_blob` owns loose/packed selection for callers that support
both formats. `batch::capture_blob` writes that same verified stream to admitted
anonymous storage, retaining bounded BLAKE3 block proofs authenticated by the
complete Git checksum. `CapturedBlob::copy_range` checks copied blocks without
decoding the original object again.

Observed source metadata changes invalidate
reuse; metadata alone never authenticates bytes. Capture storage and decoding
share scratch admission. Drop captures to release their file and reservation;
callers own serialization, idle eviction and joined cancellation.

`batch::copy_local_checkout` applies built-in ident and line-ending conversion.
Linear forced EOL streams through that same physical verifier without a complete
capture. Ident and global auto-text rules retain authenticated seekable input;
the capture keeps the raw identity for expansion.

Auto text classification
examines the complete post-ident body; long candidate keywords replay input
instead of retaining their text. Callers resolve Git attributes/configuration
and retain encoding, external-filter and publication ownership. Interrupted
input stops conversion instead of being retried by a generic I/O copier.

Output
remains untrusted until successful EOF. This API needs runtime qualification for
total-process memory and subsequent stages.

## Update the index and handle limits

`IndexStatUpdate::from_file_oid` fences the shared advisory stat writer with an
already verified Git identity, avoiding a retained large blob. Capture output
stat before publication and refresh it only after successful rename. Git's
checkout cache records the converted size; a stale nonzero size can report
modified content without running clean conversion. Staged IDs, modes and
unrelated entries remain unchanged; later edits retain different captured stats.

The caller owns the process, disables replacements/filters and supervises blocked I/O; the parser
does not spawn or detach workers. Mirror inspection/pre-push use this second
step before trusting the pointer inventory. Other reachable-set APIs retain
their documented narrower behavior.

Neither the ODB allocation ceiling nor
the parser buffer is a total-process RSS guarantee; native Git delta memory,
pack-index mappings and filesystem I/O still need qualification.

`batch::visit_small_blobs` uses the same framing and checksum reader for LFS
discovery. It hashes every requested object's raw body and visits only blobs
within the caller's capture ceiling, retaining original request ordinals.
Both SHA-1 and SHA-256 Git OIDs are accepted here; this does not enable native
SHA-256 Crab transport. The parser reuses one 64 KiB body buffer per batch.

Callers must discard accumulated candidates after any later framing, checksum,
I/O, cancellation or child-exit failure, and enforce aggregate inventory limits.
