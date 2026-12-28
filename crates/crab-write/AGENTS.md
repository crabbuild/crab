# crab-write

Root `AGENTS.md` and `crates/AGENTS.md` apply. Read
`crates/crab-write/README.md` for crate usage. Paths below are repository-root-relative.

## Purpose and ownership

Owns shared Capsule initialization/publication and captured browse-index mechanics; retained journal primitives are separate retirement work. Authorization, ref leases, dependency proof, GC fencing, and generation-owner election belong to callers.

## Read first

1. `crates/crab-write/src/lib.rs` — shared API and source-preserving errors.
2. `crates/crab-write/src/journal.rs` — `commit_edits / compact_for_owner`: commit preconditions and uncertain outcomes.
3. `crates/crab-write/src/namespace.rs` — `with_ref_namespace`: namespace lease around ref-set changes.
4. `crates/crab-write/src/generation/mod.rs` and `src/generation/browse.rs` — fenced ownership and caller-captured browse-index construction.
5. `crates/crab-write/src/capsule_protocol/mod.rs` — `initialize / prepare_publication / publish_prepared`: native Capsule authority.

Trace one path: `crates/crab-remote/src/publication.rs` → prepared Capsule
publication in `crates/crab-write/src/capsule_protocol/mod.rs` → conditional ref-head
and transaction metadata in `crates/crab-metadata/src/capsule_protocol/`.

## Common changes

| Task | Start here | Also inspect |
| --- | --- | --- |
| Ref publication | `crates/crab-write/src/journal.rs` | `crates/crab-cli/src/git/push.rs` |
| Read readiness | `crates/crab-write/src/generation/browse.rs` | `crates/crab-remote/src/browse_indexes.rs` |
| Repository initialization | `crates/crab-write/src/capsule_protocol/mod.rs::initialize` | `crates/crab-cli/src/cmd/init.rs`, SDK, gateway and view-service callers |

## Invariants

- commit_edits requires a snapshot captured under every edited ref lease; callers retain authorization, dependency checks, uploads, and lease renewal.
  Source: `crates/crab-write/src/journal.rs`.
- Only a direct Git fast-forward captured under `PinnedGitRoot` can skip the final ref epoch read. Drain the CAS before releasing the pin. Preserve it on uncertain completion.
- `install_logged` also skips that read. Its caller logged the pushes first
  and holds one publication pin until the log is settled. It replaces only the
  exact predecessor or a head from the same chain, and shows all refs of one
  push together. Successive publications of the same refs share a run and one
  write per head. Keep a run below the 1 MiB that readers fetch whole. A log
  entry holds Git objects only: content claims name the object that has a file.
  Source: `crates/crab-write/src/capsule_protocol/logged/mod.rs`.
- Every prefix of the head writes must be a state that readers and checkpoints can
  use. An accepted ref can name a lender, whose tip its evidence builds on: show the
  lender at that tip first, and the ref before the lender's next move. Direct
  publication refuses such evidence. Also show a push after those that pack objects
  which it only shows, and after the deletion of a ref whose name is in its way.
  Source: `crates/crab-write/src/capsule_protocol/logged/order.rs`. Test:
  `every_crash_leaves_refs_that_an_origin_reader_can_use`.
- Cancellation-sensitive capsule callers use `prepare_publication`, check their
  lease token, then await `publish_prepared` through commit resolution. Do not
  drop publication on renewal loss or reinterpret committed success as cleanup
  failure. Source: `crates/crab-write/src/capsule_protocol/mod.rs`.
- For independent branch moves under one durable coordinator decision, use
  `publish_authorized_group` and `repair_authorized_group` in
  `crates/crab-write/src/capsule_protocol/group.rs`. Retain all plan, ref and
  GC leases until the shared visibility result is known.
- Every coordinator decision must be able to finish, or its repository takes no
  more pushes. Check what recovery has to store, such as the plan, before asking
  for the decision. Source: `crates/crab-write/src/capsule_protocol/mod.rs`. Test:
  `a_transaction_whose_plan_cannot_be_stored_is_never_decided`.
- Format 2 binds a full predecessor page into the next leaf before its head
  CAS. Keep Git and catalog compaction in independent checkpoint maintenance.
  Test with `linked_refs_keep_qualified_pushes_flat_and_recover_without_writer_state`.
- Only use `publish_initial_streamed` for an exclusively leased, unpublished
  destination with a pristine root and no ref heads. Keep ordinary writers on
  per-ref publication. Source: `crates/crab-write/src/capsule_protocol/mod.rs`.
- A marker storage error can leave an uncertain commit. Await the commit future and resolve outcome rather than treating every error as rejection.
  Source: `crates/crab-write/src/journal.rs`.
- Ref-head retries require readback of the exact original state and retain its
  conditional token. Matching candidate bytes prove commit; unreadable state
  stays uncertain. Bound readback for both original and candidate head sizes.
  Source: `crates/crab-write/src/capsule_protocol/mod.rs`.
- Maintenance combines operation and cleanup errors through `finish_after_cleanup`
  in `crates/crab-write/src/lib.rs`. Namespace publication preserves a known
  committed result even after lease failure; keep that distinct outcome policy.
- Browse construction consumes a caller-pinned Capsule snapshot and origin-backed
  Git reader. The orchestrator rechecks root/ref-head authority before publishing
  readiness. Generation maintenance has no live v1 manifest/journal path.
  Sources: `crates/crab-write/src/generation/browse.rs`,
  `crates/crab-remote/src/browse_indexes.rs`.
- A browse build trusts stored indexes only as far as it read them. Changed refs
  open them, and an append verifies the parts that it needs. Unchanged refs load
  and verify them whole. Keep that pass complete, because no other one finds
  damage that readers met. `WriteError::StoredIndex` asks for a build without the
  last record. Source: `crates/crab-write/src/generation/browse.rs`.
- Namespace changes need a fresh final-ref-set check under the namespace lease; individual ref locks do not prevent parent/child name conflicts.
  Source: `crates/crab-write/src/namespace.rs`.

## Features and platform

No declared Cargo features. Dependencies enable storage/index/lease capabilities. Tests use local fixtures; live service publication and restart qualification belong in dedicated CI.

## Verification

Integration tests `crates/crab-write/tests/journal.rs` and `crates/crab-write/tests/generation.rs` exercise retained journal and ownership boundaries. Unit tests for the Capsule protocol exercise native initialization, publication, checkpointing and recovery. The unused mutable inventory publisher and initial-manifest publisher are removed.

Run from repository root; root `AGENTS.md` owns build directories and caching.

```sh
cargo test -p crab-write --locked --test journal
cargo test -p crab-write --locked --test generation
```

These are focused checks, not full runtime qualification. Use affected-consumer
checks and dedicated CI for broader behavior; existing interface/behavior slices
are in `crab/scripts/check-crate-interface-builds.py` and
`crab/scripts/check-crate-behavior.py`.

## Related documentation

- `crates/crab-write/README.md` — usage and detailed contracts.
- `crates/crab-write/Cargo.toml` — dependency and feature authority.

Update this guide when entry points, ownership, invariants, features, or test
routes change. Keep detailed API preconditions in rustdoc rather than copying
them into a second specification.
