# Crab Server Git over HTTPS with Cellar 4d3a9340

**Crab beat stock Git on throughput, median latency and p95 in all
16 short comparisons.** It won 15 at p99. With four writers in the second
round, Crab took 108.45 ms at p99 and Git took 104.60 ms. Replicated
Enroute still led at p95 in every comparison. In separate 90-second pushes,
Crab lost to Git at p95 and p99 in both sets. The full target remains open.

[Machine-readable results and binary hashes](forgemark-cellar-4d3a9340-rustfs.json)
· [Cellar commit](https://github.com/crabbuild/cellar/commit/4d3a9340e0df517e9cb6094f154a30ad3c301a94)
· [Previous revision](forgemark-cellar-2f1bf7fb-rustfs.md)
· [Git serving paths](../../../crates/crab-server/docs/git.md)

## Short comparisons

Each comparison covers one operation, client count and order. Round one
ran Git, Enroute and Crab in sequence. Round two reversed the order.
A win requires higher operations per second and lower p50, p95 and p99
for the same workload. The JSON records every miss in `failures`.

| Comparisons won | Throughput | p50 | p95 | p99 | All four |
| --- | ---: | ---: | ---: | ---: | ---: |
| Against Git | 16 | 16 | 16 | 15 | 15 |
| Against replicated Enroute | 3 | 4 | 0 | 1 | 0 |

| Operation | Round | Clients | Git ops/s | Crab ops/s | Enroute ops/s | Git p95 ms | Crab p95 ms | Enroute p95 ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Clone | 1 | 1 | 15.87 | 69.93 | 124.47 | 67.68 | 21.48 | 8.75 |
| Clone | 1 | 4 | 56.30 | 224.93 | 385.83 | 83.42 | 25.64 | 12.72 |
| Clone | 2 | 1 | 14.87 | 46.97 | 115.30 | 73.01 | 33.98 | 10.10 |
| Clone | 2 | 4 | 54.53 | 162.83 | 383.07 | 81.22 | 43.27 | 12.79 |
| Push | 1 | 1 | 13.30 | 64.57 | 75.13 | 121.92 | 33.76 | 21.17 |
| Push | 1 | 4 | 59.10 | 114.23 | 94.73 | 91.96 | 66.75 | 63.02 |
| Push | 2 | 1 | 14.67 | 70.60 | 68.77 | 102.06 | 29.01 | 22.53 |
| Push | 2 | 4 | 60.13 | 112.47 | 106.27 | 87.21 | 70.28 | 57.40 |
| Fetch | 1 | 1 | 10.44 | 15.05 | 24.51 | 100.81 | 77.50 | 43.62 |
| Fetch | 1 | 4 | 32.45 | 51.23 | 77.99 | 172.42 | 86.84 | 62.07 |
| Fetch | 2 | 1 | 11.03 | 15.09 | 22.81 | 100.57 | 74.70 | 57.63 |
| Fetch | 2 | 4 | 35.95 | 51.21 | 78.61 | 126.69 | 89.27 | 59.25 |
| Pull | 1 | 1 | 9.08 | 12.12 | 17.39 | 122.83 | 92.33 | 63.69 |
| Pull | 1 | 4 | 30.88 | 39.50 | 56.21 | 147.86 | 119.41 | 86.08 |
| Pull | 2 | 1 | 8.96 | 11.91 | 16.06 | 125.44 | 92.51 | 79.16 |
| Pull | 2 | 4 | 31.32 | 39.64 | 57.08 | 134.66 | 110.30 | 72.49 |

Relative to Git, Crab delivered 1.27 to 4.85 times the throughput.
Median latency fell by 20% to 83% and p95 by 18% to 72%. These ranges
compare individual trials, with no averaging across operations.

### Push latency

With four writers Crab led Enroute on throughput and median latency
in both rounds. Enroute led on p95 and p99. The replicated append step
in Crab took 36 and 38 ms at p95 and 60 ms at p99. Owner confirmation
took 13 and 14 ms at p95. Phase samples cover different operations and
can overlap. One expired grant triggered a retry in the first round.

[Cellar fleet changes](https://github.com/crabbuild/cellar/commit/c5d15c271)
reduce work on the replication path. [Checkpoint scheduling](https://github.com/crabbuild/cellar/commit/79182accb)
lets a captured change ship before maintenance. The earlier build reached
55 ms append p95 in both follow-up rounds. The builds ran at different
times on a shared host, so the measurements do not isolate either change.

### Reads

Crab completed 15,140 timed full clones. The 11,633 four-client clones
required no object-store range GETs. Each timed stock Git fetch or pull
made two successful upload-pack POSTs. With four clients their p95 was
3.35 to 4.63 ms for fetch and 2.95 to 3.21 ms for pull. Command latency
includes discovery, credential handling, TLS and local Git work.
The [pack generation trace](forgemark-cellar-fd929bd3-rustfs.md#incremental-pack-sharing)
describes the separate measurement of sharing between readers.

## Sustained four-writer pushes

Each 90-second trial started on a fresh repository with four independent
writers. The short tests above had already run one writer on the same
repository. Both duration and starting history changed. Keep the results
separate. All 12 sustained trials verified five branch tips and passed
the mirror checks. Both Crab fleets recovered after a restart in each set.

### First set

| Round | Server | Pushes/s | p50 ms | p95 ms | p99 ms |
| --- | --- | ---: | ---: | ---: | ---: |
| 1 | Git | 43.93 | 75.47 | 162.48 | 212.93 |
| 1 | Crab | 27.63 | 111.32 | 339.05 | 606.06 |
| 1 | Enroute | 40.77 | 92.64 | 148.48 | 274.16 |
| 2 | Git | 43.31 | 83.00 | 152.97 | 198.22 |
| 2 | Crab | 28.18 | 109.50 | 312.12 | 793.26 |
| 2 | Enroute | 45.59 | 81.95 | 135.10 | 224.69 |

Crab lost on all four metrics. Replicated append p95 reached 185 and
163 ms. The first set recorded load at launch and exit. It did not track
which workloads were running throughout each trial.

### Monitored repeat

| Round | Server | Pushes/s | p50 ms | p95 ms | p99 ms |
| --- | --- | ---: | ---: | ---: | ---: |
| 1 | Git | 55.93 | 67.67 | 94.69 | 120.61 |
| 1 | Crab | 80.03 | 40.95 | 99.56 | 171.65 |
| 1 | Enroute | 116.59 | 33.22 | 51.51 | 60.41 |
| 2 | Git | 57.93 | 67.15 | 82.22 | 92.91 |
| 2 | Crab | 84.94 | 34.04 | 107.91 | 194.39 |
| 2 | Enroute | 65.30 | 60.03 | 96.66 | 189.01 |

The repeat waited for four quiet observations 15 seconds apart before
each trial. Every five seconds the runner logged the one-minute load,
the number of other Cellar benchmark processes and the number of Rust
compiler processes. Samples recorded zero of the three watched process
names (`cellar-perf-cells`, `native_cell_groups_primitives`, `cellar-xtask`)
and up to one compiler. One Crab trial reached a load of 11.22.

Crab led Git on throughput and p50, and trailed it at p95 and p99 in
both rounds. Replicated append p95 fell to 54 and 56 ms. The proxy saw
a drop in the rate of successful receive-pack responses within each
Crab trial. The first 20 seconds averaged 136 responses per second
in both rounds. The last 20 averaged 53 and 50. This observation alone
does not distinguish storage, scheduling and repository growth.

Reproduce with `--strategy branch --writers 4 --seconds 90 --warmup 5`
and the three-node settings below. Keep the same two server orders.
See `sustained_pushes` and `monitored_pushes` in the JSON. Within each
Crab storage record, `receive_slices` gives the offset in seconds, count
of HTTP 200 responses, then p50, p95 and p99 in milliseconds for each
complete ten-second interval. An interval with no completions has
only its offset and zero count. The proxy uses the launch time plus
warmup as its start. Only ForgeMark totals count toward the score.

## Integrity and storage

All 24 trials checked branch tips and passed `git fsck --strict` on a
mirror. Crab restarted all three nodes before verification. No monitored
Git route on Crab returned a server error and no node self-fenced.
Crab completed 10,856 timed pushes, 1,000 fetches and 1,000 pulls.
Each fetch checked its tip and each pull also checked worktree contents.

Separate stock Git checks recovered six tips, verified 25 acknowledged
pushes from other clients and confirmed five branch deletions. Five
readers in a private organization repository, including shallow and
blob-filtered readers, fetched the same commit and annotated tag.
All checked out matching bytes and passed strict fsck. The commit and
tag survived restart.

The table covers the short comparison windows, including warmup, retries
and concurrent background work. GET excludes ranges and listings.
The storage proxy counted request and response bodies.

| Operation | Round | Clients | GET | Range | HEAD | LIST | PUT | DELETE | POST | Bytes read | Bytes written |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Clone | 1 | 1 | 450 | 53 | 23 | 129 | 50 | 4 | 0 | 1,748,116 | 220,911 |
| Clone | 1 | 4 | 543 | 0 | 21 | 88 | 48 | 0 | 0 | 334,382 | 79,464 |
| Clone | 2 | 1 | 415 | 56 | 22 | 103 | 58 | 0 | 0 | 2,812,876 | 143,164 |
| Clone | 2 | 4 | 514 | 0 | 22 | 107 | 48 | 0 | 0 | 332,226 | 72,996 |
| Push | 1 | 1 | 2,711 | 902 | 203 | 589 | 1,168 | 7 | 1 | 143,764,629 | 176,580,381 |
| Push | 1 | 4 | 1,653 | 951 | 94 | 307 | 837 | 0 | 1 | 248,491,040 | 285,690,770 |
| Push | 2 | 1 | 2,921 | 890 | 216 | 620 | 1,218 | 6 | 1 | 151,378,196 | 195,709,815 |
| Push | 2 | 4 | 1,617 | 898 | 93 | 298 | 826 | 0 | 1 | 257,472,260 | 288,086,843 |

## Reproduce

1. Follow the [three-node procedure](forgemark-cellar-7620a700-rustfs.md#reproduce)
   with this checkout. Confirm `4d3a9340` in `Cargo.lock`. Both builds
   report SDK version 0.4.1. Build the UI first, then use locked release
   builds of Crab Server and the CLI.
2. Run the stock and stock-session checks. Use
   `--nodes 3 --node-workers 2 --cellar-disk-gib 20 --writers 1 4`.
   Run fetch, pull, clone and branch in that order with both server
   orders per operation. Start each trial when the one-minute load is at
   most six and the five-minute load is at most seven.
3. Use 256 files of 4 KiB for the read and full clone seeds.
   Each fetch or fast-forward pull burst follows a fresh 1 KiB change.
   Run one warmup burst and 100 measured bursts at each level.
   Use ForgeMark for 30 seconds after five seconds of warmup for
   full clones and independent branch pushes.
4. Check exit status, expected tips, restart and mirror results before
   comparing rates and percentiles. The JSON records the arguments,
   server and CLI digests and starting and ending load.

The December 28, 2026 trials ran on a shared 12-core M2 Max with 32 GiB
of RAM and SSD test data. Starting one-minute load ranged from 3.5 to 6.0
and ending load reached 9.5. Two Tokio workers per process and a 20 GiB
Cellar disk budget per node leave CPU and memory uncapped. Results do
not establish performance on three isolated 2-vCPU, 4 GiB hosts.

Caddy served loopback HTTPS for Git 2.50.1 through the CGI adapter,
replicated Enroute 0.4.2 and private authenticated Crab repositories.
Only Crab performed Crab login and repository policy checks. Both fleets
used separate RustFS 1.0.0 containers on a local Linux VM.
