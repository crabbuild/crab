# Crab CLI system overview

For managed repositories and team collaboration, start with the
[Crab Server architecture](../../../crates/crab-server/docs/architecture.md).
This page describes the independent direct-storage path.

## Direct storage

The `crab` binary acts as both a Git remote helper and a Git filter driver.
It enables standard Git commands to work with repositories stored
entirely in cloud object storage (S3, GCS, Azure) with no servers, databases, or
LFS endpoints. Large files are content-defined chunked, deduplicated, and stored
as compressed xorbs in the object store, while Git sees only lightweight pointer
blobs.

These are implemented adapters, not equivalent release-support claims. The
retained [provider qualification matrix](../guides/provider-qualification.md)
is authoritative; currently RustFS is development-qualified and Amazon S3,
GCS, and Azure are unqualified.

## Component Diagram

![On add, the filter stages file data and gives Git a pointer. On push, the helper uploads dependencies before updating the ref.](../../../diagram/crab-cli/git-paths.svg)

## Module Map

| If you are tracing | Start here | Check next |
| --- | --- | --- |
| A command or helper invocation | [Binary dispatch](../../../crates/crab-cli/src/main.rs) | [Git protocols](git-integration.md) |
| A file entering the index | [Add](../design/add.md) | [Staging](../../../crates/crab-staging/README.md) |
| A push | [Capsule push](../../../crates/crab-cli/src/git/capsule_push/) | [Conditional publication](../../../crates/crab-write/docs/publication.md) |
| A missing file after cloning | [Lazy checkout](../guides/clone.md) | [Hydration](../../../crates/crab-read/docs/hydration.md) |
| A mounted read | [Virtual filesystem](virtual-filesystem.md) | [Range reads](../../../crates/crab-vfs/docs/reads.md) |
| A storage error | [Storage facade](../../../crates/crab-storage/README.md) | [Provider errors](storage-layer.md#retry-and-error-mapping) |

The [workspace map](../../../AGENTS.md#crates-overview) lists the shared crates.

## Data Flow Summary

| User Action | Git Mechanism | Crab Involvement | Network I/O |
|-------------|---------------|-------------------|-------------|
| `git add` | Clean filter | CDC chunk + stage locally | None |
| `git commit` | Git ODB write | None | None |
| `git push` | Remote helper | Prepare and publish a ref | Upload xorbs, shards, packs, update refs |
| `git clone/pull` | Remote helper | Download packs + shards | Download packs, xorbs on checkout |
| `git checkout` | Smudge filter | Reconstruct from chunks | Download missing xorbs |
| `git log/diff/blame` | Native Git | None (operates on pointers) | None |
| `crab hydrate` | CLI command | Selective file reconstruction | Download xorbs |
| `crab mount` | CLI + FUSE or NFS | On-demand chunk fetch | Per-read download |

## Key Invariants

1. All immutable data is durable before any ref moves (fail-forward property).
2. All SlateDB/staging instances are closed on every exit path.
3. Lock-then-push serialization per ref; every acquired lock is released.
4. GC never deletes referenced xorbs or anything inside the grace period.
5. Reconstruction is byte-identical to original or returns an error.
6. Staged xorbs must flush before any bundle push.

## Technology Stack

| Component | Technology | Purpose |
|-----------|-----------|---------|
| Language | Rust 2024 | Performance, safety, single binary |
| Async runtime | tokio | Concurrent I/O |
| Object store | `object_store` crate | Unified S3/GCS/Azure abstraction |
| Git primitives | gitoxide (`gix-*`) | Pack format, object model, traversal |
| Chunking/dedup | xet-core | CDC, MerkleHash, shard format |
| Hashing | Blake3 | File hashing (fast, secure) |
| Errors | thiserror | Structured error types |
| Logging | tracing | Structured, leveled logging |
| CLI | clap | Argument parsing |
| Serialization | serde + serde_json + toml | Config, manifests, lock records |
