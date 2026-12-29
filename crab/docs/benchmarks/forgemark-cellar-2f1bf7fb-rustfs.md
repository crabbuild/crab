# Crab Server Git over HTTPS with Cellar 0.4.1

**Crab won every clone and single-writer push comparison against Git.**
All 52 comparison trials passed integrity checks. Across the four operations, Crab
beat Git on throughput and all three latency percentiles in 7 of 16
comparisons initially and 12 of 16 in the private repository follow-up.
Replicated Enroute had higher throughput throughout. The target remains open.

[Results, binary hashes and failed criteria](forgemark-cellar-2f1bf7fb-rustfs.json)
· [Cellar revision](https://github.com/crabbuild/cellar/commit/2f1bf7fbc78696ab6a5e3f9f379ab9b4e1c0ab57)
· [Previous comparison and pack generation counts](forgemark-cellar-fd929bd3-rustfs.md)

## Initial comparison on a private repository

Each comparison covers one operation, client count and execution order.
The first round ran Git, Enroute and Crab sequentially. The second reversed
the order. A win requires higher operations per second and lower p50, p95
and p99. Only Crab performed login and private repository policy checks.

| Comparisons won | Throughput | p50 | p95 | p99 | All four |
| --- | ---: | ---: | ---: | ---: | ---: |
| Against Git | 10 | 12 | 7 | 8 | 7 |
| Against replicated Enroute | 0 | 0 | 1 | 0 | 0 |

| Operation | Round | Clients | Git ops/s | Crab ops/s | Enroute ops/s | Git p95 ms | Crab p95 ms | Enroute p95 ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Clone | 1 | 1 | 16.10 | 66.13 | 118.30 | 70.15 | 21.67 | 9.73 |
| Clone | 1 | 4 | 56.83 | 199.10 | 409.50 | 78.68 | 32.97 | 11.65 |
| Clone | 2 | 1 | 13.90 | 89.20 | 114.20 | 77.48 | 14.68 | 9.82 |
| Clone | 2 | 4 | 51.97 | 297.20 | 352.90 | 83.49 | 17.30 | 14.16 |
| Push | 1 | 1 | 3.20 | 7.40 | 21.97 | 364.28 | 225.08 | 64.02 |
| Push | 1 | 4 | 13.60 | 12.93 | 37.23 | 406.37 | 557.77 | 160.25 |
| Push | 2 | 1 | 2.63 | 6.73 | 20.97 | 477.63 | 254.39 | 68.09 |
| Push | 2 | 4 | 11.80 | 13.70 | 33.23 | 449.25 | 538.40 | 222.76 |
| Fetch | 1 | 1 | 12.03 | 14.98 | 25.35 | 91.51 | 84.12 | 44.34 |
| Fetch | 1 | 4 | 38.88 | 44.53 | 80.49 | 106.19 | 122.16 | 55.43 |
| Fetch | 2 | 1 | 4.86 | 4.89 | 6.47 | 271.93 | 287.04 | 204.14 |
| Fetch | 2 | 4 | 15.74 | 14.59 | 20.70 | 306.88 | 402.96 | 241.21 |
| Pull | 1 | 1 | 3.02 | 2.75 | 3.54 | 405.54 | 466.94 | 373.84 |
| Pull | 1 | 4 | 9.83 | 8.90 | 11.67 | 498.81 | 570.42 | 420.60 |
| Pull | 2 | 1 | 9.01 | 2.67 | 3.11 | 120.17 | 474.58 | 521.78 |
| Pull | 2 | 4 | 31.00 | 8.66 | 42.22 | 138.53 | 600.87 | 226.02 |

### Interpretation

The shared Mac ran other builds and Cellar workloads. A spot check during
pull measured about 13 GiB of swap in use. One-minute load at launch was
3.7 to 6.0, but conditions changed during individual trials. Git's
four-reader pull throughput varied from 9.83 to 31.00/s and Enroute's
from 11.67 to 42.22/s. These data cannot isolate the effect of the Cellar
upgrade or establish performance on dedicated machines.

- **Clone.** At four clients, Crab served 14,889 timed full clones over
  two windows with zero object-store range GETs at that level.
- **Push.** At four writers, replicated append p95 reached 321 and
  348 ms. Owner confirmation p95 reached 111 and 108 ms. These phases
  have different populations and their percentiles cannot be added.
  Five expired grants triggered retries. No push was lost. Success still
  requires [durability on the followers](../../../crates/crab-server/CELLAR.md).
- **Fetch and pull.** Each timed Crab command made two successful
  upload-pack POSTs. For four readers, the p95 across these requests
  was 9.8 and 50.7 ms for fetch, 50.7 and 61.4 ms for pull. Git command
  time also includes discovery, helper startup, TLS and local Git work.

## Follow-up with a second load check

The follow-up used both a one-minute load limit of six and a five-minute
limit of seven before starting each trial. All 28 trials and their initial
and final loads are under `follow_up` in the JSON. The first Git fetch
overlapped a separate Cellar performance run. The other 27 trials started
without that workload. Some runs ended with high load. The two rounds
and both sets of results remain separate.

### Reads with and without login

The controls allowed anonymous reads. For a closer comparison, we also
created a public Crab repository and disabled Git credential helpers for
reader clones, fetches and pulls. All Crab writes still required login.
Round one ran Git, Enroute, public Crab and private Crab. Round two reversed
the order. Each cell gives **commands per second / p95 in ms**.

| Operation | Round | Clients | Git | Private Crab | Public Crab | Enroute |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Fetch | 1 | 1 | 4.47 / 339.59 | 10.22 / 119.48 | 21.63 / 63.04 | 23.13 / 61.48 |
| Fetch | 1 | 4 | 15.77 / 391.60 | 34.19 / 203.49 | 67.13 / 78.51 | 80.47 / 54.15 |
| Fetch | 2 | 1 | 10.64 / 99.31 | 14.91 / 73.23 | 23.58 / 49.50 | 24.28 / 45.29 |
| Fetch | 2 | 4 | 37.48 / 109.52 | 46.25 / 135.44 | 75.23 / 57.25 | 80.64 / 53.75 |
| Pull | 1 | 1 | 9.01 / 116.43 | 11.60 / 95.11 | 15.42 / 72.76 | 16.37 / 66.42 |
| Pull | 1 | 4 | 30.86 / 134.95 | 38.29 / 109.83 | 42.61 / 241.83 | 55.53 / 81.44 |
| Pull | 2 | 1 | 7.12 / 178.02 | 10.85 / 131.20 | 15.18 / 70.29 | 16.28 / 64.19 |
| Pull | 2 | 4 | 30.54 / 133.44 | 38.26 / 114.62 | 49.78 / 86.07 | 53.94 / 82.10 |

Both Crab modes beat Git on throughput and median latency in all eight
comparisons. Public reads led on all four metrics in seven. The first
four-client pull missed p95 and p99. Private reads led in six. The second
fetch round missed p99 at both levels and p95 at four clients.
In that round, private four-reader fetches reached 46.25/s with 8.29 ms
upload-pack p95. Public reads reached 75.23/s with 2.51 ms request p95.
This measures the combined effects of client setup, access checks and host
conditions. It cannot attribute the difference to any single change.

### Private pushes and clones

| Operation | Round | Clients | Git ops/s | Crab ops/s | Enroute ops/s | Git p95 ms | Crab p95 ms | Enroute p95 ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Clone | 1 | 1 | 16.77 | 83.80 | 127.13 | 64.90 | 14.50 | 8.39 |
| Clone | 1 | 4 | 62.13 | 207.70 | 421.87 | 66.45 | 29.30 | 10.62 |
| Clone | 2 | 1 | 14.63 | 84.33 | 121.53 | 74.64 | 14.82 | 8.81 |
| Clone | 2 | 4 | 50.87 | 237.53 | 380.80 | 88.18 | 22.15 | 12.94 |
| Push | 1 | 1 | 17.87 | 76.70 | 89.87 | 61.26 | 24.71 | 15.49 |
| Push | 1 | 4 | 63.90 | 69.63 | 144.03 | 68.84 | 95.85 | 42.49 |
| Push | 2 | 1 | 17.63 | 79.83 | 96.27 | 60.33 | 21.89 | 14.06 |
| Push | 2 | 4 | 63.10 | 73.13 | 131.33 | 73.52 | 96.17 | 46.65 |

Crab beat Git on throughput and median latency in all eight comparisons.
Four-writer push p95 remained close to 96 ms in both rounds, compared
with 69 and 74 ms for Git. At p99 the gap was 118 versus 80 ms and
117 versus 108 ms. No grants expired in this repeat. Replicated append
p95 reached 55 ms and owner confirmation p95 reached 18 ms in both
rounds. Waiting for the followers to flush remains part of the write.

### Additional push diagnostics

These measurements used separate repositories and are excluded from the
score. All passed the mirror checks. The JSON stores them under `diagnostics`.

- A release run with replication tracing counted 2,148 shipping rounds
  during the four-writer window. The p95 wait in the sender queue was
  17 ms, follower fsync 15.9 ms, follower round trip 23 ms and total
  shipping 39 ms. These samples include different requests and can overlap.
- Six trials used the [earlier measuring build](forgemark-cellar-09a8193e-rustfs.md#concurrent-appends)
  at two workers and 20 GiB. Limits of one, two and four outstanding
  appends ran in both orders at four and sixteen writers. Neither lower
  limit consistently beat four across all metrics. The release keeps four.
- With `--writers 4` on fresh repositories, Crab beat Git in both rounds
  on all four metrics. It beat Enroute only in round two. A gap of nearly
  two hours between backends in that round limits the comparison.
- A separate 90-second Crab run on another fresh repository completed
  3,451 pushes at 38.34/s and p95 of 202 ms. Ten-second intervals recorded
  between 283 and 518 successful receive-pack responses. This variation
  on fresh repositories precludes attributing the slowdown to history
  length alone.

| Fresh repository | Git ops/s | Crab ops/s | Enroute ops/s | Git p95 ms | Crab p95 ms | Enroute p95 ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Round 1 | 61.27 | 130.80 | 138.67 | 78.63 | 48.23 | 45.93 |
| Round 2 | 40.40 | 146.80 | 106.63 | 140.91 | 45.27 | 59.83 |

## Integrity and recovery

Each trial checked branch tips and ran `git fsck --strict` on a mirror.
Crab restarted all three nodes before mirror verification. No monitored
Git route on Crab returned a server error and no Crab node self-fenced.
Separate stock Git checks recovered six branch tips, verified 25
acknowledged pushes from another client and confirmed five deletions.

Five readers of a private organization repository started with different
histories, including a shallow and a blob-filtered clone. They fetched
an annotated tag and the latest commit, checked out identical bytes and
passed strict fsck. The tag and commit survived a three-node restart.

## Storage traffic

The table covers the initial comparison. The proxy counted warmup,
retries and background work during each ForgeMark window. GET excludes ranges and listings. Bytes read and
written are response and request body bytes.

| Operation | Round | Clients | GET | Range | HEAD | LIST | PUT | DELETE | POST | Bytes read | Bytes written |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Clone | 1 | 1 | 588 | 54 | 25 | 114 | 54 | 0 | 0 | 1,790,163 | 106,944 |
| Clone | 1 | 4 | 634 | 0 | 21 | 99 | 50 | 0 | 0 | 358,777 | 80,696 |
| Clone | 2 | 1 | 572 | 53 | 24 | 134 | 44 | 0 | 0 | 1,751,317 | 115,201 |
| Clone | 2 | 4 | 669 | 0 | 21 | 91 | 46 | 0 | 0 | 349,317 | 78,351 |
| Push | 1 | 1 | 734 | 164 | 36 | 151 | 189 | 0 | 0 | 9,660,865 | 16,277,278 |
| Push | 1 | 4 | 638 | 14 | 27 | 122 | 346 | 0 | 1 | 1,911,294 | 25,348,031 |
| Push | 2 | 1 | 669 | 120 | 30 | 135 | 163 | 0 | 0 | 4,753,397 | 12,241,306 |
| Push | 2 | 4 | 786 | 27 | 27 | 121 | 358 | 0 | 1 | 15,202,301 | 30,107,520 |

## Reproduce

Follow the [three-node procedure](forgemark-cellar-7620a700-rustfs.md#reproduce)
with this checkout, its locked Cellar revision and a maximum starting
load of six. The December 28, 2026 run used Git 2.50.1 via the HTTP
CGI adapter, replicated Enroute 0.4.2 and Crab Server over loopback
HTTPS through Caddy. Each fleet used its own RustFS 1.0.0 instance in
a local Linux VM. Clients and servers shared an M2 Max Mac with 32 GiB
RAM and SSD test data. Each server process used two Tokio workers.
Cellar had a 20 GiB local disk budget per node. CPU and RAM were uncapped.

Use `--nodes 3 --node-workers 2 --cellar-disk-gib 20 --writers 1 4`.
Each fetch or fast-forward pull burst followed a fresh 1 KiB change.
The clients ran 100 measured bursts after warmup. Full clones used
256 files of 4 KiB. ForgeMark ran clone and independent branch push
windows of 30 seconds after five seconds of warmup.

For the read follow-up, add `--public-reads` to the
[benchmark](../../scripts/e2e/benchmark_forgemark.py) for Git, replicated
Enroute and public Crab. Omit the flag for the additional private Crab
trial. Use the same branch and clone commands for the remaining 12 trials.
The JSON records the arguments for every trial.
