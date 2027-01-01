# Fleet restart and shared-disk stalls

The Cellule patch reduced recovery work and the latency of the resume
push. It did not establish a faster end-to-end restart or a consistently
lower append tail. Both builds preserved every acknowledged ref in these
drills. The earlier incidents included a switch to bucket protection.
The tests did not reproduce lost acknowledged data.

## Restart

The 30 pairs with an unpaused restart include the four extra warm
pairs. Both followers joined by the resume append in 59 of 60 trials.
In `cw6` the second follower joined about 4 ms later, before warmup
finished. The slowest node-log recovery pass was faster on D in 22
pairs and the resume Git push was faster in 21. Start through resume
improved in 12 pairs. The median paired difference for that interval
was 26 ms slower on D, despite a slightly lower median across trials.

| Median time in ms | C, recruitment fix | D, plus journal fix |
| --- | ---: | ---: |
| Slowest member gather | 328.5 | 213.5 |
| Slowest node-log recovery pass | 347 | 239.5 |
| First log to last lease | 502 | 387 |
| Start to all three APIs ready | 1,530 | 1,517 |
| Resume append phase | 55.7 | 4.7 |
| Resume Git push | 112.8 | 60.7 |
| Start through resume Git push | 1,881 | 1,873 |

Each metric has its own median. Recovery work overlaps across nodes.
The intervals cannot be added. The VM also showed different disk pressure
between runs. One D trial took 7.37 s through the resume push, of which
only 2.21 s elapsed from the first server log through the resume append.

After a deliberate idle period, five C trials and six D trials recorded
empty follower appends. Median peak setup time on the next nonempty
append fell from 64.56 ms to 0.06 ms. Background activity often paid
that cost before Git timing started. All six pairs remain in the Git table.

## Git traffic

All 11,136 timed pushes and 2,688 warmup pushes were accepted via the
asynchronous log and installed after drain. None took a direct-upload
path or required installation confirmation before Git success.
Each cell shows C followed by D. Latencies are in milliseconds.

| Timed workload | Pairs | Pushes/s | Git p95 | Append p95 | Append p99 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 96 cold | 16 | 107.13 → 106.74 | 145 → 147 | 44 → 57 | 68 → 79 |
| 96 after idle | 6 | 102.63 → 100.05 | 156 → 160 | 59 → 67 | 69 → 76 |
| 96 after stalled restart | 4 | 99.97 → 108.97 | 147 → 137 | 63 → 35 | 80 → 53 |
| 384 warm, first block | 4 | 63.60 → 65.14 | 258 → 275 | 88 → 84 | 271 → 539 |
| 384 warm, repeat | 4 | 58.91 → 63.93 | 299 → 291 | 109 → 118 | 694 → 410 |
| 384 warm, both blocks | 8 | 60.27 → 65.10 | 275 → 288 | 97 → 90 | 506 → 539 |

The repeat followed the high D p99 in the first block. The ordering
reversed. The pooled row takes the median of eight trial percentiles.
Cold append p95 increased despite similar throughput. These small,
variable samples cannot establish tail-latency parity.

- In `cw6`, both followers spent over 1,060 ms setting up the first
  nonempty write after a probe. The peak Git append took 1,145 ms.
- In `dj3` before injection, the two followers spent 677 and 625 ms
  syncing actual entries. Their setup times were below 0.1 ms.
  The peak append took 775 ms. The VM recorded 679 ms of I/O pressure
  in the surrounding sample window. Reusing the journal cannot remove
  those syncs.
- During timing, all 68 trials had both followers serving the owner.
  No owner logged ensemble degradation, yet 8 of 9,389 committed
  group windows showed only bucket proof and 19 showed both sources.
  The other 9,362 showed only Fleet proof. C logged 42 expired grants
  and D logged 38. Every timed push ultimately succeeded.

## Failure drills

Only newly allocated ext4 loop mounts for the two followers were frozen.
The VM disk, owner and RustFS remained available. Each row summarizes
four pairs. C and D used identical fault timing and acknowledgement rules.

| Pause | C median ms | D median ms | Observed outcome across both builds |
| --- | ---: | ---: | --- |
| 350 ms during push | 364 | 365 | Fleet proof in all eight command windows |
| 2.9 s during push | 1,571 | 1,684 | Bucket proof in all eight command windows |
| 2.9 s at restart | 5,028 | 4,951 | All eight restarts recovered and resumed |

The first two rows time a new Git push to the owner after the timed batch
drained. The runner requested an immediate owner kill when Git returned,
without waiting for origin installation. It killed the other nodes after
thaw, restarted with the same disks, checked all 99 earlier refs and the
new ref on all three endpoints, cloned, checked both payloads and ran
`git fsck --full`. No fault window logged installation before the kill.
Absence of a log line cannot rule out an installation race.

The long-stall pushes returned before thaw. Only five of eight logged a
bucket transition. A bucket ticket can satisfy a write even while Fleet
remains active. In the restart drill the runner paused the original
followers immediately before launching the servers. One server per trial
logged activity before thaw. No applied lease was observed before thaw.
This tests startup with unavailable followers, without isolating the
exact seal syscall. The last row includes setup through the resume push.

These process crashes leave the VM and disks intact. They do not test
power loss, simultaneous bucket failure, bucket-only restoration or
independent hosts.

## What caused the stalls

The [recruitment fix](crab-server-fleet-startup.md) gets followers into
the ensemble earlier. A joined follower can still block on stable storage.

- **Cold seal.** A follower reopening a journal wrote a recovery checkpoint,
  then wrote another checkpoint to fence the old owner. The patch folds
  the seal into recovery. It skips the second publication only if the
  freshly published state matches the recovered, sealed state. The range
  checks and the verified tail are still required.
- **Idle probe.** An empty disk probe used to checkpoint and close an
  active journal. The next real write paid for setup again. A pure probe
  now checks the authority marker, replays the journal against the expected
  chain and syncs its end. An error refuses credit and requires a checkpoint.
  Rollover, uncertain checkpoints and truncation retain the full path.
- **Blocked workers.** Cellule runs follower sealing and adoption persistence
  in its blocking region while keeping the guards. Other tasks, including
  lease renewal, can make progress on the multithreaded executor.
- **Shared disk.** Neither change makes a real flush complete faster.
  All three loop disks and local RustFS share storage. A correlated delay
  can also slow the bucket path. Keep the Fleet health thresholds and
  fencing intact. Test independent disks before setting a latency target.

The change adds no object-store operation or timer. It changes local
follower I/O. Bucket proof, repair and asynchronous publication can still
use object storage. Request counts and costs were not measured.

## How to read the comparison

On January 1, 2027, the same eight-CPU, 16 GiB Colima VM hosted RustFS
1.0.0 and three arm64 Crab Server containers, each with two CPUs, 4 GiB
of RAM, no swap and its own 20 GiB ext4 loop disk. The builder was stopped
and build swap removed. Other activity on the physical host was uncontrolled.

Both optimized binaries use Crab `e6b0c1953e1` with Cellule `95b8b82e`
and the [recruitment patch](https://github.com/crabbuild/cellar/pull/622).
C is the [previous control](crab-server-fleet-startup.md). D adds the
local Cellule journal and seal patch at `35664303`. The Crab dependency
pin is unchanged.

| Artifact | SHA-256 |
| --- | --- |
| C server | `08c15abca7d6a7c42dfe63858a96e074c315a527309314ead9b71d99f937ef01` |
| D server | `90a5f001a257277a82fe8df11c3ca8e3c3e43eae83497646b5f2463f33838df1` |
| D production diff against C | `be151c2812d8584629609cf4553b6cd3b8eef60359f6f063afa829783bf3372a` |

The [trial CSV](crab-server-fleet-stalls.csv) preserves execution order.
Each pair uses the same workload and suffix. Run order varies by pair.
Git 2.50.1 used the [Colima runner](../../scripts/e2e/quorum/server.py)
with local instrumentation, fixed commit dates, a fixed 4 KiB proof,
identical commit sets, and `--mode fleet --ack log --writers 12`.
Both builds enabled Cellule timing and push-log debug events.
Each fresh trial pushed a branch and tag, killed all three processes,
waited seven seconds, restarted with retained disks, cloned, verified
the blob and tips, ran `git fsck --full`, pushed a resume ref and
drained publication. Each warmup and timed batch checked the tips at
all three endpoints and reconciled log acceptances with origin installs.

- `s`, `j` and `x` have identical 96-push timing. The latter two run their
  stall drills only after the batch drains. `r` pauses disks during restart.
- `h` and `w` warm up with 96 pushes. Only `h` adds 2.6 seconds of idle
  time after preparing the next commits. Background writes can end the
  quiet interval before timed pushes begin.
- Tables use medians across trials and nearest-rank percentiles within
  trials. Blank fields indicate no observation. `members_ms_max` and
  `total_ms_max` take the longest gather and recovery pass per trial.
  `log_to_leases_ms` runs from first server log to last lease.
  `restart_to_push_ms` includes container preparation and clone verification.
- The probe columns use empty follower appends between the preceding
  batch and timed work. `next_directory_max_ms` uses the biggest
  `state_directory_us` on the next nonempty append per probe. It includes
  journal setup when needed. Multiple probes can precede one write.
- Repository Cell `durable_wait` events within each committed Append
  command window are classified as Fleet, bucket, mixed or absent.
  Concurrent commands can overlap. The events show ticket selection
  before the final grant check. They cannot assign proof to individual
  pushes. An ensemble transition is a separate event.
- Guest I/O pressure and aggregate virtual disk flush time come from
  approximately 20 ms samples. They cover the whole VM. The host and
  VM clocks, request logging and sampling introduce timing uncertainty.
