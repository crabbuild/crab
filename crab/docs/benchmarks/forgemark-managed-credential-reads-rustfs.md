# Managed Git push costs with shared credential reads

[Raw counters](forgemark-managed-credential-reads-rustfs.json) · [Earlier 43.34-call study](forgemark-managed-branch-grant-rustfs.md) · [Publication and recovery](../../../crates/crab-server/DESIGN.md#group-independent-git-pushes)

**The four-request budget remains open.** In two complete pairs, four
writers used 34.15 calls per receive including cleanup, down 21% from
43.30 on `6c7ba68`. PUTs alone cost 7.34. Auth and account traffic fell
from 10.32 to 5.15 calls and transaction traffic from 6.71 to 3.49.

**Two earlier updated runs lost availability.** Across all four sequential
attempts per build, including those failures, the update delivered 4.17
successful pushes/s at four writers versus 9.08 on the previous PR
head. The complete pairs reached 8.31 versus 7.80. Host load and storage
latency varied. These runs cannot establish a reliable speedup.

## All sequential attempts

Each Crab build ran four 60-second windows per writer level. Throughput
uses timed successes over all 240 seconds per level. Storage cost divides
all requests by HTTP 200 receive-pack responses including warmup. This
denominator excludes attempts that never reached an available server.
A failed availability window can have zero storage traffic.

| Crab | Writers | Timed OK | Attempts | Pushes/s | Receives | Calls with idle | Calls/receive | Auth + accounts | Transactions | PUTs |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 6c7ba68 | 1 | 930 | 930 | 3.875 | 1121 | 64843 | 57.84 | 10.71 | 9.77 | 15.75 |
| Updated | 1 | 776 | 777 | 3.233 | 990 | 53096 | 53.63 | 10.72 | 5.72 | 15.77 |
| 6c7ba68 | 4 | 2180 | 2180 | 9.083 | 2713 | 114879 | 42.34 | 10.27 | 6.70 | 7.30 |
| Updated | 4 | 1001 | 703936 | 4.171 | 1382 | 47438 | 34.33 | 5.16 | 3.49 | 7.42 |

### Initial pairs A and B

| Run | Writers | OK/attempts | Pushes/s | p50 ms | p95 ms | Receives | Calls with idle | Calls/receive | Run verification |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| old-authA | 1 | 415/415 | 6.917 | 95 | 238 | 498 | 28125 | 56.48 | pass |
| old-authA | 4 | 550/550 | 9.167 | 238 | 882 | 778 | 32355 | 41.59 | pass |
| new-authA | 1 | 152/152 | 2.533 | 302 | 948 | 224 | 12202 | 54.47 | fail |
| new-authA | 4 | 4/8 | 0.067 | 157 | 164 | 90 | 3312 | 36.80 | fail |
| new-authB | 1 | 87/88 | 1.450 | 302 | 1351 | 145 | 7892 | 54.43 | fail |
| new-authB | 4 | 0/702931 | 0.000 | – | – | 0 | 0 | – | fail |
| old-authB | 1 | 230/230 | 3.833 | 196 | 573 | 264 | 15352 | 58.15 | pass |
| old-authB | 4 | 694/694 | 11.567 | 256 | 875 | 812 | 33895 | 41.74 | pass |

- A had a 72.5-second gap between recorded storage events with four
  pushes in flight. All four returned 503. The subsequent ref check
  returned 502. The cause of this stall remains unconfirmed.
- In B a process sample during the single-writer stall showed Cellar
  closing a local SQLite replica in a WAL checkpoint at `fsync`.
  Crab Server exited with fenced status 75. One push returned 503.
  ForgeMark continued against the unavailable endpoint. The four-writer
  window recorded 702,931 failed attempts and no storage receives.
  The ref check returned 502. Neither failed run reached restart verification.

## Repeated pairs C and F and local controls

C ran the update first. F reversed the order. All 1,534 timed pushes
on the update succeeded in these pairs. One storage 5xx in F is counted.
Every completed run matched all six advertised branch tips in a fresh
mirror and passed strict fsck. Crab restarted before the clone.

| Server | Writers | Seconds | OK | Pushes/s | Grouped/receives | Requests | Req/receive |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Updated | 1 | 120 | 537 | 4.475 | 0/621 | 32,857 | 52.9 |
| 6c7ba68 | 1 | 120 | 285 | 2.375 | 0/359 | 20,970 | 58.4 |
| Git 2.50.1 | 1 | 60 | 435 | 7.250 | – | – | – |
| Enroute 0.4.2 | 1 | 60 | 790 | 13.167 | – | – | – |
| Updated | 4 | 120 | 997 | 8.308 | 1279/1292 | 43,837 | 33.9 |
| 6c7ba68 | 4 | 120 | 936 | 7.800 | 1113/1123 | 48,463 | 43.2 |
| Git 2.50.1 | 4 | 60 | 1531 | 25.517 | – | – | – |
| Enroute 0.4.2 | 4 | 60 | 657 | 10.950 | – | – | – |

| Run | Writers | OK | Pushes/s | p50 ms | p95 ms | Grouped/receives | Req/receive | PUT ms | Load |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| new-authC | 1 | 259 | 4.317 | 159 | 653 | 0/301 | 53.2 | 5 | 3.1 |
| new-authC | 4 | 588 | 9.800 | 196 | 539 | 752/756 | 33.4 | 6 | 3.1 |
| old-authC | 1 | 179 | 2.983 | 215 | 1046 | 0/221 | 58.6 | 7 | 4.9 |
| old-authC | 4 | 551 | 9.183 | 298 | 1279 | 667/673 | 42.5 | 10 | 4.9 |
| old-authF | 1 | 106 | 1.767 | 389 | 1345 | 0/138 | 58.2 | 12 | 7.6 |
| old-authF | 4 | 385 | 6.417 | 321 | 1748 | 446/450 | 44.2 | 8 | 7.6 |
| new-authF | 1 | 278 | 4.633 | 187 | 474 | 0/320 | 52.7 | 6 | 5.7 |
| new-authF | 4 | 409 | 6.817 | 351 | 1060 | 527/536 | 34.7 | 15 | 5.7 |
| git-authA | 1 | 435 | 7.250 | 104 | 326 | – | – | – | 11.6 |
| git-authA | 4 | 1531 | 25.517 | 114 | 383 | – | – | – | 11.6 |
| enroute-authA | 1 | 790 | 13.167 | 47 | 210 | – | – | – | 5.8 |
| enroute-authA | 4 | 657 | 10.950 | 226 | 994 | – | – | – | 5.8 |

Load is the Mac's one-minute load average at launch. PUT ms is mean
storage proxy time. Percentiles belong to individual runs. The updated
four-writer p95 improved in both repeats. Median latency increased in F.
Both controls used local disk. Crab used a private repository, Cellar
0.2.6 and a counted S3 proxy to Linux RustFS. Durability and authentication
differ between targets.

## Request accounting for C and F

Active counts include discovery, warmup, retries, conditional failures
and background work. With idle adds 20 seconds per level. The PUT and
412 columns include idle. Seeding and post-run verification are separate.

| Crab | Writers | Receives | Active | With idle | PUTs | Plan lock PUTs | Ref lock PUTs | 412s |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Updated | 1 | 621 | 52.91 | 53.14 | 15.64 | 0.01 | 0.10 | 0.00 |
| 6c7ba68 | 1 | 359 | 58.41 | 59.52 | 16.07 | 0.01 | 0.17 | 0.01 |
| Updated | 4 | 1292 | 33.93 | 34.15 | 7.34 | 0.01 | 0.14 | 0.02 |
| 6c7ba68 | 4 | 1123 | 43.15 | 43.30 | 7.43 | 0.01 | 0.18 | 0.01 |

| Crab | Writers | Auth | Accounts | Refs | Root | Transactions | Plans | Pins | GC | Cellar |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Updated | 1 | 8.51 | 2.10 | 7.27 | 4.15 | 5.79 | 3.00 | 2.04 | 2.32 | 4.68 |
| 6c7ba68 | 1 | 8.89 | 2.17 | 7.43 | 4.24 | 9.60 | 3.01 | 2.08 | 2.55 | 4.96 |
| Updated | 4 | 4.13 | 1.02 | 7.55 | 2.69 | 3.49 | 3.01 | 0.54 | 0.69 | 1.42 |
| 6c7ba68 | 4 | 8.27 | 2.05 | 7.62 | 2.75 | 6.71 | 3.01 | 0.54 | 0.72 | 1.43 |

The path columns are disjoint subsets of traffic including idle. Overlapping
requests for one token can share a live authority lookup. Enrollment closes
before the first read. Each request checks its own secret and expiry.
One writer rarely shares reads. The owner can reuse a confirmed batch
record for discovery and predecessor validation, while fetching the current
ref and conditional token from storage. Cold readers still verify durable
records. The plan checks run concurrently and still cost two reads.

| Crab | Writers | GET | RANGE | HEAD | LIST | PUT | POST | DELETE | KiB in | KiB out |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Updated | 1 | 26.0 | 3.6 | 0.1 | 5.5 | 15.6 | 2.0 | 0.0 | 93.7 | 236.7 |
| 6c7ba68 | 1 | 30.3 | 4.2 | 0.2 | 5.8 | 15.9 | 2.0 | 0.0 | 93.8 | 230.9 |
| Updated | 4 | 17.6 | 5.3 | 0.1 | 3.2 | 7.3 | 0.5 | 0.0 | 84.0 | 780.3 |
| 6c7ba68 | 4 | 26.0 | 5.8 | 0.1 | 3.4 | 7.4 | 0.5 | 0.0 | 77.6 | 739.2 |

The verb table covers active traffic. RANGE counts separately from GET.
Multi-key deletes use POST. In and out are request and response bodies
at RustFS. Fewer calls did not reduce response bytes in these repeats.
The storage layout and retention rules are unchanged. Larger histories,
ref inventories and checkpoints can raise byte and pagination costs.
Neither optimization adds polling or durable objects.

| Crab | Receives | Ungrouped | Pairs | Triples | Fours | Grouped | Share | Mean size |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Updated | 1292 | 13 | 0 | 5 | 316 | 1279 | 99.0% | 3.87 |
| 6c7ba68 | 1123 | 10 | 5 | 5 | 272 | 1113 | 99.1% | 3.85 |

| Crab | Writers | Transfer | Policy | LFS lock | Pins | Txn | Cellar | Plan lock | Ref lock | Rest | Active | With tail |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Updated | 1 | 1.00 | 2.00 | 2.00 | 2.01 | 3.00 | 2.16 | 0.01 | 0.10 | 3.33 | 15.61 | 15.64 |
| 6c7ba68 | 1 | 1.01 | 2.00 | 2.00 | 2.01 | 3.00 | 2.27 | 0.01 | 0.17 | 3.44 | 15.91 | 16.07 |
| Updated | 4 | 1.00 | 0.52 | 0.52 | 0.52 | 0.78 | 0.61 | 0.01 | 0.14 | 3.21 | 7.30 | 7.34 |
| 6c7ba68 | 4 | 1.00 | 0.52 | 0.52 | 0.52 | 0.78 | 0.63 | 0.01 | 0.18 | 3.24 | 7.41 | 7.43 |

The write breakdown uses active requests except the last column. Each
receive still pays for transfer admission and typically a leaf, intent
and conditional ref update. The group shares policy, LFS, GC and commit
work. Reaching fewer than four total calls would require changing the
durable layout and coordination across clients. Removing duplicate reads
alone cannot reach that budget.

## Simultaneous single-writer check

D and E ran one process per build concurrently with separate repositories,
proxies and RustFS containers sharing the VM. E reversed launch order.
Both builds passed all pushes and verified two tips after restart. E
recorded one storage 5xx per build. These runs are outside the sequential
totals. Requests including idle fell from 60.87 to 56.62 per receive.
Throughput was slightly lower at 1.78 versus 1.82 pushes/s.

| Run | Writers | OK | Pushes/s | p50 ms | p95 ms | Grouped/receives | Req/receive | PUT ms | Load |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| old-authD | 1 | 140 | 2.333 | 289 | 944 | 0/169 | 59.6 | 13 | 4.4 |
| new-authD | 1 | 136 | 2.267 | 317 | 910 | 0/182 | 54.5 | 11 | 4.4 |
| new-authE | 1 | 78 | 1.300 | 351 | 3730 | 0/121 | 56.9 | 26 | 5.8 |
| old-authE | 1 | 78 | 1.300 | 360 | 3518 | 0/121 | 61.4 | 23 | 5.8 |

## Reproduce

Use the [fixture and pinned tools](forgemark-managed-branch-grant-rustfs.md#reproduce).
Build `6c7ba685e90` and `9ea1d4c3a2c` through main `77ee435ba40`.
Set `BIN` to each release directory. Use a fresh Linux RustFS volume per
run on a four-vCPU, 4 GiB VM. From the repository root run the following.

```sh
cargo build --release --locked -p crab-server -p crab-cli --bin crab --bin crab-server
python3 -B crab/scripts/e2e/benchmark_forgemark.py --targets crab --bin "$BIN" --writers 1 4 --seconds 60 --warmup 10 --settle-seconds 20
python3 -B crab/scripts/e2e/benchmark_forgemark.py --targets git enroute --writers 1 4 --seconds 60 --warmup 10
python3 -B crab/scripts/e2e/run_serverless_git_rustfs.py target/release/crab target/release/crab-server --interop
```

Each ForgeMark writer pushes one random 1 KiB file per commit to its own
branch over loopback HTTPS. Only disposable branches allow the 128-commit
reset. The separate RustFS recovery test passed for Git, native Xet and
LFS through standalone and managed access. Concurrent large files, cloud
storage and recovery of the two interrupted workloads remain unverified.
