# Sustained sixteen-writer Git pushes on MinIO

**Hold production rollout.** The earlier [one-second bursts](git-burst-minio.md)
did not predict sustained client latency. Both release builds missed the
150 ms p95 target with stock Git and persistent HTTPS.

## What changed

The Git credential helper handles its local request before creating a
Tokio runtime. Helpers share the login and key file read locks. Rotation,
logout and key creation still take exclusive locks, with a second check
before creating a key. Git still asks for credentials on each invocation.

With a Bucket append already running and a free slot, a writer allows
one millisecond for peers to join its Cell command. Timer scheduling
can take longer. The first writer starts immediately. A full pipeline
already collects waiters. Fleet and Quorum keep their previous behavior.
Each writer still waits for its own durable refs and the owner's view.
Authorization expiry still forces a fresh check.

## Measurement

Three Crab nodes, two Tokio workers each, one private repository and
sixteen independent branches. The [records](git-sustained-minio.json)
identify the binaries. The baseline matches the final hashes from the
burst study. The candidate uses the Rust sources at `4f3e5e369dc`.
The release build used a source archive without Git metadata, so use
the binary hashes to identify it. Both builds use Bucket durability
and loopback HTTPS. Other builds
shared this Mac and its external SSD. CPU, memory and disk pressure varied
between runs. These pairs show the observed range and cannot isolate
the effect of one code change.

- Stock Git starts a real `git push` for every change, including helper
  startup, discovery, pack generation and receive. Each writer makes a
  new commit on the seed tree before starting its push timer.
- Persistent HTTPS uses a separate connection per writer. It prepares
  a 1 KiB blob, tree and commit, then times authenticated discovery and
  receive through the exact successful Git status report. This isolates
  server behavior from launching Git processes. The payloads differ.
- Both advance uninterrupted fast-forward histories. Start sixteen
  writers together, warm for five seconds and measure pushes started
  in the next sixty seconds, including the time to finish those pushes.
  Report nearest-rank client p95 per run. Rates pool timed counts over
  two minutes per build. The records include ten-second slices.
- For each workload, reverse the order on the second pair. Use direct
  MinIO for sustained scores. The counted controls add an S3 proxy.
  Server phase and request counts include warmup and exclude the seed.

| Client | Timed pushes/s | First p95 ms | Reverse p95 ms | Cell commands per push |
| --- | ---: | ---: | ---: | ---: |
| Stock Git | 52.3 → 56.8 | 367 → 446 | 501 → 388 | 0.711 → 0.624 |
| Persistent HTTPS | 74.4 → 81.7 | 663 → 625 | 855 → 808 | 0.433 → 0.323 |

Arrows always run from baseline to candidate. Neither client passed
in any ten-second slice. The stock Git result changed direction with
run order. On the candidate, receive-pack alone took 267 and 215 ms
at p95, before counting discovery and Git process overhead.

| Persistent HTTPS phase | First p95 ms | Reverse p95 ms |
| --- | ---: | ---: |
| Append queue | 18.8 → 4.0 | 25.5 → 3.2 |
| Cell command | 182 → 209 | 228 → 253 |
| Writer append | 198 → 223 | 274 → 268 |
| Origin install through view update | 206 → 201 | 220 → 300 |

Queue time fell in both pairs and expired grants fell from 244 to
128. Cell commands took longer. The phases have different populations
and overlap across writers, so adding their p95s would misstate the
client wait. In the second pair, even the first ten seconds missed
the goal. The worst candidate slice reached 1,525 ms.

Stock bursts also changed direction across pairs. Client p95 went
from 275 to 346 ms, then 290 to 246 ms. Across all 192 pushes per
build the median improved from 217 to 189 ms, but p95 regressed
from 287 to 309 ms. A separate local test of 192 credential lookups
per build (twelve bursts of sixteen, file-backed test login) saw p95
of 42 and 40 ms. It excludes Git, the shell and macOS Keychain.

## Standalone recovery

After each trial the harness kills all three Crab nodes, waits for their
exit and moves the Cell directories aside. Only MinIO serves repository
data. A fresh home runs `git clone --mirror` through the standalone
`git-remote-crab` helper against the bucket. The mirror must pass
`git fsck --strict` and match the client's expected tips. Sustained
trials also compare every acknowledged OID, including intermediate
commits and warmup, with `git rev-list --all`. A fresh managed clone
repeats verification after restart.

Across seven trials per build the CLI recovered all 23,255 baseline
and 24,091 candidate writer commits, plus seven seeds per build.
All fourteen managed restarts passed. Client counts agreed with HTTP
receive successes, accepted log entries and confirmed publications.
Each trial checks one crash boundary after the workload. These results
cannot verify the [earlier discarded experiment](git-tail-minio.md#recovery).

A separate three-node drill checked ten acknowledged pushes at
seven crash points, including simultaneous writers, atomic ref changes,
notes, deletion and payload recovery. While one branch's head PUT
returned HTTP 503, an independent push finished in 130 ms. Only the
two acknowledged refs appeared offline. The pending push replayed on
restart. This individual timing cannot establish a latency percentile.

## Storage traffic

Requests per acknowledged writer push through the S3 counting proxy,
including warmup and one second of tail sampling. GET excludes ranges.
Bytes count HTTP bodies in and out of MinIO. The persistent control
ran for 30 timed seconds per build. The stock control used six bursts
of sixteen new branches per build, twice in opposite orders.

| Client | Build | GET | Range | HEAD | LIST | PUT | POST | DELETE | Bytes in / out |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Persistent | Before | 1.513 | 2.209 | 0.007 | 0.063 | 2.272 | 0 | 0 | 23,812 / 31,624 |
| Persistent | After | 1.277 | 2.578 | 0.008 | 0.049 | 2.244 | 0 | 0 | 25,361 / 28,963 |
| Stock burst | Before | 2.375 | 0.260 | 0.042 | 0.224 | 2.542 | 0 | 0.021 | 18,020 / 3,813 |
| Stock burst | After | 2.156 | 0 | 0.031 | 0.234 | 2.568 | 0 | 0.042 | 18,411 / 1,141 |

Each push still made one head PUT. The persistent control regressed
from 650 to 763 ms client p95 even though ref PUT p95 went from 232 to
176 ms, capsule PUT p95 from 98 to 75 ms and Cell log PUT p95 from 104
to 73 ms. There were 6,946 → 8,544 range reads. There is no new retained
object or idle poll. Large packs and remote cloud storage remain untested.

## Diagnostic run

A separate instrumented minute during compilation verified all 4,796
writer commits and the seed offline and after restart. Client p95 was
808 ms. The longest view refresh took 539 ms. Checkpoint source
admission and publication took up to 2.25 and 2.36 seconds. These
background durations do not measure time blocked on a single push.

The proxy observed 4,797 capsule GETs and 11,177 capsule range reads
during the workload and tail sample. Of 145 MB transferred, 95 MB
overlapped a previous read of the same object. The trace measures
overlap across operations. It cannot tell which reads require fresh
proof. Checkpoint maintenance already retains verified bodies within
a pass. Recovery must still read from primary storage. Attribute
repeated reads by operation before changing those checks.

## Stock Git under host contention

One extra pair ran during heavy swapping and compilation. Gitaly
`4c2f7a651c71` ran first, using local disk, the SmartHTTP adapter
and fixture authorization. Crab used three nodes and direct MinIO.
Both used stock Git and the same sixteen-writer minute. Keep these
figures separate from the paired release comparison.

| Target | Timed pushes | Pushes/s | Client p95 ms |
| --- | ---: | ---: | ---: |
| Gitaly | 438 | 7.3 | 2,939 |
| Crab | 1,435 | 23.9 | 1,803 |

Gitaly's managed mirror verified 486 writer commits and the seed.
Crab's standalone and restarted mirrors both verified 1,641 writer
commits and the seed. The server logged 23 expired grants and one
unknown owner event. No Git request returned a server error.

Repeat with isolated clients, Crab nodes and object storage before
rollout. Require sustained client p95 below 150 ms, including stock
Git, and keep the same offline recovery checks.

## Reproduce

Follow the [release setup](git-independent-rustfs.md#reproduce). From
the repository root set `bin` to the release directory containing
`crab-server` and `crab`. Run each command with both builds in the
order in the records. Each invocation creates a separate repository.

```sh
export RUST_MIN_STACK=8388608 TOKIO_WORKER_THREADS=2
measure_pushes() {
  python3 -B scripts/e2e/benchmark_forgemark.py --targets crab --bin "$bin" \
    --nodes 3 --node-workers 2 --durability bucket --object-store minio \
    --verify-offline --settle-seconds 1 --warmup 5 "$@"
}
measure_pushes --strategy stock-continuous --writers 16 --seconds 60 --direct-storage
measure_pushes --strategy continuous --writers 16 --seconds 60 --direct-storage
measure_pushes --strategy continuous --writers 16 --seconds 30
measure_pushes --strategy stock --writers 16 16 16 16 16 16
measure_pushes --strategy continuous --writers 16 --seconds 60 --trace-replication
python3 -B scripts/e2e/qualify_git_bucket_recovery.py --bin "$bin" \
  --durability bucket --object-store minio
```

Repeat the last command with `--gap` to hold one ref PUT during another
writer's push.

For the extra pair, follow the [Gitaly build instructions](git-publish-rustfs.md#reproduce).
Run from the repository root.

```sh
python3 -B scripts/e2e/benchmark_forgemark.py --targets gitaly \
  --strategy stock-continuous --writers 16 --seconds 60 --warmup 5
measure_pushes --strategy stock-continuous --writers 16 --seconds 60 --direct-storage
```
