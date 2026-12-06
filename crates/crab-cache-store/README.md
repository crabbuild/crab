# crab-cache-store

`crab-cache-store` is the read-through cache adapter between Crab's canonical
[`crab-storage`](../crab-storage/README.md) `Store` and higher-level readers.
It gives fetch, hydrate, VFS, and service code one store-shaped interface with
local disk caching, optional remote cache-service access, range reads, and
origin fallback.

Local disk retention defaults to unlimited (`CacheConfig::max_bytes = None`).
An explicit cap is propagated to both the local object cache and the shared
hydrator's decoded-range cache. This does not remove per-request memory limits,
change immutable/mutable path classification, or alter remote service capacity.

## Why it exists

Caching policy should not be reimplemented at every call site. Immutable
objects can be reused safely after hash verification; mutable refs and
manifests must continue to use origin ETags and CAS. This wrapper owns that
classification and ensures a cache outage degrades to the origin store rather
than breaking reads.

## Architecture

```text
caller
  │ ObjectStore / get_with_etag / range_get
  ▼
CachingStore
  ├── LocalCache                 always enabled
  ├── CacheClient                optional remote service
  └── origin Store               authoritative fallback
```

Immutable paths are tried in local cache → remote cache (when configured) →
origin order. Ordinary object reads can warm local cache; remote warming is
part of the write path. Mutable paths bypass caches so refs and manifests
retain real origin ETags for compare-and-swap.

The read-only storage facade retains resolved transport identity only when
the origin has no scoped read or staging routes. Mutable bodies and LISTs keep
their real provider tokens, allowing authenticated checkpoint ref-head reuse
without assigning an unproved transport identity to routed reads.

Xorb chunks and metadata share the source-specific reader in `src/xorb_read.rs`.
One attempt never mixes cache and origin bytes. Corrupt or unreadable cache
entries are bypassed even when eviction fails; corrupt origin bytes return
`CacheStoreError::OriginIntegrity` with their verification error retained.
Transport retry policy remains owned by `crab-storage`.
Sparse CDN reads authenticate the footer and chunk table, then fetch the
selected compressed spans. Span requests that exceed the qualified range
size are split before decoding. The edge attempt reuses the encoded size
from a captured file catalog when available. Otherwise it uses a native
HEAD before requesting bytes. If the authenticated shard shows that a single
span covers every chunk of an xorb, the reader can use an admitted whole GET
directly. Other high-coverage reads can choose a whole GET after validating
the chunk table.
Complete reads can also assemble a bounded xorb from admitted CDN
ranges and verify the full body before returning chunks. SDK and mount
range hydration keeps its decoded-chunk cache policy.

Small qualified capsule ranges accepted from the CDN are retained in the
private disk catalog. The next reader checks its active authority and
authenticates the retained range against the current capsule pointer.
Keys bind the physical target, binding, authorized view, publication and
exact range. Cache validation and failure handling use the same budget and
file ownership as other local payloads.

The optional `lfs` feature composes full CDN-eligible LFS reads with the
caller's bounded disk cache. Repositories, viewer bindings, and public
receipts have separate namespaces under the shared budget. Local delivery
verifies the captured descriptor. The cache checks the grant before lookup
and again before returning queued bytes from disk or a remote fill. Remote
delivery retains an object only after its complete SHA-256 and size checks.

Catalog replacement also fails closed: a live generation lease prevents
rebinding, and retained recovery files still prevent rebinding after that lease
closes. Verified origin reads remain available without changing the replacement
or replaying an unrelated WAL. A quiescent empty replacement can initialize
after the old lease closes; adapter reads do not repair ambiguous databases.

`git_pack::read_pack_ranges` supplies the file-backed native-pack path. It
uses the caller's selected origin, even when the cache was constructed around
another store. A verified local hit copies the immutable pack body and reads
sidecars from that selected origin. A miss retains the existing signed-stream
or bounded parallel-range transport, verifies the pack hash, and attempts local
retention before returning.

Corrupt/unavailable caches use origin; destination
write failures are terminal, while optional cache persistence failures do not
discard verified output.

The caller owns destination cleanup after cancellation,
sidecar authentication, Git index checks, visibility, and authorization. This
path does not add capsule/layer admission to the remote cache service.

Its operation token reaches signed and ordinary range reads. Cancellation stops
network waits, then drains file I/O and any already-started verified cache fill.
Callers await the result before removing private staging; a completed immutable
cache fill is reusable even if the surrounding Git operation is cancelled.

`CacheStoreError::Cache` and `Storage` preserve the domain error itself as
`Error::source()`, including source-free failures such as access denial.
Display text stays unchanged. Reconstruction consumers can classify the typed
failure without parsing text or mistaking an origin SDK's nested I/O for an
output-writer failure.

`xorb_chunk_metadata` verifies bounded footer/metadata ranges and the xorb
identity without reading payload. Selective chunk reads verify the requested
payload ranges. High-coverage reads may install a verified complete xorb, but
do not publish any local placement metadata. Hydration's
`get_xorb_chunks_without_install` reads a bounded complete body and installs
no duplicate full xorb; decoded-range caching belongs to `crab-read`'s runtime.

`XorbReadMode::ReadOnlyRanges` verifies the xorb identity from its footer and
chunk metadata, then reads and authenticates the selected payload spans. The
mode keeps high-coverage reads on the same range path and leaves full-xorb
installation to other read modes.

### Choose the metadata contract

| API/request | Metadata authority |
| --- | --- |
| `CachingStore::head` | Always origin; retains its ETag, version, and modification time. |
| `object_store()` with mutable paths | Always origin, including HEAD. |
| `object_store()` with conditions or a version | Entire request goes to origin, including HEAD and ranges. |
| Unconditional immutable adapter reads | Cache hits and materialized local-cache reads have synthetic metadata; streamed origin misses retain the origin metadata. |
| Bound online grants | Check the captured scope and renew the grant before cache lookup. Keep local payloads in the physical target's view namespace with the existing shared retention catalog. |
| Unconditional immutable adapter HEAD | Cache-service hits have synthetic metadata; origin misses retain the actual ETag, version, and modification time. |

Full reads without a local-cache key, and bounded range misses, forward the
origin request and streaming response without collecting the body or adding a
size probe. Suffix misses resolve once
against origin metadata and issue a pinned bounded read because Azure does not
support suffix headers. An origin HEAD retains
its identity so large immutable range downloads can pin conditional reads.

Use origin metadata for CAS and freshness decisions. Do not interpret a
synthesized modification time as the object's creation or update time.
Explicit cache-service HEAD/range methods query that service without origin
fallback; they are separate from the read-through adapter.

### Local range reads

A warm local xorb or shard can satisfy every `GetRange` form without an
origin HEAD request:

| Request | Returned interval for an object of size `n` |
| --- | --- |
| `Bounded(start..end)` | `start..min(end, n)`; start must precede EOF. |
| `Offset(start)` | `start..n`; start must precede EOF. |
| `Suffix(count)` | `n.saturating_sub(count)..n`, including an empty suffix. |

Bounded ranges must have `end > start` and meet `object_store`'s size limit.
The adapter uses `object_store`'s range resolver. Xorb resolution and reads
use the same opened file; shard resolution uses the verified cached body.
Invalid requests do not evict valid entries. The lower-level exact-range
xorb API used by hydration still rejects ranges extending beyond the file.

### Process-local result retention

The process-local xorb result cache retains at most 4,096 entries and charges
up to 64 MiB for owned result buffers, offsets, both range-key copies, and entry
structures. It copies retained slices so a few requested bytes cannot pin an
entire serialized xorb. Oversized keys/results, empty results, and failed
fallible reservations skip this optional cache without changing the verified
read result.

Hash-table/queue allocation slack is separate bounded bookkeeping;
this is not a whole-process RSS or reconstruction-memory limit. Caller-owned
results, transient decode buffers, and queued work need their own admission.

Separate store instances can share a `VerifiedXorbCache` with one aggregate
budget. The caller binds the namespace to the repository and storage authority.
Cache hits still pass the requesting store's read admission, and a cancelled
fill leaves later callers free to fetch the range.

`CacheConfig` controls service URL, cache/dedup mode, push warming, and TLS or
client-authentication material. The `remote-client` feature is required when a
remote service URL is configured; local caching remains available without it.

### Cache observations

`CachingStore::with_cache_observer` attaches an optional process-local observer
to the canonical routing path. It reports one completed attempt as the fixed
`memory`, `local`, or `service` source and `hit`, `miss`, or `failure` outcome,
plus verified bytes returned by hits. It also reports best-effort local
persistence failures separately because the verified origin or service result
remains usable.

Origin reads and writes are outside this observer; consumers
should combine these events with the storage transport's own metrics.

Observations contain no object path, repository, endpoint, or credential data.
The default observer is a no-op, so library callers pay no metrics-backend
dependency and can choose their own bounded aggregation. Errors intentionally
collapsed by `LocalCache` into a safe miss retain that established contract;
they remain visible in warning logs rather than being reclassified here.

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
