# crab-coordination

Two writers can upload immutable objects at the same time. When both
want to advance `main`, they need a way to decide which update wins.

## Choose a coordination mechanism

| Task | Mechanism | Test |
| --- | --- | --- |
| Limit concurrent admissions | `PushAdmissionTicket` claims one of a fixed number of slots | [Admission](src/push_admission_tests.rs) |
| Serialize one ref update | [PushLock](src/push_lock.rs) checks the lease holder | [Lock lifecycle](src/push_lock_tests.rs) |
| Switch between direct and managed publication | [PublicationHandoff](docs/leases.md#in-place-publication-handoff) checks repository slots and decisions | [Writer races](src/gc_fence/renewal_tests.rs) |
| Coordinate commits across regions | [WriteCoordinator](src/write_coordinator.rs) records durable state | [Coordinator transitions](src/write_coordinator_tests.rs) |

```text
Writer A   acquire main → renew while working → release main
Writer B   busy ───────────────────────────────→ acquire main
```

This example assumes A keeps its lease until release. If a lease expires,
the old holder must never release a newer writer's claim.

`PushLock` protects a Git ref or internal resource under a repository prefix.
It has a default five-minute TTL, holder-checked release, renewal, and
expired-lease reclamation. Enable it with `object-store-lock`.

Unrepresentable expiry or renewal deadlines return a configuration error;
deadline arithmetic must not panic or wrap into an expired lease.

Read [lease renewal and garbage collection](docs/leases.md) before changing
the lock lifetime. For multi-region writes, see [admission and active-active commits](docs/coordination.md).

## Usage

Use the in-memory coordinator to exercise the transaction contract in a test
or local integration:

```rust
use crab_coordination::{
    CommitRequest, CoordinatedCapsulePublication, InMemoryWriteCoordinator,
    commit_uploaded_push_refs,
};

async fn example() -> Result<(), Box<dyn std::error::Error>> {
    let coordinator = InMemoryWriteCoordinator::new();
    let run_hash = "4".repeat(64);
    let outcome = commit_uploaded_push_refs(
        &coordinator,
        CommitRequest {
            operation_id: "push-123".into(),
            writer: "writer-a".into(),
            region: "west".into(),
            capsule_publication: CoordinatedCapsulePublication {
                base_root_digest: "1".repeat(64),
                transaction_id: "2".repeat(64),
                activation_id: "3".repeat(64),
                run_hash: run_hash.clone(),
                run_size: 1024,
            },
            refs: vec![],
            uploaded_objects: vec![format!("repo/v2/capsules/44/{run_hash}")],
            target_regions: vec!["west".into()],
        },
    )
    .await?;

    assert_eq!(outcome.commit_sequence, 1);
    // This state-machine example does not publish a regional Capsule.
    // A product caller must do that before marking its region materialized.
    Ok(())
}
```

For a lock-backed critical section, compile with `object-store-lock` and
acquire a lock from an `Arc<dyn object_store::ObjectStore>` using
`PushLock::acquire_ref_default`. Always release the returned lock, including
on error paths; its release operation is holder-checked.

Provider features are independent. Enable the required provider in a consuming
Crab workspace member; this crate is not published to the registry:

```toml
[dependencies]
crab-coordination = { workspace = true, features = ["coordinator-dynamodb"] }
```

## Boundaries

- [`crab-storage`](../crab-storage/README.md) owns object access and CAS
  primitives; this crate owns the mutation protocol built on them.
- [`crab-metadata`](../crab-metadata/README.md) owns Capsule records and indexes;
  coordination orders exact native transactions before regional materialization.
- [`crab-auth-store`](../crab-auth-store/README.md) supplies scoped stores;
  credential validity is separate from write serialization.
