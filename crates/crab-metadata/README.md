# crab-metadata

`crab-metadata` defines the schemas, codecs and validation rules for repository
metadata. Readers and writers share the same keys, hashes and generation checks.

## Architecture

### Capsule roots and catalogs

When a reader opens `main`, it needs a consistent answer even if a push
finishes during the read. A **capture** fixes the repository state for
that operation.

![A root selects a checkpoint. Ref heads in the same epoch select newer runs. Together they determine Git visibility and file lookup.](../../diagram/crab-metadata/capture.svg)

| Term | What it tells the reader |
| --- | --- |
| Root | Which checkpoint and generation of ref heads (epoch) belong together |
| Checkpoint | The shared state after combining earlier updates |
| Ref head | Which updates apply to a branch or tag in this epoch |
| Run | An immutable group of updates stored together |
| Pointer catalog | Which stored data can reconstruct a file named by a pointer |

New roots and pointer catalogs use format 2. Readers accept tagged format 1.
Stop writers before an explicit upgrade. See the
[format and upgrade contract](docs/roots.md#upgrade-a-format-1-root).

| Task | Reference |
| --- | --- |
| Capture refs and resolve literal Git blobs | [Roots and catalogs](docs/roots.md) |
| Inspect bindings or check publication candidates | [Catalog lookups](docs/catalogs.md) |
| Build commit graphs and retain path history | [Browse indexes](docs/browse.md) |
| Verify object membership in a ref | [Checkpoints and visibility](docs/visibility.md) |
| Manage a lookup session and its limits | [Readers and writers](docs/indexes.md) |

### Manifest layout

The manifest APIs use a separate version-1 layout. A manifest alone cannot
establish current Capsule authority.

```text
{repo}/manifest                  mutable CAS root
        │ points to
        ├── segmented shard index immutable bulk object
        ├── segmented pack index  immutable bulk object
        ├── commit graph / refs   optional bulk summaries
        └── file_index_db         repo-scoped SlateDB index

.crab/chunk_index_db/             bucket-global chunk receipts and placements
```

`Manifest` is version 1 and contains the complete ref map, HEAD, generation,
and content hashes for larger metadata objects. `seal_git_validation` binds
the semantically validated Git state to a BLAKE3 digest; readers call
`validate_manifest_payload` before trusting refs or index pointers.

## Payload modules and features

Payload modules cover manifests, segmented lists, pack metadata, commit-graph
summaries, ref registries, chunk/file indexes, receipts, transactions, and
canonical key/value codecs. Enable only the features you need.

| Feature | Adds |
| --- | --- |
| `storage` | Object-store manifest, segmented-index, prefilter helpers and timed ref capture |
| `file-index-reader` | Read-only file-index lookup sessions |
| `local-index` | SQLite-backed local chunk index |
| `remote-index` | SlateDB remote index readers and writers |
| `slatedb-cache` | Byte-bounded SlateDB caches with coalesced concurrent loads |

## Usage

Create and validate a manifest payload without enabling a storage runtime.

```rust
use crab_metadata::manifests::{Manifest, validate_manifest_payload};

fn example() -> Result<(), Box<dyn std::error::Error>> {
    let mut manifest = Manifest::default_for_repo("refs/heads/main");
    manifest.refs.insert(
        "refs/heads/main".into(),
        "0000000000000000000000000000000000000000".into(),
    );
    manifest.seal_git_validation();
    validate_manifest_payload(&manifest)?;
    Ok(())
}
```

For remote indexes, enable the feature in the consuming workspace member.

```toml
[dependencies]
crab-metadata = { workspace = true, features = ["remote-index"] }
```

Build the layout for the repository prefix.

```rust
use crab_metadata::remote_index::RemoteIndexConfig;

let indexes = RemoteIndexConfig::for_repo("repositories/team/project");
assert_eq!(indexes.chunk_index_path, ".crab/chunk_index_db/");
```

Always await close on opened readers and writers, including after a write
error. A buffered entry becomes durable only after a successful close.

## Boundaries

- [`crab-types`](../crab-types/README.md) owns cross-crate hash, storage, and
  replication types.
- [`crab-storage`](../crab-storage/README.md) owns object reads, writes, and
  CAS; metadata defines the objects and keys stored through it.
- [`crab-read`](../crab-read/README.md) owns reconstruction orchestration;
  this crate owns the metadata it consumes.
- [`crab-coordination`](../crab-coordination/README.md) decides when a new
  manifest generation is authoritative.
