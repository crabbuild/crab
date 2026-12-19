# crab-types

Define the data that Crab components exchange and persist. Network,
filesystem and runtime decisions stay with each caller.

## Follow a pointer

A Crab pointer records the file hash and size. A shard hint is optional.
Try a round trip in the [pointer tests](src/pointer_tests.rs) and compare
the bytes with the [wire format](src/pointer.rs).

```text
File hash + size + optional hint → encode → Git blob
Git blob → decode → pointer → caller chooses how to read data
```

## What it owns

- `pointer` — the compact Crab pointer wire format: a BLAKE3 file hash, byte
  size, and optional shard hint.
- `file_layout` — bounded ordered chunk metadata shared by native and SDK
  read clients. Counts include repeated occurrences; absent xorb placement is
  unknown, not zero.
- [`pointer_read`](src/pointer_read.rs) — reader session messages shared by the CLI helper and desktop sidecar.
- `storage` — provider kinds, normalized bucket identity, and auth-issued
  path scopes.
- `replication` — read-replica and active-active configuration contracts.
- `workflow` — stable stage hashes used by workflow and metadata consumers.
- `error` and `time` — cross-crate error categories and serialized timestamps.

The serialized forms are contracts. A change to a field, tag, or validation
rule requires checking every consumer and any persisted data that uses it.

Higher-level crates own behavior. For example, [`crab-git`](../crab-git/README.md)
parses Git and LFS pointers, while this crate owns the Crab-native pointer
format used by the data plane.

## Check a reader session

Upgrade the CLI and desktop together. Protocol 2 rejects mismatched
versions. Consumers own process lifetime and reconstruction policy.

| Step | Required behavior |
| --- | --- |
| Open | Check the version and Git, Crab or LFS authority before applying logical size limits. |
| Dehydrate | `Open.dehydrate_path` requests worktree prefetch protection for a verified read. |
| Read Git data | Bind readiness to the exact SHA-1 and byte length. Read immutable bytes on the same stream. |
| List files | Reuse one captured catalog across bounded classification batches. |
| Acknowledge | Finish range, chunk, cancel or close work before replying. |

## Usage

```rust
use crab_types::pointer::{Pointer, is_pointer};

fn example() -> Result<(), Box<dyn std::error::Error>> {
    let pointer = Pointer {
        file_hash: [0x42; 32],
        size: 3,
        shard_hint: None,
    };

    let bytes = pointer.serialize();
    assert!(is_pointer(&bytes));
    assert_eq!(Pointer::parse(&bytes)?.size, 3);
    Ok(())
}
```

`is_pointer` is a detection heuristic, not a validation result. Call
`Pointer::parse` before using pointer fields; for example, a decimal size can
look like a pointer but overflow `u64`. Parsing failures expose underlying
UTF-8 and integer errors through `std::error::Error::source()`.

Use `serde`/`schemars` derives on shared configuration types when a contract
must cross a JSON or YAML boundary. Keep implementation-specific state in its
owner crate; do not move a type here merely because two modules currently
share it.

## Feature and dependency policy

There are no optional features. The dependency surface is intentionally limited
to serialization and schema generation so this crate can sit at the bottom of
the workspace dependency graph.

## Timestamp errors

Timestamp formatting returns `Result<String, TimestampError>`. Unix milliseconds
must be at most `253402300799999` (the last millisecond of year 9999); system
times before the Unix epoch are rejected instead of being replaced by 1970.
`from_system_time` truncates sub-millisecond precision and preserves the cause of
a pre-epoch clock error.

```rust
use crab_types::time::{TimestampError, from_epoch_millis};

fn main() -> Result<(), TimestampError> {
    let timestamp = from_epoch_millis(1_777_055_537_123)?;
    assert_eq!(timestamp, "2026-04-24T18:32:17.123Z");
    Ok(())
}
```

Resolve timestamps before starting the write that records them. Terminal error
reporting must handle clock failure without recursively constructing another
timestamped error.
