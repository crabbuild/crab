# crab-read

`crab-read` selects a replica, checks Git fetch requests and reconstructs
verified bytes for the CLI, server and virtual filesystem.

## Feature boundaries

| Feature selection | Available operations |
| --- | --- |
| No default features | Capture Capsule metadata and open Git views. The SDK uses this for `remote`. |
| `hydration` (default) | Reconstruct content, use caches, verify dependencies and orchestrate fetches. SDK `content` and `write` enable it. |
| `local-staging` | Enable hydration and read unpublished recipes through `PointerReader`. |

## Architecture

```text
Git fetch wants
      │ captured refs + admission policy
      ▼
fetch admission and hidden-ref filtering
      │
      ▼
replica readiness / routing policy
      │
      ▼
StoreClient + CachingStore
      │ catalog → file recipe → shard/xorb objects
      ▼
ShardHydrator → Xet reconstruction → whole-file BLAKE3 verification
```

`FetchAdmissionPolicy` defaults to allowing ref tips while rejecting arbitrary
object wants. It can also admit reachable objects and hide configured refs.
Replica selection reports readiness, generations, fallbacks, and routing
choices so callers can distinguish an unavailable replica from a corrupt
object.

Replica readiness requires authenticated Capsule roots and matching captured
views. A manifest-only Crab pack v1 repository cannot supply readiness authority;
there is no legacy manifest/index probe. An initialized empty Capsule repository
remains a valid view. Deep checks verify the external payloads named by its
captured catalog before selecting the replica.

## Usage

Wrap the origin in the cache adapter, create the repository layout and reuse
one hydrator for a read session.

```rust
use crab_auth::CloudCredentials;
use crab_auth_store::build_store_from_credentials;
use crab_cache_store::{CacheConfig, CachingStore};
use crab_read::{ReadRuntimeBuilder, ReadStoreLayout};
use crab_types::storage::StorageProviderKind;

async fn example(pointer_bytes: &[u8]) -> Result<(), Box<dyn std::error::Error>> {
    let origin = build_store_from_credentials(
        "bucket",
        CloudCredentials::StaticEnv {
            provider: StorageProviderKind::S3,
        },
    )?;
    let cached = CachingStore::new(origin.clone(), CacheConfig::default())?;
    let layout = ReadStoreLayout::new(origin, "repositories/team/project".to_owned());
    let hydrator = ReadRuntimeBuilder::new(cached, layout, 16).build()?;
    let bytes = hydrator.reconstruct_from_pointer(pointer_bytes).await?;
    println!("read {} bytes", bytes.len());
    Ok(())
}
```

### Choose an output

| Output | API |
| --- | --- |
| Bounded range in memory | `reconstruct_range_from_pointer` |
| Range on disk | `reconstruct_range_to_path` |
| Complete large file | `reconstruct_to_path` |
| Verification or cache warming | `reconstruct_to_writer` |

A range verifies only the chunks it reads. Keep the retained view alive
through worker cleanup. See [reconstruction and cancellation](docs/hydration.md).

### Inspect a captured Capsule repository

Configure S3 credentials and run from the repository root with your bucket,
prefix and paths.

```sh
cargo run --locked -p crab-read --example inspect_remote -- \
  my-bucket team/project README.md
```

The [example](examples/inspect_remote.rs) reads selected paths and drains its
runtime on success or failure.

## Reference

- [Git views and targeted ref capture](docs/capture.md)
- [Diff term resolution](docs/hydration.md#diff-term-resolution)
- [Replica readiness, installation and integrity checks](docs/installation.md)

## Crate ownership

- [`crab-metadata`](../crab-metadata/README.md) defines manifests, file
  indexes, and shard metadata; this crate consumes them.
- [`crab-cache-store`](../crab-cache-store/README.md) supplies cache-aware
  object access and origin fallback.
- [`crab-xet`](../crab-xet/README.md) owns pointer/chunk/shard mechanics; this
  crate owns the end-to-end read order and verification.
- [`crab-vfs`](../crab-vfs/README.md) and
  [`crab-auth-server`](../crab-auth-server/README.md) are callers, not
  alternate reconstruction implementations.
