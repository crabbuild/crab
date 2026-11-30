# crab-lfs

`crab-lfs` stores and verifies Git LFS object bytes in Crab object storage. It
owns the LFS object layout and SHA-256 integrity boundary, while leaving Git
LFS pointer parsing to [`crab-git`](../crab-git/README.md).

## Why it exists

An LFS pointer is only a small Git blob; the actual object can be many
gigabytes. Uploads and downloads need a provider-neutral address, idempotent
creation, bounded multipart memory, and verification that the bytes match the
pointer’s OID. Those guarantees belong beside the storage adapter rather than
inside Git parsing or CLI protocol code.

## Architecture

```text
Git LFS pointer (crab-git)
          │  SHA-256 OID
          ▼
LfsObjectStore(prefix)
          │
          ▼
{prefix}/lfs/objects/{aa}/{bb}/{oid}
          │
          ▼
verified bytes through crab-storage
```

`LfsObjectStore` provides idempotent `put`, bounded-memory `put_stream`,
`get`, `exists`, and `verify` operations. Its stream APIs let the direct Crab
CLI transfer path verify immutable objects while keeping file-sized payloads
out of memory.

`LfsObjectStore::stream_content` can use an authorized CDN for a full read
using the descriptor's OID and size. Streams and file downloads use bounded
ranges when qualified. If ranges are unavailable, an admitted whole object can
use one GET when it fits the 8 MiB response buffer. Streams hold the final bytes
until SHA-256 verification succeeds. CDN-aware streams also recheck any bound
online grant before returning buffered bytes. Partial reads require proof of the
native object version or a verified local descriptor.
Verified edge delivery and CLI local-cache evidence include a SHA-256
fingerprint of the physical object key so qualification can match the selected
payload without recording its path.

`local` shares local payload paths and storage-key precedence with CLI and SDK
callers. Its preparation snapshots verify SHA-256 and exact size while copying
into caller-owned scratch, then return the Blake3 digest for durable recovery.
`local::ObjectWriter` and `StagedObject` own the shared atomic local writer used
by CLI clean, extension transforms, migration and mounted publication. The writer
hashes incrementally, synchronizes its completed temporary file, and installs it
under the verified SHA-256 path. Installation precedes Git pointer publication.
The temporary owner removes abandoned output; failed Git publication can retain
valid content-addressed objects for retry. Atomic installation does not itself
prove directory-sync or power-loss recovery.

`LfsReadSession::read_local_range` verifies complete SHA-256 and exact size on
first selection. A bounded session cache then retains the opened file and
BLAKE3 proofs for 1 MiB blocks observed in that verified pass. Later ranges
read and verify every covered block before returning owned bytes. File metadata
or a matching pathname never substitutes for content verification; replacing
or unlinking the path cannot redirect a retained source. A failed range clears
that proof for a fresh later repair, while the failing call remains an error.

`read_opened_range` checks a caller-captured file through the same verifier.
It scopes proofs to source key, SHA-256, size and captured-source mode. Unlike
worktree selection, only block hashes survive between these operations; later
reads check their newly supplied descriptor. A cache owner can therefore drain
its session, release the file lease and reclaim disk space while an idle snapshot
retains bounded verification proofs. A proof never authorizes a pathname reopen.

`LfsReadCache` separates checked-source retention from verification jobs.
`LfsReadSession::new(cache.clone())` owns one independently drained operation;
its close releases that cache claim. Drop the shared cache after all sessions
close to release retained local sources. The default session owns a private
cache, preserving its close/release boundary.

The local cache retains at most 128 sources and 8 MiB of block hashes. Active claims
cannot be evicted into duplicate verifiers. If a proof cannot fit, that read
still performs full verification without retaining it. Payload buffers and other
sessions are separate resources. Only open-time `NotFound` returns absence;
other I/O or integrity failures remain errors. Callers resolve Git settings
before callbacks. Blocking reads retain shared process verification admission
after cancellation; session close drains jobs and releases its cache claim.
The last cache owner releases retained sources.
Retention is an acceleration cache, not a durable LFS GC-root/payload pin.

Streaming uploads use the storage facade for multipart start and completion;
protected writes stay under their staging prefix and enter the verified object
inventory only after successful completion. Empty payloads use an ordinary
verified object write because S3 requires parts for multipart completion.

Uploads and explicit `verify_size` record a validator-bound
receipt when the provider exposes an ETag or version, allowing later presence
checks to avoid re-reading the object body. `get_stream` never writes receipts.

A configured primary fallback can serve reads when a selected replica is stale
or unavailable; selected replicas are verified before exposing their stream so
corruption can trigger fallback without replaying emitted bytes.

Full `get_stream` reads without a replica fallback use one body request and
verify delivered SHA-256 and size. Range streams first establish whole-object
proof, then require matching strong ETag/version metadata for delivery. A
provider without a strong validator cannot serve a verified partial stream.

All streams check exact response framing and withhold their final bytes until
EOF verification succeeds, including for HTTP Content-Length consumers.
Dropping a stream is cancellation, not evidence that verification succeeded.

Streamed uploads admit at most four part futures, including the final partial
part. Read/assembly buffers and provider allocations sit outside that queue
bound. Uploads verify size and SHA-256 before completion.

Read, part, hash, and completion failures attempt multipart abort; a cleanup failure preserves
the original upload error. Await the operation to finish cleanup: dropping its
future or terminating the process cannot guarantee remote part reclamation.

Verified HTTP/range streams require a strong ETag or object version. The
response must match the version that passed verification; a same-size
replacement is rejected before its stream is returned. Without such a validator,
use `download_to_file`, which hashes the bytes from one read before succeeding.

Receipts use wire version 2 and verifier `crab-lfs/3`. They bind the canonical
transport identity in addition to SHA-256, key, size and provider validators.
Scoped routes and unbound stores cannot reuse or record a canonical receipt:
opaque tokens from distinct stores may coincide. Ordinary verified reads still
work through fresh hashing.

The `v2.0.0-alpha.1` release wrote wire version 1 / verifier 2 receipts without
transport binding. Those and earlier receipts are cache misses after upgrade;
file data is preserved. Explicit verification rewrites eligible receipts with
the new binding, while reads stay read-only. An upgrade may therefore require
one full-object verification before later range reuse. New uploads never bind
verified input bytes to an unrelated later HEAD response; receipts retain the
identity of the verified GET or acknowledged PUT.

`verify_origin(oid, expected_size)` performs a fresh SHA-256 and exact-size check
without reading/writing verification receipts or using the configured fallback.
Supply an origin-only store and bound the expected size and request deadline at
the caller. It checks response metadata before consuming the body and rejects
streams that exceed it.

Four body verifications may run per process; hashing
runs on blocking workers that retain admission after caller cancellation. The
ordinary receipt-aware path uses the same body verifier when a receipt misses.

`LfsLockManager` owns the shared CAS-backed file-lock format used by both
`crab-server` and the direct-storage CLI. LFS records remain at
`{prefix}/lfs/locks/{blake3(path)}`; native locks use `locks/files`.
Format 2 requires an explicit account UUID, local, organization automation,
or direct-storage advisory authority. The retained `owner` string is historical
display text and never selects hosted permissions. Direct-storage Git identity
labels cannot acquire a hosted account's lock.

Each namespace requires a complete source-bound inventory certificate before
ordinary reads or writes. `lock::preparation` exposes bounded inspection,
reviewed retirement and two-pass certification for operators who have drained
HTTP and direct-storage writers. Its private legacy decoder never maps an old
string to a current account or service. Explicit retirement preserves exact
original bytes in immutable evidence before CAS-releasing the old record with
a typed retired authority; the holder can then reissue a new lock after cutover.
Retired authority is invalid on active records. Old binaries must remain drained;
mixed-format serving and automatic ownership adoption are unsupported.

Malformed records retain their object key and typed `serde_json::Error` source.
`unlock_with_id` and `force_unlock_with_id` preserve holder/ID checks across a
CAS tombstone and return an exact existing tombstone on retry. Expired locks can
be replaced only through CAS; a stale ID cannot release a replacement. Shared
force release reports `NotFound` for absence, while the CLI deliberately keeps
its tagged path-only force-release success behavior. CLI lock mutations share
the hosted publication lease; direct-storage pre-push checks remain advisory.

## Usage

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

## Boundaries

- [`crab-git`](../crab-git/README.md) parses and classifies the pointer blob.
- [`crab-storage`](../crab-storage/README.md) builds the object store and maps provider
  errors.
- The CLI and transfer-agent protocol remain in higher-level product crates.

The only content identity used here is the Git LFS SHA-256 OID. Crab-native
file hashes, shards, and Xorbs are owned by [`crab-xet`](../crab-xet/README.md).

Callers with explicit shutdown obligations use `get_stream_with_session` and an
`LfsReadSession`. Drop outstanding read futures and streams before awaiting
session close. Both receipt-miss preverification and full delivery register
blocking SHA-256 jobs with this session; close drains started jobs after a
cancelled join and rejects new verification work. The native pointer helper
closes an operation session before acknowledging each query, while retaining
its file-owned proof cache. SDK content operations share snapshot-owned proof
retention and drain their own verification sessions.

Remote proof retention accepts at most 128 validator records and 8 MiB. A record
binds SHA-256, size, object key, process store incarnation and an explicit
canonical transport identity. Every reuse compares fresh HEAD metadata, and
range delivery still requires its GET to match the verified strong validator.
A mismatch discards the cached record before fresh verification. Routed or
unbound transports verify through the ordinary path; opaque validators cannot
carry proof across stores. Only verified GET bytes or existing valid receipts
populate retention; full delivery records proof after successful EOF. These
reads do not write receipts. The ordinary `get_stream`
entry point retains its existing global verification admission contract.
