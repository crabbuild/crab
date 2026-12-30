# crab-read

Root `AGENTS.md` and `crates/AGENTS.md` apply. Read
`crates/crab-read/README.md` for crate usage. Paths below are repository-root-relative.

## Purpose and ownership

Owns read selection, fetch admission, term resolution, and verified hydration. VFS and product commands compose this path; storage/cache crates retain transport and cache mechanics.

## Read first

1. `crates/crab-read/src/lib.rs` — public admission and reconstruction APIs.
2. `crates/crab-read/src/selection.rs` — `select_read_replicas / ReadRoutingPolicy`: replica readiness and routing decisions.
3. `crates/crab-read/src/hydrator/mod.rs` — `ShardHydrator / ReadRuntimeBuilder`: whole-file versus range reconstruction.
4. `crates/crab-read/src/term_resolver.rs` — `TermResolver::resolve_batch`: file-index/shard lookup and session closure.
5. `crates/crab-read/src/store_client/mod.rs` — `StoreClient`: cache-aware object reads.
6. `crates/crab-read/src/capsule_protocol/mod.rs` — verified root and bounded capsule-frontier loading.

Trace one path: `crates/crab-vfs/src/hydration.rs` →
`ShardHydrator::reconstruct_range_from_pointer` in
`crates/crab-read/src/hydrator/mod.rs` → read-side store/metadata resolution.
For object download changes continue into `crates/crab-read/src/store_client/mod.rs`.

## Common changes

| Task | Start here | Also inspect |
| --- | --- | --- |
| Hydration or range integrity | `crates/crab-read/src/hydrator/mod.rs` | `crates/crab-vfs/src/hydration.rs` |
| Fetch authorization | `crates/crab-read/src/fetch_admission.rs` | `crates/crab-cli/src/git/remote_helper.rs` |
| What a clone or fetch sends | `crates/crab-read/src/fetch_negotiation.rs` | `crates/crab-read/src/upload_pack.rs`, `crates/crab-server/src/git/mod.rs` |
| Deep dependency proof | `crates/crab-read/src/capsule_protocol/dependency.rs` | CLI metadata diagnosis, historical checkpoint verification, recovery and HTTP integrity |
| Replica readiness | `crates/crab-read/src/selection.rs` | `crates/crab-cli/src/replication/mod.rs` |
| Term resolution | `crates/crab-read/src/term_resolver.rs` | `crates/crab-metadata/src/file_index_lookup.rs` |

## Invariants

- Replica readiness requires authenticated Capsule roots and exact captured
  views. A missing root never selects a legacy manifest/index readiness path.
- `CapsuleRepositoryCapture::with_accepted` adds logged publications to one captured
  view. Capture through a layout with its own `PendingObjects`, and insert each leaf
  there first. Views, catalog lookups and repositories of that capture keep the set,
  because the origin may only store such a leaf inside a run.
  Source: `crates/crab-read/src/capsule_protocol/mod.rs`.
- `git_view_after` reuses a run or checkpoint only when both views name the same pointer. It keeps ordered refs and closures only under the same root digest and when every applied transaction is still required. The comparison with the captured heads always runs. The new view takes the closures through `CapturedVisibility::for_store`, because only its own capture may show later leaves.
  Source: `crates/crab-read/src/capsule_protocol/mod.rs`.
- `CapsuleRepositoryCapture::current` shares the refs of an earlier capture if one listing beside the root proves both unchanged. Pass only a capture from the same origin, and never one with accepted pushes.
  Source: `crates/crab-read/src/capsule_protocol/mod.rs`.
- `git_visibility` answers from checkpoint pages on a Git view. `git_visibility_index` builds the complete index. Use it only for work that needs every closure.
  Source: `crates/crab-read/src/capsule_protocol/mod.rs`.
- `FetchNegotiation` may send an object that its client has, but never leaves out one that it lacks. Pass only visible refs. A want needs an exact answer, whatever it costs. A have that the likely refs leave open counts as unknown, because clients name commits of deleted refs all the time. A client that left out content can lack an object of a closure that it otherwise has, so a filtered response brings every want. A client with a shallow boundary gets no plan here. `random_pushes` in `crates/crab-remote/tests/logged_pushes.rs` compares its answers with real Git.
  `PackPlan::completed` rests on that rule: the client has whatever its wants reach and the plan leaves out. Never set it for a filtered plan.
  Source: `crates/crab-read/src/fetch_negotiation.rs`.
- Requests naming hidden refs remain rejected even when arbitrary wants are enabled. This does not imply that the same SHA is denied under every other name; inspect policy and advertisement together.
  Source: `crates/crab-read/src/fetch_admission.rs`.
- `verify_captured_installed_pointer_bytes` proves reachable Git/Crab/LFS bytes
  against captured selected closures. Complete integrity callers separately
  prove all catalog descriptors; do not treat this phase as global catalog proof.
- Preserve the difference between full-file hash verification and range/chunk verification; partial output is not proof of the complete file.
  Source: `crates/crab-read/src/hydrator/mod.rs`.
- TermResolver construction rejects zero/oversized permit counts. Its semaphore
  is shared across batches; do not recreate independent capacity per call.
  Bound retained worker tasks per batch too; reap completion order while
  retaining input-order strict errors and cancellation precedence.
  Source: `crates/crab-read/src/term_resolver.rs`.
- Reuse metadata's SharedFileIndexLookup for term batches; do not duplicate lazy
  session ownership or depend on unique Arc ownership to close it.
- Batch cancellation uses a child token and drop guard: abandonment must
  release admission waiters without cancelling the caller or sibling batches.
- A batch admission token keeps its closed TaskTracker nonempty while workers
  can still register. The cleanup task waits for that token and every tracked
  worker before closing the file-index session. Normal and abandoned batches
  share this owner; dropping a cleanup await must not interrupt close.
- Await batch futures through cancellation before shutting down Tokio; cleanup
  after abandonment requires the runtime to remain alive.
  Source: `crates/crab-read/src/term_resolver.rs`.
- Preserve typed worker join failures through `ReadError::ResolutionTask` and
  consumer conversions. Strict resolution must not stringify away JoinError;
  best-effort batches still log and omit failed files.
  Sources: `crates/crab-read/src/error.rs`, `crates/crab-cli/src/core/error/mod.rs`.

## Features and platform

Default `hydration` enables dependency proofs, cache/index integration and
verified reconstruction. Without default features, only capsule metadata capture,
Git views and base errors are available. Test both profiles.
`local-staging` adds `PointerReader` and its staging dependency and implies
`hydration`; remote-only consumers retain their dependency boundary.
`PointerReader::pin_file` lets open-file owners retain an unpublished recipe
without retaining global staging admission. It shares canonical source selection;
a local pin never replaces authenticated captured remote ownership.
Cancellation-aware owners use `pin_file_with_cancel`; range, chunk and complete
reads pass the same token through staging-writer admission. The tokenless API
shipped in `v2.0.0-alpha.1` uses that same canonical source selection.
`PointerReader` accepts resolved local LFS storage separately from Crab staging.
Its LFS range path selects the captured remote only for absent local payloads;
selected local corruption and I/O errors fail. Callers own an `LfsReadSession`
whose local source cache retains bounded authenticated block proofs and opened
files; it never trusts timestamps or reopens a retained pathname. Drain it after
outstanding read futures finish/drop. Remote LFS shares
buffer/download admission with reconstruction and consumes verified stream EOF.
Hydration fixtures cannot prove live replica selection or mounted read behavior;
qualify those affected consumers separately.

## Verification

Tests in `crates/crab-read/src/fetch_admission_tests.rs` cover hidden-ref and non-tip rejection; hydration tests live with `crates/crab-read/src/hydrator/mod.rs` and its adjacent modules.
`pointer_proof::tests::verifies_multi_gib_deduplicated_file_without_materializing_it`
is an explicit ignored qualification for large logical Xet content; architecture
CI runs it with `--exact --ignored`.

Run from repository root; root `AGENTS.md` owns build directories and caching.

```sh
cargo test -p crab-read --locked --lib fetch_admission::tests
cargo test -p crab-read --locked --lib hydrator
```

These are focused checks, not full runtime qualification. Use affected-consumer
checks and dedicated CI for broader behavior; existing interface/behavior slices
are in `crab/scripts/check-crate-interface-builds.py` and
`crab/scripts/check-crate-behavior.py`.

## Related documentation

- `crates/crab-read/README.md` — usage and detailed contracts.
- `crates/crab-read/Cargo.toml` — dependency and feature authority.

Update this guide when entry points, ownership, invariants, features, or test
routes change. Keep detailed API preconditions in rustdoc rather than copying
them into a second specification.
