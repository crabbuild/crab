# crab-remote

Crab SDK, CLI, HTTP and managed services share remote operations here.
Each caller decides who can perform an operation.

| [Feature](Cargo.toml) | Where to start |
| --- | --- |
| Default | No runtime dependencies |
| `local` | [Git processes](src/local.rs) and [clone and fetch](src/transfer.rs) |
| `publication` | [Prepare artifacts](src/prepare/), [publish](src/publication.rs) and [maintain checkpoints](src/checkpoint/) |

Publication coordinates operation and ref leases, ordered garbage collection
(GC) fences, journal outcomes and readiness. It also tracks durable plans,
reconciles history and binds protected pushes to their requests.

## Follow a background index build

Suppose a push changes `main` while a worker builds a browse index.
The worker must check that its captured view still matches the repository.
Follow [`browse_indexes::ensure`](src/browse_indexes.rs) and the
[ref-change and expired-builder tests](src/browse_indexes_tests.rs).

```text
Capture snapshot → build Git indexes → recheck root and refs
  ├─ View changed → discard stale result
  └─ Still current → conditionally publish v2/browse-indexes
                       ↓
                     Readers verify the binding again
```

The worker renews generation ownership and holds GC fences. Conditional
publication protects a newer maintenance result. Ordinary pushes, clones
and fetches skip this derived record.

### Show the first page early

When path state cannot be reused, `FirstPage` can attribute the default
branch's first root page alongside the full build. Its separate budget is
60 seconds and 50,000 commits.

1. Prove every row. Store the page by content hash and retain it.
2. Publish the record naming the page. Call `published` to refresh readers'
   cached probes.
3. Pass the new compare-and-swap (CAS) token to the full build. Its final
   record omits the temporary page.

A resumed build for the same capture keeps the published page. Finishing
path state cancels a pending walk. Walk, proof or page publication failures
are logged and full attribution continues.

### Repair physical pages

Build object ID and pack-offset pages from complete authenticated sidecars.
The upload proves the stored bytes, so a new index is not read back. A pass
over unchanged refs verifies every page of the index that it reuses. Keep the
pages through path publication.

The elected owner repairs missing or corrupt pages. Foreground reads report
those errors without scanning whole pack indexes.

## Find the operation you need

| Task | Guide |
| --- | --- |
| Upgrade a repository, consolidate packs or measure maintenance | [Checkpoints](docs/checkpoints.md) |
| Prepare a push and prove dependencies | [Capsule publication](docs/publication.md) |
| Trace a Git subprocess or cancel an operation | [Shared helpers](docs/lifecycle.md) |
| Compare a captured view with native Git | [Read qualification](docs/qualification.md) |
| Update an adapter for Root2 | [Authenticated Git intent](docs/adapters.md) |
