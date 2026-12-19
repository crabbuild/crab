# Source adaptation for authenticated Git intent

[Back to crab-remote](../README.md)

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
| VFS snapshot/offline publication | Supply the captured `PointerReader` as described in [the VFS source contract](../../crab-vfs/README.md#captured-literal-git-intent). |

## Attach verified source encodings

The tagged `ContentFile::new(hash, size, shard)` const constructor remains
available. Its payload descriptor alone cannot authorize a new Root2 write;
attach exact verified encodings with `PreparedContent::with_pointer_blobs` and
let `Prepared::attach_content` validate them against its opaque plan. Reader
protocol2 and recovery-token7 boundaries are documented by `crab-types` and
`crab-sdk`; stored token6 recovery remains read-only and preserves its identity.

## Compare both repositories

Shared-source publication compares literal evidence in both captured repositories
before uploading data. An operation-visible OID that is literal on one side and
visible without the same exact literal row on the other is refused, including
symlink-only prior use.

Already-visible leaves omitted from graph preparation
remain subject to this check. Unrelated hidden objects do not provide authority;
ordinary Git wire bytes alone do not carry another repository's metadata intent.
