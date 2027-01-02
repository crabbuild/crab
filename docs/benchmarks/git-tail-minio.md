# Sixteen-writer Git push latency on MinIO

**Hold production rollout.** The final release build met the 150 ms client
p95 target in 33 of 36 sixteen-writer windows. Three single-node bursts
missed it. The worst reached 1,935 ms. A three-node restart also failed
after the offline mirror passed. The [records](git-tail-minio.json) include
both failures and the discarded experiments.

See the [restart and burst follow-up](git-burst-minio.md) for the direct
MinIO comparison and the remaining rollout blockers.

## Client results

The baseline is the independent scheduler from the
[previous comparison](git-independent-rustfs.md), matched by binary hash.
Both builds use `851d099a4ae5` plus working tree changes, Bucket durability
and the same publication guarantee. The final build wakes only the writer
whose refs landed, avoids a blocking task for small single-entry evidence
checks and lets the [optional disk copy](../../crates/crab-storage/docs/transport.md#keep-copies-on-the-local-disk)
finish after publication. It still waits for verified capsule storage,
conditional ref activation and the updated view.

Each row covers 12 one-second windows per build. Values show baseline →
final. Client p95 is the **median of window p95s**. Rate divides timed
successes by nominal seconds. Operations can finish after the window.
A baseline warmup overran one timed window. It contributes zero throughput
and a target miss, with no percentile. The failed restart remains in the
timing data and fails qualification.

| Nodes | Writers | Warmup | Pushes/s | Client p95 ms | Windows under 150 ms |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 4 | None | 282.6 → 192.2 | 23.8 → 42.8 | 12 → 10 |
| 1 | 16 | None | 571.8 → 424.8 | 49.0 → 55.5 | 12 → 9 |
| 1 | 16 | 1 s | 332.6 → 499.9 | 102.5 → 66.5 | 8 → 12 |
| 3 | 16 | None | 541.2 → 549.8 | 48.1 → 44.5 | 12 → 12 |

## Where pushes waited

These are medians of window p95s in ms at 16 writers, including warmup.
Queue and Cell command samples count each accepted group once. Append
counts each writer. Origin includes installation and updating the view.
These phases overlap across requests. The pooled receive-pack timings
in the records exclude discovery and client work.

| Nodes | Warmup | Sender queue | Cell command | Writer append | Origin | Ref PUT |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | None | 4.0 → 5.8 | 19.0 → 25.1 | 29.5 → 36.8 | 13.4 → 22.5 | 6.1 → 11.5 |
| 1 | 1 s | 6.9 → 5.3 | 34.6 → 26.8 | 47.8 → 32.8 | 39.7 → 19.7 | 22.4 → 9.0 |
| 3 | None | 4.5 → 4.9 | 16.5 → 19.9 | 22.0 → 22.6 | 15.4 → 15.7 | 6.0 → 7.2 |

The worst final burst saw maxima of 1,770 ms for installation, 1,507 ms
for a ref PUT, 1,508 ms for a Cell command and 1,017 ms for a Cell log
PUT. Maxima can come from different pushes. The baseline also stalled
for 1,653 ms in installation with all three PUT classes under 22 ms.
Shared host and storage load varied. These measurements cannot isolate
the cause of every stall. Repeat on isolated hosts with a sustained
workload and trace the time between provider calls before release.

**Rejected experiment.** Two in-flight Bucket appends reduced commands
per push from 0.495 to 0.305 across 12 three-node windows per build.
Median queue p95 rose from 5.7 to 21.1 ms and client p95 from 87 to
152 ms. The final build retains four. The records label the two-command
builds `two_sync` before and `two_async` after deferring disk copies.

## Recovery

- With all Crab nodes killed and Cell disks set aside, fresh standalone
  Crab CLI mirrors matched advertised tips and passed strict fsck for
  all 26,240 final writer commits, including warmup, and 12 seeds.
  Each writer's numbered history was complete. The baseline recovered
  25,348 writer commits and 12 seeds. These checks cover the end of
  each trial. They do not simulate a crash after every concurrent reply.
- In `threea2` the CLI recovered all 2,282 writer commits before a
  managed peer failed readiness. The other three final three-node trials
  restarted successfully. The cause remains open.
- Stock Git supplied independent expected OIDs for 48 pushes and a seed.
  The [crash drill](../../scripts/e2e/qualify_git_bucket_recovery.py)
  also verified ten pushes across seven crashes. With one head PUT
  held at HTTP 503, another branch finished in 73 ms. Only the two
  acknowledged tips were visible offline. The pending tip replayed later.
- A discarded two-command run (`steadya2`) self-fenced before advertising
  refs. Its 1,243 confirmed writer pushes and seed remain unverified.
  The old harness removed the fixture. The updated harness checked 433
  writer commits offline during a simulated advertisement failure and
  still failed the trial. Absent advertisement, it checks the seed,
  writer names, histories and counts without claiming an OID comparison.

## Storage cost

Per confirmed sixteen-writer receive, including warmup, concurrent
maintenance and one second of tail sampling per window. GET excludes
ranges. Bytes are request and response bodies at the S3 proxy.

| Build | GET | Range | HEAD | LIST | PUT | POST | DELETE | Total | Bytes in / out |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Baseline | 0.351 | 0.024 | 0.003 | 0.019 | 2.263 | 0 | 0.003 | 2.662 | 22,752 / 948 |
| Final | 0.340 | 0.076 | 0.002 | 0.017 | 2.257 | 0 | 0.003 | 2.695 | 22,689 / 1,498 |

All 526 baseline and 1,828 final range reads occurred during tail
sampling in one three-node trial per build. Both builds issued exactly
one head PUT per writer receive. There is no new retained bucket object
or idle polling. An early cache miss can still fetch from the origin.
Copies up to 256 KiB share the 16 MiB read-ahead budget. Larger uploads
retain the existing synchronous copy behavior. Large packs were not timed.

## Reproduce

Use the [release setup](git-independent-rustfs.md#reproduce) on the
shared Apple Silicon host with the tool revisions in the records. Run
from the repository root with the release directory in `bin`.
ForgeMark pushes one 1 KiB file per commit to independent branches over
loopback HTTPS. Each invocation uses a fresh repository.

```sh
export TOKIO_WORKER_THREADS=2 RUST_MIN_STACK=8388608
run_branch() {
  python3 -B scripts/e2e/benchmark_forgemark.py --targets crab --bin "$bin" \
    --strategy branch --verify-offline --node-workers 2 --durability bucket \
    --object-store minio --seconds 1 --settle-seconds 1 "$@"
}
run_branch --nodes 1 --warmup 0 --writers 4 16 4 16 4 16
run_branch --nodes 1 --warmup 0 --writers 16 4 16 4 16 4
run_branch --nodes 1 --warmup 1 --writers 16 16 16
run_branch --nodes 3 --warmup 0 --writers 16 16 16
python3 -B scripts/e2e/benchmark_forgemark.py --targets crab --bin "$bin" \
  --strategy stock --verify-offline --node-workers 2 --durability bucket \
  --object-store minio --nodes 3 --writers 16 16 16 --settle-seconds 1
```

For the mixed and three-node series run baseline, final, final,
baseline. Reverse this order for the warmed series. Repeat each series
with the opposite build order. The mixed series uses four writers first
on the first pair and sixteen first on the second. The JSON preserves
run order, SHA-256 hashes, command counts, window percentiles and maxima.
