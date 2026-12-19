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

Start with the question your caller needs to answer.

| Question | Entry point | Test |
| --- | --- | --- |
| May Git fetch this object? | [Fetch admission](src/fetch_admission.rs) | [Hidden refs and non-tip requests](src/fetch_admission_tests.rs) |
| Which replica can serve this view? | [Replica selection](src/selection.rs) | [Routing](src/selection_tests.rs) |
| Which bytes make up this file? | [Hydrator](src/hydrator/mod.rs) | [Range reads](src/hydrator/range_tests.rs) |

By default Git can request ref tips. Callers can hide refs or permit other
reachable objects. Replica selection requires an authenticated Capsule root
and a matching [capture](docs/capture.md). An initialized empty repository
is valid. A legacy manifest alone cannot establish readiness.

### Reconstruct a file

A pointer identifies a file. Its recipe lists chunks in order. A full read
checks the final BLAKE3 file hash. A partial read checks the chunks that
overlap the requested bytes.

![A request starts inside chunk B and ends inside C. The reader verifies both chunks and returns only the bytes between the dashed lines.](../../diagram/crab-read/range.svg)

See [a byte-by-byte example](docs/hydration.md) and
[deep replica checks](docs/installation.md#replica-readiness).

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
