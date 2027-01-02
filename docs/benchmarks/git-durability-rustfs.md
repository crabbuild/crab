# Git push durability on three Crab Server nodes

**Choose `cells.durability = "bucket"` when every acknowledged push must
survive the loss of all server disks.** With local RustFS and no added proxy
it also delivered higher throughput and lower p50, p95 and p99 than
`fleet` at every tested writer count, in both orders. The three processes
shared a Mac and its SSD.
Measure again with the deployment's bucket and independent follower disks.

[Measurements and binary hashes](git-durability-rustfs.json) ·
[Commit and recovery protocol](../../server/DESIGN.md#log-branch-and-tag-pushes-in-the-cell) ·
[Fleet failure boundaries](../../server/CELLAR.md#fleet-durability)

## Matched pushes

Each trial ran one, four, then sixteen writers against the same private
repository, using one branch per writer. Each level had four seconds of
warmup and 20 seconds of timing. Each trial started with an empty bucket.
Latency covers a complete ForgeMark push over loopback HTTPS.

| Trial | Mode | Writers | Pushes/s | p50 ms | p95 ms | p99 ms |
| ---: | --- | ---: | ---: | ---: | ---: | ---: |
| 1 | Bucket | 1 | 107.10 | 8.04 | 16.00 | 24.09 |
| 2 | Fleet | 1 | 15.00 | 45.99 | 90.71 | 137.74 |
| 3 | Fleet | 1 | 20.20 | 41.43 | 74.93 | 184.23 |
| 4 | Bucket | 1 | 145.95 | 6.20 | 10.16 | 16.52 |
| 1 | Bucket | 4 | 273.40 | 12.28 | 26.26 | 49.16 |
| 2 | Fleet | 4 | 44.10 | 91.82 | 161.12 | 287.75 |
| 3 | Fleet | 4 | 39.75 | 92.63 | 146.64 | 322.95 |
| 4 | Bucket | 4 | 322.05 | 10.09 | 22.20 | 55.39 |
| 1 | Bucket | 16 | 425.75 | 31.78 | 76.47 | 108.67 |
| 2 | Fleet | 16 | 89.40 | 158.56 | 309.58 | 412.61 |
| 3 | Fleet | 16 | 83.05 | 174.97 | 302.39 | 433.09 |
| 4 | Bucket | 16 | 592.65 | 20.36 | 66.96 | 97.53 |

All 43,168 timed pushes succeeded. Each trial restarted all nodes on their
existing disks, cloned a mirror, ran `git fsck --strict`, checked all 22 branch
tips and checked writer progress. The fleet logs recorded four expired push
grants across the two runs. The server retried internally. No node reported
self-fencing.

With four writers, the Repository Cell append took 17.9–20.9 ms at p95
in bucket mode and 118.9–127.0 ms in fleet mode. This spans the wait for a
group, the Cell command and its durability proof. It does not isolate
follower disk flushes. Request and phase windows include warmup, so their
percentiles cannot be subtracted from client percentiles.

## Storage traffic

Counts per 1,000 HTTP 200 receive-pack responses pool the two trials for
each mode. GET excludes ranges and listings. Bytes are KiB per response
from the proxy to storage and back. Counts include warmup, retries and
concurrent maintenance. They exclude work after the sampling window,
including outstanding uploads, and do not measure retained size.

| Mode | Writers | GET | Range | HEAD | LIST | PUT | DELETE | POST | KiB sent | KiB read |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Bucket | 1 | 1164.0 | 36.0 | 5.8 | 53.3 | 1061.3 | 1.7 | 0 | 34.9 | 24.1 |
| Fleet | 1 | 779.0 | 93.4 | 41.0 | 244.9 | 263.1 | 14.8 | 0 | 30.4 | 18.5 |
| Bucket | 4 | 599.5 | 20.4 | 2.0 | 17.2 | 578.3 | 0 | 0 | 31.5 | 17.3 |
| Fleet | 4 | 503.3 | 89.8 | 11.9 | 77.5 | 415.9 | 0 | 0.8 | 32.0 | 24.4 |
| Bucket | 16 | 285.0 | 9.0 | 1.1 | 9.6 | 311.5 | 0 | 0 | 30.2 | 25.9 |
| Fleet | 16 | 274.9 | 52.8 | 6.1 | 42.0 | 354.1 | 0 | 0.5 | 29.6 | 21.4 |

One writer paid roughly one Cellule LTX PUT per bucket-durable push.
At four writers this fell to 0.53 and at sixteen to 0.16. The application
still submitted almost every four-writer push individually. At sixteen
writers each append averaged 2.94–2.95 pushes. Cellule can combine storage
writes separately from Crab's grouping of Git submissions.

## Sensitivity to storage latency

A second proxy held each S3 response for 20 ms. Git and peer connections
bypassed it. Each diagnostic used three seconds of warmup and twelve
seconds per level, once per mode. The 0 ms control keeps the same proxy.
The storage column covers all observed S3 operations.

| Delay ms | Mode | Writers | Pushes/s | Push p50 ms | Push p95 ms | Push p99 ms | Storage p50 ms |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 0 | Bucket | 1 | 140.83 | 6.38 | 10.31 | 14.94 | 1.75 |
| 0 | Bucket | 4 | 263.08 | 9.63 | 21.38 | 88.01 | 1.99 |
| 0 | Bucket | 16 | 184.75 | 19.09 | 208.27 | 2234.10 | 4.21 |
| 0 | Fleet | 1 | 13.50 | 48.29 | 238.29 | 398.69 | 2.36 |
| 0 | Fleet | 4 | 34.33 | 96.28 | 193.51 | 481.64 | 5.67 |
| 0 | Fleet | 16 | 79.58 | 155.03 | 576.38 | 1046.08 | 13.46 |
| 20 | Fleet | 1 | 20.92 | 41.37 | 74.55 | 178.10 | 29.05 |
| 20 | Bucket | 1 | 14.08 | 67.25 | 102.12 | 128.04 | 30.98 |
| 20 | Fleet | 4 | 37.50 | 91.74 | 176.51 | 420.14 | 30.16 |
| 20 | Bucket | 4 | 39.92 | 86.73 | 188.04 | 328.71 | 30.69 |
| 20 | Fleet | 16 | 80.17 | 172.90 | 320.13 | 1051.02 | 34.17 |
| 20 | Bucket | 16 | 132.67 | 105.13 | 231.38 | 280.26 | 31.52 |

With delayed responses fleet led on throughput and p95 at one writer.
At four, bucket sustained 6% more pushes with a 7% higher p95. At sixteen,
bucket led on both measures. The last level saw 14 expired grants in
bucket and 19 in fleet. All timed pushes completed. The shared host also
ran part of a recovery probe during the first delayed fleet trial.
These samples cannot predict a cloud provider's crossover point.

The zero-delay control also had stalls. With sixteen writers in bucket
mode, p99 reached 2.23 seconds, with 42 expired grants and four queue
expirations. Investigate stalls under sustained load before using the
local rates as a capacity target. The proxy and shared host introduce
enough variability that subtracting the control would be misleading.

A separate four-writer fleet trace with no delay recorded p95 of 172.6 ms
for the append, 161 ms for shipping, 72 ms for a follower round trip
and 55.6 ms for a follower state flush. These phases overlap and sample
different events. They point to replication and disk timing as the first
things to measure on independent nodes. The trace ran for 15 seconds
and overlapped harness tests. Exclude it from the throughput comparison.

## Recovery with empty server disks

The [recovery probe](../../scripts/e2e/qualify_git_bucket_recovery.py)
creates a private repository, a seed commit and an issue. Once the seed
is visible to the direct Crab CLI remote, Git atomically pushes a new
branch tip and tag with a 64 KiB payload. On Git success the probe kills
all three processes with SIGKILL, moves every Cell data directory out of
reach and checks the bucket before starting replacements.

In **all four historical trials** the direct remote still had only the seed branch,
with no new Git capsule. This caught the interval between Git success and
publication to the CLI-readable layout. The replacements had the original
configuration, keys and addresses and the **entire** bucket, including the
Cellule log under `repositories/.crab/cellar/`.

| Replacement startup | Bucket | Fleet |
| --- | --- | --- |
| Sequential | Restored, HTTPS clone in 13.84 s | Startup exited, one loss record |
| Concurrent | Restored, HTTPS clone in 10.69 s | Readiness failed, one loss record |

Times start when Git returned and include a deliberate ten-second lease
wait. Both bucket trials verified the issue, the exact parent and tip,
the tag and the original bytes. An HTTPS clone and a direct
`crab clone --no-lazy` each passed `git fsck --strict`. Both fleet trials
left a `.loss.json` marker and refused normal recovery. This establishes
a dependency on retained follower data in that interval. It cannot tell
us whether an operator could salvage a particular commit.

A separate control repeated the fleet crash on the same release build
with all three data directories retained. Recovery succeeded and both
clones passed the same checks. With the directories removed, Cellule
marked two log epochs as blocked. Each loss record listed followers
and set `recovery_blocked` to true.

In one additional drill, the replacements again blocked on two epochs.
We stopped those processes, set aside their empty directories, put each
original directory back at its original path and restarted all three
peers together with unchanged identities. Both clones recovered the exact
acknowledged tip, tag and payload, passed strict checks and the issue
was readable. This drill used a temporary extension of the probe. The
`fleet_controls` records include the failed startup and lease waits in
the 89.19 seconds from push success to clone. See
[fleet recovery](../../server/CELLAR.md#fleet-durability).

For bucket-only recovery, preserve the Cellule data along with the Git
objects and bootstrap the server to replay pending work. A CLI-only
reader can lag an acknowledged push. Restoring a copied bucket under
new identities, large pushes, LFS and losing the object store itself
were outside the test.

## Keeping the Cellule model fast

1. **Keep the Repository Cell in charge.** Prepare immutable bytes outside
   the command. Commit the ref checks, policy version, atomic ref changes,
   receipt and pending publication together. Reply only after Cellule's
   bucket proof and owner visibility. Continue to install Git data in
   batches with retryable work. Track time from acknowledgment to direct
   visibility separately. Requiring a CLI-only reader to see every push
   immediately would put that publication on the acknowledgment path.
2. **Reduce the bucket round trip first.** Place the owner close to the
   storage endpoint. Measure log PUT latency, connection reuse and queue
   time separately. A lone writer must wait for durable storage. Keep
   follower disks available if choosing fleet for faster individual pushes.
3. **Share the wait under load.** Keep the existing
   [four concurrent appends and bounded groups](../../server/DESIGN.md#share-appends)
   as the control. Test combining already queued independent refs before
   dispatch when storage is busy. Send a lone push immediately. Preserve
   ordering, byte and grant limits. Reject changes that worsen p99, grant
   retries or PUTs per push. A previous [append sweep](forgemark-cellar-09a8193e-rustfs.md#concurrent-appends)
   found no universal concurrency setting.
4. **Qualify on the target deployment.** Repeat both orders for 90 seconds
   or more on separate hosts with the intended storage provider. Compare
   matched throughput, p95 and p99 at each writer count. Include a shared
   branch, multiple repositories, large packs and concurrent clones.
   Track CPU, storage requests and bytes through background drain. Repeat
   the crash test during sustained traffic and verify every acknowledged
   ref before accepting a speedup.

## Scope and reproduction

The raw measurements keep the original `object` configuration spelling.
Current Crab Server calls this same Cellule mode `bucket`.
The measured release binaries match the hashes from the
[Cellule 0.5.0 study](forgemark-cellule-f104f938-rustfs.md#scope-and-reproduction).
That build used Crab `91f27918590` plus the Cellule upgrade and read ID
changes described there. The harness is based on `7c28faff532`. The
measurements do not qualify a fresh build of that revision.

One shared 12-core M2 Max with 32 GiB of RAM ran three native processes,
two Tokio workers and a 20 GiB disk budget per node. RustFS 1.0.0 ran
in a local Docker VM. Caddy served HTTPS. ForgeMark pushed one 1 KiB
file per commit to independent branches and reset each branch to an
orphan history every 128 commits. The short trials measure small
pushes. The [earlier 90-second fleet trials](forgemark-cellule-f104f938-rustfs.md#pushes)
started at four writers on fresh repositories and reached 99–121 pushes/s.
Duration, initial history and system load matter.

Follow the [build instructions](forgemark-cellar-09a8193e-rustfs.md#reproduce)
and [VM setup](forgemark-cellar-09a8193e-rustfs.md#use-the-vm-store).
From the repository root with Python 3.11 or newer, run the following
against isolated test buckets.

```sh
measure_pushes() {
  python3 -B scripts/e2e/benchmark_forgemark.py --bin target/release \
    --targets crab --strategy branch --nodes 3 --node-workers 2 \
    --cellar-disk-gib 20 "$@"
}
for mode in bucket fleet fleet bucket; do
  measure_pushes --durability "$mode" --writers 1 4 16 --seconds 20 --warmup 4
done
for pair in 20:fleet 20:bucket 0:bucket 0:fleet; do
  measure_pushes --durability "${pair#*:}" --writers 1 4 16 --seconds 12 \
    --warmup 3 --storage-delay-ms "${pair%:*}"
done
measure_pushes --durability fleet --writers 4 --seconds 15 --warmup 4 --trace-replication
```

The historical trials above predate the
[publication requirement](../../server/docs/git.md#git-storage-and-recovery).
The current probe requires the seed at Git success. After killing all three
nodes it checks the acknowledged branch and tag, then clones with a fresh
Crab CLI home before starting any replacements. It checks both payloads,
the exact reachable commits and strict Git integrity. A missing update
fails the run.

Run each mode separately. Replacements start concurrently. A blocked Fleet
restart prints the loss record count and returns a nonzero exit code even
when the independent Git recovery succeeded.

```sh
python3 -B scripts/e2e/qualify_git_bucket_recovery.py --bin target/release --durability bucket
python3 -B scripts/e2e/qualify_git_bucket_recovery.py --bin target/release --durability fleet --keep-disks
python3 -B scripts/e2e/qualify_git_bucket_recovery.py --bin target/release --durability fleet
```
