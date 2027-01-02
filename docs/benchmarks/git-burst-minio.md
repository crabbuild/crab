# Sixteen-writer bursts and three-node restart on MinIO

**Hold production rollout.** All 24 direct MinIO bursts met the 150 ms
client p95 target. With the S3 counting proxy, 22 of 24 bursts and 10
of 12 warmed windows met it. Stock Git also missed the target. The
[records](git-burst-minio.json) include all stages and failures.

See the [sustained sixteen-writer follow-up](git-sustained-minio.md)
for minute-long runs and offline checks of every client commit.

## Release comparison

The baseline matches the final binary hashes in the
[previous run](git-tail-minio.json). The new release uses `732509fae248`
plus these changes. Both use Bucket durability on the same shared Mac.
Only the S3 hop differs between direct and counted runs. Both send Git
over HTTPS. Each row includes 12 one-second windows per build. Throughput
excludes warmup. Compare the median and worst **window p95**, in ms.

| S3 path | Nodes | Warmup | Pushes/s | Median p95 | Worst p95 | Under 150 ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Direct | 1 | None | 633 → 717 | 46.6 → 33.7 | 466 → 68 | 10 → 12 |
| Direct | 3 | None | 424 → 472 | 74.3 → 77.7 | 701 → 117 | 9 → 12 |
| Counted | 1 | None | 551 → 568 | 46.8 → 50.8 | 126 → 189 | 12 → 11 |
| Counted | 3 | None | 608 → 527 | 51.4 → 68.2 | 99 → 269 | 12 → 11 |
| Counted | 1 | 1 s | 480 → 467 | 79.8 → 79.9 | 279 → 656 | 10 → 10 |

One direct three-node baseline failed startup before any push. An
additional trial supplied its three windows. That trial passed offline
verification and failed managed restart. Both failures count against
qualification. The direct and counted series ran at different times.
Other builds competed for CPU and disk. These results cannot isolate
the proxy's overhead or establish a production latency bound.

## Where writers waited

A pinned session checks for GC concurrently with publication. Up to 32
independent installs can progress while the owner updates its view.
That update stays serialized. A writer still waits for durable publication
and confirmation of its own refs. A blocked earlier position prevents
retiring the log past it.

With a Bucket command in flight and a spare slot, a ready writer yields
once to share its command with peers. The first writer starts immediately.
The four slots and the Cell's authorization checks remain unchanged.

| S3 path, burst | Cell commands per push | Writer append p95 ms | Origin p95 ms |
| --- | ---: | ---: | ---: |
| Direct, 1 node | 0.469 → 0.435 | 22.9 → 17.5 | 13.8 → 10.3 |
| Direct, 3 nodes | 0.471 → 0.443 | 40.9 → 40.2 | 33.0 → 33.4 |
| Counted, 1 node | 0.475 → 0.442 | 24.5 → 27.7 | 15.3 → 17.2 |
| Counted, 3 nodes | 0.475 → 0.439 | 25.0 → 46.3 | 20.2 → 37.3 |

These are medians of window p95s. The phases overlap across pushes.
In the 269 ms burst, writer append and origin p95 reached 97 and 99 ms.
In the 656 ms warmed window, ten grants expired, writer append p95
reached 306 ms and a Cell log PUT took up to 441 ms. No writer lost its
commit. Repeat under sustained load with isolated compute and storage
before rollout. Keep measuring command queueing, log PUTs and origin
installation separately.

## Recovery

The old build sometimes lost its S3 connection during the startup
probe's update after an intentional duplicate create. Two cold starts
or restarts in the direct benchmark recorded both errors. Separate
crash drills reproduced the failure. The earlier `threea2` run lacks
a diagnostic to establish its cause.

On custom S3 endpoints each conditional probe step gets a fresh client.
The four fencing checks still run once each. Ordinary writes and leases
keep their existing pools. Recheck the private `probe/` key prefix and
object-store trait on Cellule upgrades. Remove the wrapper when Cellule
isolates these requests itself.

- The final build recovered **39,897 writer commits and 20 seeds**
  across 20 ForgeMark trials. With every Crab node killed and Cell disks
  set aside, a fresh standalone Crab CLI mirror matched all advertised
  tips and passed strict fsck. Numbered histories had no gaps or resets.
  HTTP receives, accepted entries, confirmed publications and offline
  writer counts agreed, including warmup. All 20 managed restarts passed.
- This checks history at each trial boundary. Stock Git independently
  supplied 48 expected commit IDs and a seed over three bursts. All 49
  matched offline. Individual stock push p95 was 262 ms by nearest rank.
- Three direct three-node drills verified 30 acknowledged pushes at
  21 crash boundaries. The CLI checked exact refs, payloads and strict
  fsck before each restart. Each drill included four simultaneous writers,
  an atomic tag, deletion and branch update, and Git notes.
- With a head PUT held at HTTP 503, a separate branch finished in
  61 ms. The CLI saw only the seed and independent tip offline.
  The pending branch replayed after restart.

The [earlier unverified experiment](git-tail-minio.md#recovery) remains
outside these totals. Its discarded bucket cannot be checked retroactively.

## Storage traffic

Per confirmed receive across the counted comparison, including warmup
and one second of tail sampling per window. GET excludes range requests.
Bytes measure request and response bodies. Direct runs omit these fields.

| Build | GET | Range | HEAD | LIST | PUT | POST | DELETE | Total | Bytes in / out |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Before | 0.328 | 0 | 0.002 | 0.016 | 2.252 | 0 | 0.003 | 2.602 | 22,635 / 713 |
| After | 0.322 | 0.020 | 0.002 | 0.017 | 2.244 | 0 | 0.003 | 2.610 | 22,505 / 951 |

Both builds issued one head PUT per receive. All 513 final range reads
occurred during tail sampling. The changes add no retained object or
idle poll. Open sessions still check two gates every ten seconds.
Startup isolation changes connections without adding probe writes.
Large packs and remote cloud storage remain unmeasured here.

## Reproduce

Use the [release setup](git-independent-rustfs.md#reproduce) with the
tool revisions in the records. From the repository root, set `bin` to the
release directory containing both executables.

```sh
export RUST_MIN_STACK=8388608 TOKIO_WORKER_THREADS=2
run_burst() {
  python3 -B scripts/e2e/benchmark_forgemark.py --targets crab --bin "$bin" \
    --durability bucket --object-store minio --node-workers 2 --verify-offline \
    --strategy branch --seconds 1 --settle-seconds 1 --writers 16 16 16 "$@"
}
run_burst --nodes 1 --warmup 0 --direct-storage
run_burst --nodes 3 --warmup 0 --direct-storage
run_burst --nodes 1 --warmup 0
run_burst --nodes 3 --warmup 0
run_burst --nodes 1 --warmup 1
python3 -B scripts/e2e/benchmark_forgemark.py --targets crab --bin "$bin" \
  --durability bucket --object-store minio --node-workers 2 --verify-offline \
  --strategy stock --nodes 3 --settle-seconds 1 --writers 16 16 16
python3 -B scripts/e2e/qualify_git_bucket_recovery.py --bin "$bin" \
  --durability bucket --object-store minio
```

Repeat the last command three times total and once with `--gap`. For
each burst series use baseline, final, final, baseline, then reverse
the order. Start warmed runs with the opposite build. The records also
include the initial baseline and the intermediate build before append
grouping. Each direct window omits the three PUT timings and traffic
columns. A missing storage measurement is unknown.
