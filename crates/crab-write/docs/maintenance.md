# Build a captured browse index

[Back to crab-write](../README.md)

```text
Pin snapshot → build graph → verify uploaded graph
                                   ↓
           checkpoint path attribution → publish complete index
```

## Publish graph and path data

`generation::browse::build_graph` consumes a pinned, origin-backed capsule Git
reader and exact snapshot. It persists a reusable attribution prefix before the
orchestrator publishes graph readiness.

Upload verification proves the stored
graph equals the one built in memory, so the owner validates and reuses that
graph for path attribution without downloading it, and resumes from its durable
checkpoint. An initial
checkpoint covers 32 commits.

Later checkpoints cover up to 1,024 commits and
close earlier when buffered inputs reach the byte threshold. The next
checkpoint's inputs are read while the previous one uploads and publishes; each
append still follows the previous publication.

Completion replaces
the partial record through its CAS token. Cached readers can observe both phases
without a ref change.

Graph construction writes paged descriptor version 3, reuses unchanged paged layers
and performs bounded-directory carries. The Capsule owner rebuilds an eager browse graph
even when its state digest is otherwise current, preserving reusable attribution
through the existing checkpoint boundary.

Full readback validates graph and page closure, including recomputed ancestor-set
recurrence, before publishing readiness. The physical lookup build supplies
pack-ordered commit candidates, and graph discovery verifies objects in bounded
batches before selecting the closure of the captured refs.

Attribution prefetches
commits and changed directory pairs, compares small groups concurrently, and applies the
results in graph order. Path-state compaction merges similarly sized suffixes
while retaining older layer identities.

`generation::with_generation_owner` shares renewed owner election and
global/repository GC fences for the Capsule browse orchestrator;
all acquired leases are released on returned failure or cancellation. The
orchestrator rechecks capsule activity and conditionally publishes the small
derived record. None of this is a foreground ref-publication prerequisite.
Generation maintenance never reads a stored v1 manifest or writes a legacy
generation CAS.
