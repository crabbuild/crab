# crab-write

Publish a prepared Git change and determine whether it committed.
Callers authorize the change, prove its dependencies and hold the ref
leases and garbage collection fences.

## Publication flow

Suppose the write to `main` succeeds but the reply never arrives.
For a single-ref conditional write, exact readback can confirm the outcome.

```mermaid
sequenceDiagram
    participant W as Publisher
    participant S as Object store
    W->>S: Write candidate head conditionally
    S--xW: Reply lost
    W->>S: Read the exact ref head
    S-->>W: Stored bytes
    alt Bytes match candidate
        W->>W: Confirm commit
    else Other result
        W->>W: Reconcile before reporting failure
    end
```

Start with [Capsule publication](src/capsule_protocol/) and the
[publication tests](src/capsule_protocol/tests.rs).

Resolve uncertain commits before retrying or reporting a rejection.
A durable ref update can precede the derived indexes readers need.

| Task | Reference |
| --- | --- |
| Prepare or reconcile ref updates | [Conditional publication](docs/publication.md) |
| Rebuild a browse index | [Captured browse maintenance](docs/maintenance.md) |
| Maintain retained journal operations | [Journal commit and compaction](docs/journal.md) |

## Initialization

The CLI, SDK, gateway and view service call `capsule_protocol::initialize`.

| Prefix contents | Result |
| --- | --- |
| Empty | Create a Capsule root with no commits. |
| Valid Capsule root | Adopt it and preserve HEAD. |
| Nonempty without a Capsule root | Reject it without changing stored data. |

Initialization cannot upgrade pack-v1 storage. The old manifest initializer,
inventory publishers and remote opening path have been removed. Retained
journal operations provide no fallback for Capsule callers.

## Verification

| Contract | Executable evidence |
| --- | --- |
| Renewed owner election and GC admission release after error/cancellation | [Generation tests](tests/generation.rs) |
| Atomic batches, namespace conflicts, holder-safe cleanup, failed compaction and retry | [Journal tests](tests/journal.rs) |
| Capsule initialization, publication and recovery | [Capsule protocol tests](src/capsule_protocol/mod.rs) |
| Original error retained when cleanup also fails | [Error precedence test](src/lib.rs) |

Run these focused checks from the repository root. Follow the
[workspace build rules](../../AGENTS.md#build-and-test) on the shared Mac.

```sh
cargo test -p crab-write --locked --lib --test generation --test journal
cargo clippy -p crab-write --locked --all-targets -- -D warnings
```

The tests use local fixtures and in-memory storage; native pack fixtures require
Git. They establish component contracts, not a complete HTTP receive path or
provider qualification. Use the repository's dedicated CI and RustFS qualification
for live storage, race/crash behavior, and cross-platform proof.
