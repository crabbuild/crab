# crab optimize xorbs

`crab optimize xorbs` rewrites content-addressed xorbs to a target size
and grouping profile for cost and performance optimization. This is not
`crab optimize packs` or `crab repack`, which consolidate Git pack files.

```text
Changing Git pack layout?   → crab repack --dry-run
Changing file chunk layout? → crab optimize xorbs --dry-run
```

## Profiles

| Profile | Target xorb | Max xorbs/file | Group by | Compression |
|---------|-------------|----------------|----------|-------------|
| `ml` | 256 MiB | — | — | LZ4 |
| `dataset` | 64 MiB | — | — | LZ4 |
| `code` | 16 MiB | — | — | LZ4 |

When `--profile` is omitted, Crab scans the live repository Xorb inventory and
selects a profile from median source-object size. V2 inventory comes only from
Xorbs reachable through the authenticated file/shard catalog, not every object
in the shared global namespace:

- p50 > 100 MiB: `ml`
- p50 >= 1 MiB: `dataset`
- otherwise: `code`

## Custom Profiles

Custom profiles live in `.crab/local.toml`:

```toml
[optimize.xorbs.profiles.my-profile]
target_xorb_bytes = 134217728   # 128 MiB
compression = "lz4"
```

Custom profiles live under the same command namespace as `crab optimize xorbs`.

## Usage

Dry-run first:

```bash
crab optimize xorbs --profile ml --dry-run
crab optimize xorbs --profile ml --dry-run --json
```

`--dry-run` lists the live source xorbs, obtains their sizes and storage
classes, and produces an estimate without writing remote objects. The
inventory is disk-backed and bounded; malformed manifests fail closed before
unbounded download or HEAD fan-out.

Apply the rewrite:

```bash
crab optimize xorbs --profile ml --apply
```

Apply writes immutable destination xorbs, records progress in a WAL journal,
and verifies source and destination size/hash. V2 rebuilds affected shards,
verifies the complete replacement dependency closure, and publishes it in an
exact-root-CAS checkpoint without creating legacy metadata. V1 retains its
manifest-CAS path.

Old roots remain protected until reconciliation completes.
Sources may share a destination: every source chunk must retain a unique,
size-preserving placement, and every destination chunk must be covered by a
source mapped to that destination. Missing, foreign, or ambiguous placements
fail before shard publication.

Source mappings sharing a destination are
committed as one journal page, after all immutable destinations are uploaded;
an interrupted page cannot leave a partially completed source mapping.
If the process is interrupted, rerun with `--resume`; uploaded immutable
objects are safe to reuse and old objects remain eligible for normal garbage
collection.

Resume an interrupted run:

```bash
crab optimize xorbs --resume
```

Abort and clean up:

```bash
crab optimize xorbs --abort
crab gc
```

Drop a corrupt or abandoned journal:

```bash
crab optimize xorbs --drop-journal --yes-really
```

## Tier-Aware Optimization

Archive-class source xorbs are restored before processing when included:

- `--include-cold=false`: skip archive xorbs.
- `--restore-tier=<tier>`: restore tier for archive sources.
- `--output-class=<class>`: provider-native class for newly created destinations.

Crab validates and canonicalizes the output class before starting the run. An
already present content-addressed destination is verified and reused without
changing its storage class; local stores ignore this cloud-only placement
setting.

## Structured Output

- `--json` emits `optimize.xorbs.plan` or `optimize.xorbs.event`.
- `--jsonl` emits streaming `optimize.xorbs.event` lines.

## Concurrent Operation Safety

- Two `crab optimize xorbs` runs: second fails with `CRAB-E0332`.
- `crab gc` + `crab optimize xorbs`: `ConcurrentMaintenance [E0333]`.
- `crab push` + `crab optimize xorbs --dry-run`: safe; dry-run performs no writes.
- `crab push` + `crab optimize xorbs --apply`: authority CAS retries from the
  winning push, so current file roots are preserved.
