# crab-lfs

`crab-lfs` stores and verifies Git LFS object bytes in Crab object storage. It
owns the LFS object layout and SHA-256 integrity boundary, while leaving Git
LFS pointer parsing to [`crab-git`](../crab-git/README.md).

Each LFS pointer names a payload by SHA-256 and size. Verify both before
accepting the content. Stream large transfers to bound memory use.

## Architecture

![A Git pointer supplies the expected SHA-256 and size. The reader compares both against the downloaded LFS object.](../../diagram/crab-lfs/pointer.svg)

The **object ID** (OID) is the hexadecimal SHA-256 digest. The first four
characters split the storage key into two directories.

```text
OID       abcd…                    (shortened)
Key       {prefix}/lfs/objects/ab/cd/{full_oid}
```

Use [`LfsObjectStore`](src/object_store/mod.rs) for idempotent `put`,
bounded-memory `put_stream`, `get`, `exists` and `verify`. For a range
preview, see [why a receipt matters](docs/verification.md#prove-an-interactive-range).

## Usage

This example writes a small object to S3 and checks its bytes.

```rust
use bytes::Bytes;
use crab_lfs::LfsObjectStore;
use crab_storage::{StorageProviderKind, build_static_env_store};
use sha2::{Digest, Sha256};

async fn example() -> Result<(), Box<dyn std::error::Error>> {
    let store = build_static_env_store("models", StorageProviderKind::S3)?;
    let lfs = LfsObjectStore::new(store, "team/repository");
    let data = Bytes::from_static(b"large-object-content");
    let oid: [u8; 32] = Sha256::digest(&data).into();

    lfs.put(&oid, data.clone()).await?;
    assert_eq!(lfs.verify(&oid).await?, data);
    Ok(())
}
```

For large local files, use `put_stream(&oid, path)` so the upload uses bounded
multipart buffers and aborts an incomplete upload on hash failure. Use
`object_path_for` when a higher-level Crab read path needs the canonical object
key.

Local upload failures retain the filename, I/O error kind, and original OS
error through `std::error::Error::source()`. Callers can report file context
and inspect the underlying cause without parsing the message.

## Verification

| Task | Read |
| --- | --- |
| Stream a full object or preview a range | [Delivery and proof requirements](docs/verification.md) |
| Prepare a local file before publishing a pointer | [Atomic installation](docs/verification.md#install-a-local-payload) |
| Bound multipart uploads | [Part admission and abort](docs/verification.md#bound-multipart-uploads) |
| Validate a replica or the origin | [Copy and origin checks](docs/verification.md#verify-copies-and-origins) |
| Inspect lock races | [Lock ownership](docs/verification.md#lock-and-unlock-files) |
| Close a reader | [Session shutdown](docs/verification.md#drain-verification-jobs) |

## Boundaries

- [`crab-git`](../crab-git/README.md) parses and classifies the pointer blob.
- [`crab-storage`](../crab-storage/README.md) builds the object store and maps provider
  errors.
- The CLI and transfer-agent protocol remain in higher-level product crates.

The only content identity used here is the Git LFS SHA-256 OID. Crab-native
file hashes, shards, and Xorbs are owned by [`crab-xet`](../crab-xet/README.md).
