# Verify transfers

[Back to crab-storage](../README.md)

```text
Immutable write
  ├─ Qualified provider checksum → verify the proof
  └─ No qualified proof → read back and verify the object
```

## Upload integrity and multipart transfer

Official AWS S3 builders send an explicit SHA-256 upload checksum and expose
that provider-validated integrity evidence through `Store`. Ordinary writes
to custom S3 endpoints, GCS, Azure, URL-parsed stores and raw `Store::new`
wrappers require readback. Endpoint names and ETags never qualify an
immutable write.

`Store::put_direct_capsule` requests a signed SHA-256 checksum on a
conditional S3 PUT for capsules up to and including 128 MiB. A custom
S3 endpoint must return exactly one matching full-object checksum on
that request to avoid readback. Missing or ambiguous evidence still
requires full byte verification before ref publication.

A verified direct create can skip local BLAKE3 passes over the upload.
An occupied key still requires a content match. Staged writes still record
their digest. For a custom S3 endpoint with static keys, the checksum and
ref clients share one HTTP pool per store. Each request keeps its own
signature and write condition. The ref update waits for verified creation.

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

Other S3 create-only bodies of at least 32 MiB and direct capsules over
128 MiB use multipart transfer with 16 MiB parts and at most
four active parts per built store, shared by its clones. Part planning grows
the part size when necessary to stay within 10,000 parts.

Each part retries its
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

## Stream verification and file downloads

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
