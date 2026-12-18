# crab-storage

Explicit Azure SAS credentials use the provider's SAS-string parser before
request query encoding. Percent-encoded signature characters must be decoded
exactly once; passing encoded strings as query-pair values corrupts signatures.
The local HTTP regression checks the value actually received by a server.

`crab-storage` is Crab’s provider-neutral object-store boundary. It turns
S3, S3-compatible, GCS, Azure Blob, and local object stores into one `Store`
facade with stable paths, retries, conditional writes, range reads, and
integrity-aware errors.

`build_probe_store` uses explicit credentials and disables transport retries for
interactive connection tests. Normal store construction keeps its retry policy;
callers still own the probe's overall deadline and credential-safe diagnostics.

`build_static_env_s3_store` pins a caller-resolved signing region while retaining
the default refreshable AWS credential chain, endpoint/addressing policy,
multipart support and transport identity. This lets generated server config
carry its discovered region into independent administration processes.

`CdnTransport` reads exact-length immutable bodies and ranges over HTTPS.
Its private request interface keeps the concrete HTTP connection pool inside
this crate, bounding `Send`/`Sync` proofs for downstream `Store` consumers.
`StoreLayout::cdn_object_namespace` classifies the physical repository and
global keys eligible for this transport. The composing reader must establish
whole-object access and verify the returned bytes against authenticated
metadata. Conditional operations and origin receipts use the provider store.
For transport failures, only the initial edge GET can authorize an origin
restart. A private viewer denial requires a successful recheck at the same
edge. Credential and recheck errors stay terminal through range batches.
Each release row limits full-object bytes, the total size of a ranged object,
the bytes in each range, and the operation deadline. The limits use sizes from
the read owner and apply before obtaining an edge viewer credential. A native
read selected upfront keeps its ordinary deadline.
Streamed LFS and file-backed reads split an admitted object into requests no
larger than the qualified range size or the 8 MiB transport buffer.
File-backed transfers drain staging writes and recheck bound read authority
within the same deadline before returning the staged result.
CDN transfer diagnostics retain SHA-256 request fingerprints for joining
qualification fetches to provider logs. They include the requested byte
offset and length. CloudFront and Front Door use
response request IDs. The Cloud CDN measurement worker opts into a
per-request User-Agent tag, which the backend bucket excludes from its cache key.
The public export digest comes from the verified receipt attached to the
selected route. Qualification compares it independently of the viewer URL.

## Why it exists

Every higher layer needs object storage, but none should duplicate provider
construction, URL handling, retry classification, or the Crab storage layout.
Keeping those decisions here makes a write through S3 behave like a write
through GCS, and makes CAS failures distinguishable from transient transport
failures.

## Architecture

```text
provider credentials / URL
            │
            ▼
   provider_store + options
            │
            ▼
       Store facade
   ┌────────┼─────────┐
   │        │         │
 layout   retry    CAS / ranges / streams
   │        │         │
   └────────┴─────────┘
            │
            ▼
       object_store
```

`StoreLayout` routes content-addressed objects such as shards and xorbs to a
global `.crab/` prefix while keeping manifests, refs, packs, and locks under a
repository prefix. `Store` adds conditional create/update, optional staged
writes, bounded reads, byte/request observers, and provider-neutral
`StorageError` values. `put_if_absent` distinguishes a new immutable object
from an identical retry without a preceding HEAD, and streamed size/hash
verification uses the GET response metadata instead of a separate HEAD.

`create_or_read_immutable` retains both ETag and version from the successful
PUT, verified readback, or occupied-key GET alongside its outcome. Origin proof
consumers must carry that identity with the verified bytes; a later HEAD may
observe another object version. Occupied-key bytes still require caller validation.

`Store::verify_bounded` combines that content-hash contract with pre-body size
admission and streamed length checks. It uses one GET for a successful read;
the limit applies to buffered encoded bytes, not the caller's decoded objects.

Readback-required immutable writes use that same bounded verifier and corruption
retry: one corrupt hash response permits one more GET, while persistent corruption
still fails. An acknowledged PUT is not replayed during verification. A successful
logical create carries the ETag and version from the hash-verified GET, including
when that response follows a corrupt read.

Checksum-qualified writes still skip
readback, and occupied logical content addresses still return their body for
caller validation rather than requiring the candidate's physical encoding.

The admission token cancels pending admission, response headers, streamed
body reads and pending listings without retrying the cancellation.

### Read transport and admission

`ReadProgress` observes physical origin response-body consumption through
`ReadAdmission::received`, independently of `bytes` budget reservations. It
counts partial failures, rejected chunks and repeated bytes in resumed ranges;
headers, connection setup, local files and cache copies do not contribute.
Counters are explicitly shared by their caller and use a bounded coalescing
channel. Attaching observation preserves existing cancellation and admission.
Managed HTTP gateways report the same receipts through `read_transport`.

`read_prefix_target_identity` supplies resolved target proof only when every
read under the requested prefix uses the bound transport. Overlapping scoped
read or staging routes disable that proof: a routed child can otherwise make
LIST and GET observe different stores with coincident ETags. Disjoint payload
routes and admission/observation wrappers preserve the prefix's proof.

`Store::with_verified_read_cache` attaches a bounded, process-local
`VerifiedReadCache` that clones share. Origin `read_verified` reads,
`read_retained`, and caller-paired `reuse_verified`/`verify_and_retain` key
entries by store instance, bound transport target, path and exact range of at
most 64 KiB. Routed and staged prefixes are never retained. Every hit runs the
caller's verifier again; a rejected hit is dropped and the origin answers.
Retained bytes can outlive the origin object, so strict presence proofs use
`without_cdn_route`, which drops both edge routes and retention.

`read_retained_body` uses the same byte budget and 64 KiB entry limit for
complete GETs with fresh listing proof. These entries have a separate
authority scope and retain both provider receipt fields. The caller checks
listed size and identity on warm and cold reads. Only matching, verified
bodies enter retention. Strict origin reads, CDN routes and unbound targets
bypass it. A receipt from retention cannot authorize a conditional write.

Signed-range acceleration is used only when no object-store read wrapper is
required. Routed reads, caller admission/cancellation, and lifecycle observers
keep the canonical transport path; direct HTTP must not bypass their policy or
accounting. Attaching a signer later does not change that choice. Explicit URL
signing remains available, and unwrapped reads retain the accelerated path.

Signed responses require one valid `Content-Range` matching the requested
offsets before any payload is exposed. Missing, ambiguous, overflowing, or
wrong-offset headers are corruption even when the body length is correct.

Signed file extraction also takes the operation cancellation token. Network and
retry waits stop cooperatively; sibling failures cancel the other downloads and
all local writers flush before return. This is a drain-on-return contract, not
permission to drop the enclosing future before removing its private destination.

`Store::with_read_admission` adds caller-owned asynchronous GET/HEAD/listing admission
after read-route configuration. The supplied policy is shared by clones and
read routes, including access through `inner()`. Crab-built cloud providers
charge HTTP attempts, listing pages and consumed response bytes. Their body
polls retain the same admission scope, including provider range-resume requests
after response headers have returned. Other stores reserve the advertised body
size before payload polling. Both paths reject body length mismatches.

`ReadRejected` preserves the caller source and is fatal
through storage/cache/I/O wrappers. Admission and response-framing failures use
a non-retryable object_store envelope so SlateDB cannot retry them indefinitely.
The typed source remains authoritative: the Store facade still retries framing
corruption once, while admission rejection is terminal.

Each listing invocation charges one request; streaming listings defer admission
and backend construction until first poll.

Admission rejection remains latched through provider body retries, preventing
a second request from escaping an exhausted owner. Writes retain their existing
behavior.

### Provider identity

Provider builders also bind `Store::target_identity` to credential-free
transport configuration: provider, bucket/container, effective endpoint and
addressing context. Endpoint URL host/port normalization preserves path case;
credentials, query strings and fragments are rejected in endpoint URLs. GCS
service-account endpoint selection is pinned before the provider loads the
credentials, so file rotation cannot redirect an already identified target.

This digest is separate from the established `BucketIdentity` used for logical
cross-scheme comparison and cache keys. Raw `Store::new` wrappers have no target
identity; integrity callers must not infer one from their display text.

Public Azure CDN activation accepts management-plane authorization from its
caller. Storage verifies the ARM resource documents against the sealed receipt
and the selected data-plane endpoint before installing the route.

An account-qualified Cloudflare R2 endpoint selects a distinct private CDN
policy while preserving the S3-compatible storage identity. The direct CLI
qualification build binds the Worker to the selected bucket and repository.
See the [Cloudflare Worker setup](../../crab/deploy/cdn/cloudflare/README.md).

### Upload integrity and multipart transfer

Official AWS S3 builders send an explicit SHA-256 upload checksum and expose
that provider-validated integrity evidence through `Store`. Custom S3
endpoints, GCS, Azure, URL-parsed stores, and raw `Store::new` wrappers remain
readback-required; endpoint names and ETags never qualify an immutable write.

Uploads divide existing byte buffers into zero-copy 8 MiB HTTP frames so
multi-GiB objects do not exceed macOS's vectored-write limit.

`provider_store::build_s3_transfer_store` enables checksum verification
for delegated LFS uploads on a separate connection pool. It retains the
canonical bucket, region and endpoint. `Store::s3_sha256_proof` uses a
signed origin HEAD with checksum mode enabled. It accepts an exact size
and a matching provider SHA-256 for a full object or a one-part copy.
For a one-part composite, SHA-256 hashes the binary digest of that part.
User metadata and ETags cannot establish this proof. Missing, ambiguous
or unsupported headers require the caller's normal verification path.

S3 create-only bodies of at least 32 MiB use multipart transfer with 16 MiB parts and at most
four active parts per built store, shared by its clones. Part planning grows
the part size when necessary to stay within 10,000 parts. Each part retries its
explicit index, preserving ordering after an uncertain response. Completion
carries `If-None-Match: *`; an occupied destination is never overwritten. The
scoped transport condition does not affect ordinary multipart overwrites,
small creates, or mutable CAS.

Returned errors await abort; dropping an upload
schedules abort. Process crashes still require provider multipart-expiration
policy. Immutable readback and checksum contracts remain unchanged, and
same-content conflicts stream their hash verification without buffering
another complete body.

Raw URL-parsed stores retain the dependency's own upload
behavior; Crab-built S3 providers own automatic conditional multipart selection.

Non-resumable multipart uploads use one bounded part queue with or without a
progress callback. Part and completion failures attempt abort before returning;
an abort failure does not replace the original error used for retry decisions.

Crab-built S3 multipart handles retry each part at its original explicit index,
including file-backed generated response-pack uploads during clone and fetch.
They share the four-part admission limit with automatic immutable uploads;
ordinary multipart completion retains overwrite semantics. Dropping an active
handle schedules abort without publishing it.

Durable resumable uploads keep their journal lease and recovery protocol.

### Stream verification and file downloads

Stream responses must match the requested range, including EOF clamping. Drain
the stream through EOF to validate its declared length: short or oversized bodies
return `CorruptObject`. Provider errors retain their existing classification.

Use `Store::range_get_with_meta` for buffered reads that need the provider
generation from the same response. The operation charges a range request,
checks framing through EOF, and retries the complete bounded read on transient
transport errors. A requested end beyond EOF returns the available bytes.

File downloads share one bounded download path. Returned errors trigger a
best-effort removal of partial files; callers own cleanup if they cancel by
dropping the future. No check requires buffering the complete object.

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
  caller-attached, bounded retention of verified immutable reads.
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

## Private maintenance spills

`scratch::ScratchSpace` owns bounded immutable local spill files. `temporary`
selects platform temporary storage; `create` accepts an existing private parent.
It admits live bytes before creation and verifies exact length, EOF and Blake3 on reads. References cannot cross workspace identities.

Catalog maintenance uses it to replace repeated remote joins with sorted local
reductions. This does not change foreground metadata reads or provider routing.

Every blocking operation pins its directory until the worker exits, even when its
awaiting future is dropped. `close` drains those workers before removing the root;
callers retain primary validation errors while reporting cleanup failures. Drop
performs best-effort off-thread cleanup after the last owner exits. No SlateDB,
SQLite, new dependency or additional configuration is introduced by this transport.

The `test-support` `CountingObjectStore::cancel_after_put` hook arms one
cancellation after a successful PUT beneath a selected component prefix. It
leaves failed writes and unrelated keys untouched, so publication tests can
separate immutable-preparation cancellation from cancellation after visibility.

## Large immutable transfers

Large immutable Git transfers use `Store::get_parallel_stream` and
`Store::get_parallel_range_stream`: ranges larger than 512 MiB use ordered 32 MiB requests. Four active or queued
range buffers are shared across store clones, bounding internal buffering to
128 MiB. Capacity is reserved in source order and retained through ordered delivery.

HEAD captures the source size and any available identity tokens; later requests
retain those tokens, validate exact response framing, and retry complete private
ranges. Cache-only metadata may lack origin identity, so complete caller hash
verification remains mandatory when an origin response enriches that metadata.

All ranges use the normal routing, admission and observation path, including
caller-owned origin concurrency for each request through body completion.
Cancellation or dropping the stream stops pending reads; callers still verify the complete
content hash. Small ranges retain one streaming GET without an extra HEAD.

`get_immutable_bounded` applies the same transfer policy when authenticated capsule
decoders require a complete resident body. Its declared byte ceiling is checked
before allocation; small bodies retain the existing bounded single-GET retry
path. The complete returned body is caller-owned memory, separate from the
128 MiB transfer-buffer budget; callers still verify its content commitment.
