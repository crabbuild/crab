# Provider selection and CDN routes

[Back to crab-storage](../README.md)

```text
Conditional operation or origin receipt → provider store
Eligible immutable read → check size and deadline → CDN request
```

## Configure Azure signatures

Explicit Azure SAS credentials use the provider's SAS-string parser before
request query encoding. Percent-encoded signature characters must be decoded
exactly once; passing encoded strings as query-pair values corrupts signatures.
The local HTTP regression checks the value actually received by a server.

## Build an origin store

`build_probe_store` uses explicit credentials and disables transport retries for
interactive connection tests. Normal store construction keeps its retry policy;
callers still own the probe's overall deadline and credential-safe diagnostics.

`build_static_env_s3_store` pins a caller-resolved signing region while retaining
the default refreshable AWS credential chain, endpoint/addressing policy,
multipart support and transport identity. This lets generated server config
carry its discovered region into independent administration processes.

## Route immutable reads through a CDN

`CdnTransport` reads exact-length immutable bodies and ranges over HTTPS.
Its private request interface keeps the concrete HTTP connection pool inside
this crate, bounding `Send`/`Sync` proofs for downstream `Store` consumers.
`StoreLayout::cdn_object_namespace` classifies the physical repository and
global keys eligible for this transport.

The composing reader must establish
whole-object access and verify the returned bytes against authenticated
metadata. Conditional operations and origin receipts use the provider store.
For transport failures, only the initial edge GET can authorize an origin
restart.

A private viewer denial requires a successful recheck at the same
edge. Credential and recheck errors stay terminal through range batches.
Each release row limits full-object bytes, the total size of a ranged object,
the bytes in each range, and the operation deadline.

The limits use sizes from
the read owner and apply before obtaining an edge viewer credential. A native
read selected upfront keeps its ordinary deadline.
Streamed LFS and file-backed reads split an admitted object into requests no
larger than the qualified range size or the 8 MiB transport buffer.

File-backed transfers drain staging writes and recheck bound read authority
within the same deadline before returning the staged result.
CDN transfer diagnostics retain SHA-256 request fingerprints for joining
qualification fetches to provider logs. They include the requested byte
offset and length.

CloudFront and Front Door use
response request IDs. The Cloud CDN measurement worker opts into a
per-request User-Agent tag, which the backend bucket excludes from its cache key.
The public export digest comes from the verified receipt attached to the
selected route.
Qualification compares it independently of the viewer URL.

## Provider identity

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
See the [Cloudflare Worker setup](../../../crab/deploy/cdn/cloudflare/README.md).
