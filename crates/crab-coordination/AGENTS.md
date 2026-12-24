# crab-coordination

Root `AGENTS.md` and `crates/AGENTS.md` apply. Read
`crates/crab-coordination/README.md` for crate usage. Paths below are repository-root-relative.

## Purpose and ownership

Owns lease/admission and active-active write coordination mechanics. Callers choose operation policy and must maintain the required ref/GC authority through publication.

## Read first

1. `crates/crab-coordination/src/lib.rs` — feature-gated exports.
2. `crates/crab-coordination/src/push_lock.rs` — `PushLock`: holder-checked lease lifecycle.
3. `crates/crab-coordination/src/lease_operation.rs` — `while_renewing`: renewal while draining an operation.
4. `crates/crab-coordination/src/gc_fence/mod.rs` — public GC lease lifecycle; `gc_fence/{state,writer,sweep}.rs` own canonical schema, private claims and the sweep gate. `gc_fence/handoff.rs` owns in-place publication changes.
5. `crates/crab-coordination/src/write_coordinator.rs` — `WriteCoordinator / PushTransactionState`: transaction state contract.

Trace one path: `crates/crab-write/src/generation/mod.rs` → `while_renewing` in
`crates/crab-coordination/src/lease_operation.rs` → `PushLock::renew` in
`crates/crab-coordination/src/push_lock.rs`. The caller still releases its lease.

## Common changes

| Task | Start here | Also inspect |
| --- | --- | --- |
| Lease cancellation | `crates/crab-coordination/src/lease_operation.rs` | `crates/crab-write/src/generation/mod.rs` |
| GC fence lifecycle | `crates/crab-coordination/src/gc_fence/mod.rs` | `crates/crab-cli/src/cmd/gc` |
| Active-active transitions | `crates/crab-coordination/src/write_coordinator.rs` | `crates/crab-coordination/src/active_active_runtime.rs` |

## Invariants

- `GcFenceLease::pin_publications` pins one decision under the first attempt before checking all distinct live claims against one backend clock. Keep the original leases through the decision. See [publication pins](docs/leases.md#pin-a-publication-decision).
- Managed Cell owners can pin uploads before checking both gates and recording writer history. Use distinct pins for the decision. Recover pending work before reaping displaced epochs.
- A push log holds one pin for a whole owner session. It checks `PublicationPin::blocks_gate` every ten seconds and gives the pin up. A closed sweep therefore waits up to 30 seconds, at most a third of its TTL, for pins before it fails. Shorten neither time alone. Sources: `gc_fence/publication_pin.rs`, `gc_fence/sweep.rs`.
- Git publishers must confirm the active global prefix after claiming the repository slot or direct pin. Direct pins precede root capture. A registered branch can instead publish only by CAS against its exact granted version. Sweep and handoff must revoke every registered head before capture. Include direct writer history when comparing sealed sweep plans. Use paired claims for Xet. Retention alone never authorizes publication. A handoff cannot delete objects or advance read history.

- while_renewing borrows the lease: await it to completion, then explicitly release. Dropping its future does neither cleanup action.
  Source: `crates/crab-coordination/src/lease_operation.rs`.
- Renewal failure signals cancellation and drains work; preserve primary operation errors instead of replacing them with renewal failure.
  Source: `crates/crab-coordination/src/lease_operation.rs`.
- Do not conflate ref leases, GC fences, and active-active transaction state; inspect the corresponding owner contract before moving authority boundaries.
  Source: `crates/crab-coordination/src/write_coordinator.rs`.
- Stored coordinator authority requires the `capsule_v2` format and exact Capsule descriptors. Reject retired state as a whole before refs, repair or GC use; never convert decode errors into empty protection. Force policy cannot bypass exact coordinator ref CAS.
  Sources: `write_coordinator.rs` and provider coordinator modules in this crate.
- Coordinator GC admission and protection are one atomic mutation. Release only its acquired epoch after work drains; every later fence advances the epoch. Administrative resume requires external quiescence/repair proof and is never automatic GC cleanup. Source: `write_coordinator.rs`.
- Write fencing rejects new transactions, not committed repair snapshots or durable regional acknowledgements. Repair preserves the fence and still requires provider admission, valid committed state and target ownership. Sources: `write_coordinator.rs`, `active_active_runtime.rs`.

- Check both Unix expiry and monotonic renewal-deadline arithmetic. Reject unrepresentable durations before storage access; retain fresh expiry calculation on each renewal attempt.
  Source: `crates/crab-coordination/src/push_lock.rs`.
- GC writer acquisition retries retain their selected private slot without duplicate
  holders or a new writer epoch. Sweep admission closes control before checking
  all fixed slots; writer admission validates control after claiming its slot.
  Released slot ledgers are persistent history and must never be deleted.
  Expired/quarantined claims remain lost. Holder IDs need entropy across hosts and PID namespaces; never repair malformed state
  by deduplicating holders. Sources: `gc_fence.rs` and `push_lock.rs` in this crate.

## Features and platform

Empty default. `object-store-lock` exposes lease/fence/admission code. `coordinator-dynamodb`, `coordinator-spanner`, and `coordinator-cosmosdb` enable their provider adapters. Provider SDK semantics require locked source review and dedicated backend proof; do not assume default tests exercise those services.

## Verification

Inline lease_operation tests cover lost-lease draining and error precedence; `crates/crab-coordination/src/active_active_tests.rs` covers coordinator behavior.

Run from repository root; root `AGENTS.md` owns build directories and caching.

```sh
cargo test -p crab-coordination --locked --lib --features object-store-lock lease_operation::tests
cargo test -p crab-coordination --locked --lib active_active_tests
```

These are focused checks, not full runtime qualification. Use affected-consumer
checks and dedicated CI for broader behavior; existing interface/behavior slices
are in `crab/scripts/check-crate-interface-builds.py` and
`crab/scripts/check-crate-behavior.py`.

## Related documentation

- `crates/crab-coordination/README.md` — usage and detailed contracts.
- `crates/crab-coordination/Cargo.toml` — dependency and feature authority.

Update this guide when entry points, ownership, invariants, features, or test
routes change. Keep detailed API preconditions in rustdoc rather than copying
them into a second specification.
