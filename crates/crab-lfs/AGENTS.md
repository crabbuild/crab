# crab-lfs

Root `AGENTS.md` and `crates/AGENTS.md` apply. Read
`crates/crab-lfs/README.md` for crate usage. Paths below are repository-root-relative.

## Purpose and ownership

Owns LFS object layout, SHA-256 byte verification, receipts, and file-lock storage. crab-git owns pointer parsing; CLI/server layers own protocol and authorization.
`src/local.rs` also owns local payload paths, storage override precedence and
verified preparation snapshots shared by CLI and SDK callers. Its ObjectWriter
and StagedObject supply the canonical local writer for CLI clean/extensions/
migration and VFS pointer publication.

## Read first

1. `crates/crab-lfs/src/lib.rs` — payload and lock entry points.
2. `crates/crab-lfs/src/read_cache.rs` and `read_session.rs` — bounded proof retention and independently drained verification jobs.
3. `crates/crab-lfs/src/object_store.rs` — `LfsObjectStore`: upload/download integrity and receipts.
4. `crates/crab-lfs/src/object_store/origin.rs` — `inspect`: fresh bounded origin verification.
5. `crates/crab-lfs/src/lock/mod.rs` — `LfsLockManager::unlock_with_id`: holder identity and CAS tombstones.

Trace one transfer path: `crab/src/lfs/transfer_agent.rs` →
`LfsObjectStore::put_stream_with_size` in
`crates/crab-lfs/src/object_store.rs` → `Store`/multipart transport from
`crates/crab-storage/src/store.rs`. Trace lock protocol composition separately
through `crates/crab-server/src/git/lfs/mod.rs`.

## Common changes

| Task | Start here | Also inspect |
| --- | --- | --- |
| Transfer integrity | `crates/crab-lfs/src/object_store.rs` | `crab/src/lfs/transfer_agent.rs` |
| Origin proof | `crates/crab-lfs/src/object_store/origin.rs` | `crates/crab-read/src/dependency_proof.rs` |
| Lock/unlock races | `crates/crab-lfs/src/lock/mod.rs` | `crab/src/cmd/lfs/locks.rs`, `crab/src/lfs/locking.rs` |

The HTTP server and direct-storage CLI use the shared `LfsLockManager` and strict
format-2 `LockRecord`. `src/lock/model.rs` owns typed advisory authority;
`src/lock/preparation/mod.rs` alone reads the tagged string-owner record for explicit
source-bound retirement. The CLI mutation lease lives in
`crab/src/lfs/locking.rs`; authorization remains with the product caller.
`owner` is historical display text, never a hosted account, local or service key.
Both LFS and native file-lock namespaces require complete drained inventory
certificates. Old binaries and unprepared lock records cannot join serving.

## Invariants

- Bind a receipt to the canonical transport and metadata returned with verified
  bytes, never a later HEAD. Routed/unbound reads cannot reuse canonical receipts. Serving a second response requires matching strong ETag/version identity;
  old verifier receipts cannot establish that proof.
  Source: `crates/crab-lfs/src/object_store.rs`.

- Non-resumable multipart completion uses `crab_storage::multipart::complete_upload`: abort on failure, preserve the completion error, and await cleanup before retry. Durable journal sessions retain their separate recovery protocol.
  Source: `crates/crab-storage/src/multipart.rs`.

- Route full and final partial upload parts through the same admission helper;
  the EOF tail must not exceed the four-part queue bound.
  Source: `crates/crab-lfs/src/object_store.rs`.
- Multipart uploads begin and complete through `crab_storage::Store`, which
  routes protected writes and records their verified size and Blake3 inventory.
  Calling the raw origin handle bypasses staging and can expose unpublished data.
- `LfsReadSession::read_local_range` verifies whole SHA-256/size once before
  retaining its opened source and bounded 1 MiB block proofs. Later ranges prove
  every covered block; metadata/path identity alone is insufficient. Cache
  pressure evicts only inactive claims; unretained reads still verify fully.
  A failed read clears its proof for later repair without selecting remote in
  that call. Operation-session close drains jobs and releases its cache claim;
  the last cache owner releases retained sources. Native query acknowledgements
  follow per-operation drain. This is not a durable GC pin.
  Only open-time absence may select remote. Resolve Git settings outside data
  callbacks. Tracked jobs retain global verification admission after cancellation.
- `LfsReadSession::read_opened_range` uses an already-captured descriptor through
  that same verifier. Proof keys bind source key, SHA-256 and declared size;
  an ambient pathname cannot redirect the read. Captured proofs retain only
  block hashes between operations; each read checks its supplied descriptor.
  External cache owners retain their lease through delivery and drain jobs
  before finishing it. Do not retain a descriptor beyond its eviction lease.
- Remote read-proof retention requires a bound canonical transport and fresh
  matching HEAD metadata. GET delivery still matches that verified validator;
  store incarnation, target, key and SHA-256 cannot cross cache authority.
  Routed/unbound reads keep fresh verification. Full reads retain only verified
  response metadata at EOF, never a later HEAD. No read writes receipts.
- Keep declared SHA-256 identity and size verification together; presence or a matching path alone does not prove object bytes.
  Source: `crates/crab-lfs/src/object_store.rs`.
- Fresh origin verification differs from receipt-aware reads and replica fallback; callers needing publication proof must retain the origin-only boundary.
  Source: `crates/crab-lfs/src/object_store/origin.rs`.
- Retain the typed JSON cause and object key when decoding lock records. Do
  not collapse corrupt metadata into absence or a display-only error.
- Release locks with holder/ID checks and CAS tombstones; a stale unlock must
  not remove a replacement lock. An exact owner/ID retry must return the
  existing tombstone so a lost HTTP response is recoverable.
  Source: `crates/crab-lfs/src/lock/mod.rs`.

## Features and platform

No declared Cargo features. Local object-store tests do not prove provider multipart/conditional-write behavior; inspect crab-storage and the locked object_store contract before changing those calls.

## Verification

Inline object_store tests cover hash rejection and streamed round trips. Inline lock tests include force_unlock_id_mismatch_preserves_replacement_lock.

Run from repository root. The target below is the example for worktree `089c`;
replace it with a unique directory for your checkout. Before compilation, verify
`$HOME/Workspace` resolves to the mounted workspace volume and the target is
writable. Stop if unavailable; never fall back to a local target directory.

```sh
CARGO_TARGET_DIR="$HOME/Workspace/crabbuild-target/crab-089c" cargo test -p crab-lfs --locked --lib object_store::tests
CARGO_TARGET_DIR="$HOME/Workspace/crabbuild-target/crab-089c" cargo test -p crab-lfs --locked --lib lock::tests
```

These are focused checks, not full runtime qualification. Use affected-consumer
checks and dedicated CI for broader behavior; existing interface/behavior slices
are in `crab/scripts/check-crate-interface-builds.py` and
`crab/scripts/check-crate-behavior.py`.

## Related documentation

- `crates/crab-lfs/README.md` — usage and detailed contracts.
- `crates/crab-lfs/Cargo.toml` — dependency and feature authority.

Update this guide when entry points, ownership, invariants, features, or test
routes change. Keep detailed API preconditions in rustdoc rather than copying
them into a second specification.
