# crab-metadata

Root `AGENTS.md` and `crates/AGENTS.md` apply. Read
`crates/crab-metadata/README.md` for crate usage. Paths below are repository-root-relative.

## Purpose and ownership

Owns metadata schemas, codecs, manifests, visibility evidence, and feature-gated indexes. Storage owns transport; crab-write composes publication and caller-held authority.

## Read first

1. `crates/crab-metadata/src/lib.rs` — payload-only versus persistence exports.
2. `crates/crab-metadata/src/manifests.rs` — `Manifest / validate_manifest_payload`: validation and serialized roots.
3. `crates/crab-metadata/src/manifest_store.rs` — `read_repository_snapshot / RepositorySnapshot`: stored snapshots and CAS.
4. `crates/crab-metadata/src/ref_journal.rs` — `commit_ref_transaction / RefJournalSnapshot`: committed transaction overlay.
5. `crates/crab-metadata/src/git_visibility/mod.rs` — `GitVisibilityIndex / GitCatalogVisibilityIndex`: generation-bound authorization evidence.

Trace one path: `crates/crab-write/src/journal.rs` → `commit_ref_transaction` in
`crates/crab-metadata/src/ref_journal.rs` → bounded marker write/readback on
`Store` in `crates/crab-storage/src/store/mod.rs`.

## Common changes

| Task | Start here | Also inspect |
| --- | --- | --- |
| Manifest/journal change | `crates/crab-metadata/src/manifest_store.rs` | `crates/crab-write/src/journal.rs` |
| Catalog coverage | `crates/crab-metadata/src/git_object_locator` | `crates/crab-remote-git/src/repository.rs` |
| Local dedup index | `crates/crab-metadata/src/persistent_chunk_index.rs` | `crates/crab-staging/src/index.rs` |
| Captured catalog inspection | `crates/crab-metadata/src/capsule_protocol/pointer/inspection/mod.rs` | GC shard discovery and replica readiness |
| Capsule chunk hints | `crates/crab-metadata/src/capsule_protocol/chunk_candidates/store/mod.rs` | CLI/shared/protected capsule publishers and bucket GC |

## Invariants

- Grouped activation records bind each branch digest to its own transaction.
  Use `CapsuleTransactionRecord::matches_ref` even for a single-ref capture.
  Source: `crates/crab-metadata/src/capsule_protocol/transaction_record.rs`.

- `RefHeadSnapshot::with_accepted` shows publications that a log accepted and the
  origin lacks. Its caller proves that the log committed them and supplies them in
  log order. A ref that shows a transaction outside its logged chain is an error.
  The heads it builds must never reach the origin.
  Source: `crates/crab-metadata/src/capsule_protocol/store.rs`.
- `RefHeadSnapshot::is_current` proves by one listing that no ref moved since a capture. It rests on two facts. Every write of a ref head has its own transaction, so a head never returns to an earlier body. A committed activation stays committed. A snapshot with an undecided activation, with accepted pushes or without strong object identities is never current. Keep that true for every new way to write a head.
  Source: `crates/crab-metadata/src/capsule_protocol/store.rs`.
- Validate manifest payloads before trusting refs and bulk index pointers; preserve the distinction between compacted manifest and journal-overlay snapshot.
  Source: `crates/crab-metadata/src/manifest_store.rs`.
- Pack presence alone does not authorize object visibility; inspect closure evidence and its generation binding together.
  Source: `crates/crab-metadata/src/git_visibility/mod.rs`.
- `CapturedVisibility` answers membership from checkpoint pages and applied edits. Copies share their layers, so applying a control to one copy never changes another. Its paged and complete paths must give equal answers. Every push copies the view of the one before it, so keep what grows with the pushes since the checkpoint in `shared_collections`, and ask for the closure of a tip instead of walking all layers. Closures that share a question also share its reads, so ask once about all of them and not once for each. Only an answer for each of many refs needs `load_checkpoint`, whose time and memory grow with all objects and refs. Copies that need it at the same time share one.
  Source: `crates/crab-metadata/src/capsule_protocol/captured_visibility.rs`.
- Evidence can start from the closure of another ref's tip (`GitVisibilityEdit::borrowed_base`). It must then set `borrows`, because release v2.0.0-alpha.2 misreads such evidence and only refuses it for the unknown field. Readers that apply controls in order call `keep_bases` first, so the closure survives when that ref moves within the same capture, and `drop_bases` at the end. A base that no captured ref shows is an error, never an empty closure. The refs of one transaction can build on each other, so readers apply them in `evidence_order` and not by name.
  Source: `crates/crab-metadata/src/git_visibility/mod.rs`.
- `open_split_commit_graph` and `open_path_state` prove only what they read. Append
  to such an index, but never call it intact. An append must give the same bytes as
  one to a completely loaded index, so test both ways against each other.
  Sources: `crates/crab-metadata/src/split_commit_graph/mod.rs`,
  `crates/crab-metadata/src/path_state/storage.rs`.
- Remote index writers reject entries for unopened indexes before buffering either batch. A successful write is not durable until close.
  Source: `crates/crab-metadata/src/remote_index.rs`.
- Shared lookup initialization must not serialize its first lookup. Both point
  and batch reads keep shared access until completion; close takes exclusive
  access and rejects new work. Keep exclusive access through reader cleanup so
  concurrent close calls cannot finish early. Use SharedFileIndexLookup.
  Source: `crates/crab-metadata/src/file_index_lookup.rs`.
- Current-state file lookup captures only native root/catalog authority. An
  absent root means no bindings; do not revive legacy manifest, journal or
  acceleration-index authority through CLI/filter/shared hydration callers.
- Keep explicit close ownership when adding index readers/writers; inspect error and cancellation paths as well as successful reads.
  Source: `crates/crab-metadata/src/git_object_locator`.

- Capsule chunk hints are advisory. `CapsuleChunkIndex` authenticates bounded
  pages; callers still verify current source membership and fresh origin identity.
  Writers retain global GC admission through verified pages and conditional root
  publication. Read-only discovery can recapture a changed advisory root after a
  missing page; unchanged-root absence/corruption remains an error.
  Source: `crates/crab-metadata/src/capsule_protocol/chunk_candidates/store/mod.rs`.
  Packed-run encoding and authenticated filters live in `store/run.rs` and
  `store/filter.rs`. Only the canonical version-1 root is supported; no
  development-format conversion or runtime fallback reader.

- `PointerCatalogInspection` exposes external descriptors only after complete
  precedence/conflict/dependency proof. Await `finish` on all returned paths;
  cancelled reads must resume without losing a block or object.
  Consuming `group_by_shard` replays the complete capture and retires its input
  run before returning; grouped cursors retain the same finish/cleanup contract.
  Source: `crates/crab-metadata/src/capsule_protocol/pointer/inspection/mod.rs`.

- Format 2 resolves only the active ref history down to the captured checkpoint.
  Keep expanded pages out of serialized heads and derived caches.
  See `crates/crab-metadata/src/capsule_protocol/ref_head/linked.rs`.
- Full capsule materialization uses `Store::get_immutable_bounded`; keep declared
  byte admission and complete pointer/hash validation around concurrent transfer.
  Source: `crates/crab-metadata/src/capsule_protocol/store.rs`.

## Features and platform

Empty default. `storage` adds object-store helpers; `file-index-reader` and `remote-index` also enable storage and SlateDB paths; `local-index` adds SQLite. `slatedb-cache` supplies shared byte-bounded caches without enabling either index API. Use its coalesced load path for cache-enabled adapters; concurrent cold misses must share origin reads. Inspect locked SlateDB session/writer close contracts before changing lifecycle. Payload-only checks must remain a separate slice.

## Verification

Unit tests for manifest-store/visibility cover stale proofs and malformed roots. `crates/crab-metadata/src/file_index_lookup.rs` and `crates/crab-metadata/src/persistent_chunk_index.rs` have feature-gated lookup tests.

Run from repository root; root `AGENTS.md` owns build directories and caching.

```sh
cargo test -p crab-metadata --locked --no-default-features --lib
cargo test -p crab-metadata --locked --lib --features storage,remote-index git_visibility
cargo test -p crab-metadata --locked --lib --features file-index-reader file_index_lookup
cargo test -p crab-metadata --locked --lib --features local-index persistent_chunk_index
```

These are focused checks, not full runtime qualification. Use affected-consumer
checks and dedicated CI for broader behavior; existing interface/behavior slices
are in `crab/scripts/check-crate-interface-builds.py` and
`crab/scripts/check-crate-behavior.py`.

## Related documentation

- `crates/crab-metadata/README.md` — usage and detailed contracts.
- `crates/crab-metadata/Cargo.toml` — dependency and feature authority.

Update this guide when entry points, ownership, invariants, features, or test
routes change. Keep detailed API preconditions in rustdoc rather than copying
them into a second specification.
