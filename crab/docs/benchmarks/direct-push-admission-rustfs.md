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

## Sequential updates under a shared pin

Compare the previous release build from `11d0c636c15` (the code merged in
#991) with the stream change on `3de7c2246ce`. The benchmark ran before
lint cleanup and rebase. The changed source files matched `14778787df9`
byte for byte. Both builds used the no-FUSE release features above and
the same local RustFS version. The stream is
[opt-in](../../../crates/crab-cli/docs/storage.md#stream-consecutive-git-updates).
Ordinary one-shot pushes still acquire and release their own pin.

1. Use separate prefixes in one disposable bucket. For each variant seed
   500 random 8 KiB files and a one-byte file. Push main, then 16 worker
   branches at the same tip. Precommit linear one-byte edits. Use independent
   Git checkouts and homes with a local read-only Git object source.
2. Barrier-start a wave on separate branches at each width. Use 16 updates
   per writer at widths 1 and 2, then eight each at 4, 8 and 16. Continue
   each branch from its last acknowledged tip. Reverse variant order
   between widths. Repeat widths 1 and 2 through a per-writer HTTP relay
   just after their direct wave, reversing order again.
3. For the baseline, launch one `crab push origin <oid>:refs/heads/w0` per
   commit. For the candidate launch `crab push origin --stdin refs/heads/w0`
   once per wave. Substitute each worker's branch. Send the next ID only
   after receiving `ok <oid>`. Count launch in the first latency and EOF,
   cleanup and process exit in throughput. No latency divides batch duration
   by update count.
4. Check the bucket for pins, remove all writers and clone into a fresh
   home. Compare all worker tips, the 500 seed files and strict fsck.

### Direct waves

Each build published 272 timed updates. Values are pushes/s and latency
in milliseconds from submission through acknowledgment or one-shot exit.

| Writers | One-shot/s | p50 | p95 | Stream/s | p50 | p95 |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 0.79 | 955 | 3984 | 1.58 | 522 | 1654 |
| 2 | 2.13 | 723 | 2230 | 4.37 | 332 | 1249 |
| 4 | 2.45 | 1239 | 3524 | 3.91 | 855 | 1658 |
| 8 | 4.01 | 1651 | 3777 | 6.31 | 947 | 2456 |
| 16 | 6.46 | 2349 | 3435 | 6.49 | 1914 | 5843 |

No direct update finished within 100 ms. Throughput flattened at 16
writers and p95 increased. The shared Mac was running concurrent builds.
A separate single-writer trace measured a median 237 ms across the two
serial PUTs of each three-call update. The median time outside the relay's
requests was 82 ms. These medians are independent.

### Traced waves

| Metric | One-shot | Stream |
| --- | ---: | ---: |
| Calls for 16 updates at one writer | 172 | 62 |
| Calls for 32 updates at two writers | 344 | 170 |
| GET / PUT / DeleteObjects | 300 / 168 / 48 | 116 / 111 / 5 |
| Total / mean per update | 516 / 10.75 | 232 / 4.83 |
| Request / response bytes | 4,219,545 / 7,227,602 | 3,555,138 / 5,152,137 |
| Final visible bytes after all waves | 26,130,212 | 16,181,393 |

The relay saw no HEAD or LIST calls. Forty of 48 streamed updates used
three requests each. RustFS received the immutable capsule PUT, its
verification GET and the conditional ref PUT. Three openers used seven
calls each. Five compactions used 12–20 including any readmission.
Both two-writer traces crossed the ten-second limit, retired their pins
and reopened before the next update. Counts include all five pin deletions.
The four-call target holds for ordinary successors. It is not a cap on
individual updates or the mixed workload. Wider folds can leave more
individual runs to read between compactions.

Both clones passed all comparisons. In a separate live trial the stream
released its idle pin and rejected the next update after handoff. After
switching back and collecting the repository, a valid update followed by
invalid input committed only the acknowledged prefix. A new Xet payload
required a separate one-shot push. A second collection and fresh clone
preserved the Git tip, Xet and LFS payloads and passed strict fsck.

### Repeat at low concurrency

A fresh two-branch fixture repeated the one- and two-writer waves. Each
build contributed another 48 timed and 48 traced pushes. Both cold clones
passed the same checks.

| Writers | One-shot/s | p50 | p95 | Stream/s | p50 | p95 |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 1.31 | 642 | 2070 | 1.94 | 412 | 1434 |
| 2 | 2.50 | 547 | 2775 | 3.02 | 330 | 2149 |

The baseline used 516 calls again. No stream needed readmission in these
traced waves. Each set of 16 updates used 62 calls including cleanup.
The 186 calls comprised 78 GETs, 105 PUTs and three DeleteObjects.
Forty-two updates used three calls, three used seven and three used 12.
Across both experiments, 82 of 96 streamed updates used three calls and
the overall average was 4.35. Reaching two calls would require a qualified
integrity guarantee for immutable uploads or a different publication
protocol. The RustFS adapter still reads each new capsule back.

## One-shot pushes with verified local leaves

Compare `main` at `7b023af26c5` and the changes in `0d99e0252c1`. Both
used the no-FUSE release configuration and local RustFS 1.0.0-rc.1.
The candidate was built from the working tree before committing, so
`crab version` displayed its parent `204d27317c4`.

Repeat the [shared-pin fixture](#sequential-updates-under-a-shared-pin)
with a new **process per push on both sides**. Use the candidate to
seed both prefixes and precommit the one-byte changes. Each worker runs
`crab push origin <oid>:refs/heads/w0` with its own branch. Include
launch, pin cleanup and exit. Measure direct timing separately from
the HTTP relay. No daemon or stdin stream runs between commands.

### One-shot timing

Both builds completed 272 timed pushes. Latency is in milliseconds.
The table includes all first pushes. With only 16 observations at width
one, nearest-rank p95 is the maximum.

| Writers | Main/s | p50 | p95 | PR/s | p50 | p95 |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 0.43 | 972 | 18,188 | 0.59 | 1,475 | 3,720 |
| 2 | 1.17 | 1,095 | 9,204 | 0.80 | 1,077 | 20,839 |
| 4 | 1.48 | 2,152 | 6,511 | 1.07 | 818 | 23,638 |
| 8 | 6.01 | 1,283 | 1,869 | 6.32 | 1,065 | 2,043 |
| 16 | 7.41 | 2,019 | 3,052 | 7.87 | 1,923 | 3,020 |

Neither build finished any timed push in under 100 ms. The fastest
candidate push took 366 ms. Throughput improved at eight and sixteen
writers. It regressed at two and four. The candidate's first push took
up to 20.8 and 23.6 seconds in those waves. Main's single-writer first
push took 18.2 seconds. Concurrent builds and tests on the shared Mac
make these timings noisy. The direct waves do not isolate the cause
of those stalls.

### One-shot requests

Trace 16 more updates at one writer and 32 more at two. Count all
requests, including verification, compaction and cleanup.

| Metric | Main | PR |
| --- | ---: | ---: |
| One writer | 172 | 136 |
| Two writers | 344 | 272 |
| GET / PUT / DeleteObjects | 300 / 168 / 48 | 210 / 150 / 48 |
| Total / mean | 516 / 10.75 | 408 / 8.50 |
| Request / response body bytes | 4,217,612 / 7,224,205 | 3,435,632 / 4,659,025 |
| Final visible objects / bytes | 466 / 26,121,606 | 392 / 17,185,203 |

The relay saw no LIST or HEAD requests. On main 36 pushes used eight
calls and 12 used 18–21. The PR used eight calls 45 times and 16 calls
three times. The 21% reduction comes from fewer folds and verified
reuse within each checkout. Other writers can evict cached inputs,
adding up to 15 origin reads for a 16-leaf fold. The checkout retains
at most 960 KiB of disposable capsule data. Each fresh clone recovered
all worker tips and seed files and passed strict fsck. No pins remained.

The ordinary path still exceeds four calls. It creates a pin, reads the
gate, reads the root and branch concurrently, writes and reads back the
capsule, conditionally updates the ref and deletes the pin. On 15
ordinary single-writer traces the median combined time for the three
PUTs and cleanup was 859 ms. The root and branch reads each took
0.9 ms median and overlapped by 0.5 ms median. The median time outside
the relay's request intervals was 146 ms. These are separate medians.

A local cache cannot establish that no handoff or collection occurred
between commands. Reaching four calls requires a different way to fence
the ref update and verify the payload. This patch keeps both checks.

### Alternating single-writer repeat and recovery

Repeat on a fresh repository with one worker branch. Alternate build
order after every matched pair of commits. In 16 pairs, main measured
751 / 2,176 ms p50 / p95 and the candidate measured 661 / 2,974 ms.
The candidate won only six pairs. Both clones passed. The lower request
count is repeatable. A consistent latency improvement is unproven.

A separate live trial prepared a storage handoff and published 17 edits
with plain `crab push origin main`. One cached input was overwritten
with same-length garbage and another removed before compaction. A repeat
of the same tip left no pins. After activation, the old publication
root rejected a new edit. Switching back, running repository GC,
pushing that edit and changing the Xet payload all succeeded. A second
collection and cold clone recovered the tip and byte-identical native
Xet and Git LFS content and passed strict fsck.

## One-shot pushes with revocable branch grants

**Four requests for ordinary updates. The full workload averaged 5.23.
No timed push finished under 100 ms.** This section compares main
`7b023af26c5` with the source committed as `d150c66e0a8`. The release
binary was built before committing, so it prints its parent `26ea0aad536`.

Use the [release build](#what-to-reproduce) and a fresh local RustFS.
Enable [branch grants](../../../crates/crab-cli/docs/storage.md#reduce-requests-for-repeated-branch-pushes)
only in candidate writer checkouts after upgrading every participant.

1. Seed both repository prefixes with the candidate using default settings.
   Use the same 500 random 8 KiB files, a one-byte file, main and 16
   worker branches. Use separate writer homes and local Git clones with
   shared objects per build. Precompute single-parent commits that change
   the one-byte file.
2. Run a new `crab push origin <oid>:refs/heads/w<number>` process for
   each update. Start writers together on distinct branches. Alternate
   which binary runs first by width, starting with main for direct timing.
3. At one and two writers, first trace 16 updates per worker through
   separate loopback relays, reversing binary order. Then time 16 more
   directly. At 4, 8 and 16 writers time eight per worker directly.
   Keep all launches, registration, cleanup and foreground compactions.
   Switching between relay and origin changes the target identity and
   requires a fresh grant. No persistent CLI or `--stdin` was used.
4. Remove writers. Clone each prefix with a new home and `--no-lazy`.
   Verify all 16 worker tips, seed bytes, absence of transient pins and
   `git fsck --full --strict`. Both builds passed.

### Direct measurement

| Writers | Pushes/build | Main/s | p50 ms | p95 ms | Grants/s | p50 ms | p95 ms |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 16 | 0.72 | 1,313 | 3,073 | 0.72 | 559 | 13,219 |
| 2 | 32 | 0.78 | 1,950 | 11,529 | 1.55 | 1,250 | 2,069 |
| 4 | 32 | 2.09 | 1,715 | 4,056 | 2.39 | 1,109 | 5,649 |
| 8 | 64 | 2.81 | 2,660 | 3,699 | 4.66 | 1,441 | 2,961 |
| 16 | 128 | 3.16 | 4,058 | 10,511 | 5.34 | 2,223 | 8,166 |

Throughput is completed pushes divided by wave duration. Latencies
cover process start through exit. Nearest-rank p95 at width one is the
slowest sample. The first grant update in that direct wave took 13.2 s.
The other 15 had a median of 510 ms. The fastest of all 272 direct grant
pushes was 304 ms. Medians improved at every width, while p95 regressed
at one and four writers. Shared-host stalls limit repeatability.

On a fresh single-writer fixture alternate the binary order after
every commit. Across 16 pairs, main took 1,419 / 5,262 ms p50 / p95
and grants took 1,233 / 2,771 ms. Grants were faster in 12 pairs.
Both cold clones passed. The size of the median improvement varied
substantially across runs.

### HTTP cost and latency

| Metric | Main | Grants |
| --- | ---: | ---: |
| Traced pushes | 48 | 48 |
| GET / PUT / DeleteObjects | 301 / 168 / 48 | 135 / 110 / 6 |
| Total / mean | 517 / 10.77 | 251 / 5.23 |
| Request / response body bytes | 3,397,751 / 5,568,480 | 2,333,441 / 1,579,089 |
| Final visible objects / bytes | 466 / 26,127,832 | 392 / 17,192,780 |

The relay counted every attempt, including 404s. No HEAD, LIST or
conditional conflicts occurred. Main used eight calls 34 times, 11
twice and 17–20 on 12 folds. Grants used four calls 42 times, 9–13
for three enrollments or changes of endpoint, and 16 on three folds.
These totals exclude separate maintenance. Revocation adds a GET and
up to one successful PUT per registered branch, then a control GET and
CAS. The registry is capped at 64 entries, independent of repository size.

On 14 ordinary single-writer grant pushes the relay measured median
root and head GETs of 0.7 and 1.0 ms. The conditional capsule PUT
took 135 ms and the conditional head PUT took 110 ms. Per push the two
writes together took 243 ms median, compared to 609 ms for main's
three PUTs and cleanup. The grant process spent 121 ms median outside
the union of relay intervals. These are separate medians. Durable upload
must complete before the ref CAS. Reducing client overhead alone cannot
reach 100 ms at those storage latencies.

### Recovery checks

The [RustFS smoke test](../../scripts/e2e/run_serverless_git_rustfs.py)
meters the second ordinary `crab push origin main` through exit and
confirms the published tip with Git. A separate live trial repeated
the 17 edits and cache corruption probe with grants enabled. Forward
handoff rejected the old root. Reverse handoff, two repository GC runs,
a post-GC push and an Xet update succeeded. After deleting the writer,
a cold clone recovered the Git tip, native Xet and LFS bytes and passed
strict fsck.

A second RustFS probe held the successful capsule PUT response before
the ref CAS and completed repository GC. Releasing the response caused
the stale writer to exit with code 3. Git still saw the prior tip. A
fresh push registered again and published the intended tip. Git Trace2
recorded two config invocations, two remote invocations, pack-objects
and index-pack in the paused process. This identifies additional local
work without attributing the entire non-HTTP interval to Git.

## One-shot CLI and RustFS profiling

### Where the write time went

The preceding 243 ms measurement was the combined time for two writes
on a shared Mac. It was sensitive to storage load. Native signed HTTP
requests reproduced **239 ms without Crab** during concurrent builds.
The same prior CLI on quieter storage later measured 67 ms for both PUTs.

RustFS 1.0.0-rc.1 used its default
[strict durability](https://github.com/rustfs/rustfs/blob/778f1dfa2155cbbc61ad54e6896de9e29d2c4d8d/docs/operations/durability-modes.md#what-each-mode-fsyncs).
Metadata, rollback and directory changes can require multiple flushes.
[Rust 1.97.1 on Apple](https://github.com/rust-lang/rust/blob/1.97.1/library/std/src/sys/fs/unix.rs#L1391-L1411)
uses `fcntl(F_FULLFSYNC)` for file and data sync. An eight-second
`sample` of a private RustFS doing 27 pairs of 32 KiB writes at 2 ms
intervals recorded 2,731 thread samples in `__fcntl` and 244 in
`__rename`. The stripped binary did not expose the individual sync
sites. Sample counts are neither syscall counts nor elapsed times.

Use an isolated loopback bucket on the same USB APFS SSD. In 36 trials
during builds, bracket a GET, conditional SHA-256 create of 20,350 bytes
and If-Match replacement of 4,000 bytes with full flushes of new 4 KiB
local files. Measure HTTP time with curl's `time_total`, excluding
process startup. GET, create and replace medians were 1.3, 79 and
141 ms. Median paired PUT time was 239 ms. Rank correlation with the
mean of the adjacent flush times was 0.56.

| Trials by adjacent flush time | Median flush | Median PUT pair |
| --- | ---: | ---: |
| Fastest 12 | 19 ms | 162 ms |
| Slowest 12 | 91 ms | 272 ms |

A separate 15-trial 8 KiB probe measured 30 ms for ordinary PUT,
29 ms for conditional checksum create and 50 ms for replacement.
File write, ordinary fsync and full flush medians were 0.27, 0.33
and 14 ms. These probes implicate flush latency and contention.
They cannot assign the entire delay to a particular device or syscall.
No storage settings, publication fences or acknowledgement order changed.

### Process profile

A simple named direct remote now needs one effective Git config read.
Ambiguous targets, push URLs and rewrite rules retain Git resolution.
On the grant path, the checked single-parent walk can supply a
[small pack](../../../crates/crab-cli/src/git/capsule_push/small_pack.rs)
of at most 64 full objects and 64 KiB, both before and after encoding.
The CLI verifies reconstructed IDs, types and bytes. Pointers, shallow
history, merges and larger changes retain the general path.

Count Git children with Git Trace2 and timestamp requests with a loopback
relay. Take the 11 ordinary four-request pushes after enrollment in each
12-push run. Subtract the union of relay intervals from launch-to-exit
time. This includes startup, scheduling, client HTTP work and teardown
in the remainder. Each row reports a separate median.

| Stage | Prior PR | Updated |
| --- | ---: | ---: |
| Git children | 6 | 1 |
| Launch to first request | 50.7 ms | 25.6 ms |
| Last initial GET completion to capsule PUT | 30.2 ms | 3.1 ms |
| Last response to exit | 2.1 ms | 2.4 ms |
| Total outside relay intervals | 84.3 ms | 31.7 ms |
| Two PUTs | 67.3 ms | 241.5 ms |

The prior run launched two config reads, two remote queries,
`pack-objects` and `index-pack`. Storage load changed between these
runs. Compare end-to-end performance with the paired runs below.

### Same-server comparison

Build as above for main `7b023af26c5`, previous PR `690c012d93d` and
the update in `11f82a57aea`. The two PR binaries were built from working
trees and reported their respective parents `26ea0aad536` and
`690c012d93d`. Measurements preceded lint and comment cleanup and
rebasing over Desktop changes through `4fe214e918b`. Those changes
did not affect the tested feature set.

1. Give each build a separate prefix on one strict RustFS. Use the
   500-file fixture above. Enable `crab.directRefGrants` locally for
   both PR versions. Keep main on its normal admission path.
2. Trace 16 one-shot updates to the first branch through the relay.
   Then bypass the relay and start each wave at a barrier. Rotate build
   order by width. Each writer has a local clone and branch, and runs
   `crab push origin <commit>:refs/heads/wN` for each precommitted
   one-byte edit. Include registration and compaction when they occur.
3. Divide completed pushes by wall time from first start to last exit.
   Report median and nearest-rank p95 from individual process times.
   With 16 samples p95 is the slowest push.

| Writers | Pushes/build | Main/s | p50 / p95 ms | Prior PR/s | p50 / p95 ms | Updated/s | p50 / p95 ms |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 16 | 1.13 | 510 / 1679 | 2.83 | 310 / 670 | 2.85 | 272 / 975 |
| 2 | 16 | 2.82 | 619 / 1373 | 4.70 | 428 / 517 | 5.55 | 306 / 693 |
| 4 | 16 | 3.80 | 882 / 1540 | 6.80 | 466 / 1018 | 8.64 | 376 / 852 |
| 8 | 32 | 7.38 | 1005 / 1366 | 5.71 | 1043 / 2607 | 10.27 | 498 / 1477 |
| 16 | 64 | 7.06 | 2108 / 3059 | 8.26 | 1418 / 3418 | 10.44 | 951 / 3874 |

No push in these waves finished under 100 ms. At 16 writers the update
completed 26% more pushes per second than the prior PR. The rate barely
grew from eight writers and p95 regressed at one, two and 16 writers.
These are single waves on a shared host. They cannot establish a stable
tail or predict cloud performance.

| 16 traced pushes | GET | PUT | DeleteObjects | Request / response body bytes | Final objects / bytes after all waves |
| --- | ---: | ---: | ---: | ---: | ---: |
| Main | 101 | 56 | 16 | 1,189,557 / 1,969,397 | 265 / 14,404,026 |
| Prior PR | 46 | 37 | 2 | 787,621 / 549,249 | 216 / 9,426,372 |
| Updated | 46 | 37 | 2 | 795,793 / 553,474 | 215 / 9,488,883 |

No HEAD or LIST in the traced pushes. Both PR versions used two GETs
and two PUTs on 14 updates, 13 requests on registration and 16 at
compaction, averaging **5.31**. Full entries can cost more bytes than
deltas. On the 14 ordinary pushes the median time outside HTTP fell
from 130 to 30 ms while the two PUTs took 277 and 283 ms respectively.
After removing the writers, cold clones recovered all 16 tips and all
500 seed files for each build. Strict Git fsck passed and no pin remained.

### Paired named-branch pushes

Alternate which PR build runs first for each of 32 pairs per fixture
on fresh prefixes. Enable grants for both, advance local main outside
the timer and measure `crab push origin main` through exit without a
relay. The seed counts exclude `crab.toml` and the edited one-byte file.

| Seed files | Prior p50 / p95 ms | Updated p50 / p95 ms | Updated fastest | Updated wins | Updated under 100 ms |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 500 | 363 / 1302 | 304 / 949 | 165 ms | 24/32 | 0/32 |
| 1 | 294 / 864 | 228 / 503 | 91 ms | 26/32 | 2/32 |

The prior build had no sub-100 ms push. An independent 32-push
updated-only run with one seed file measured 350 / 793 ms p50 / p95
and no sub-100 ms push. All runs passed cold recovery and strict fsck.
The **100 ms target remains open**. On a typical 30 ms client budget,
both durable PUTs and the initial reads together need to fit in 70 ms.

Repeated the recovery checks above with this build, including missing
and damaged caches, live migration in both directions, repository GC
and Git, Xet and LFS byte recovery. A writer paused after upload again
lost its ref update after GC and succeeded on fresh admission. Git
Trace2 recorded just the config read in this writer.
