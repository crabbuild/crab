# Capsule preparation and publication

[Back to crab-remote](../README.md)

`prepare_capsule` is the incoming-graph preparation entry point. Its Git reader
and visibility proof must come from the same captured Capsule view; the caller
retains that capture, scratch space, ref leases and GC fences through completion.

Manifest preparation, `Prepared::upload`, the journal `Artifacts::commit` and its
protected-plan staging API are removed without wrappers. Current SDK consumers
use `upload_capsule` and `CapsuleArtifacts` for direct and protected publication.
The older CLI publisher still uses separate journal helpers and the manifest
plan type; retiring that owner remains work.

## Resolve outgoing dependencies

Capsule preparation resolves outgoing pointer files and only the prepared
shard/xorb identities against a captured paged catalog. Ordinary Git and LFS-only
uploads do not read historical Xet catalog pages. Selected dependencies retain
complete closure, size and immutable-descriptor conflict checks.

Scratch ownership does not freeze artifact bytes. Bounded reads revalidate the
inspected raw Blake3 body identity before upload; Xet protocol identities retain
their distinct word-ordered representation.
Prepared shard closures sort those serialized protocol identities after
conversion from raw digest bytes, preserving the catalog's canonical ordering
for files spanning multiple xorbs.

## Keep verification evidence alive

Capsule commitment retains exact
verified create/read identities with their source catalog, publishes rebuildable
chunk hints only after proven ref visibility, and preserves a committed outcome
if hint-index maintenance fails. Uncertain publication does not publish hints.

Caller-owned ref leases and GC fences cover this complete operation.

Preparation rechecks caller cancellation and namespace renewal immediately before
visibility. Cancellation during immutable preparation leaves only unadvertised
objects; cancellation after visibility retains the known committed result while
all publication and lease cleanup drains.

## Prove visibility across refs

New refs and explicit cross-ref visibility bases publish complete replacement
closures from the captured proof. Only same-ref updates retain additive evidence;
a different ref's later deletion must not invalidate an acknowledged branch.

Refs of one publication become visible together, so a new one can build on another
one's new tip. Many tags along one history then list it once.

A new or rewritten ref whose received commits rest on a proven ref's tip copies
that ref's captured closure and walks only the received objects. A rewritten ref
without such a tip keeps its own old tip as the base.

Planning reuses a base
only after reaching its tip, and otherwise walks the complete new graph.
