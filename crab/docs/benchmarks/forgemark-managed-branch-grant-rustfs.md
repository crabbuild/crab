# Managed Git push costs with branch lease handoff

[Raw counters](forgemark-managed-branch-grant-rustfs.json) · [Earlier 49.25-call study](forgemark-managed-pin-transfer-rustfs.md) · [Commit and recovery protocol](../../../crates/crab-server/DESIGN.md#group-independent-git-pushes)

**Four writers averaged 42.79 storage calls per receive, down from 49.94
on the previous PR head.** Including idle cleanup, the total fell from
50.49 to 43.34 and PUTs from 11.52 to 7.50. Plan and ref lease PUTs
together fell from 4.00 to 0.29. All three pairs used fewer calls.
The five-call target remains open. Credential and account paths alone
averaged 10.37 calls.

Four-writer throughput rose from 4.26 to 7.20 pushes/s across all three
pairs. Pair B ran slower on the update. The four-writer p95 improved
in all three pairs. Git and Enroute remained faster.

**One writer regressed in the sequential runs**, from 2.11 to 1.62
pushes/s. Mean PUT service time rose from 10 to 17 ms. The updated
build spent 280 ms per receive in aggregate PUT time despite fewer
writes, up from 210 ms. Service times can overlap. These runs do
not establish a causal throughput improvement or regression.

## Release comparison

| Server | Writers | Seconds | OK | Pushes/s | Grouped/receives | Requests | Req/receive |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| bc04403 | 1 | 180 | 380 | 2.111 | 0/453 | 28,434 | 62.8 |
| Updated | 1 | 180 | 291 | 1.617 | 0/330 | 19,942 | 60.4 |
| Git 2.50.1 | 1 | 60 | 396 | 6.600 | – | – | – |
| Enroute 0.4.2 | 1 | 60 | 1411 | 23.517 | – | – | – |
| bc04403 | 4 | 180 | 767 | 4.261 | 903/916 | 45,746 | 49.9 |
| Updated | 4 | 180 | 1296 | 7.200 | 1539/1552 | 66,417 | 42.8 |
| Git 2.50.1 | 4 | 60 | 1479 | 24.650 | – | – | – |
| Enroute 0.4.2 | 4 | 60 | 2412 | 40.200 | – | – | – |

ForgeMark pushed a random 1 KiB file over smart HTTP through loopback HTTPS.
Each writer used its own branch in one repository. Only the disposable
load branches allow ForgeMark's history reset every 128 commits.
Rates use successful timed pushes over 60 seconds per level after ten
seconds of warmup. Git CGI and Enroute dev used local disk. Crab used a
private repository, Cellar 0.2.6 and a counted S3 proxy in front of Linux
RustFS. These targets have different authentication and durability costs.

| Run | Writers | OK | Pushes/s | p50 ms | p95 ms | Grouped/receives | Req/receive | PUT ms | Load |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| old-grantA | 1 | 46 | 0.767 | 1104 | 2593 | 0/53 | 69.6 | 27 | 35.2 |
| old-grantA | 4 | 168 | 2.800 | 1260 | 2383 | 178/182 | 51.3 | 32 | 35.2 |
| new-grantA | 1 | 59 | 0.983 | 827 | 2399 | 0/66 | 62.9 | 34 | 22.2 |
| new-grantA | 4 | 236 | 3.933 | 842 | 1870 | 275/279 | 45.4 | 24 | 22.2 |
| new-grantB | 1 | 64 | 1.067 | 715 | 2339 | 0/81 | 61.7 | 16 | 20.2 |
| new-grantB | 4 | 276 | 4.600 | 717 | 1883 | 298/302 | 43.8 | 27 | 20.2 |
| old-grantB | 1 | 100 | 1.667 | 445 | 1206 | 0/105 | 64.4 | 13 | 25.3 |
| old-grantB | 4 | 291 | 4.850 | 485 | 2898 | 324/328 | 49.2 | 12 | 25.3 |
| git-grantA | 1 | 396 | 6.600 | 130 | 308 | – | – | – | 11.6 |
| git-grantA | 4 | 1479 | 24.650 | 136 | 312 | – | – | – | 11.6 |
| enroute-grantA | 1 | 1411 | 23.517 | 28 | 122 | – | – | – | 8.6 |
| enroute-grantA | 4 | 2412 | 40.200 | 77 | 200 | – | – | – | 8.6 |
| new-grantC | 1 | 168 | 2.800 | 264 | 652 | 0/183 | 59.0 | 11 | 4.4 |
| new-grantC | 4 | 784 | 13.067 | 208 | 667 | 966/971 | 41.7 | 7 | 4.4 |
| old-grantC | 1 | 234 | 3.900 | 228 | 494 | 0/295 | 60.9 | 6 | 16.0 |
| old-grantC | 4 | 308 | 5.133 | 609 | 1684 | 401/406 | 49.9 | 15 | 16.0 |

Load is the Mac's one-minute load average at launch. A ran the previous
PR first. B reversed the order. C repeated B after both controls because
the first two pairs disagreed on throughput. The first baseline overlapped
the end of focused tests. Other builds shared the Mac throughout.
PUT ms is mean service time at the storage proxy. Latency percentiles
belong to individual runs. All attempts are included.

## Single-writer check under simultaneous load

D and E launched one process for each release at the same time, with
separate repositories, servers, proxy counters and RustFS containers
sharing the VM. E reversed launch order. A concurrent build also used
the host. Each run verified two branches after restart. These pairs
share disk contention and are excluded from the sequential totals.

| Run | Writers | OK | Pushes/s | p50 ms | p95 ms | Grouped/receives | Req/receive | PUT ms | Load |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| old-grantD | 1 | 147 | 2.450 | 215 | 1207 | 0/187 | 62.2 | 18 | 12.4 |
| new-grantD | 1 | 160 | 2.667 | 192 | 1022 | 0/206 | 57.9 | 19 | 12.4 |
| new-grantE | 1 | 202 | 3.367 | 246 | 612 | 0/255 | 57.2 | 9 | 6.5 |
| old-grantE | 1 | 175 | 2.917 | 277 | 698 | 0/222 | 61.2 | 9 | 6.5 |

The sequential slowdown did not repeat. Over 120 seconds per build,
the update completed 362 pushes versus 322, or 3.02 versus 2.68 pushes/s.
Both pairs improved p50 and p95. Mean storage PUT times were within
one millisecond in each pair. Including idle, requests fell from 62.63
to 58.38 per receive and PUTs from 19.91 to 15.91.

## Sequential cost per receive

The denominator is HTTP 200 receive-pack responses including warmup.
The numerator includes discovery, retries, range reads, background work
and cleanup in that interval. With idle adds another 20 seconds per level.
The last four columns include idle work. HTTP 412s are already counted.

| Crab | Writers | Receives | Active | With idle | PUTs | Plan lock PUTs | Ref lock PUTs | 412s |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| bc04403 | 1 | 453 | 62.77 | 63.39 | 20.12 | 2.00 | 2.00 | 0.01 |
| Updated | 1 | 330 | 60.43 | 61.09 | 16.73 | 0.02 | 0.32 | 0.02 |
| bc04403 | 4 | 916 | 49.94 | 50.49 | 11.52 | 2.00 | 2.00 | 0.01 |
| Updated | 4 | 1552 | 42.79 | 43.34 | 7.50 | 0.02 | 0.27 | 0.01 |

Each branch creation still takes a plan lock. A normal move on an eligible
existing branch checks both replay records under its exclusive ref grant.
A cold or expired grant needs a storage claim. The server retains at most
256 idle leases and writes no retention record. A hot handoff reuses that
claim. The final release remains conditional.

| Crab | Writers | GET | RANGE | HEAD | LIST | PUT | POST | DELETE | KiB in | KiB out |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| bc04403 | 1 | 30.8 | 3.8 | 0.2 | 6.0 | 20.0 | 2.0 | 0.0 | 87.4 | 207.9 |
| Updated | 1 | 31.0 | 4.1 | 0.3 | 6.3 | 16.6 | 2.0 | 0.0 | 86.5 | 202.0 |
| bc04403 | 4 | 26.8 | 6.3 | 0.1 | 4.7 | 11.4 | 0.5 | 0.0 | 67.6 | 557.2 |
| Updated | 4 | 25.8 | 5.6 | 0.1 | 3.4 | 7.5 | 0.5 | 0.0 | 72.8 | 727.6 |

The verb and byte table covers active traffic. In and out are request
and response bodies at RustFS. RANGE counts separately from GET. Multi-key
deletes use POST. Retained Git, Xet and LFS data follow the same storage
layout. Omitted plan locks avoid accumulating a tombstone per eligible plan.
Larger histories and checkpoint timing can change response sizes.

### Selected path totals including idle

| Crab | Writers | Auth | Accounts | Refs | Root | Transactions | Plans | Pins | GC | Cellar |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| bc04403 | 1 | 9.07 | 2.21 | 7.50 | 4.27 | 9.55 | 3.01 | 2.08 | 2.71 | 5.09 |
| Updated | 1 | 9.38 | 2.26 | 7.68 | 4.36 | 9.31 | 3.01 | 2.11 | 3.02 | 5.24 |
| bc04403 | 4 | 8.52 | 2.10 | 8.44 | 3.39 | 7.06 | 3.01 | 0.56 | 0.89 | 1.61 |
| Updated | 4 | 8.31 | 2.06 | 7.52 | 2.77 | 6.62 | 3.01 | 0.54 | 0.75 | 1.43 |

Each column counts one disjoint class of calls. Plans covers durable
intents and receipts, distinct from plan leases. Auth and Accounts include
credential and suspension checks. The benchmark measures all callers of
these paths and includes background work.

| Crab | Receives | Ungrouped | Pairs | Triples | Fours | Grouped | Share | Mean size |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| bc04403 | 916 | 13 | 4 | 1 | 223 | 903 | 98.6% | 3.80 |
| Updated | 1552 | 13 | 0 | 5 | 381 | 1539 | 99.2% | 3.89 |

Further batching has limited room in this workload. Even an entire group
needs one leaf, intent and conditional ref update per member, plus shared
commit evidence, GC pins, policy fencing and Cellar persistence. Reaching
four total requests would require changing both credential verification
and the publication layout. Any such change must preserve prompt revocation,
standalone reads, replay and cold recovery.

## Reproduce

Use the [pinned tools](forgemark-group-release-rustfs.md#reproduce) and
[Linux fixture](forgemark-managed-pin-transfer-rustfs.md#reproduce) with
a fresh RustFS volume per run. Both release builds used main through
`1e78ada97dd`. The previous build was `bc044037be7`. The updated build
was `0965f98efaf` before rebasing onto `77ee435ba40`. To reconstruct it
from the rebased PR, cherry-pick the branch grant change onto the previous
build. Use the same updated harness for both. From the repository root,
set `BIN` to the release directory of the build under test.

```sh
cargo build --release --locked -p crab-server -p crab-cli --bin crab --bin crab-server
python3 -B crab/scripts/e2e/benchmark_forgemark.py --targets crab --bin "$BIN" --writers 1 4 --seconds 60 --warmup 10 --settle-seconds 20
python3 -B crab/scripts/e2e/benchmark_forgemark.py --targets git enroute --writers 1 4 --seconds 60 --warmup 10
python3 -B crab/scripts/e2e/run_serverless_git_rustfs.py target/release/crab target/release/crab-server --interop
```

All 1,587 timed pushes on the updated build succeeded in A through C.
After a restart each Crab run verified all six tips and a mirror with
strict fsck. Both controls passed their tip and integrity checks. Direct
and managed Git, native Xet and LFS recovery passed separately. The
push workload exercises Git objects. Large-file concurrency, a production
cloud backend and a crash during a live batch remain unmeasured.
