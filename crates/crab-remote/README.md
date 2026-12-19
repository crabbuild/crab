# crab-remote

Crab SDK, CLI, HTTP and managed services share remote operations here.
Each caller decides who can perform an operation.

| [Feature](Cargo.toml) | Where to start |
| --- | --- |
| Default | No runtime dependencies |
| `local` | [Git processes](src/local.rs) and [clone and fetch](src/transfer.rs) |
| `publication` | [Prepare artifacts](src/prepare/), [publish](src/publication.rs) and [maintain checkpoints](src/checkpoint/) |

Publication coordinates operation and ref leases, ordered garbage collection
(GC) fences, journal outcomes and readiness. It also tracks durable plans,
reconciles history and binds protected pushes to their requests.

## Follow a background index build

Suppose a push changes `main` while a worker builds a browse index.
The worker must check that its captured view still matches the repository.
Follow [`browse_indexes::ensure`](src/browse_indexes.rs) and the
[ref-change and expired-builder tests](src/browse_indexes_tests.rs).

```text
Capture snapshot → build Git indexes → recheck root and refs
  ├─ View changed → discard stale result
  └─ Still current → conditionally publish v2/browse-indexes
                       ↓
                     Readers verify the binding again
```

The worker renews generation ownership and holds GC fences. Conditional
publication protects a newer maintenance result. Ordinary pushes, clones
and fetches skip this derived record.

### Show the first page early

When path state cannot be reused, `FirstPage` can attribute the default
branch's first root page alongside the full build. Its separate budget is
60 seconds and 50,000 commits.

1. Prove every row. Store the page by content hash and retain it.
2. Publish the record naming the page. Call `published` to refresh readers'
   cached probes.
3. Pass the new compare-and-swap (CAS) token to the full build. Its final
   record omits the temporary page.

A resumed build for the same capture keeps the published page. Finishing
path state cancels a pending walk. Walk, proof or page publication failures
are logged and full attribution continues.

### Repair physical pages

Build object ID and pack-offset pages from complete authenticated sidecars.
Verify all pages before readiness and keep them through path publication.

The elected owner repairs missing or corrupt pages. Foreground reads report
those errors without scanning whole pack indexes.

## Checkpoint publication and maintenance

`checkpoint::prepare_capsule_catalog_from_view` prepares durable catalog pages
without making a checkpoint visible. Checkpoint publication and historical
restore use this same captured-delta folding owner under caller-held GC admission.
Ref-only preparation retains the existing root without catalog I/O.

`publish_capsule_checkpoint_with_catalog_root_from_view` consumes that prepared
root through the same publication owner, avoiding duplicate delta preparation.

`checkpoint::upgrade_repository_format` explicitly upgrades a tagged format-1
repository while all serving/direct/coordinated writers are stopped. It uses the
existing exclusive GC fence, authenticated capture and checkpoint/history owner;
one root CAS installs format 2 and a fresh ref epoch.

Unborn repositories use the
same fenced root transition without manufacturing Git history. Existing refs,
Git bytes, visibility and catalog bindings remain intact; stale epoch heads are
ignored. A lost reply can be reconciled or retried without resetting storage.

Ordinary format-1 writes refuse until this operator action completes.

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

Other candidates retain minimal footer admission; larger
merges remain background work. Source-count admission uses the compressed-byte
geometric cut to amortize work across later checkpoints. Keeping a fixed
63-source prefix would repeatedly rewrite the growing tail during continuous
writes.

The existing 512 MiB suffix budget still defers a larger geometric
merge in favor of the minimum consolidation required for format admission.

Background owners then pin the published checkpoint for geometric repacking without folding
newer per-ref heads. The shared maintenance pass retains the successful root-CAS
receipt and complete checkpoint between phases; it does not reread its own
publication. The metadata owner and HTTP server use this two-phase pass, with
separate CAS and cancellation boundaries.

Cancellation during pack intake returns `CheckpointError::Cancelled`, as do
phase-boundary checks; already-completed logical publication remains visible.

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

Replacement
kind metadata comes from the authenticated source sidecars retained by the
installer. This avoids reinflating historical objects just to query their kinds;
conflicting kinds fail publication. Temporary external bases never enter the
selected or published object universe.

If logical publication loses its CAS, maintenance stops without attempting a
physical rewrite of that known-stale root. Already-completed logical work stays
accounted. Physical debt below the logical threshold still runs against its
captured checkpoint, excluding newer ref heads.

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

## Capsule preparation and publication

`prepare_capsule` is the incoming-graph preparation entry point. Its Git reader
and visibility proof must come from the same captured Capsule view; the caller
retains that capture, scratch space, ref leases and GC fences through completion.

Manifest preparation, `Prepared::upload`, the journal `Artifacts::commit` and its
protected-plan staging API are removed without wrappers. Current SDK consumers
use `upload_capsule` and `CapsuleArtifacts` for direct and protected publication.
The older CLI publisher still uses separate journal helpers and the manifest
plan type; retiring that owner remains work.

Capsule preparation resolves outgoing pointer files and only the prepared
shard/xorb identities against a captured paged catalog. Ordinary Git and LFS-only
uploads do not read historical Xet catalog pages. Selected dependencies retain
complete closure, size and immutable-descriptor conflict checks.

Scratch ownership does not freeze artifact bytes. Bounded reads revalidate the
inspected raw Blake3 body identity before upload; Xet protocol identities retain
their distinct word-ordered representation.
Prepared shard closures sort those serialized protocol identities after
conversion from raw digest bytes, preserving the catalog's canonical ordering
for files spanning multiple xorbs.

Capsule commitment retains exact
verified create/read identities with their source catalog, publishes rebuildable
chunk hints only after proven ref visibility, and preserves a committed outcome
if hint-index maintenance fails. Uncertain publication does not publish hints.

Caller-owned ref leases and GC fences cover this complete operation.

Preparation rechecks caller cancellation and namespace renewal immediately before
visibility. Cancellation during immutable preparation leaves only unadvertised
objects; cancellation after visibility retains the known committed result while
all publication and lease cleanup drains.

New refs and explicit cross-ref visibility bases publish complete replacement
closures from the captured proof. Only same-ref updates retain additive evidence;
a different ref's later deletion must not invalidate an acknowledged branch.

A new or rewritten ref whose received commits rest on a proven ref's tip copies
that ref's captured closure and walks only the received objects. A rewritten ref
without such a tip keeps its own old tip as the base.

Planning reuses a base
only after reaching its tip, and otherwise walks the complete new graph.

## Shared helpers and lifecycle

`objects` owns bounded tree reads, deterministic tree edits and encoding,
commit encoding, and Git object identities. `prepare` owns normalized packs and
hydrated content artifacts used by remote commits and recovery. File bodies and
caller admission policy stay outside the object helpers.

Capsule publication preparation queries only outgoing file bindings and
candidate shard/xorb identities from its captured catalog roots. All three key
sets and their dependency pages share one query budget. Candidate identities
still need collision checks when a new file reuses historical artifacts; they
cannot be inferred only from existing file bindings.

The caller retains its ref leases and GC fences through lookup, payload verification and commitment.
This does not change physical content-proof limits or authorize a newer view.
Full catalog inspection remains an explicit maintenance operation.

The `local` feature owns explicit Git and Crab subprocesses, capabilities
handshake, bounded I/O, cancellation, hook isolation, repository leases, filter
configuration, and exact command-path quoting. `transfer` owns direct clone and
fetch snapshots used by the SDK while local ref, shallow, and worktree state
remain under Git locks.

Nested Git calls use the compatible Crab executable's `git-forward` capability
and the launcher's process-scoped `CRAB_INTERNAL_GIT_EXECUTABLE` binding. Git
runs at its selected installation path; copying a Windows installation wrapper
loses its relative payload and custom Unix wrappers can require adjacent files.

Forwarding preserves argv and standard streams before CLI configuration loads.
The launcher owns a Unix process group or Windows kill-on-close job and stops
the owned tree before draining pipes on explicit cancellation.

Every publication callback retains its terminal outcome while leases and
heartbeats drain. Missing historical proof stays indeterminate; current ref
equality never invents attribution. Protected receive remains server-authorized
and cannot be invoked as a client-authorized commit.

## Read qualification

The `publication` feature exposes `qualify_remote` and `qualify_browse` examples.
They compose capsule capture, read APIs and explicit browse-index maintenance at
this orchestration boundary. The low-level remote Git reader retains its narrow
Git/storage/metadata dependency boundary. See the
[indexed-read qualification contract](../../crab/docs/architecture/indexed-remote-reads.md)
for commands, native Git oracles and cold/warm measurement semantics.

Foreground qualification uses `open_git_view_from_root`; browse-index builders
use the complete metadata entry point. Pack payloads stay in authenticated origin
ranges before and after checkpoints. Checkpoint catalog/visibility decoding and
ref capture remain measured opening work, not a completed bounded-opening gate.

`capture-browse` captures the immutable view and readiness before its stdin
handshake, then constructs the repository after external GC. Its separate
`reader-open` measurement includes normal tip validation, keeping graph, physical
and path pages cold until the external lifecycle transition completes.

`capture-catalog` takes a word-ordered file hash instead of a text path. It holds
the canonical current-state file-index session across the same stdin handshake,
then measures cold/warm duplicate lookups before closing and running the bulk
oracle. This tests catalog source lifetime without requiring browse indexes.

`qualify_remote <bucket> <prefix> <text-path> graph-pages` measures sampled
ordinal/parent records and duplicate OID batches through `CommitGraphReader`.
It verifies the derived graph's captured state and Git identity before reads.
Control capture remains in the reported opening measurements; this component
workload does not claim bounded foreground opening or replace ref visibility.

`graph-ancestry` adds membership checks against the HEAD tip from the same captured
ref view. The native oracle uses `git merge-base --is-ancestor`, treating only
exit status 1 as a valid negative answer. Foreground graph conversion is a separate
gate; this component qualification does not bypass repository visibility.

`checkpoint` publishes through the real logical-checkpoint API, then verifies
the advertised checkpoint pointer and authenticated footer. It mutates the
chosen repository; use a dedicated qualification prefix. Run `build-indexes`
afterward, then repeat the same native-Git query oracles. This separates
checkpoint maintenance costs from foreground opening and prevents a no-op
maintenance command from standing in for checkpoint qualification.

`qualify_remote <bucket> <prefix> <file-hash-hex> catalog` measures selected file
and chunk dependency lookup against a captured paged Git view, cold and warm.
The hash argument uses Xet's word-ordered catalog-key hex, as produced by
`crab_xet::hash::merkle_hex_from_bytes` from the pointer's raw hash bytes.
Its complete-catalog maintenance oracle runs outside measured lookup work.
`pointer_catalog_pages` reports parsed checkpoint catalog pages separately;
opening still includes eager publication deltas and ref/visibility metadata.

Prepared native content binds exact Git representations. The tagged const
`ContentFile::new(hash, size, shard)` remains a payload-only descriptor.
`PreparedContent::new` validates those payloads; `with_pointer_blobs` binds
actual OID-to-byte-length claims for every file before publication. The native
factory derives identities from its returned pointer bytes.

Local producers
retain every discovered encoding, including old advisory shard hints.
`Prepared::attach_content` requires bound claims and verifies exact OID/length
and native hash/size against its opaque admitted Git plan. Hints remain encoded
in the OID but do not select canonical shard authority.

Unbound descriptors or
bare claims cannot exclude dependency proof. Never infer an original Git OID
from its payload hash or substitute a regenerated canonical encoding.

## Source adaptation for authenticated Git intent

Adapters compiled against `v2.0.0-alpha.1` need explicit source changes before
serving or writing Root2 repositories. These safety boundaries replace syntax
or payload-hash inference; there are no default-false compatibility methods.

| Owner | Required adaptation |
| --- | --- |
| `crab_git::receive_plan::PointerDependency` | Supply `git_size` from the actual verified Git blob bytes, preserving its original OID and encoding. |
| `crab_git::import_graph::ImportGraph::pointers` | Consume `(OID, pointer kind, actual Git length)` rather than the old two-item tuple. |
| `crab_read::dependency_proof::verify_capsule_dependencies_except_prepared` | Exclude only verified prepared Git OIDs, rather than payload hashes. The caller must prove each original encoding against the admitted Git plan. The separate tagged manifest proof API retains its existing contract. |
| `Prepared::upload_capsule_from_shared_source` | Pass the same captured source view used to generate the Git pack, retaining its source identity, batch/GC protection and read lifetime through publication. Do not reopen latest authority. |
| CLI `git::clean::FileIndexChecker` | Implement `is_literal_candidate` using the same captured lookup as native recipe checks. Configured capture failure remains typed uncertainty; only an explicitly unconfigured source has syntax-only semantics. |
| CLI `git::clean::ChunkStager` | `preserve_committed_recipe` now takes a verified managed `Pointer`; selection and exact-OID classification belong to the clean session before payload deduplication. |
| CLI `cmd::hydrate::Hydrator` | Implement `select_candidates` for exact `read::PointerCandidate` values before native work, and close owned captured readers through `shutdown`. |
| VFS snapshot/offline publication | Supply the captured `PointerReader` as described in [the VFS source contract](../crab-vfs/README.md#captured-literal-git-intent). |

The tagged `ContentFile::new(hash, size, shard)` const constructor remains
available. Its payload descriptor alone cannot authorize a new Root2 write;
attach exact verified encodings with `PreparedContent::with_pointer_blobs` and
let `Prepared::attach_content` validate them against its opaque plan. Reader
protocol2 and recovery-token7 boundaries are documented by `crab-types` and
`crab-sdk`; stored token6 recovery remains read-only and preserves its identity.

Shared-source publication compares literal evidence in both captured repositories
before uploading data. An operation-visible OID that is literal on one side and
visible without the same exact literal row on the other is refused, including
symlink-only prior use.

Already-visible leaves omitted from graph preparation
remain subject to this check. Unrelated hidden objects do not provide authority;
ordinary Git wire bytes alone do not carry another repository's metadata intent.
