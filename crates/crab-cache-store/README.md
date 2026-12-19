# crab-cache-store

`CachingStore` lets fetch, hydration and filesystem readers use the same
[storage API](../crab-storage/README.md). An immutable object can be
reused after verification. A mutable ref needs the provider's current
version token.

## Read path

```text
Object request
  ├─ Mutable   → origin (keep the real ETag)
  └─ Immutable → local disk
                   └─ miss → optional cache service
                               └─ miss → origin
```

For example, follow a Git pack range through [git_pack](src/git_pack.rs)
and the [range tests](src/git_pack_tests.rs).

Local disk retention defaults to unlimited (`CacheConfig::max_bytes = None`).
An explicit cap is propagated to both the local object cache and the shared
hydrator's decoded-range cache. This does not remove per-request memory limits,
change immutable/mutable path classification, or alter remote service capacity.

| Change | Reference |
| --- | --- |
| Origin identity, pack or xorb reads | [Read routing](docs/reads.md) |
| Pick a metadata source | [Metadata comparison](docs/reads.md#choose-the-metadata-contract) |
| Reuse ranges and observe requests | [Local ranges](docs/reads.md#local-range-reads) and [observations](docs/reads.md#cache-observations) |

## Construction and startup

| Constructor | Remote service behavior | Failure result |
| --- | --- | --- |
| `new` | Build the configured client without probing health. | Configuration/client construction error. |
| `new_with_local_cache` | Same client setup, using the caller's existing local cache. | Configuration/client construction error. |
| `try_build_healthy` | Probe health and the route/capability contract before enabling remote access. | `None` on construction error; otherwise keep a local-only wrapper when the probe fails. |

`new` configures its local cache from `CacheConfig::max_bytes`.
`new_with_local_cache` retains the supplied cache's own limits; it does not
reconfigure that shared instance. These retention limits do not bound aggregate
read memory, decode buffers, or caller-held results.

A configured service URL without `remote-client` is a construction error.
The optional-return helper converts that error to `None`; callers then decide
whether and how to use the origin directly.

## Usage

Compose an origin store and wrap it once at the read boundary:

```rust
use crab_auth::CloudCredentials;
use crab_auth_store::build_store_from_credentials;
use crab_cache_store::{CacheConfig, CachingStore};
use crab_types::storage::StorageProviderKind;
use object_store::path::Path;

async fn example() -> Result<(), Box<dyn std::error::Error>> {
    let origin = build_store_from_credentials(
        "bucket",
        CloudCredentials::StaticEnv {
            provider: StorageProviderKind::S3,
        },
    )?;
    let cached = CachingStore::new(origin, CacheConfig::default())?;
    let (bytes, _etag) = cached
        .get_with_etag(&Path::from("repositories/team/manifest"))
        .await?;
    println!("read {} bytes", bytes.len());
    Ok(())
}
```

For an optional service, enable `remote-client` and set
`CacheConfig::service_url`, `service_mode`, and the deployment's auth/TLS
fields. Use `try_build_healthy` when constructing a best-effort client around
a service that may be unavailable at startup.

## Boundaries

- [`crab-cache`](../crab-cache/README.md) owns cache files and HTTP contracts;
  this crate owns store routing and fallback.
- [`crab-read`](../crab-read/README.md) owns shard completeness and full-file
  reconstruction; this crate supplies verified xorb bytes and metadata.
- [`crab-coordination`](../crab-coordination/README.md) owns mutable write
  authority, which cached reads never replace.

`CachingStore::with_read_admission` scopes origin GET/HEAD admission while
preserving the existing local cache and shared verified-xorb state. Local
cache hits do not consume origin transport budget. Remote cache-service
traffic is not intercepted by this origin-only hook.
