# crab-storage

Root `AGENTS.md` and `crates/AGENTS.md` apply. Read
`crates/crab-storage/README.md` for crate usage. Paths below are repository-root-relative.

## Purpose and ownership

Owns provider construction, object paths, conditional writes, transport retries, and storage errors. Auth resolves credentials; callers supply mutation and publication policy.

## Read first

1. `crates/crab-storage/src/lib.rs` — Store facade and exports.
2. `crates/crab-storage/src/layout.rs` — `StoreLayout / canonical_global_content_path`: global versus repository key routing.
3. `crates/crab-storage/src/store/mod.rs` — `Store`: read/write operations and observers.
4. `crates/crab-storage/src/cas.rs` — `cas_update_bounded`: bounded load/mutate/conditional-write loop.
5. `crates/crab-storage/src/error_map.rs` — `classify_auth_error / map_object_store_error`: dependency error classification.

Trace one path: `crates/crab-auth-store/src/lib.rs` (credential conversion) → provider
builders in `crates/crab-storage/src/provider_store/mod.rs` → object_store builders.
For protocol changes, resolve their locked version from Cargo.lock and read the
dependency source before asserting provider behavior.

## Common changes

| Task | Start here | Also inspect |
| --- | --- | --- |
| CAS behavior | `crates/crab-storage/src/cas.rs` | `crates/crab-metadata/src/manifest_store.rs` |
| Provider or target identity | `crates/crab-storage/src/provider_store/mod.rs` | `crates/crab-auth-store/src/lib.rs` |
| Object key layout | `crates/crab-storage/src/layout.rs` | `crates/crab-cache/src/path_class.rs` |
| Global capsule hint paths | `StoreLayout::capsule_chunk_index_path / capsule_chunk_pages_prefix` in `layout.rs` | `crab-metadata::capsule_protocol::CapsuleChunkIndex` and bucket GC |
| Private local spills | `crates/crab-storage/src/scratch.rs` | `crates/crab-metadata/src/capsule_protocol/pointer/object/reader/inspection.rs` |

## Invariants

- Validate response ranges before exposing a stream and drain through EOF to
  prove its declared length. File downloads share bounded validation and remove
  partial destinations on returned errors (best-effort). Callers own cancellation
  cleanup; transport errors retain their source.
  Source: `crates/crab-storage/src/store/mod.rs` (`get_stream`, `range_get_with_meta`, `download_to_path_bounded`).

- Non-resumable multipart completion uses `crab_storage::multipart::complete_upload`: abort on failure, preserve the completion error, and await cleanup before retry. Durable journal sessions retain their separate recovery protocol.
  Source: `crates/crab-storage/src/multipart.rs`.
- Stream producers pair `Store::create_multipart_upload` with
  `Store::complete_multipart_upload` when their verified bytes must enter a
  protected staging inventory. Supply the digest and length of the exact parts;
  failed completion must not record a staged object.

- Preserve throttling's optional provider source through product conversions;
  local admission errors use no source. Retry classification uses the hint,
  while read diagnostics retain the original chain rather than cloning errors.
  Sources: `crates/crab-storage/src/error_map.rs`, `crates/crab-cli/src/core/error/mod.rs`.
- `Store::with_pending_objects` serves accepted objects that the origin lacks to
  body reads only. HEAD, LIST, signed reads and every write still describe the
  origin, so no caller can mistake a pending object for a stored one. A ranged read
  copies its part. Whoever accepted the object counts its memory until the last
  reader is done, and a cached slice would never be.
  Source: `crates/crab-storage/src/pending.rs`.
- Keep CAS conditional create/update and conflict handling distinct from transport retry. The mutation callback may be evaluated more than once.
  Source: `crates/crab-storage/src/cas.rs`.
- S3 large create-only writes complete multipart with `If-None-Match: *`.
  Part retries reuse explicit indices; the scoped completion condition must
  never affect ordinary multipart overwrites or mutable CAS. Returned failures
  await abort; cancellation schedules abort. Source and regression tests:
  `crates/crab-storage/src/s3_upload.rs` and `s3_upload_tests.rs`.
- Large immutable range streams use shared bounded request admission, pin the
  captured source identity and preserve ordered output for caller hash checks.
  Range retries must not expose partial bytes or bypass read admission.
  Complete-body consumers use `get_immutable_bounded` and retain full hash
  checks; materialized body memory is separate from transfer buffering.
  Source and sibling tests in `crates/crab-storage/src/store/parallel_read.rs` and `parallel_read_tests.rs`.
- Check both loaded and newly serialized CAS object sizes; a successful write must remain within the same read ceiling.
  Source: `crates/crab-storage/src/cas.rs`.
- Logical bucket identity and credential-free transport target identity serve different consumers; do not derive the latter from display text.
  Source: `crates/crab-storage/src/identity.rs`.

- Verified read retention binds bytes to the store instance, transport target,
  path and exact range or scoped whole body. `read_retained_body` requires
  fresh listed size and provider identity proof on every reuse. A cached
  receipt cannot authorize a write. Routed or staged prefixes, CDN routes
  and `without_cdn_route` stores never reuse it. Hits run the verifier again and a
  rejected hit is dropped. Pass only this store's origin bytes to
  `verify_and_retain`. Source and sibling tests in
  `crates/crab-storage/src/store/verified_cache.rs` and `verified_cache_tests.rs`.

- `LocalBlocks` hold unverified copies of immutable origin bytes. Read through them with
  `range_get_immutable` only where the caller checks the content, and call
  `drop_local_blocks` when that check fails. They skip what verified retention skips,
  and pending objects. Wrap the origin that fills them together with `inner`, or a load
  escapes its observers. Each reader pays for its own range, never for the neighbours
  that a load brings along. `load_local_blocks` can leave ranges out or fail, and tells
  nobody. So nothing may rely on what it loads.
  Source: `crates/crab-storage/src/store/local_blocks.rs`.

- Explicit CDN diagnostics use only admitted immutable read forms. They
  prove both edge reads against a bounded, verified native object before
  checking mutable-root denial with the same viewer. Only the diagnostic
  path sends a mutable GET to the edge and it inspects status.
  Sources: `crates/crab-storage/src/store/cdn_read.rs`, `crates/crab-cli/src/cmd/doctor/cdn.rs`.

- HTTPS public CDN routes pin the operator-approved publication receipt before
  use. Check the selected physical origin, viewer and repository binding, then
  require exact key membership and descriptor size before sending an edge GET
  or range. Unlisted native objects remain readable through the selected origin.
  Sources: `crates/crab-storage/src/cdn/publication.rs`, `crates/crab-storage/src/store/cdn_read.rs`.

- Private spill writes admit live bytes first; reads verify committed length/hash.
  Blocking workers pin directory ownership through cancelled futures. Await close
  on normal and returned-error paths; drop defers cleanup until the last worker owner
  exits. Source: `crates/crab-storage/src/scratch.rs`.

## Features and platform

Empty default; `test-support` exposes shared test helpers.
`provider-cdn-qualification` enables HTTPS fixture routes and is reserved for
dedicated qualification builds. Release HTTPS routes require an exact match
to a provider, access mode, consumer, immutable family and authorization profile
in `src/cdn/qualified-scopes.txt`. S3/GCS/Azure/fs capabilities are dependency
features. Read the locked object_store ObjectStore/PutMode/UpdateVersion
contract before changing conditions or error mapping. Live provider behavior
needs dedicated credentials and CI.

## Verification

Tests in `crates/crab-storage/src/provider_store/tests.rs` exercise construction; `crates/crab-storage/src/cas_tests.rs` covers conditional updates and size ceilings.

Run from repository root; root `AGENTS.md` owns build directories and caching.

```sh
cargo test -p crab-storage --locked --lib provider_store
cargo test -p crab-storage --locked --lib cas::tests
```

These are focused checks, not full runtime qualification. Use affected-consumer
checks and dedicated CI for broader behavior; existing interface/behavior slices
are in `crab/scripts/check-crate-interface-builds.py` and
`crab/scripts/check-crate-behavior.py`.

## Related documentation

- `crates/crab-storage/README.md` — usage and detailed contracts.
- `crates/crab-storage/Cargo.toml` — dependency and feature authority.

Update this guide when entry points, ownership, invariants, features, or test
routes change. Keep detailed API preconditions in rustdoc rather than copying
them into a second specification.
