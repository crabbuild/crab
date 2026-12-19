# Read qualification

[Back to crab-remote](../README.md)

The `publication` feature exposes `qualify_remote` and `qualify_browse` examples.
They compose capsule capture, read APIs and explicit browse-index maintenance at
this orchestration boundary. The low-level remote Git reader retains its narrow
Git/storage/metadata dependency boundary. See the
[indexed-read qualification contract](../../../crab/docs/architecture/indexed-remote-reads.md)
for commands, native Git oracles and cold/warm measurement semantics.

Foreground qualification uses `open_git_view_from_root`; browse-index builders
use the complete metadata entry point. Pack payloads stay in authenticated origin
ranges before and after checkpoints. Checkpoint catalog/visibility decoding and
ref capture remain measured opening work, not a completed bounded-opening gate.

## Capture a read view

`capture-browse` captures the immutable view and readiness before its stdin
handshake, then constructs the repository after external GC. Its separate
`reader-open` measurement includes normal tip validation, keeping graph, physical
and path pages cold until the external lifecycle transition completes.

`capture-catalog` takes a word-ordered file hash instead of a text path. It holds
the canonical current-state file-index session across the same stdin handshake,
then measures cold/warm duplicate lookups before closing and running the bulk
oracle. This tests catalog source lifetime without requiring browse indexes.

## Compare results with Git

`qualify_remote <bucket> <prefix> <text-path> graph-pages` measures sampled
ordinal/parent records and duplicate OID batches through `CommitGraphReader`.
It verifies the derived graph's captured state and Git identity before reads.
Control capture remains in the reported opening measurements; this component
workload does not claim bounded foreground opening or replace ref visibility.

`graph-ancestry` adds membership checks against the HEAD tip from the same captured
ref view. The native oracle uses `git merge-base --is-ancestor`, treating only
exit status 1 as a valid negative answer. Foreground graph conversion is a separate
gate; this component qualification does not bypass repository visibility.

## Publish a test checkpoint

`checkpoint` publishes through the real logical-checkpoint API, then verifies
the advertised checkpoint pointer and authenticated footer. It mutates the
chosen repository; use a dedicated qualification prefix. Run `build-indexes`
afterward, then repeat the same native-Git query oracles. This separates
checkpoint maintenance costs from foreground opening and prevents a no-op
maintenance command from standing in for checkpoint qualification.

## Measure catalog lookup

`qualify_remote <bucket> <prefix> <file-hash-hex> catalog` measures selected file
and chunk dependency lookup against a captured paged Git view, cold and warm.
The hash argument uses Xet's word-ordered catalog-key hex, as produced by
`crab_xet::hash::merkle_hex_from_bytes` from the pointer's raw hash bytes.
Its complete-catalog maintenance oracle runs outside measured lookup work.
`pointer_catalog_pages` reports parsed checkpoint catalog pages separately;
opening still includes eager publication deltas and ref/visibility metadata.

## Bind native content to Git objects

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
