# Fleet follower recruitment after a Crab Server restart

In the [previous comparison](crab-server-fleet-ab.md), the earlier build
recorded a repair after the resume push in 9 of 16 cold trials. The newer
build recorded one in 14 of 16. The ordering reversed in the new cold series.
The first pass missed peers still recovering their leases.
There is no consistent release effect in these runs.

The [shared-disk follow-up](crab-server-fleet-stalls.md) compares the
recruitment fix with a Cellule journal patch and tests recovery after
follower stalls.

## Why first writes vary

1. A Cellule node [recovers its predecessor](https://github.com/crabbuild/cellar/blob/95b8b82e/crates/cellule/node/embedded.rs#L1222-L1268)
   before advertising the new lease. The repository owner can finish first.
   Of the 23 late trials above, 22 had a recovering peer and an owner
   without predecessor recovery. The remaining trial also had a late lease.
   In the new cold series all three nodes recovered predecessor sessions
   in every trial. The late repair count changed to five on A and three on B.
2. The [Fleet watch](https://github.com/crabbuild/cellar/blob/95b8b82e/crates/cellule/durability/log/mod.rs#L8254-L8344)
   ticks every 250 ms. A zero last-attempt timestamp still has to satisfy
   a one-second interval measured from the execution domain's start.
   A recorded peer shortage can move the deadline later. One follower
   permits service while the target remains two. The owner can also use
   the bucket while no ensemble is active.
3. A resume push can therefore finish before both followers join.
   First use of a [follower journal](https://github.com/crabbuild/cellar/blob/95b8b82e/crates/cellule/durability/log/follower_journal.rs#L522-L536)
   then falls inside the timed burst. The watch reports `posture_repair`
   when it observes service restored. That message alone proves neither
   full membership nor a write to both journals.

The two pinned Cellule revisions differ in container capacity support.
Their Fleet watch and journal implementations are identical. In eight
additional launch-order probes (`f`, `l`), the four owners opening short
took 1.00–1.26 seconds to reach two followers. The other four took at most
21 ms. Starting a node first does not guarantee it acquires its lease first.

## Cellule change

Build C tests [Cellule PR #622](https://github.com/crabbuild/cellar/pull/622)
on Crab’s pinned SDK revision. An ordinary Fleet below its follower target
can recheck leases at 250 and 500 ms. Reaching the target or failing a maintenance
attempt ends the extra checks. Missed ticks do not accumulate. The existing
manager still selects live peers, checks the ownership epoch and drains
outstanding writes before a membership change. The patch does not change
Crab readiness, journal sync, the protected Fleet policy or Bucket mode.

Each extra discovery pass lists `nodes/` and can read each recent lease.
With three current records on one page, the extra scan budget per node is
two LISTs and six GETs per boot, excluding retries. There is no additional
steady-state polling. The budget excludes normal ensemble publication
and recovery. These runs did not record request or byte counts.

## Release measurements

Values are medians across trials. Latencies are in milliseconds. Each
trial uses nearest-rank percentiles. At 96 pushes, p99 is the maximum.
“Both served” counts trials where both followers had served the owner
before the timed batch. Warmup can satisfy that condition.

| Series | Build | Both served | Pushes/s | Git p95 | Append p95 | Append p99 | Resume Git | Restart to push |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Cold | A | 7/12 | 85.59 | 443.15 | 284.64 | 367.12 | 82.81 | 3134.69 |
| Cold | B | 9/12 | 57.72 | 440.60 | 262.33 | 389.65 | 130.65 | 4131.62 |
| Cold | C | 12/12 | 67.28 | 302.72 | 213.36 | 237.06 | 109.89 | 4451.52 |
| Warmed | A | 6/6 | 72.60 | 261.69 | 77.60 | 191.77 | 57.59 | 1782.97 |
| Warmed | B | 6/6 | 73.41 | 239.42 | 75.38 | 185.46 | 51.57 | 1653.49 |
| Warmed | C | 6/6 | 74.76 | 240.61 | 77.97 | 105.10 | 113.64 | 2119.59 |
| Repeat | B | 6/8 | 116.27 | 129.41 | 50.87 | 64.81 | 50.45 | 1649.13 |
| Repeat | C | 8/8 | 116.10 | 125.81 | 42.23 | 54.30 | 69.96 | 1820.40 |
| Staggered | B | 6/8 | 113.48 | 171.75 | 94.24 | 108.43 | 50.85 | 1725.31 |
| Staggered | C | 8/8 | 122.29 | 125.31 | 40.03 | 59.06 | 52.08 | 2001.02 |
| Restart only | B | 5/8 | 104.61 | 240.48 | 159.02 | 182.21 | 51.37 | 2532.59 |
| Restart only | C | 7/8 | 96.52 | 236.10 | 155.24 | 175.73 | 55.22 | 2773.39 |

Across the four series without warmup, both followers served before
timing in 26 of 36 B trials and 35 of 36 C trials. When at least one
peer published later than the owner, median time to full membership
was 1,112 ms on B (15 trials) and 421 ms on C (12 trials). These subsets
are descriptive. The patch can change who has work to recover.

### Reading the result

- In the first cold series, B had five owners whose last peer published
  later. C had six. In that subset median time from the owner lease to
  full membership fell from 1,316 to 338 ms. Across all cold-series
  trials, including immediate recruitment, B reached full membership
  in a median 50 ms and C in 242 ms. The small groups had different
  launch timing.
- In the normal repeat, the patched build won five of eight pairs on
  append p95. The first resume push cost a median 20 ms more. Earlier
  recruitment can move first-use journal work onto that push. The results
  do not establish a faster end-to-end restart.
- In the 150 ms stagger, all eight patched owners published after both
  peers. The stagger changed launch order but did not reliably produce
  missing leases. With B before every crash, both followers served before
  timing in five of eight B restarts and seven of eight C restarts.
  In `cr6`, the second lease arrived 403 ms after the owner. The owner
  started replacing its one-follower ensemble at 1,454 ms and opened
  its successor at 2,364 ms, after the resume append at 2,307 ms.
- In the warmed series, both builds sustained about 74 pushes/s. Shared
  disk stalls affected all builds. For the 32 cold-series trials with
  disk samples, median VM I/O pressure was 86% during the sampling window
  around each trial's slowest append. No sampled container reported CPU
  throttling. Results cannot predict independent-host throughput.

### Durability checks

All 14,976 timed and 1,728 warmup pushes in the table used the Git
publication log and reached the origin after drain. None used direct
upload or required confirmed installation at acknowledgement. The
eight preliminary launch probes verified another 768 timed pushes.
The timed batches recorded 175 expired grants.

The Git publication log is separate from Cellule's durability proof.
The owner logged a switch to bucket acknowledgements during `as9`, `cw1`,
`bt8` and `cr4`. In `cd8` it was already degraded at the start of timing.
The table includes all trials. Excluding those five changes the median
append p95 to 256.02 ms for cold A, 75.31 ms for warmed C, 91.18 ms for
staggered B, 85.78 ms for restart-only C and 47.54 ms for repeat C.
The logs cannot certify a follower proof for every write.
This run does not qualify the patch for production.

## Reproduction and limits

On December 31, 2026 (Pacific time), one Colima VM with eight CPUs and
16 GiB ran RustFS 1.0.0 and three Linux arm64 server containers. Each
server had two CPUs, 4 GiB, no swap and a separate 20 GiB ext4 loop disk.
All three disks shared one physical device. The build container was
stopped and build swap removed before timing. Host activity was not isolated.

- A and B use the [previous release binaries](crab-server-fleet-ab.md).
  A includes Cellule `f104f938`. B uses Crab `e6b0c1953e1` with Cellule
  `95b8b82e`.
- C uses the same Crab sources and release profile as B. Its isolated
  build resolves Cellule and cellule-container from the local SDK tree.
  Server SHA-256 `08c15abca7d6a7c42dfe63858a96e074c315a527309314ead9b71d99f937ef01`.
  Local Cellule diff SHA-256 `3c7c513c1e013ce744d5929cdd7ce5cfd5f9dfd9b77d3fe4bddea1a078307110`.

The [runner](../../scripts/e2e/quorum/server.py) at Crab `070bf9bdb58`
used Git 2.50.1 with `--mode fleet --ack log --writers 12`. The local
fixture fixed the 4 KiB proof, commit dates and branch prefixes across
arms. The sorted Git commit ID sets matched for each timed workload.

Each trial created fresh storage, pushed a branch and tag, killed all
three servers and waited seven seconds. After restarting on retained
disks it cloned, checked contents and tips, ran `git fsck --full`, pushed
a resume ref and drained installation. Timed pushes went to distinct refs.
The client checked all tips at all endpoints and verified the origin drain.

The [CSV](crab-server-fleet-startup.csv) gives execution order. The first
letter identifies the measured binary and the suffix identifies a block.
Build order varied by block. The middle letter selects a workload.

| Code | Timed pushes | Launch and warmup |
| --- | ---: | --- |
| f, l | 96 | Diagnostic only. Launch node 1 first or last with a 320 ms gap on restart. |
| s | 96 | Normal restart without warmup |
| w | 384 | Normal restart, then 96 verified warmup pushes |
| d | 96 | Normal repeat interleaved with t |
| t | 96 | Start node 1 first, wait 150 ms, then start nodes 2 and 3 |
| r | 96 | Initial B on both arms, then normal restart into B or C |

The r trials use independent fresh clusters. They control the initial
binary. The predecessor sessions and timing can differ.
Restart time starts immediately before the harness relaunches the servers
and ends when the resume push returns. It includes configuration copying,
readiness polling, cloning and Git checks. The resume Git timer covers
that push alone. The eight preliminary probes did not record these timers.

Lease times use the first successful lease write per node after restart.
Peer lag measures the last peer relative to the owner, floored at zero.
Full recruitment measures the first two-member opening relative to the
owner lease. Follower service counts distinct nodes that processed an
append for that owner since restart. A bucket transition is an owner log
message that acknowledgements have switched to the bucket. The logs do
not count individual bucket writes.

The I/O columns span samples bracketing the longest timed append. They
measure VM-wide Linux I/O pressure. They cannot attribute stalls to a Git
request. Blank timing fields indicate missing observations. CPU samples
report container throttling. Host contention can still affect results.
