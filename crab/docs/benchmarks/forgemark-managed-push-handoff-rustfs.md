# Managed Git push batching and transfer handoff

[Raw measurements](forgemark-managed-push-handoff-rustfs.json) · [Previous comparison](forgemark-managed-idle-rustfs.md) · [Publication design](../../../crates/crab-server/DESIGN.md#group-independent-git-pushes)

**Four-writer throughput was effectively flat across all attempts.**
Successful pushes rose from 0.750 to 0.758 per second, with two timed
failures on the updated build. Participation rose from 71.6% to 94.1%.
Active PUTs fell 17.5% and total active requests fell 2.9%. Single-writer
throughput rose 24.8% overall but fell in two of four pairs.

**The target of fewer than five storage requests per push remains open.**
The previous study measured 82.1 active calls per four-writer receive.
Rerunning that same release produced 73.58. The updated build used 71.48,
or 75.74 including another 40 seconds of traffic. The shared host saw
large changes in storage latency. Comparing against the older 82.1
alone overstates the effect of the code change.

## All attempts

Each Crab build ran four sweeps on the shared Mac. D, E and F were
scheduled first. G repeated D after errors. The table includes every
timed attempt in all four sweeps. Each rate divides successful pushes
by total timed seconds. Costs divide observed calls by HTTP 200
receive-pack responses, including warmup. An HTTP 200 can carry a Git
rejection. A failed push can incur costs with no corresponding response.

| Build | Writers | OK/tries | Pushes/s | Grouped | PUT | PUT + tail | Calls | Calls + tail |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 76e6c41 | 1 | 101/101 | 0.281 | 0/114 | 29.63 | 31.50 | 105.83 | 115.77 |
| Updated | 1 | 126/126 | 0.350 | 0/152 | 26.57 | 27.97 | 95.57 | 103.71 |
| 76e6c41 | 4 | 270/270 | 0.750 | 222/310 | 17.91 | 18.71 | 73.58 | 78.77 |
| Updated | 4 | 273/275 | 0.758 | 288/306 | 14.78 | 15.49 | 71.48 | 75.74 |

In D, the updated server completed four of six timed four-writer pushes.
The HTTP proxy saw three 429s including warmup. Object-store p95 rose
to 956 ms. Mean PUT time was 711 ms versus 122 ms on the baseline.
The six branch tips verified after restart. The counters cannot attribute
each failure to a particular admission or publication deadline.

## Matched successful sweeps

E, F and G had no timed failures on either build. Each updated four-writer
run was faster, with a lower p50 and p95. Combined throughput rose 64.0%.
Active PUTs fell from 18.77 to 13.98 and calls from 75.84 to 67.56.
This subset excludes both sides of D. It describes performance when the
service stayed available. The all-attempt comparison above is the better
measure of the remaining regression risk.

Mean PUT latency fell from 221 to 202 ms in this subset. In E the updated
build was faster even with slower PUTs. In F and G the storage speedup
also helped. Response bytes increased from 144.9 to 239.3 KiB per
four-writer receive and range reads increased. A faster run accumulated
more history in the same time. Larger repositories need separate testing.

The following cost and grouping tables cover E, F and G. The controls
ran once after F. Their four-writer medians were 110 ms for Git and
355 ms for Enroute. The updated Crab medians were 4,418, 3,324 and
3,017 ms.

| Server | Writers | Seconds | OK | Pushes/s | Grouped/receives | Requests | Req/receive |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 76e6c41 | 1 | 270 | 51 | 0.189 | 0/60 | 7,121 | 118.7 |
| Updated | 1 | 270 | 84 | 0.311 | 0/96 | 9,581 | 99.8 |
| Git 2.50.1 | 1 | 90 | 527 | 5.856 | – | – | – |
| Enroute 0.4.2 | 1 | 90 | 1019 | 11.322 | – | – | – |
| 76e6c41 | 4 | 270 | 164 | 0.607 | 132/185 | 14,030 | 75.8 |
| Updated | 4 | 270 | 269 | 0.996 | 286/298 | 20,134 | 67.6 |
| Git 2.50.1 | 4 | 90 | 2543 | 28.256 | – | – | – |
| Enroute 0.4.2 | 4 | 90 | 805 | 8.944 | – | – | – |

ForgeMark used loopback HTTPS, one random 1 KiB file per commit and one
branch per writer. Git used CGI and Enroute ran in single-node dev mode.
Both used local disk. Crab used a private repository, authentication,
policy, Cellar 0.2.6 and proxied RustFS. These configurations provide
different authorization and durability guarantees.

## What changed

Each row below counts four-writer receive-pack responses, including branch
creation during warmup. Pairs, triples and fours count accepted Cell
decisions. The mean counts each ungrouped receive as one publication.

| Crab | Receives | Ungrouped | Pairs | Triples | Fours | Grouped | Share | Mean size |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 76e6c41 | 185 | 53 | 0 | 44 | 0 | 132 | 71.4% | 1.91 |
| Updated | 298 | 12 | 0 | 2 | 70 | 286 | 96.0% | 3.55 |

In an initial trace, writers were still acquiring plan and ref leases
when the leader took its last queue snapshot. Registering after ref
capture missed them. Both builds formed five triples and no fours in C.
The updated [queue](../../../crates/crab-server/src/git/receive/batch.rs)
tracks candidates after admission, before the plan claim. Only validated
ref holders can join. When peers are preparing, the leader waits once,
at most its own preparation time capped at two seconds. A lone writer
adds no delay. Slow or conflicting writers can consume that budget.

A [receive handoff](../../../crates/crab-server/src/transfer_admission.rs)
lets one subsequent transfer reuse a deployment ticket on the same
replica. The slot remains reserved for up to 500 ms of idle time and
never beyond its original renewal deadline while parked. The next
holder releases it. This can make other replicas wait. Every new request
still needs independent authorization.

## PUTs per receive

| Crab | Writers | Transfer | Policy | LFS lock | Pins | Txn | Cellar | Plan lock | Rest | Active | With tail |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 76e6c41 | 1 | 2.00 | 2.00 | 2.00 | 4.00 | 3.00 | 6.13 | 2.00 | 11.55 | 32.68 | 35.67 |
| Updated | 1 | 1.03 | 2.00 | 2.00 | 4.00 | 3.00 | 4.39 | 2.00 | 9.03 | 27.45 | 29.05 |
| 76e6c41 | 4 | 2.00 | 1.05 | 1.05 | 1.33 | 1.57 | 2.51 | 2.00 | 7.26 | 18.77 | 19.79 |
| Updated | 4 | 1.02 | 0.56 | 0.56 | 1.05 | 0.85 | 1.34 | 2.00 | 6.59 | 13.98 | 14.53 |

The first seven categories cover transfer admission, policy and LFS
leases, GC pins, transaction records and markers, Cellar, and plan
leases. Remaining PUTs include per-ref leases, ref heads, intents,
immutable uploads and background work. The final column adds 40 seconds
of idle traffic after each level.

**Why five remains out of reach.** On an ordinary existing-branch push
the current [lease protocol](../../../crates/crab-remote/src/publication.rs)
uses two conditional writes each for the plan and ref. The
[group publisher](../../../crates/crab-write/src/capsule_protocol/group.rs)
still writes a separate intent and ref head for every member. Those six
PUTs alone exceed the budget before immutable content, the shared
visibility CAS, marker, GC, Cellar, discovery, authentication or retries.

Reducing that floor requires replacing per-member locks and publication
objects together. A new format would need an ordered batch of ref changes
and replay receipts behind one conditional head update. Standalone readers,
live handoff, recovery and GC would all need to understand that head before
writers could use it. The measured implementation retains the existing
format. Committed refs and contents remain recoverable from storage.

## Active storage traffic

The counting proxy samples from before warmup through 300 ms after
ForgeMark exits. Counts include discovery, background operations, retries,
failed conditionals and cleanup. GET excludes ranges and LIST. POST
includes batch deletes. KiB measure request and response bodies. There
are no new durable objects. Retained bytes were not measured.

| Crab | Writers | GET | RANGE | HEAD | LIST | PUT | POST | DELETE | KiB in | KiB out |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 76e6c41 | 1 | 53.2 | 11.2 | 2.5 | 15.1 | 32.7 | 4.0 | 0.0 | 55.2 | 74.6 |
| Updated | 1 | 43.6 | 11.9 | 1.6 | 11.3 | 27.4 | 4.0 | 0.0 | 62.5 | 86.4 |
| 76e6c41 | 4 | 33.0 | 14.1 | 0.9 | 7.7 | 18.8 | 1.3 | 0.0 | 51.7 | 144.9 |
| Updated | 4 | 29.0 | 16.8 | 0.6 | 6.2 | 14.0 | 1.1 | 0.0 | 50.2 | 239.3 |

Selected paths overlap clock probes, marker writes, terminal receipts
and HTTP 412 counts. Transfer and transaction conflicts are included.

| Crab | Writers | GC | Pins | Transactions | Cellar | Clock | Markers | Terminal | 412 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 76e6c41 | 1 | 8.8 | 4.6 | 10.9 | 12.1 | 2.9 | 1.0 | 0.1 | 0.1 |
| Updated | 1 | 6.4 | 4.4 | 9.8 | 9.1 | 1.9 | 1.0 | 0.0 | 0.1 |
| 76e6c41 | 4 | 2.9 | 1.5 | 7.3 | 5.0 | 1.1 | 0.5 | 0.1 | 0.0 |
| Updated | 4 | 2.1 | 1.2 | 5.3 | 2.7 | 0.7 | 0.3 | 0.0 | 0.0 |

| Crab | Writers | Transfer PUTs | Transfer 412 | Txn 412 | Manifest 412 | Cellar 412 | All 412 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 76e6c41 | 1 | 2.00 | 0.00 | 0.00 | 0.07 | 0.08 | 0.15 |
| Updated | 1 | 1.03 | 0.00 | 0.00 | 0.04 | 0.04 | 0.08 |
| 76e6c41 | 4 | 2.00 | 0.00 | 0.00 | 0.00 | 0.03 | 0.03 |
| Updated | 4 | 1.02 | 0.00 | 0.00 | 0.00 | 0.02 | 0.02 |

Cellar PUTs include transport and application work. LTX is the SQLite
transaction log. All Cellar includes reads.

| Crab | Writers | LTX | Node | Capacity | Wake | Other | Cellar PUTs | All Cellar |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 76e6c41 | 1 | 2.50 | 2.38 | 1.05 | 0.17 | 0.03 | 6.13 | 12.10 |
| Updated | 1 | 2.34 | 1.22 | 0.67 | 0.12 | 0.03 | 4.39 | 9.08 |
| 76e6c41 | 4 | 1.29 | 0.79 | 0.36 | 0.06 | 0.00 | 2.51 | 4.96 |
| Updated | 4 | 0.71 | 0.39 | 0.21 | 0.03 | 0.00 | 1.34 | 2.71 |

## After pushes stop

Counts below sum the extra 40 seconds after each level. All/receive
combines active and idle windows. Later maintenance, restart and mirror
verification are outside the sample.

| Crab | Writers | GET | RANGE | HEAD | LIST | PUT | POST | DELETE | Tail total | All/receive |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 76e6c41 | 1 | 437 | 108 | 42 | 160 | 179 | 0 | 0 | 926 | 134.1 |
| Updated | 1 | 398 | 104 | 38 | 159 | 154 | 0 | 0 | 853 | 108.7 |
| 76e6c41 | 4 | 528 | 291 | 42 | 175 | 189 | 0 | 0 | 1225 | 82.5 |
| Updated | 4 | 477 | 185 | 38 | 174 | 165 | 0 | 0 | 1039 | 71.1 |

## Latency and variation

Service times sum proxy durations per receive. Concurrent requests
overlap. PUT share is the fraction of summed storage time spent on PUTs.

| Crab | Writers | Mean PUT ms | PUT share | GC s | Cellar s | Transactions s | Clock s | PUT s |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 76e6c41 | 1 | 253 | 97.7% | 0.62 | 2.17 | 0.65 | 0.39 | 8.26 |
| Updated | 1 | 162 | 96.5% | 0.31 | 0.96 | 0.47 | 0.20 | 4.44 |
| 76e6c41 | 4 | 221 | 97.9% | 0.18 | 0.67 | 0.30 | 0.11 | 4.15 |
| Updated | 4 | 202 | 96.9% | 0.10 | 0.29 | 0.12 | 0.06 | 2.82 |

Each level includes 15 seconds of warmup and 90 timed seconds.
Percentiles are per run. PUT ms is the mean active PUT service time.

| Run | Writers | OK/tries | Pushes/s | p50 ms | p95 ms | Grouped | PUT | Calls | PUT ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| old-waveD | 1 | 50/50 | 0.556 | 1494 | 3552 | 0/54 | 26.2 | 91.6 | 98 |
| old-waveD | 4 | 106/106 | 1.178 | 2511 | 5230 | 90/125 | 16.6 | 70.2 | 122 |
| new-waveD | 1 | 42/42 | 0.467 | 1102 | 4645 | 0/56 | 25.1 | 88.3 | 102 |
| new-waveD | 4 | 4/6 | 0.044 | 31836 | 56281 | 2/8 | 44.6 | 217.4 | 711 |
| new-waveE | 1 | 23/23 | 0.256 | 3476 | 5534 | 0/26 | 28.5 | 105.0 | 191 |
| new-waveE | 4 | 76/76 | 0.844 | 4418 | 6874 | 84/88 | 14.3 | 66.7 | 222 |
| old-waveE | 1 | 27/27 | 0.300 | 2871 | 4598 | 0/30 | 28.8 | 100.8 | 167 |
| old-waveE | 4 | 67/67 | 0.744 | 4884 | 9116 | 54/75 | 17.9 | 72.4 | 186 |
| old-waveF | 1 | 8/8 | 0.089 | 5797 | 23031 | 0/11 | 41.5 | 159.8 | 430 |
| old-waveF | 4 | 53/53 | 0.589 | 5875 | 7969 | 42/59 | 19.1 | 76.1 | 220 |
| new-waveF | 1 | 21/21 | 0.233 | 3578 | 6603 | 0/26 | 29.4 | 108.1 | 189 |
| new-waveF | 4 | 93/93 | 1.033 | 3324 | 4959 | 95/99 | 14.2 | 67.9 | 195 |
| old-waveG | 1 | 16/16 | 0.178 | 5282 | 6979 | 0/19 | 33.7 | 123.2 | 242 |
| old-waveG | 4 | 44/44 | 0.489 | 6761 | 20403 | 36/51 | 19.7 | 80.6 | 269 |
| new-waveG | 1 | 40/40 | 0.444 | 1958 | 4636 | 0/44 | 25.7 | 91.8 | 124 |
| new-waveG | 4 | 100/100 | 1.111 | 3017 | 6054 | 107/111 | 13.6 | 67.9 | 191 |

## Diagnostics and verification

All eight Crab sweeps and both controls verified the six advertised
branches by mirror and strict fsck. Crab restarted before verification.
The release recovered Git, native Xet and LFS through direct and hosted
access after a rebuild. In a separate two-node test, Git reads recovered
13.68 seconds after killing the owner. Git and Crab transfers then passed.

The [GC test](../../../crates/crab-server/src/server/peer_e2e_tests/fence_requests.rs)
checks one gate read and distinct upload and decision pins, with exact
retirement in each domain. The [admission tests](../../../crates/crab-server/src/transfer_admission_tests.rs)
check that two receives can share one claim and release. All 66 focused
server tests and two benchmark accounting tests passed.

The raw comparison contains E, F, G and the two controls. D is retained
in the diagnostic rows and included in the all-attempt totals above.
The local measurement wrapper also recorded timing and fixed operation
labels from the proxy and counted server warnings. Only numeric metrics
and fixed categories appear in the report.

Earlier development runs appear separately in the raw data. Before the
host restarted, the baseline in A and B returned HTTP 502s. The B load
generator was stopped after the server exited. The intermediate server
failed during repository creation in A and B. C passed on both builds.
The additional four-writer trace used the intermediate build with 12
seconds of warmup and 70 timed seconds. These runs predate the change
to registration before lease claims.

## Reproduce

Use the [pinned tools and build commands](forgemark-group-release-rustfs.md#reproduce).
Set `BIN` to the release directory for the old PR head `76e6c413a0c`
or the updated server at `fb59029903c`. Both used the same [harness](../../scripts/e2e/benchmark_forgemark.py).
Run from the repository root, reversing the order for E. The updated
build included intervening main changes. Subsequent desktop-only rebases
did not change the benchmarked server code.

```sh
python3 -B crab/scripts/e2e/benchmark_forgemark.py --targets crab --bin "$BIN" --writers 1 4 --seconds 90 --warmup 15 --settle-seconds 40
python3 -B crab/scripts/e2e/benchmark_forgemark.py --targets git enroute --writers 1 4 --seconds 90 --warmup 15
python3 -B crab/scripts/e2e/run_serverless_git_rustfs.py target/release/crab target/release/crab-server --interop
python3 -B crab/scripts/e2e/run_serverless_git_rustfs.py target/release/crab target/release/crab-server --failover
```

Keep the full storage root including shared Xet objects and durable Cellar
state for collaboration and pending decisions. Mixed versions, mid-commit
failover under load, same-ref benchmarks, concurrent large-file pushes
and production cloud storage remain unverified.
