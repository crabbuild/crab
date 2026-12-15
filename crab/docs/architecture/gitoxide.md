# Git object lookup and checkout

The [Git integration guide](git-integration.md) covers the remote helper and
filter protocols. This page describes the object database that Crab passes to
Gitoxide during checkout.

## Object lookup

[`CrabOdb`](../../../crates/crab-git/src/odb_adapter.rs) implements
`gix_object::Find`. For each object ID it checks three sources in order.

1. The in-memory cache of blobs previously returned by the xorb resolver.
2. Git's native object database, including commits, trees, tags, and blobs.
3. The configured xorb resolver, after a native miss. Successful resolutions
   enter the blob cache.

A native read error propagates to the caller. Only a missing object proceeds
to the resolver. A resolver miss leaves the object unavailable.

[`checkout_from_index`](../../../crates/crab-cli/src/git/checkout.rs)
creates the working directory if needed and passes the index, a cloned
database handle, and the caller's interrupt flag to
`gix_worktree_state::checkout`. Callers inspect the returned checkout outcome
for file updates and conflicts.

## Streaming strategy for pointer-backed blobs

The Gitoxide lookup interface copies a complete resolved blob into the caller's
buffer. Returning the contents of a multi-gigabyte file through that interface
would require holding the full file in memory. For large-file reads, see the
[hydration implementation](../../../crates/crab-read/README.md) and
[mount read path](virtual-filesystem.md).

The [streaming regression test](../../../crates/crab-cli/tests/hydrate_streaming.rs)
uses a synthetic object ID and a resolver that returns a miss. It checks that
the resolver runs once and the output buffer stays empty. Where peak memory
measurements are available, it also checks memory growth. Testing an actual
large file requires a separate hydration run that verifies the output bytes.
