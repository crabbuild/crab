# Install and verify Git packs

A Git **pack** stores objects together. Its index maps object IDs to
locations in the pack. Verify the two together before installing a download.

```text
Full cold install
  ├─ capture refs and expected objects
  ├─ download packs and indexes into private files
  ├─ check sizes, hashes and object coverage
  └─ install verified files
```

For a failed fetch, first check whether the replica has the [right view](#replica-readiness).
For a failed download, check [retry and cleanup](#retry-failed-reads).
The [installation tests](../src/capsule_protocol/tests.rs) cover missing
and unauthorized pack members.

## Replica readiness

1. Compare the authenticated Capsule view with the requested view.
2. Validate the full catalog for conflicts and missing dependencies, even
   when the sample size is zero.
3. Use `PointerCatalogInspection` to check one shard or xorb at a time.
   Full probes verify every body. Samples check shards first, then xorbs.
4. Finish the cursor on success, error or early exit. If the task is
   abandoned, blocking workers retain the resources until cleanup.

Large-body hashing and parsing run outside the async executor; worker failures
remain typed as `ReadError::ReadinessTask`. Streamed recipes move into that worker;
already-built publication catalogs clone borrowed recipes only at the worker
boundary. Both inputs share the physical body verifiers.

Product caches may skip
repeated immutable-body validation, but must recheck the replica's authenticated
view digest before selection; a sampled probe does not publish full-readiness
cache state.

## Check dependencies before transfer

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

## Pack installation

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

### Stage a cold installation

Cold layered installation stages and authenticates every pack and sidecar
before publishing pack files. Body and sidecar ranges share one pre-I/O byte
budget. Its result reports complete visibility only after the downloaded index
OID union exactly matches the authenticated closure and includes every captured
ref/peeled tip; metadata alone is not installation proof.

Historical, incremental, and maintenance range reads stream selected pack
sections into private files and authenticate every section before installation.
Sidecars remain resident; body memory no longer grows with the total selected
pack bytes. The existing storage stream bounds large-range transfer buffers
separately.

Source sizes, exact ranges, complete stream EOF, hashes, and the aggregate
intake budget are still checked. Resident Capsule bodies supplied by a caller
retain that caller's memory cost.

### Retry failed reads

These reads use storage's streaming retry contract: opening a request is
retryable; a body failure after delivery fails the operation, drains private
writes, and permits a fresh caller retry. Large parallel ranges retry their
complete bounded buffers before delivery. They do not use the collected-range
signed-download accelerator. Explicit cancellation drains active workers before
returning.

If the installer future is abandoned, its workers retain staging until they
drain; keep Tokio alive and the destination intact through cleanup.

### Handle duplicate bodies

Duplicate pack bodies are installed once, including repeated members in one compacted run. Native
installation and remote object reads use metadata's content comparison to reject
conflicting commitments while retaining authenticated physical member positions.

A newer per-ref frontier disqualifies checkpoint-only
installation; physical packs with extra objects still require caller-owned
connectivity checks. Hidden-ref/filter/shallow selection remains caller policy
and must use the authorized selected-object path rather than copying all packs.

### Use the pack cache

Cold installation can retain native pack bodies through an optional
`CachingStore`. A hit is length/BLAKE3-verified into a private file; the
selected origin still supplies sidecars, and index/locator checks and the
complete visibility proof still precede publication. Cache corruption uses the
canonical origin path; destination I/O failures remain terminal.

The same aggregate byte admission applies before cache or origin I/O. Strict
administrative verification passes no cache. Filtered, shallow, and incremental
selected-object paths do not inherit complete-pack cache admission.

### Cancel installation

The selected `StoreLayout` owns both paths and origin for these installers;
there is no independent store argument that can disagree with its authority.

Native and incremental installers take the operation token. They cancel source
waits and await local/blocking work before returning, so the caller can release
reader admission and remove staging afterwards. Do not implement cancellation by
dropping the enclosing installer future.

This does not add cancellation to older administrative entry points that do not
accept an operation token.

### Repair thin packs

Native installation and maintenance have different pack contracts. Maintenance
preserves authenticated thin source bytes and their identities.

Native Git needs the base of a delta in the same pack. So complete native installation
joins all thin source packs and lets one `git index-pack --fix-thin` add the bases:

1. Check every pack against its descriptor.
2. Choose one entry for each object that no self-contained pack holds. Reject the
   installation if a base is missing or if some objects are only deltas of each other.
3. Install the self-contained packs with their original bytes.
4. Complete the joined pack with bases from the packs of step 3. It must hold exactly
   the chosen objects and their bases before it is installed under its own content hash.
   Installing the same view again gives the same pack.

No pack appears in the repository before the second step has succeeded.

Repeated installation verifies existing bodies and sidecars;
corrupt local artifacts are errors, not cache hits. Thin-source installation
does not claim the self-contained cold path's complete-visibility proof.

## Historical and administrative verification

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

### Verify catalog dependencies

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

### Verify immutable sources

Current-view administrative verification also authenticates complete immutable
sources, including framing outside member ranges. It admits the deduplicated
source inventory before the first source read, and bounds source verification
and pack installation separately under the caller's Git byte ceiling.

These strict checks read source bodies and then member ranges; ordinary
push/fetch does not inherit those extra reads.

Token cancellation drains native installation
before releasing its temporary database, as it already does for the Git scan.

Rebuild verifies the reachable Git/Xet/LFS closure before publishing a new
checkpoint or claiming a no-op.

Catalog-read statistics count logical shard/xorb verification reads, separately
from file reconstruction and transport retries.

### Check file recipes

`verify_catalog_file_recipe` shares the CLI's catalog-selected shard and
origin-reconstruction proof. It ignores pointer shard hints, bounds each shard
by the existing 512 MiB format limit, authenticates the selected recipe, and
uses `verify_origin_recipe` to stream its ordered chunks and prove the final
file hash/size. Reconstruction retains at most one bounded xorb and one decoded
chunk.

This deep administrative check rereads selected shard/xorb bodies after
catalog verification; it is not a foreground-request optimization. Live
historical Xet restoration and the complete qualification matrix remain required.

## Incremental installation

Incremental installation revalidates existing pack, index, and reverse-index
hashes before treating a member as local. An entirely local selection returns an
empty installed-path list with a successful admission proof and makes no origin
reads; it does not attempt to consume absent download windows.

Local corruption remains an error, not a reason to skip verification or silently
replace files.

Cold installation resolves source/member iterator closures before awaiting I/O,
keeping its future usable in spawned server integrity tasks. Checkpoint fixtures
exercise that same task boundary as well as pack bytes and visibility proofs.

## Prove reachable content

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

[Back to `crab-read`](../README.md)
