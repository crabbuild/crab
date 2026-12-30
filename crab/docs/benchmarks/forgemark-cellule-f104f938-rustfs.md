# Crab Server Git over HTTPS with Cellule 0.5.0

**Crab beat stock Git in throughput and median latency in all 18
comparisons. It won 16 on all four metrics.** Short four-writer
pushes missed Git at p95 and p99 in both orders. Crab won four
comparisons outright against replicated Enroute. The full target
remains open.

[Trial data, failures and binary hashes](forgemark-cellule-f104f938-rustfs.json)
· [Cellule revision](https://github.com/crabbuild/cellar/commit/f104f93858d2877ca4ff40c5dee4701af2e67c56)
· [Earlier comparison](forgemark-cellar-4d3a9340-rustfs.md)
· [Git serving paths](../../../crates/crab-server/docs/git.md)

## Results

Each control has 18 comparisons across nine workloads in two orders.
A win requires higher operations per second and lower p50, p95 and p99
than the same control at the same client count, in the same round.
Ties count as misses. The JSON lists each missed metric in `failures`.

| Wins out of 18 | Throughput | p50 | p95 | p99 | All four |
| --- | ---: | ---: | ---: | ---: | ---: |
| Git | 18 | 18 | 16 | 16 | 16 |
| Replicated Enroute | 9 | 9 | 8 | 5 | 4 |

The first scored round ran Git, replicated Enroute and Crab one at a
time. The next reversed the order. The tables keep the trial numbers
from the JSON. Rounds 1 and 2 were diagnostics. Their controls ran
hours before the new Crab binary finished building, so the JSON keeps
those measurements separate in `diagnostics`.

### Operations per second

| Operation | Clients | Git 3 | Crab 3 | Enroute 3 | Git 4 | Crab 4 | Enroute 4 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Clone | 1 | 13.73 | 98.93 | 86.53 | 13.37 | 111.10 | 109.43 |
| Clone | 4 | 43.27 | 318.10 | 278.47 | 34.00 | 357.93 | 314.07 |
| Fetch | 1 | 7.88 | 13.70 | 20.09 | 9.39 | 13.78 | 21.84 |
| Fetch | 4 | 24.92 | 40.53 | 71.47 | 30.71 | 50.78 | 67.82 |
| Pull | 1 | 8.39 | 11.57 | 15.20 | 8.12 | 11.84 | 14.32 |
| Pull | 4 | 25.82 | 39.21 | 50.23 | 22.42 | 39.45 | 41.26 |
| Push | 1 | 17.33 | 121.27 | 83.77 | 15.47 | 70.07 | 57.63 |
| Push | 4 | 62.87 | 103.00 | 119.70 | 52.03 | 76.63 | 65.37 |
| Push 90 s | 4 | 40.31 | 120.89 | 58.44 | 40.69 | 98.53 | 69.42 |

### End-to-end p95 in milliseconds

| Operation | Clients | Git 3 | Crab 3 | Enroute 3 | Git 4 | Crab 4 | Enroute 4 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Clone | 1 | 83.60 | 12.73 | 16.14 | 83.04 | 10.10 | 10.65 |
| Clone | 4 | 105.78 | 16.46 | 19.38 | 183.51 | 14.89 | 15.57 |
| Fetch | 1 | 168.67 | 87.87 | 59.33 | 115.46 | 80.68 | 50.60 |
| Fetch | 4 | 260.88 | 113.04 | 65.50 | 137.04 | 85.23 | 65.88 |
| Pull | 1 | 129.28 | 94.81 | 73.17 | 132.16 | 95.79 | 77.16 |
| Pull | 4 | 205.78 | 111.40 | 93.29 | 331.24 | 112.15 | 133.84 |
| Push | 1 | 60.33 | 14.83 | 16.20 | 78.30 | 31.13 | 23.06 |
| Push | 4 | 69.01 | 74.68 | 51.02 | 125.71 | 132.09 | 91.28 |
| Push 90 s | 4 | 200.55 | 70.94 | 170.83 | 157.60 | 83.45 | 87.79 |

### Pushes

Each short trial ran one writer first, then four writers in the same
repository. With four writers, Crab beat Git on throughput and median
latency but took 5.67 and 6.38 ms longer at p95. The 90-second trials
started with four writers on fresh repositories. Both the starting
history and duration changed. Keep the two workloads separate.

| Round | Server | Pushes/s | p50 ms | p95 ms | p99 ms |
| --- | --- | ---: | ---: | ---: | ---: |
| 3 | Git | 40.31 | 81.18 | 200.55 | 321.41 |
| 3 | Crab | 120.89 | 25.41 | 70.94 | 131.00 |
| 3 | Enroute | 58.44 | 53.45 | 170.83 | 267.54 |
| 4 | Git | 40.69 | 94.03 | 157.60 | 202.06 |
| 4 | Crab | 98.53 | 35.26 | 83.45 | 127.73 |
| 4 | Enroute | 69.42 | 56.04 | 87.79 | 102.89 |

Crab led Git on all four metrics in both sustained trials. Replicated
append p95 was 43.62 and 53.68 ms. Proxy counts varied within each
trial. In round 3, receive-pack responses dropped from 1,816 in the
fifth ten-second interval to 832 in the sixth. In round 4 the sixth
interval was the busiest. These counts include warmup boundary effects.
Only ForgeMark totals determine the score.

In the scored short four-writer windows, replicated append p95
was 44.85 and 75.37 ms. A separate short run with
`--trace-replication` measured 90.90 ms at p95 for append,
13.86 ms for staging the capture file, 14.92 ms for follower
fsync and 43.00 ms for shipping. These phases overlap and use different
sample populations. One replication round can cover multiple pushes.
Keep tracing off when scoring. The JSON also retains a 90-second
diagnostic with additional timing fields from the same SDK events.

### Reads

Crab completed 26,582 timed full clones. It led both controls on
throughput, median and p95 latency at both client counts, in both
orders. At four clients in round 4, Enroute led by 0.19 ms at p99.
The 20,281 four-client Crab clones needed no storage range reads
after the one-client levels.

Crab led Git on every fetch and pull metric. Enroute had higher
throughput than Crab in every read burst workload. Each timed Crab
read involved two successful upload-pack requests. Their p95 was
1.37–2.60 ms for fetch and 1.23–1.37 ms for pull. Command timing also
includes discovery, authentication, TLS and local Git work.

Separate `--public-reads` diagnostics omitted the login helper for
readers. Four-client p95 reached 211 ms for fetch and 498 ms for pull.
Upload-pack p95 also rose to 18 and 23 ms. These runs used fresh
public repositories at a different time and cannot isolate helper cost.

## Integrity and storage

Stock Git checked six expected branch tips and separately verified
25 acknowledged pushes before deleting five branches. Every scored
trial checked a mirror with `git fsck --strict` and verified its tips.
Crab restarted all three nodes before verification. Each recovered
repository reported `cellar` and `0.5.0+f104f9385`. The tests cover
fresh fleets and same-version restarts. Review the
[upgrade limits](../../../crates/crab-server/CELLAR.md#dependency-pins)
before changing an existing fleet.

The proxy counted Crab object-store operations and response and
request bodies during the ForgeMark windows, including warmup,
retries and overlapping background work. GET excludes listings and
ranges. Fetch and pull lack separate storage windows.

| Operation | Round | Clients | GET | Range | HEAD | LIST | PUT | DELETE | POST | Bytes read | Bytes written |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Clone | 3 | 1 | 462 | 11 | 23 | 137 | 71 | 4 | 0 | 2,602,199 | 113,808 |
| Clone | 4 | 1 | 491 | 11 | 24 | 143 | 83 | 8 | 0 | 2,616,163 | 116,839 |
| Clone | 3 | 4 | 386 | 0 | 21 | 90 | 71 | 0 | 0 | 274,269 | 104,077 |
| Clone | 4 | 4 | 382 | 0 | 21 | 90 | 71 | 0 | 0 | 271,433 | 104,077 |
| Push | 3 | 1 | 516 | 116 | 24 | 231 | 280 | 7 | 1 | 117,549,024 | 161,661,180 |
| Push | 4 | 1 | 581 | 113 | 30 | 206 | 242 | 8 | 1 | 60,456,068 | 87,895,507 |
| Push | 3 | 4 | 438 | 124 | 21 | 146 | 379 | 0 | 1 | 92,487,317 | 150,254,925 |
| Push | 4 | 4 | 506 | 259 | 21 | 145 | 356 | 0 | 1 | 106,500,933 | 109,358,548 |
| Push 90 s | 3 | 4 | 1,275 | 471 | 60 | 468 | 1,056 | 8 | 4 | 303,230,725 | 441,896,535 |
| Push 90 s | 4 | 4 | 1,239 | 244 | 60 | 432 | 990 | 7 | 3 | 229,082,073 | 344,193,005 |

## Scope and reproduction

These December 30, 2026 runs shared a 12-core M2 Max with 32 GiB of
RAM. Each fleet used three native processes with two Tokio workers
each. Each Crab node had a 20 GiB application disk budget. CPU and
RAM were uncapped. Local SSD tests cannot establish performance on
three isolated 2-vCPU, 4 GiB nodes.

One-minute load sampled every three seconds ranged from 4.0 to
22.2. Samples saw up to seven Rust compiler processes on the host.
The highest sampled resident memory per process was 954 MiB for Crab
and 121 MiB for Enroute. Load fell during the first sustained round
and rose during the reverse round. Crab had the lightest load in
both. These trials compare observed deployments. They cannot isolate
the effect of the SDK upgrade.

Caddy 2.11.7 served loopback HTTPS for Git 2.50.1 through the CGI
adapter, three-replica Enroute 0.4.2 and private authenticated Crab
repositories. Only Crab performed Crab sign-in and policy checks.
Each fleet used a fresh RustFS 1.0.0 container in the local Linux VM.

The release build used a source archive of Crab `91f27918590` with
the Cellule changes. Two pairs of read handlers in that base shared
IDs. The measured build moved Iceberg reads to 553 and 554. The final
source follows [Crab's fix](https://github.com/crabbuild/Crab/commit/2030885bf2d)
and moves the Lance reads to 555 and 556 instead. These four reads
are outside the Git paths measured here. The JSON records both ID
sets and the measured binary digests.

1. Follow the [build steps](forgemark-cellar-09a8193e-rustfs.md#reproduce)
   and [VM store setup](forgemark-cellar-09a8193e-rustfs.md#use-the-vm-store)
   with this checkout. Check the `cellule` pin in `Cargo.lock`.
   Build the UI before the locked release binaries.
2. Add `--node-workers 2 --cellar-disk-gib 20` to the three-node
   benchmark command. Run `stock` and `stock-session` on Crab first.
   Run both server orders per workload before starting the next.
3. Start with `--strategy branch --writers 4 --seconds 90 --warmup 5`.
   For short branch pushes and full clones use `--writers 1 4 --seconds 30 --warmup 5`.
   ForgeMark pushes one 1 KiB change per commit to independent branches.
4. For full clones, fetches and pulls include
   `--seed-files 256 --seed-bytes 4096 --clone-depth 0`. For fetch
   and fast-forward pull use `--writers 1 4 --read-rounds 100`.
   After a warmup burst each measured burst follows a new 1 KiB
   commit. Only the read commands count toward the score. Each
   client checks its tip and each pull also checks worktree bytes.
5. Check exit statuses, mirrors, client counts and sample durations
   before comparing scores. The broader
   [qualification script](../../scripts/e2e/qualify_forgemark.py)
   also accepts `--strategy sustained` and includes two additional
   controls, Git with explicit fsync and single-node Enroute.
