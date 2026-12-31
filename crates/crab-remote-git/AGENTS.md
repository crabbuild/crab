# crab-remote-git

Root `AGENTS.md` and `crates/AGENTS.md` apply. Read
`crates/crab-remote-git/README.md` for crate usage. Paths below are repository-root-relative.

## Purpose and ownership

Owns bounded filesystem-free Git reads from caller-validated captured metadata, authenticated catalogs, and immutable packs. Caller authorization and resolved placement identity precede repository opening; logical Xet hydration belongs to crab-read.

## Read first

1. `crates/crab-remote-git/src/lib.rs` — supported public API.
2. `crates/crab-remote-git/src/repository.rs` — `RemoteGitRepository::from_snapshot / RepositoryIdentity`: identity and immutable capture binding.
3. `crates/crab-remote-git/src/snapshot/mod.rs` — `RemoteGitSnapshot`: pinned commit/tree operations.
4. `crates/crab-remote-git/src/tree_listing.rs` — bounded prefix/continuation blob pages in canonical Git path order.
5. `crates/crab-remote-git/src/operation/mod.rs` — `OperationContext::finish`: budgets, cancellation, and explicit finish.
6. `crates/crab-remote-git/src/reader/mod.rs` — `RemoteGitReader::read_with_session`: object lookup and verified decoding.

Trace one path: service capture in `crates/crab-remote/src/browse_indexes.rs`
→ `CapsuleRepositoryView::git_repository_from_store` in
`crates/crab-read/src/capsule_protocol/mod.rs`
→ `RemoteGitRepository::from_snapshot_with_lookup_sources` in
`crates/crab-remote-git/src/repository.rs`. The caller owns live Capsule authority;
this crate opens no stored manifest or ref journal.

## Common changes

| Task | Start here | Also inspect |
| --- | --- | --- |
| Repository consistency | `crates/crab-remote-git/src/repository.rs` | `server/src/server/mod.rs` |
| Object range/decode | `crates/crab-remote-git/src/reader/mod.rs` | `crates/crab-remote-git/src/pack.rs` |
| Bounded recursive listing | `crates/crab-remote-git/src/tree_listing.rs` | `crates/crab-s3-gateway/src/gateway.rs` |
| Operation lifetime | `crates/crab-remote-git/src/operation/mod.rs` | `crates/crab-remote-git/src/runtime/mod.rs` |

## Invariants

- Keep repository identity, captured inventory and lookup-source binding checks in snapshot construction; locator presence alone is not a visibility proof.
  `snapshot_retained` requires an independently authorized exact root. Keep it
  out of generic revision resolution. Apply `RepositoryOptions::without_ref_namespace` or `without_ref_namespaces`
  before binding graph roots so indexed and graphless revision reads share visibility.
  Source: `crates/crab-remote-git/src/repository.rs`.
- Finish each OperationContext with its semantic result so the locator session closes and close failures remain observable. Runtime shutdown is a separate process-lifecycle obligation.
  Source: `crates/crab-remote-git/src/operation/mod.rs`.
- Preserve operation work budgets and cancellation through object lookup/decode, including cache hits; individual request limits do not bound aggregate work.
  Source: `crates/crab-remote-git/src/operation/mod.rs`.
- Views of one placement share cached pack indexes, raw pack windows and entries,
  because the pack ID alone determines them. They also share deltas between two
  objects, which the IDs of both determine. Check an entry from the cache
  like one from the origin. Key decoded objects, misses and generated
  packs by the view's snapshot digest. A shared object would hide that a view's
  own inventory lacks it.
  Source: `crates/crab-remote-git/src/runtime/mod.rs`.
- A delta in a response may name a base outside it only if the client provably has that base. It said so (`thin_bases`), or one of the `CompletedClosures` holds the object and the response leaves it out. Send any other delta as a whole object, because a client cannot install a pack whose base it lacks.
  Source: `crates/crab-remote-git/src/pack.rs`.
- A response must install in a client that has any of its objects already. Git before
  2.50 then fails on a delta that stands before its base, if the base's own chain leaves
  the response. `DeltaOrder` prevents that, and a stored pack goes out as a response only
  if it holds all bases of its deltas. Newer versions of Git hide a wrong order, so read
  it from the response in tests.
  Sources: `crates/crab-remote-git/src/delta_order.rs` and `pack.rs`.
- `copy_packed_entries` writes every response that needs no walk by Git itself. It
  copies stored entries and compresses only an object that must be whole, so the first
  clone after a push waits for no new pack. New deltas are the one exception. They
  join versions of one path in a fetch of `RELATED_OBJECTS`. Keep that work bounded and
  optional: without it, every stored entry must still be right.
  Sources: `crates/crab-remote-git/src/pack.rs` and `versions.rs`.
- A response pack holds `ResponseSpace` for its files until they are deleted, also
  while a cancelled caller's blocking work still runs. Create those files through
  it, so that they land on the disk whose space was counted. Take the space of source
  packs and of their response, with all its parts, in one step. Two responses that each
  held only their sources would wait for each other. Only objects that have to go out
  whole take more later, because nobody knows them before. Run Git through
  `SourcePacks::build`, which takes more space while Git writes and stops Git when none
  is left or its caller is gone.
  Sources: `crates/crab-remote-git/src/pack_space.rs` and `pack.rs`.
- All reads of a process share `ResidentBudget`, and a read that finds no memory fails
  at once. Whatever a read keeps for later has to give way first, as the caches and the
  spare delta bases do. Pack generation waits in a `Room` before it reads a part, and a
  walk before it reads ahead. Generation admits its parts in the order in which it writes
  them, and writing a part waits for no more room of that kind. Nothing else may wait for
  a room while it holds a permit of the same one.
  Sources: `crates/crab-remote-git/src/resident.rs`, `reader/mod.rs` and
  `OperationContext::read_packed_parts`.
- A `GrowingPack` hands out bytes before the pack is checked as a whole. Never change
  bytes that are already in its file, and end a reply as complete only after the call
  that generates its pack has succeeded.
  Sources: `crates/crab-remote-git/src/sideband.rs` and `pack.rs`.
- Walks along the history of a path read ahead through `PathChanges`. That may only fill
  caches: it charges requests and bytes but no logical work, and never fails or changes the
  walk. Results and logical charges must be the same with and without it. Charge what it
  reads through `OperationBudget::for_versions_ahead`. The first charge that an operation's
  own budget refuses ends the operation, also for others who wait for the same blame.
  Sources: `crates/crab-remote-git/src/snapshot/path_changes.rs`,
  `operation/version_prefetch.rs`, `budget/mod.rs`.
- Preserve complete-path byte ordering and exclusive continuation when seeking recursive blob pages; an S3-sized page must not traverse or hydrate the complete repository.
  Source: `crates/crab-remote-git/src/tree_listing.rs`.

- Range coalescing limits merging, not individual entry admission. Keep per-entry ReaderLimits and aggregate OperationBudget checks before fetching; do not split or truncate a valid larger pack entry to fit the merge threshold.
  Source: `crates/crab-remote-git/src/reader/mod.rs`.

- Edge batch reads verify all reconstructed objects before publication. A
  recoverable range waits for in-flight edge responses. Denial stops the read,
  and a permitted origin restart inherits the same deadline and budget.
  Source: `crates/crab-remote-git/src/reader/edge_batch.rs`.

- Canonical, embedded and cached large pack downloads share the storage range
  stream. Preserve the complete Git/content hashes, byte budgets and file flush
  on every returned exit. Sources: `reader.rs` and `pack.rs`.

## Features and platform

No declared Cargo features. Inspect locked gix-pack/delta and SlateDB session contracts before altering decode or close behavior. Dedicated large-repository/HTTP qualification is separate from local fixture tests.

## Verification

Unit tests for operation cover close-error precedence. `crates/crab-remote-git/tests/remote_repository.rs` covers repository behavior with real Git fixtures; inspect fixture requirements before broad execution.

Run from repository root; root `AGENTS.md` owns build directories and caching.

```sh
cargo test -p crab-remote-git --locked --lib operation::close_fault_tests
cargo test -p crab-remote-git --locked --lib repository::tests
```

These are focused checks, not full runtime qualification. Use affected-consumer
checks and dedicated CI for broader behavior; existing interface/behavior slices
are in `scripts/check-crate-interface-builds.py` and
`scripts/check-crate-behavior.py`.

## Related documentation

- `crates/crab-remote-git/README.md` — usage, entry points, and ownership map.
- `crates/crab-remote-git/REFERENCE.md` — detailed consistency, lifecycle, performance, and qualification contracts.
- `crates/crab-remote-git/Cargo.toml` — dependency and feature authority.

Update this guide when entry points, ownership, invariants, features, or test
routes change. Keep detailed API preconditions in rustdoc rather than copying
them into a second specification.
