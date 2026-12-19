# Local cache and staging

The object store holds committed file data, Git packs, and repository metadata.
Crab can rebuild cached copies from that store. Until a push completes,
[`crab-staging`](../../../crates/crab-staging/README.md) can hold the only
copy of unpublished chunks. Cache maintenance must leave staging intact.

```text
Committed content → disposable cache → refill from origin
Unpublished data  → local staging   → retain through push
```

## Read path

- [`crab-cache`](../../../crates/crab-cache/README.md) owns cache keys,
  content verification, local storage, and the cache catalog.
- [`crab-cache-store`](../../../crates/crab-cache-store/README.md) reads
  eligible objects from local disk, the optional authenticated cache service,
  and the origin. Mutable state still requires origin freshness checks.
- [`crab-read`](../../../crates/crab-read/README.md) assembles the read
  pipeline. Fetch, hydration, smudge, and mount reads can reuse decoded
  ranges. A cache hit cannot replace authorization or a valid repository view.

An optional cache write can fail after a verified read succeeds. A failed
origin read or a mismatch during reconstruction must reach the caller.
Reconstruction must return the exact bytes identified by the pointer.

## Retention

The default root is `~/.cache/crab`. Set `CRAB_CACHE_DIR` to use a different
directory. Keep it private to the operating-system user who owns the data.
For reuse across machines, deploy the [cache service](../architecture/cache-service-implementation.md).

Local retention defaults to unlimited. A root budget and repository-specific
limits can both constrain new entries. A zero-byte budget stops new retention.
Retained databases, busy entries, and temporary files can keep physical usage
above a payload budget.

| Operation | Effect |
| --- | --- |
| [Fetch](../guides/fetch.md) | Verifies selected files and warms reusable ranges without changing working files. |
| [Inspect](../guides/cache.md) | Reports usage by cache family. Measurements can change while readers and writers run. |
| [Prune](../guides/prune.md) | Trims eligible payloads toward a configured budget. With no budget it removes nothing. |
| [Clean](../guides/cache.md) | Removes eligible payloads even when retention is unlimited. Preserves busy files and retained state. |
