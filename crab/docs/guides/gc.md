# crab gc

Remote garbage collection can permanently remove data. From the
configured repository, preview candidates first.

```sh
crab gc --dry-run
```

## Synopsis

```text
crab gc [OPTIONS]
```

## Description

For a local disk budget, use [`crab prune`](prune.md). For repository-scoped
v2 collection, review the plan against the captured state.

```text
Referenced or protected? → retain
Too recent or changed?   → retain
Unreachable and old?     → recheck identity before deletion
```

Shared xorbs and shards stay outside this repository sweep.

### Protocol-v2 repositories

Repository-scoped v2 GC marks the current checkpoint and ref frontier,
retained history checkpoints, coordinator-protected sources, and graph/path-state
objects referenced by a browse-index record for the captured state. It sweeps the
repository's capsule, checkpoint, pack-layer, history, commit-graph, and
path-state namespaces, and selects graph/path-state descriptors from the
repository's `manifests/` listing under the root fence and sweep lease.

Shared xorbs and shards are outside this sweep. The mutable browse-index pointer is not
changed by GC; corrupt referenced descriptors fail the sweep closed. Unreachable
derived-index objects are reported separately from pack objects. This is one
fenced operation; `--resume` is not supported for v2 repository GC.

V2 retains the immutable-reader grace period even with `--force`. Both the
initial LIST and final HEAD must establish that a candidate is old enough.
HEAD also revalidates its ETag/version and size.

A changed identity or newly
fresh object is retained, including a same-content rewrite with an unchanged
ETag. Real deletion counts and reclaimed bytes exclude retained candidates;
dry runs report the eligible plan without deleting objects.

The four pack-byte classes below count unique physical capsule-run and
pack-layer objects, including embedded indexes. Checkpoint and history control
records are excluded from those byte classes. Current sources take precedence
over retained-history sources, so shared sources are not counted twice.
These classes describe the marked/listed snapshot; final HEAD revalidation can
retain a candidate that was collectible in that snapshot.

For Crab Server repositories with managed Iceberg tables, the same sweep
collects aged table orphans. It protects files reachable from every retained
Git ref and historical checkpoint and files covered by the table's upload
protection window. Run against the repository's configured backing-store
remote. Dry runs and completed sweeps report `table_objects_deleted` separately
from packs and derived indexes. See
[Iceberg table maintenance](../architecture/iceberg-tables.md#maintenance-and-cleanup).

## Options

| Option | Default | Description |
|--------|---------|-------------|
| `--dry-run` | `false` | List unreachable objects without deleting anything |
| `--force` | `false` | Bypass the grace period for v1/bucket GC; v2 repository GC preserves reader grace |
| `--yes` | `false` | Skip interactive confirmation when `--force` is used |
| `--grace-period <duration>` | configured value (24h by default) | Override the minimum age, such as `1h` or `7d` |
| `--resume <run-id>` | — | Resume an interrupted durable run; unsupported for v2 repository GC |
| `--scope <repo\|bucket>` | `repo` | Select repository-local or bucket-global GC |
| `--list-profile <profile>` | configured value | Override bucket listing with `adaptive`, `cost`, or `latency` |

Bucket administrators can rebuild the shared GC root registry with
`crab gc --repair-registry --bucket <bucket>`. The repair enumerates repository
roots and retains every registered repository identity, authenticates each
protocol-v2 Capsule pointer catalog, CAS-replaces the captured entries, and only
then marks bucket coverage complete.

A retired manifest marker still identifies a repository, but cannot supply its roots.
Missing or corrupt Capsule roots abort repair before registry replacement;
root capture, marking, and closure repair never fall back to manifest history.
A missing marker does not deregister a known repository.

Restore its root before repair;
if retiring that repository, explicitly remove its registry entry with
`crab gc --deregister <repo-prefix> --bucket <bucket>`. Repair can rebuild a
missing or corrupt coverage marker without discarding valid repository records.
Destructive bucket GC fails closed while the registry schema or coverage marker is incomplete.

The registry stores a small record per repository and spreads each repo's
shard roots across deterministic four-hex CAS partitions. Push contention and
write size therefore do not grow with the number of repositories or require a
whole-repository shard-set rewrite. This is a hard cutover: stop older writers,
upgrade every writer, then repair the registry before destructive bucket GC.

Bucket-global xorb and shard listing defaults to `adaptive`. Small namespaces
complete through one recursive stream per kind. Large namespaces cross a
bounded provider-aware probe threshold and restart as concurrent scans of only
the populated two-hex hash partitions.

The crossover waits until recursive
pagination costs as many calls as the complete 256-way fan-out, bounding the
restart overhead to about 2x at the threshold. Use `cost` to minimize LIST
calls or `latency` to prefer parallel wall time. The logged `list_requests`
value counts logical streams; provider pagination and retries can issue
additional API requests.

Destructive bucket runs persist candidate batches and partitioned reachability
marks under the run journal. Mark membership is loaded one hash partition at a
time, and an interrupted planning phase is replayed from its original snapshot
before any delete is allowed.

Referenced shard closures are authoritative: a
missing or corrupt closure fails closed instead of downloading an unverified
shard body. Closure hashes are read from bounded immutable segments; orphaned
segments from an interrupted publication are collected after the grace period.
File-index reconciliation is committed before the run advances to object
deletion and is retried idempotently after a crash.

Root walking and LIST run without blocking writers. Crab then takes a short
exclusive fence to reconcile the exact root snapshot and a separate short
fence for each 512-object delete batch or file-index partition. If a writer
crosses between batches, its fence epoch invalidates the plan before the next
delete.

Each resumed candidate is HEADed under the fence and must still match
its planned ETag/version and size; a recreated or newly fresh key is retained.
After success, candidate batches, outcomes, and mark chunks are retired and
only the small completed-run state remains.

V1 repository runs use the same durable plan, but walk current, historical,
journal, workflow, and pack roots directly into key-partitioned marks.
Pack-list segments and delete outcomes are consumed in bounded batches;
store-only deletion does not build a process-wide deleted-key list.

Generated response-pack descriptors and their content-addressed artifacts are treated as
soft cache roots while they are inside the configured grace period; older
cache pairs become repo-GC candidates, and `--force` may remove them
immediately.

A descriptor is read with a fixed body limit before its artifact
is retained, so a corrupt cache descriptor fails closed instead of allowing a
possibly referenced artifact to be collected. Bucket previews use a
non-executable journal and remove its temporary batches and marks after
reporting.

Descriptor resolution is streamed with at most the configured
GC list-concurrency count of reads in flight, so a large response-cache
namespace does not create an unbounded task or descriptor backlog. Repair
commands intentionally retain their collection-oriented behavior.

## How It Works

1. Takes a snapshot of all current git refs (branches, tags).
2. Marks the repository roots. V1 and bucket runs use durable partitioned marks;
   v2 repository runs use the fenced current/history snapshot described above.
3. Lists all objects in the remote store under the repository prefix.
4. Computes the set of unreachable objects (present in store but not reachable
   from any ref).
5. For shared bucket objects, requires a complete ref-registry and preserves
   the union of every registered repository's shard roots. Ordinary push
   registers its base-plus-candidate shard set before manifest CAS.
6. Applies a grace period filter: recently-created objects are retained even if
   unreachable, to avoid deleting objects from in-progress pushes.
7. Deletes eligible unreachable objects after revalidation. V1/bucket GC can
   bypass age checks with confirmed `--force`; v2 repository GC cannot.

### Grace Period

When `--grace-period` is omitted, Crab uses the resolved
`gc_grace_period` config value (24 hours by default). This prevents race
conditions where a concurrent push creates objects that have not yet been
linked to a ref. Non-force runs also clamp the effective value to the one-hour
minimum.

For v1/bucket GC, `--force` bypasses object-age checks after an explicit
confirmation. It does not bypass writer/sweep fencing, bucket ref-registry
completeness, active-active coordinator proof, closure coverage, or reachability.
V2 repository GC keeps the configured grace period, clamped to at least one
hour, with or without `--force`.

### Object Categories

GC tracks deletions across several categories:

- Xorbs — chunk data blobs
- Shards — metadata shards
- Packs — Git objects in repo-scope GC
- Generated response packs — immutable clone accelerators retained only as
  grace-period soft roots

Repo-scoped dry runs also report pack storage in four disjoint byte classes:

- active: referenced by the current manifest or uncompacted ref journal;
- retained history: referenced by immutable manifest history, workflows, or
  coordinator recovery roots;
- grace period: currently unreachable but still too recent to collect;
- collectible: independently proven unreachable and outside the grace period.

Manifest history is the canonical object-store-native stale-pack inventory: it
records the generation and publication time at which each old pack was still
reachable. Crab does not maintain a second mutable liveness database. Pruning
history changes only the recovery-root set; GC still independently recomputes
reachability and applies the grace period before deleting a pack.

## Examples

### Dry run to see what would be collected

```bash
crab gc --dry-run
```

```text
GC dry run:
  Unreachable xorbs:       42 (1.2 GB)
  Unreachable shards:      8 (45 MB)
  Total reclaimable:       1.24 GB
  (no objects deleted — dry run)
```

### Run garbage collection

```bash
crab gc
```

### Force-delete all unreachable objects

```bash
crab gc --force
```

You will be prompted for confirmation:

```text
WARNING: --force bypasses the grace period. Objects from in-progress
pushes may be deleted. Continue? [y/N]
```

### Force without confirmation

```bash
crab gc --force --yes
```

## Safety

- The grace period protects against deleting objects from concurrent pushes.
- `--force` requires explicit confirmation (or `--yes`) to prevent accidents.
- GC never deletes objects that are reachable from any ref.
- Without `--force`, GC never deletes objects inside the configured grace
  period (or the one-hour minimum, if the configured value is shorter).
- With `--force`, age protection is disabled, but writer fencing,
  reachability, closure coverage, and bucket registry/coordinator safety checks
  still apply.

## Prerequisites

- The repository must be initialized with `crab init`.
- AWS credentials must be configured with write/delete permissions on the
  bucket.

## Related Commands

- [`crab prune`](prune.md) — remove unreferenced objects from the local cache.
- [`crab fsck`](fsck.md) — check repository integrity.
- [`crab repack`](repack.md) — consolidate remote Git pack files.
- [`crab du`](du.md) — see storage usage breakdown.

## JSON Output

Supports `--json` and `--jsonl`.

- `--json` runs to completion and emits a single result envelope.
- `--jsonl` emits any available progress/warnings followed by a terminal
  `result` event.

### crab gc --json

```json
{
  "schema": "gc",
  "version": "1.0",
  "timestamp": "2026-04-24T18:32:20.400Z",
  "data": {
    "packs_deleted": 0,
    "derived_index_objects_deleted": 0,
    "xorbs_deleted": 42,
    "shards_deleted": 8,
    "bytes_reclaimed": 1342177280,
    "dry_run": false,
    "cancelled": false,
    "partial_enumeration": false,
    "active_pack_bytes": 2300000000,
    "retained_history_pack_bytes": 900000000,
    "grace_period_pack_bytes": 12000000,
    "collectible_pack_bytes": 48000000
  }
}
```

### crab gc --jsonl

```json
{"schema":"gc.event","version":"1.0","timestamp":"2026-04-24T18:32:20.400Z","type":"result","data":{"packs_deleted":0,"derived_index_objects_deleted":0,"xorbs_deleted":42,"shards_deleted":8,"bytes_reclaimed":1342177280,"dry_run":false,"cancelled":false,"partial_enumeration":false,"active_pack_bytes":2300000000,"retained_history_pack_bytes":900000000,"grace_period_pack_bytes":12000000,"collectible_pack_bytes":48000000}}
```

See [Structured Output](structured-output.md) for envelope details, event types,
and error handling.
