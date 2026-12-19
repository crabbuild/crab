# Index readers and writers

A successful batch write can still be buffered. Always close every SlateDB
reader and writer, even after an error. For one batch, prefer
[`write_index_entries`](../src/remote_index.rs).

```mermaid
sequenceDiagram
    participant Caller
    participant Writer as RemoteIndexWriter
    participant DB as Open indexes
    Caller->>Writer: Write entries
    Writer->>Writer: Validate both batches
    alt Index missing for nonempty batch
        Writer-->>Caller: Reject before buffering
    else All required indexes open
        Writer->>DB: Buffer entries
        Writer-->>Caller: Return batch result
    end
    Caller->>Writer: Await close on every path
    Writer->>DB: Flush and close each open index
    Writer-->>Caller: Return close result
```

| Failure | Which error reaches the caller? |
| --- | --- |
| Both indexes fail to close | `RemoteIndexWriter::close` returns the file-index error first. |
| Write and close both fail | `write_index_entries` preserves the write error. |

The two databases do not share an atomic transaction. Dropping a future
cannot perform asynchronous cleanup.

## Shared lookup lifecycle

`SharedFileIndexLookup::new_for_storage` lazily captures only the current
native root and its authenticated pointer catalog. An absent root yields no
bindings; it never opens legacy manifests, journals or acceleration indexes.
Corrupt native roots and missing committed dependencies remain errors. CLI
clean/filter/hydration and shared term/store clients use this same path.

Initialization is shared. Cold catalog-page reads do not block unrelated warm
queries. Await `close()` after the operation's readers finish: close rejects new
queries and waits for active reads and parser cleanup, including when handle
clones remain. Concurrent close calls wait for the same cleanup. Current-state
lookup does not create SlateDB checkpoints.

Explicit snapshot constructors retain their separate captured-authority and
reader-lifecycle contracts.

## Snapshot-bound lookup

Integrity callers use `FileIndexLookupSession::from_snapshot` with an already
captured `RepositorySnapshot` and its scoped storage layout. This constructor
does not open SlateDB, refresh metadata, or write reader checkpoints.

Lookup uses canonical shards, including committed journal additions; duplicate recipes
select the smallest shard hash deterministically.

The caller still owns freshness revalidation and protection against concurrent GC. This path scans
the captured shard inventory, so it is not an acceleration-index performance
claim.

## Git object catalog checkpoints

Each published Git object catalog checkpoint has a small identity marker written
after SlateDB makes the checkpoint durable.
`GitObjectLocatorSession::latest_published_identity` reads that marker without
opening the large catalog.

SlateDB consumers use `slatedb_cache` and `default_slatedb_cache`, backed by
Moka's coalesced loading API. Concurrent cold requests for one block share one
origin read; the built-in Moka adapter does not provide that behavior.

Locator sessions retain a 16 MiB weighted cache, the CLI's shared metadb cache
retains 256 MiB, and default adapters retain separate 512 MiB block and 128 MiB
metadata caches. This excludes Foyer storage's Linux x86 TSC calibration
constructor. Shared load failures preserve their source chain and remain
unavailable errors, matching the previous cache.

Checkpoint identity, database durability and explicit reader/writer close
ownership remain unchanged.

### Check pack identity

Callers may use the identity only after proving its immutable pack inventory is
covered by their pinned repository snapshot, then open the named checkpoint for
the actual lookup. A missing marker means publication is incomplete; malformed
or name-mismatched marker content fails closed.

Locator maintenance bounds the shared L0 frontier and compaction fan-in at 16.
The coordinator, worker and result commit poll every 500 ms while maintenance is
enabled. This prevents frequent checkpoint flushes from starving sorted-run
compaction or waiting on the dependency's five-second coordinator default.

Publication enables maintenance under measured L0 pressure; coverage-only and
reader-repair writers keep their existing maintenance-free behavior.

## Snapshot identity

`RepositorySnapshot` also captures the validated canonical layout descriptor.
The reader validates it around metadata materialization, and the snapshot digest
binds its semantic content along with the complete manifest, CAS token, and
journal frontier. Equivalent JSON formatting or a new layout ETag does not
change this identity; missing, malformed, unsupported or oversized descriptors
fail closed.

A missing manifest still returns its ordinary not-found error; neither snapshot
reads nor raw manifest creation initialize a layout.

The snapshot digest does not replace the manifest's Git-only validation digest.
Callers bind the repository namespace separately and revalidate the snapshot;
neither digest reserves physical dependencies against GC.

Receive validation uses
`FileIndexLookupSession::for_snapshot(&layout, &snapshot, limits)` when the
composing operation must supply stricter aggregate bounds.

## Lookup resource limits

| Limit | Scope |
| --- | --- |
| `max_files` | Each batch and the session's cached distinct files. |
| `max_shard_visits` | Cumulative shard visits, reserved before a scan is dispatched. |
| `max_shard_bytes` | Each fetched shard body. |
| `max_recipe_entries` | Expanded recipe entries. |

### Limit shard visits

The captured inventory must fit the visit budget before session creation.
Failed or cancelled scans consume their reservation and cannot cache absences.
Cached results need no further shard visits.

At most four shard scans overlap across all sessions in a process. A scan
acquires capacity before origin I/O, then moves its permit into the blocking
hash/recipe parser. Dropping or timing out the caller leaves that permit held
until the worker exits; hashing and parsing stay off async workers.

Explicit session close drains these parsers before closing its reader or
returning.

Excluding transport retries, the read budget is:

```text
shard bodies ≤ max_shard_visits × max_shard_bytes
per visit:   ≤ one HEAD + 12-byte trailer + 4 KiB bloom prefilter
```

### Verify dependencies before use

A selected shard is only a dependency candidate. Verify the file's content at
origin with `crab-read::pointer_proof`, and hold GC fences and recheck the exact
publication base before accepting a write.

The composing request must still own
an overall deadline and admission for the other receive stages. A timed-out
lookup may finish its current bounded parser in the background, retaining its
permit until completion; the caller must await session close before releasing
its operation resources.

Pointer content proofs have their own four-operation
process bound and include admission queue time in their deadline.

## Open a captured shard index

`SharedFileIndexLookup::for_shard_index` lazily opens the canonical shard lookup
from a caller-captured immutable root and generation. It never reads the latest
manifest or opens SlateDB. The root cardinality is checked before segment
fetches, and the normal verified segment reader is reused. Clones share lookup
state until explicit close; scope and content retention remain the caller's
responsibility.

## Unborn default branches

A manifest or replayed ref journal may retain a symbolic `refs/heads/...` HEAD
that has no commit while tags or other branches exist. The validation digest still
binds HEAD and every ref; an unresolved non-branch HEAD remains invalid for a
nonempty repository. Read-side name and object validation remains mandatory.

This extends the readable states of the existing serialized schema. Deploy the
updated readers and publication services together: v1.0.1 and v1.1.0 reject this
state. Existing manifests with resolved HEADs require no migration.

[Back to `crab-metadata`](../README.md)
