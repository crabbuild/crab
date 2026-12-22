# Managed Git with Cellar 0.2.6 on RustFS

[Raw ForgeMark results](forgemark-cellar-026-rustfs.json) · [Previous comparison](forgemark-managed-admission-cleanup-rustfs.md) · [Publication design](../../../crates/crab-server/DESIGN.md#group-independent-git-pushes)

**Four writers averaged 103.9 storage requests per HTTP 200 receive-pack
response**, down 22.5% from the paired baseline of 134.1 and 2.3% from
the earlier 106.4 measurement. Including another 40 seconds of traffic
after each level raises the comparison to 115.9 versus 142.7, down 18.8%.
Throughput increased 31% at four writers and fell 40% at one writer.

**The single-writer regression remains open.** One writer used 11.6%
fewer active requests, or 5.1% fewer with the idle window. A higher cost
per PUT and more Cellar writes per receive accompanied slower pushes.
The paired runs varied substantially. The previous 106.4 result came
from four concurrent writers and excluded the extra idle window.

| Server | Writers | Seconds | OK | Pushes/s | Grouped/receives | Requests | Req/receive |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 7d0125d | 1 | 270 | 40 | 0.148 | 0/50 | 9,671 | 193.4 |
| Updated | 1 | 270 | 24 | 0.089 | 0/33 | 5,644 | 171.0 |
| Git 2.50.1 | 1 | 90 | 823 | 9.144 | – | – | – |
| Enroute 0.4.2 | 1 | 90 | 2024 | 22.489 | – | – | – |
| 7d0125d | 4 | 270 | 58 | 0.215 | 60/72 | 9,657 | 134.1 |
| Updated | 4 | 270 | 76 | 0.281 | 73/91 | 9,457 | 103.9 |
| Git 2.50.1 | 4 | 90 | 3516 | 39.067 | – | – | – |
| Enroute 0.4.2 | 4 | 90 | 2956 | 32.844 | – | – | – |

ForgeMark pushed one random 1 KiB file per commit over loopback HTTPS on
one branch per writer. The CLI created a private repository. Git smart
HTTP carried the pushes. Git CGI and Enroute dev mode used local disk.
Crab included authentication, policy, Cellar object durability and
proxied RustFS. These results compare the tested configurations on a
shared Apple M2 Max.

## Where writes went

The [lease tests](../../../crates/crab-coordination/src/push_lock_tests.rs)
measure a warm claim at one conditional PUT. Previously a fresh contender
usually tried a create, received HTTP 412, read the released lock and
then issued a conditional update. The process now retains at most 256
successful release versions, scoped to the store client and key. A stale
version loses the provider CAS and requires an authoritative holder check.
A cold claim and a unique plan still need the normal acquisition path.

The [proxy](../../scripts/e2e/benchmark_hosted_git.py) classifies lock
traffic by path, including transfer admission, LFS, policy, plans and
other locks. Creates and updates count PUTs with If-None-Match and
If-Match respectively. Each column is per HTTP 200 receive-pack response.

| Crab | Writers | Lock creates | Lock updates | Lock PUTs | Lock 412 | Other 412 | Cellar PUTs |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 7d0125d | 1 | 5.86 | 10.02 | 16.04 | 4.50 | 0.74 | 12.84 |
| Updated | 1 | 1.55 | 9.48 | 11.03 | 0.00 | 0.27 | 15.88 |
| 7d0125d | 4 | 5.10 | 7.47 | 12.68 | 4.01 | 1.07 | 7.97 |
| Updated | 4 | 2.08 | 7.34 | 9.42 | 0.98 | 0.26 | 7.31 |

The [browse projection](../../../crates/crab-server/docs/browse-projection.md#build-protocol)
saves one durable command per non-empty build by promoting the final
128 or fewer refs with the epoch after checking the object-store snapshot.
The number of earlier batches still scales with ref count. Unchanged
sources need no new projection writes. The ten-second sweep skips busy
publication turns and reads pending decisions and cleanup in one snapshot.
The two foreground Cellar commands and the object-store visibility CAS,
marker and epoch checks remain mandatory for a successful batch in the
normal path. An uncertain completion leaves durable recovery state.

Successive moves of an existing personal branch can share a
[scheduled rebuild](../../../crates/crab-server/DESIGN.md#keep-readiness-separate-from-acceptance)
for 30 seconds. The first request can start immediately. Another move
can queue a single build without holding a maintenance permit. The timer
does not slide. A repair wakes it early. Browse and search freshness can
lag during bursts. Git fetch still opens a verified snapshot.

## Provider cost per receive

The proxy includes all completed storage requests during each level,
including warmup, discovery, retries, concurrent maintenance and cleanup
through 300 ms after ForgeMark exits. The next table of idle traffic
extends each sample by 40 seconds. Restart verification and work after
those 40 seconds are outside both windows. A receive can carry a Git
rejection. Throughput counts successful timed pushes per measured second.
Grouped receives count members of accepted multi-push decisions.

RANGE and LIST are separate from GET. POST includes batch deletes.
KiB in and out measure request and response bodies. The release cache
adds no stored objects. Retained storage was not measured.

| Crab | Writers | GET | RANGE | HEAD | LIST | PUT | POST | DELETE | KiB in | KiB out |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 7d0125d | 1 | 90.7 | 17.8 | 5.2 | 21.5 | 54.2 | 4.0 | 0.0 | 102.9 | 112.8 |
| Updated | 1 | 79.7 | 12.6 | 4.6 | 23.1 | 47.1 | 4.0 | 0.0 | 91.0 | 83.4 |
| 7d0125d | 4 | 62.4 | 19.8 | 2.8 | 13.4 | 34.3 | 1.4 | 0.0 | 90.3 | 174.5 |
| Updated | 4 | 47.3 | 16.2 | 1.8 | 10.7 | 26.5 | 1.4 | 0.0 | 74.5 | 108.8 |

### After pushes stop

These are absolute counts in the three extra 40-second windows per writer
level. They include periodic idle polling, retries and any delayed
maintenance. The final column adds those calls to the active count before
dividing by receives. A fixed observation interval cannot prove that all
background work has drained.

| Crab | Writers | GET | RANGE | HEAD | LIST | PUT | POST | DELETE | Tail total | All/receive |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 7d0125d | 1 | 355 | 43 | 32 | 149 | 143 | 0 | 0 | 722 | 207.9 |
| Updated | 1 | 421 | 63 | 36 | 163 | 182 | 0 | 0 | 865 | 197.2 |
| 7d0125d | 4 | 320 | 18 | 27 | 134 | 121 | 0 | 0 | 620 | 142.7 |
| Updated | 4 | 508 | 141 | 40 | 168 | 231 | 0 | 0 | 1088 | 115.9 |

### Active traffic by path

Clock probes, marker PUTs, terminal PUTs and preconditions overlap the
path counts.

| Crab | Writers | GC | Pins | Transactions | Cellar | Clock | Markers | Terminal | 412 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 7d0125d | 1 | 19.7 | 4.9 | 15.2 | 25.6 | 7.9 | 1.1 | 0.1 | 5.2 |
| Updated | 1 | 14.5 | 5.0 | 13.4 | 31.5 | 5.4 | 1.1 | 0.1 | 0.3 |
| 7d0125d | 4 | 8.9 | 2.0 | 11.5 | 16.0 | 3.8 | 0.6 | 0.2 | 5.1 |
| Updated | 4 | 5.5 | 1.8 | 9.2 | 14.4 | 2.1 | 0.6 | 0.1 | 1.2 |

Provider times sum overlapping requests. The PUT share uses total
provider time. Mean PUT latency is per call.

| Crab | Writers | Mean PUT ms | PUT share | GC s | Cellar s | Transactions s | Clock s | PUT s |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 7d0125d | 1 | 214 | 97.0% | 1.39 | 3.91 | 0.58 | 0.92 | 11.61 |
| Updated | 1 | 349 | 96.9% | 1.36 | 7.41 | 0.95 | 0.85 | 16.41 |
| 7d0125d | 4 | 293 | 96.1% | 0.78 | 3.28 | 0.42 | 0.53 | 10.07 |
| Updated | 4 | 298 | 96.3% | 0.48 | 2.61 | 0.32 | 0.28 | 7.89 |

### What limits throughput

- One writer avoided 4.5 lock precondition failures per receive. The
  server still spent 16.41 aggregate seconds on PUTs per receive, up
  from 11.61. Mean PUT latency rose 63%. Median push latency regressed
  in both initial pairs, then fell from 10.71 to 5.88 seconds in C.
  Cellar PUTs fell in absolute terms from 642 to 524 while the receive
  count fell from 50 to 33. Periodic work weighs more on slower runs.
- Four writers improved median latency in A and B. In B, mean PUT
  latency was nearly identical and throughput rose from 0.367 to
  0.533 pushes/s. In C, only 5 of 11 updated receives joined a group,
  mean PUT latency reached 460 ms, and median push latency doubled.
  These observations cannot isolate SDK performance from provider
  latency, background activity or group size.
- Coalescing moved some work beyond the active sample. Four-writer
  idle traffic grew from 620 to 1,088 requests and from 0.89 to
  2.76 MiB of combined body bytes. Of 33 updated idle HTTP 412s,
  three were on Cellar paths and 30 were unclassified. None were
  classified as lock conflicts. Across the three 40-second windows
  Cellar still made 106 PUTs, versus 100 before. The next measurement
  should separate periodic Cellar writes from projection and checkpoint
  writes and identify the unclassified conditional requests.
- A warm lease reclaim saves two calls independently of repository
  size. Projection work still scales with the new layers and ref count.
  At 10,000 refs the server sends 78 full batches before the last 16
  refs and promotion. This saves one command per non-empty rebuild.
  The timer needs no storage polls or persistent records.

## Individual windows

Load is the one-minute host load at the start of each sweep. The first
two Crab pairs ran in opposite orders while Rust checks shared the host.
The third pair started after the test binary linked. Other users and
background jobs still shared the machine. The local-disk controls ran
during the earlier diagnostic series with the same workload and durations.

| Run | Writers | OK | Pushes/s | p50 ms | p95 ms | Grouped/receives | Req/receive | PUT ms | Load |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| old-burstA | 1 | 15 | 0.167 | 6114 | 9401 | 0/22 | 176.8 | 175 | 13.0 |
| old-burstA | 4 | 6 | 0.067 | 39001 | 50348 | 5/9 | 219.4 | 490 | 13.0 |
| new-burstA | 1 | 4 | 0.044 | 8952 | 34544 | 0/8 | 190.8 | 477 | 9.3 |
| new-burstA | 4 | 21 | 0.233 | 12048 | 19088 | 18/26 | 111.2 | 319 | 9.3 |
| git-c26A | 1 | 823 | 9.144 | 77 | 263 | – | – | – | 3.9 |
| git-c26A | 4 | 3516 | 39.067 | 78 | 212 | – | – | – | 3.9 |
| enroute-c26A | 1 | 2024 | 22.489 | 32 | 93 | – | – | – | 4.9 |
| enroute-c26A | 4 | 2956 | 32.844 | 94 | 223 | – | – | – | 4.9 |
| new-burstB | 1 | 7 | 0.078 | 10167 | 14684 | 0/10 | 184.0 | 358 | 6.9 |
| new-burstB | 4 | 48 | 0.533 | 6394 | 11304 | 50/54 | 86.9 | 219 | 6.9 |
| old-burstB | 1 | 18 | 0.200 | 4331 | 10062 | 0/20 | 180.2 | 180 | 9.0 |
| old-burstB | 4 | 33 | 0.367 | 8228 | 13391 | 35/39 | 119.4 | 220 | 9.0 |
| old-burstC | 1 | 7 | 0.078 | 10712 | 14609 | 0/8 | 272.2 | 347 | 13.1 |
| old-burstC | 4 | 19 | 0.211 | 11446 | 24500 | 20/24 | 126.1 | 276 | 13.1 |
| new-burstC | 1 | 13 | 0.144 | 5882 | 10028 | 0/15 | 151.9 | 259 | 7.1 |
| new-burstC | 4 | 7 | 0.078 | 23977 | 38402 | 5/11 | 170.5 | 460 | 7.1 |

### Earlier runs and failures

The raw file also preserves diagnostics outside the final comparison.

- The initial 30-second baseline check used a five-second warmup.
- Four earlier pairs tested the upgrade, lock and projection changes
  before coalescing rebuilds. A and B used 90 seconds plus 15 seconds
  warmup. C and D used 180 plus 25. One writer went from 206.9 to 205.0
  requests per receive and 0.137 to 0.106 pushes/s. Four went from 116.4
  to 112.1 requests and 0.344 to 0.320 pushes/s. Mean PUT latency rose
  from 242 to 349 ms and 255 to 317 ms respectively. All timed pushes
  succeeded. Three four-writer samples each saw one HTTP 429.
- An extra baseline run during compilation (`old-burst0`) failed.
  One writer completed 6/6 pushes. Four writers completed 3/7, with
  seven HTTP 429 responses and mean PUT latency of 780 ms. The mirror
  matched advertised tips and passed strict fsck but only four of six
  expected branches existed. The harness rejected the run. The paired
  comparison started again after the release build.

All timed pushes in the comparison succeeded. Both controls and all six
Crab sweeps passed mirror tip comparison and strict fsck. Each Crab
sweep restarted the server before cloning. The proxy saw one HTTP 429
each in the four-writer baseline A and updated C windows.

The first final-build RustFS interoperability run returned HTTP 502 on
`git fetch origin during` just after switching to managed storage. A full
retry with server stderr captured passed live handoff in both directions,
rejection of retired writers, and direct and hosted recovery of Git,
native Xet and Git LFS history. The initial 502 remains unexplained.

## Reproduce

Use the [pinned tools](forgemark-group-release-rustfs.md#reproduce) and
the updated [harness](../../scripts/e2e/benchmark_forgemark.py) for both
builds. Run from the repository root, setting `BIN` to each release
directory. The baseline was the previous PR release build at `7d0125d`
with Cellar 0.2.4. Both builds include the same group commit protocol.
The comparison measures the SDK upgrade and Crab changes together.
Use the updated proxy for both builds so conditional write counts match.

```sh
python3 -B crab/scripts/e2e/benchmark_forgemark.py --targets crab --bin "$BIN" --writers 1 4 --seconds 90 --warmup 15 --settle-seconds 40
python3 -B crab/scripts/e2e/benchmark_forgemark.py --targets git enroute --writers 1 4 --seconds 90 --warmup 15
python3 -B crab/scripts/e2e/run_serverless_git_rustfs.py target/release/crab target/release/crab-server --interop
```

Keep the whole storage root, including shared Xet objects. Pending
decisions and collaboration require durable Cellar state. Multi-node
failover, mixed SDK versions, cloud latency and concurrent large-file
batches remain unqualified.
