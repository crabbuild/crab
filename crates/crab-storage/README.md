# crab-storage

Use one `Store` API for S3, S3-compatible providers, Google Cloud Storage,
Azure Blob and local storage. Callers provide credentials and decide
which repository changes to publish.

## Find an object

For two repositories in the same bucket, a content-addressed chunk can
be shared while a branch name belongs to one repository.

```text
Bucket
├─ .crab/       shared xorbs and shards
├─ team/app/    refs, packs, locks and manifests for app
└─ team/docs/   separate repository state for docs
```

Check [StoreLayout](src/layout.rs) against the [key layout tests](src/layout_tests.rs)
before changing an object path.

`Store` supports conditional writes, staging, bounded reads and request
observers. Callers see provider-neutral `StorageError` values.

`put_if_absent` distinguishes a new immutable object
from an identical retry without a preceding HEAD, and streamed size/hash
verification uses the GET response metadata instead of a separate HEAD.

| Change | Reference |
| --- | --- |
| Select credentials, configure a probe or read through a CDN | [Providers and routes](docs/providers.md) |
| Bound requests, retries or transfers | [Transport and admission](docs/transport.md) |
| Verify an upload or streamed read | [Transfer integrity](docs/integrity.md) |

## Error classification

Classification and source retention are separate contracts in the current
storage API:

| Mapped error | Retained provider source |
| --- | --- |
| `NetworkTransient`, `NotSupported`, `ObjectStore` | Original `object_store::Error` |
| `Throttled` | Original provider error when mapped; local admission failures have no source |
| `StateConflict`, `NotFound`, `Forbidden` | Object path, without the provider source |
| `NoCredentials` | Neither provider source nor object path |

Generic throttling detection currently examines display text; it does not
extract a typed HTTP status or `Retry-After` header. Other generic errors map
to `NetworkTransient`. Auth-specific classification is a separate helper;
callers must invoke it explicitly. See `src/error_map.rs` for classification
and `src/retry.rs` for retry decisions.

## Usage

```rust
use bytes::Bytes;
use crab_storage::{StorageProviderKind, StoreLayout, build_static_env_store};

async fn example() -> Result<(), Box<dyn std::error::Error>> {
    let store = build_static_env_store("models", StorageProviderKind::S3)?;
    let layout = StoreLayout::new(store.clone(), "team/repository".to_owned());

    store
        .put(
            &layout.repo_path("example.txt"),
            Bytes::from_static(b"hello"),
        )
        .await?;
    let (body, _etag) = store
        .get_with_etag(&layout.repo_path("example.txt"))
        .await?;
    assert_eq!(&body[..], b"hello");
    Ok(())
}
```

Use `build_object_store` or `build_object_store_with_endpoint` when credentials
are already resolved by [`crab-auth`](../crab-auth/README.md). Use `cas_update` for
mutable manifest/ref state and `range_get` or `get_stream` for large immutable
objects.

`ObjectStoreCredentials` and `AzureAuthorization` omit secrets from `Debug`
output. Their string fields still contain credential material; pass those
fields only to the provider construction boundary.

## Design boundaries

- Provider credentials are inputs; credential resolution belongs to
  [`crab-auth`](../crab-auth/README.md).
- Metadata schemas and indexes belong to
  [`crab-metadata`](../crab-metadata/README.md).
- Caching belongs to [`crab-cache-store`](../crab-cache-store/README.md), which wraps
  this facade without changing origin semantics. The facade itself keeps only
  caller-attached, bounded retention of verified immutable reads and
  [copies on the local disk](docs/transport.md#keep-copies-on-the-local-disk).
- `Store::flush_staged_writes` is the publication barrier for protected pushes;
  finalizers must wait for it before committing metadata.

The crate enables the AWS, GCP, Azure, and filesystem `object_store` adapters
for its provider construction API. It has no Crab-specific runtime feature
flags; callers select the provider and optional behavior at the composition
boundary.

`build_explicit_store` consumes explicit credentials, endpoint and allow-HTTP
policy without provider environment overrides. It rejects default credential
chain selection and retains the built store's signing, multipart and target
identity capabilities. Azure logical identity retains account and container.
The existing environment-selection and grant-endpoint constructors retain their
caller policies; all share the provider construction implementation.
