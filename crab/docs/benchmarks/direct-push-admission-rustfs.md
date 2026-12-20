# Direct CLI publication on RustFS

This measures native `crab push` to object storage. The managed Git server,
the Git remote helper and large-file transfers are outside the timed workload.
[Admission and recovery](../../../crates/crab-coordination/docs/leases.md#direct-git-publication)
describe the rollout requirements.

## What to reproduce

Use the published Apple Silicon binary for `v2.0.0-alpha.1` (`7e8aa458cc5`).
Build the two checkouts separately with the same no-FUSE release features
from [the Makefile](../../Makefile). Run this at each checkout root.

```sh
features=$(awk '/^CRAB_CLI_FEATURES_NO_FUSE := /{print $3}' crab/Makefile)
cargo build --locked --release -p crab-cli --bin crab \
  --no-default-features --features "$features"
target/release/crab version
```

1. Start one disposable RustFS 1.0.0-rc.1 on loopback. Give each binary
   a separate empty bucket and a matching `git-remote-crab` symlink. Use
   Git 2.50.1, path-style S3 and isolated writer homes and checkouts.
2. Configure a `crab://` remote with `--provider s3`. Seed 500 files of
   8 KiB each plus a one-byte file. Publish main and 16 worker branches
   from the same seed. Warm up with one push per worker.
3. Change one byte and commit locally before each push. Barrier-start
   one process per worker on distinct branches using
   `crab push origin <oid>:refs/heads/worker-<number>`. Rotate and reverse
   the binary order between waves. Keep ref histories aligned across builds.
4. Run widths 1, 1, 2, 4, 8, 16 and reverse. For each ascending width,
   time a direct wave, trace two waves, then time another direct wave.
   On descent use trace, direct, direct, trace. Count S3 HTTP calls
   through a per-worker loopback relay only in traced waves. Keep retries,
   404s, conditional conflicts and cleanup in the totals.
5. Confirm no publication pins remain. Remove the writers and restart
   RustFS on the same data. Clone with a fresh home and `--no-lazy`.
   Compare all 17 branch histories, 272 one-byte edits per build including
   warm-up, all seed bytes and `git fsck --full --strict`.

Each build contributes 128 timed pushes and 128 separately traced pushes.
Throughput is successes divided by summed wave durations. Latency runs
from process launch through exit. Use the median and nearest-rank p95
over 8, 8, 16, 32 and 64 individual pushes respectively. At small sample
sizes p95 is the maximum. Timing includes foreground compaction. No
production capacity claim follows from these shared Mac measurements.

## Direct timing

Values per build are pushes/s, p50 ms and p95 ms. The first run overlapped
other tests and builds on the shared volume. It included long stalls and
some regressions at low concurrency. The second run used the updated main
and rebased branch. Compare builds within a run.

### Main `8246b846b0c` and patch `a6e1fc2bd9d` before rebase

| Writers | Alpha/s | p50 | p95 | Main/s | p50 | p95 | Patch/s | p50 | p95 |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 1.07 | 422 | 3875 | 0.97 | 875 | 2044 | 1.19 | 572 | 3099 |
| 2 | 1.28 | 828 | 4101 | 0.56 | 3051 | 6933 | 0.53 | 926 | 12571 |
| 4 | 1.09 | 2416 | 9430 | 0.94 | 4265 | 7245 | 0.76 | 1066 | 18144 |
| 8 | 2.86 | 1240 | 7541 | 1.09 | 3756 | 15911 | 1.51 | 4725 | 9567 |
| 16 | 5.65 | 1667 | 5036 | 2.25 | 5280 | 8086 | 5.09 | 2514 | 4527 |

### Main `1520cfc6c1a` and patch `a0bbe847eb4`

| Writers | Alpha/s | p50 | p95 | Main/s | p50 | p95 | Patch/s | p50 | p95 |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 1.40 | 518 | 1558 | 0.48 | 1517 | 4041 | 0.79 | 1051 | 3577 |
| 2 | 2.55 | 602 | 1352 | 1.14 | 1296 | 2744 | 2.15 | 693 | 1621 |
| 4 | 5.03 | 553 | 1557 | 2.12 | 1696 | 2633 | 3.16 | 1142 | 1574 |
| 8 | 9.45 | 659 | 1259 | 2.55 | 2476 | 3397 | 6.13 | 1094 | 1746 |
| 16 | 7.23 | 1891 | 3082 | 2.60 | 3782 | 6766 | 6.74 | 1789 | 3664 |

## Object-store requests

Classify compaction by history traffic or multiple capsule uploads.
The ordinary path creates the pin, reads control, the root and the ref,
stores and verifies the capsule, conditionally publishes the ref and
deletes its pin. The S3 adapter sends one DeleteObjects POST for cleanup.
No LIST is needed on that path. A gate lists the existing publication pin
prefix. No idle polling was added.

| Run and build | Ordinary calls | Compaction calls | GET | HEAD | PUT | DeleteObjects | Total | Ledger 412s |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| First alpha | 6 | 17–20 | 797 | 0 | 352 | 0 | 1149 | 0 |
| First main | 16–31 | 27–44 | 1526 | 327 | 1073 | 0 | 2926 | 138 |
| First patch | 8 | 19–22 | 797 | 0 | 480 | 128 | 1405 | 0 |
| Second alpha | 6 | 17–20 | 797 | 0 | 352 | 0 | 1149 | 0 |
| Second main | 16–31 | 27–42 | 1525 | 334 | 1079 | 0 | 2938 | 137 |
| Second patch | 8 | 19–22 | 797 | 0 | 480 | 128 | 1405 | 0 |

Both runs had 96 ordinary and 32 compacting pushes per build. On the
second run the patch averaged 10.98 calls per push including compaction,
down from 22.95 on main. All 96 ordinary pushes cost four GETs, three
PUTs and one DeleteObjects each. Across 16 writers, main had 100 failed
ledger conditions in 64 traced pushes. Independent pins removed those
retries. Contending updates to the same Git ref still require CAS.

Median time spent in coordination requests per ordinary push at 16 writers
fell from 2770 ms to 472 ms. Measure the union of request intervals for the
control, clock, ledger, pin and cleanup calls on each traced push. Across
all ordinary patch pushes, median pin creation took 242 ms, capsule PUT
223 ms, ref PUT 231 ms and cleanup 60 ms. These medians are independent.
Small writes still dominate. Doubling from 8 to 16 writers raised throughput
only 10% on this run.

| Second run | Mean ordinary request / response bytes | All traced request / response bytes | Final logical bytes |
| --- | ---: | ---: | ---: |
| Alpha | 23,082 / 23,557 | 8,922,024 / 13,557,572 | 23,917,302 |
| Main | 25,751 / 26,048 | 9,266,729 / 13,875,798 | 23,914,648 |
| Patch | 23,251 / 23,475 | 8,941,866 / 13,543,268 | 23,918,268 |

Byte counts use HTTP bodies without headers. Final sizes sum visible S3
object lengths after all waves. Each bucket contained 338 capsule runs.
Commit timestamps and coordination records can differ between builds.
No active pins remained. Versioned buckets can retain noncurrent versions
and delete markers. Apply the provider's request and retention prices for
a monetary estimate.

The [request regression test](../../../crates/crab-cli/src/git/capsule_push/tests/mod.rs)
counts at the backend boundary. A non-compacting push on a larger repository
still reads one ref and one root. Body sizes depend on the ref frontier and
pack. The first writer after a destructive sweep adds a control CAS. Writers
racing that CAS may retry. A no-op or a push that later needs a renewable
lease can also pay for early admission.

## Correctness probes

On each patch build, eight writers with divergent changes to the same tip
produced one acknowledgment and seven rejections. Restart and clone
recovered exactly that winner and its parent. In a separate trial a relay
held a ref CAS while activation listed the pin. The writer completed and
activation caught up. The inactive remote and stale reverse generation
were rejected. After switching back, two repository GC runs and a restart,
Git, a 4 MiB native Xet file and a 2 MiB LFS file matched the originals.
Both runs recovered all three benchmark repositories with no lost pushes
or strict fsck failures. These probes exercised the live storage commands.
Managed server adoption and cloud-provider timing remain unmeasured.

## Direct compaction follow-up

Repeated the same workload in a separate paired run. Compare the admission
patch (`a0bbe847eb4`) with direct compaction (`11d0c636c15`). Each build
completed 128 direct and 128 separately traced pushes. Latencies are in ms.

| Writers | Prior/s | p50 | p95 | Updated/s | p50 | p95 |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 3.52 | 282 | 470 | 3.02 | 300 | 724 |
| 2 | 4.78 | 398 | 610 | 5.00 | 347 | 540 |
| 4 | 3.63 | 999 | 1615 | 5.55 | 699 | 853 |
| 8 | 3.92 | 1404 | 4121 | 3.47 | 1390 | 4930 |
| 16 | 6.65 | 1886 | 3320 | 8.50 | 1396 | 3183 |

Throughput fell at one and eight writers. Across the 32 traced compactions,
median latency fell from 2,620 to 2,282 ms and p95 rose from 2,786 to
3,146 ms. All 32 updated compactions overlapped the capsule upload with
history work. The relay adds overhead. Use direct waves for end-to-end timing.

| Traced workload | Prior | Updated |
| --- | ---: | ---: |
| Calls per ordinary push (96) | 8 | 8 |
| Calls per compaction (32) | 19–22 | 17–20 |
| GET / PUT / DeleteObjects | 797 / 480 / 128 | 765 / 448 / 128 |
| Total calls / mean per push | 1,405 / 10.98 | 1,341 / 10.48 |
| Request / response body bytes | 8,946,230 / 13,551,032 | 8,285,323 / 12,885,977 |

Each observed compaction absorbed the new leaf. Skipping its separate
upload and verification saved one PUT and one GET. A merge of older
runs can still require both uploads. After all waves, visible capsule runs
fell from 338 to 274 and logical bytes from 23,926,779 to 22,608,638.
Both fresh clones passed the same restart, history, byte and fsck checks.

The ordinary path still exceeds the four-call goal and the eventual
two-call goal. Even before admission and cleanup, reading the root and
ref, storing and verifying a capsule and publishing the ref cost five calls.

The updated build repeated the conflict, handoff and large-file probes.
The first compacting push after GC took 18 calls, down from 20. In a
separate trial a relay rejected the compacted upload. The writer never
issued the ref PUT, released its pin and left the old tip visible. A retry
succeeded and a second collection and restart preserved Git, Xet and LFS.
