# Git push cleanup and single-writer latency

[Raw ForgeMark results](forgemark-push-cleanup-rustfs.json) · [Managed admission](../../../crates/crab-server/DESIGN.md#admit-managed-git-pushes) · [Previous comparison](forgemark-owner-release-rustfs.md)

**One writer completed 22 pushes versus 12 on the previous PR revision.**
Provider requests per receive fell 19.1% from 306.5 to 247.9. With four
writers they fell only 2.1% from 170.5 to 166.9, above the historical
133.8. **Four-writer throughput fell 13.9%.** The sample includes the
last repeat where only 4 of 27 receives shared a decision.

| Writers | Build | Timed seconds | Pushes | Pushes/s | Requests / receives | Requests/receive | Grouped receives |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 83b9e63 | 180 | 12 | 0.067 | 5,211 / 17 | 306.5 | 0 |
| 1 | Updated | 180 | 22 | 0.122 | 6,446 / 26 | 247.9 | 0 |
| 4 | 83b9e63 | 540 | 115 | 0.213 | 24,720 / 145 | 170.5 | 111 |
| 4 | Updated | 540 | 99 | 0.183 | 21,190 / 127 | 166.9 | 78 |

## Investigate the earlier regression

In the previous report, `83b9e63` completed 11 pushes versus 21 on
`7031401` in 60 seconds. Storage p95 rose from 97 to 199 ms.
At 180 seconds storage p95 was similar (166 and 169 ms) and the order
flipped to 38 versus 35 pushes. One writer cannot share a decision.

We reran both revisions. In the two new 90-second single-writer runs,
`83b9e63` completed 6 and 6 pushes against 7 and 4 for `7031401`.
The previous 12.5% aggregate throughput regression did not repeat.
The small samples do not establish a code regression. The proxy measured
PUTs at about 98% of summed provider time. Mean PUT latency also fell
from 291 ms on `83b9e63` to 211 ms on the update. Concurrent calls
overlap, so their durations cannot be added to obtain push latency.

On one writer the old build made 84.2 PUTs per receive and the update
made 70.0. At the old mean latency that reduction accounts for 4.1 of
the 9.7 seconds saved in summed PUT time per receive. The change in
mean PUT latency accounts for the other 5.6 seconds. This arithmetic
includes the effect of fewer background requests per completion and
changes to the mix of PUTs. It cannot isolate the speedup due to code.

### Bound the change independently of host load

| Successful operation | Previous | Updated | Proof |
| --- | ---: | ---: | --- |
| One attempt, two GC domains | 10 requests | 8 requests | [Pin verification](../../../crates/crab-coordination/src/gc_fence/publication_pin.rs) |
| Four attempts sharing the same two GC slots | 40 requests | 14 requests | [Request and expiry test](../../../crates/crab-coordination/src/gc_fence/renewal_tests.rs) |
| Release two unchanged writer slots after all commits | 12 requests | 4 requests | [Mixed outcomes test](../../../crates/crab-remote/src/publication_lease_tests.rs) |
| Extra singleton marker validation and terminal copy | 2 GETs and 2 PUTs | 0 on the push path | [Five-write and replay test](../../../crates/crab-write/src/capsule_protocol/publication_scaling_tests.rs) |

For an eligible existing-branch move with unchanged slot ledgers this
removes 14 requests. Four overlapping writers sharing a pair of claims
save 34 requests across the group. Each still has its own durable pins.
The counts exclude retries and unrelated work. A rejection, cancellation
or missing confirmation preserves ordinary cleanup. A changed ledger
requires a fresh check before release.

The object-store transaction CAS still makes refs visible. The server waits
for the immutable commit marker and ref epoch verification. A singleton
retains its version-one record. Readers can prove the plan from its intent
and marker. A resolver can write a terminal copy later. Repair with a new
activation still requires a durable replacement receipt. Cellar remains
the decision coordinator. No polling or retained Git payload copies were added.

## Compare release builds

ForgeMark pushed one random 1 KiB file per commit over loopback HTTPS,
one branch per writer in a single private repository. The CLI created the
repository and configured credentials. Git smart HTTP carried the pushes.
These are server measurements. Direct object-store CLI pushes were outside
the test.

The following rows are in execution order. Every Crab invocation started
with a fresh repository. Each level in this table ran for 90 seconds
after 15 seconds of warmup. The second pass reversed the build order. Load is the
host one-minute average at invocation start.

| Build | Writers | OK/attempted | Pushes/s | p50 ms | p95 ms | Receives | Requests/receive | Storage p95 ms | Load |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 7031401 | 1 | 7/7 | 0.078 | 6,695.4 | 30,174.6 | 9 | 314.9 | 300.0 | 15.5 |
| 83b9e63 | 1 | 6/6 | 0.067 | 12,124.9 | 22,892.5 | 9 | 297.1 | 401.9 | 8.5 |
| 83b9e63 | 4 | 15/15 | 0.167 | 14,813.9 | 27,107.5 | 20 | 208.0 | 277.6 | 8.5 |
| Updated | 1 | 14/14 | 0.156 | 5,660.9 | 8,139.3 | 17 | 237.8 | 203.8 | 11.5 |
| Updated | 4 | 24/24 | 0.267 | 10,268.4 | 14,958.7 | 31 | 159.4 | 212.2 | 11.5 |
| Updated | 1 | 8/8 | 0.089 | 8,822.7 | 13,500.8 | 9 | 267.0 | 430.6 | 9.7 |
| Updated | 4 | 9/9 | 0.100 | 26,426.1 | 30,699.1 | 14 | 191.7 | 397.0 | 9.7 |
| 83b9e63 | 1 | 6/6 | 0.067 | 10,189.8 | 14,510.9 | 8 | 317.1 | 434.9 | 6.8 |
| 83b9e63 | 4 | 8/8 | 0.089 | 23,499.1 | 30,613.7 | 14 | 206.9 | 518.2 | 6.8 |
| 7031401 | 1 | 4/4 | 0.044 | 14,226.3 | 26,719.2 | 5 | 389.6 | 568.3 | 5.3 |

### Check the historical four-writer result

Each build ran twice for 180 seconds after 25 seconds of warmup,
starting with a fresh repository and no single-writer history. The
second pair reversed the build order. It started at lower load, but
load rose before the second build ran.
The first attempt stopped before measurement because Crab Server or
Caddy exited during startup. The harness could not distinguish which
process exited. The retry used fresh services.

| Build | Writers | OK/attempted | Pushes/s | p50 ms | p95 ms | Receives | Requests/receive | Storage p95 ms | Load |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Updated | 4 | 44/44 | 0.244 | 12,938.8 | 35,687.6 | 55 | 145.4 | 341.0 | 11.0 |
| 83b9e63 | 4 | 46/46 | 0.256 | 11,760.6 | 32,252.1 | 58 | 159.5 | 287.0 | 7.2 |
| 83b9e63 | 4 | 46/46 | 0.256 | 11,088.9 | 26,317.2 | 53 | 158.7 | 321.9 | 3.3 |
| Updated | 4 | 22/22 | 0.122 | 26,734.3 | 30,868.2 | 27 | 206.2 | 343.0 | 11.9 |

The short four-writer runs improved from 23 to 33 pushes, though
median latency rose in the second repeat. The longer runs fell from
92 to 66 pushes. In the first long pair both builds grouped 46 receives.
The update saved 8.8% of requests per receive (159.5 to 145.4) but
completed two fewer pushes. In the reverse pair the baseline grouped
45 of 53 receives and the update grouped 4 of 27. The update used
30% more requests per receive. We have no measurement isolating why
those requests missed the same decision.

### Compare local disk controls

Git used a CGI adapter and Enroute ran in single-node dev mode. Each
level ran for 60 seconds after 10 seconds of warmup. Both controls used
local disk. Crab used authenticated requests, policy and dependency checks,
durable Cellar and RustFS. The shared machine and different durability
guarantees limit cross-server comparisons.

| Server | Writers | OK/attempted | Pushes/s | p50 ms | p95 ms | Load |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Git 2.50.1 | 1 | 627/627 | 10.450 | 84.7 | 159.4 | 9.8 |
| Git 2.50.1 | 4 | 1506/1506 | 25.100 | 147.4 | 249.6 | 9.8 |
| Enroute 0.4.2 | 1 | 1330/1330 | 22.167 | 34.1 | 77.3 | 11.4 |
| Enroute 0.4.2 | 4 | 1663/1663 | 27.717 | 84.9 | 589.5 | 11.4 |

## Count requests and bytes

Divide all proxied RustFS traffic during each level, including warmup,
discovery, retries and background maintenance, by HTTP 200 receive-pack
responses. Git may encode rejection in HTTP 200. Throughput uses only
successful timed pushes per measured second. Fewer completions can
increase the background work attributed to each receive.

Pool request and receive totals separately for each window length.
Range and LIST are separate from GET.
Bytes in and out are relative to RustFS. With four writers in the short
runs, bytes in fell 2.0% and bytes out rose 9.5% per receive. Across
all four-writer windows, bytes in rose 0.4% and bytes out fell 8.0%.
Request savings apply to each qualifying move regardless of payload size.
This test measured only small pushes in new repositories. It gives no
estimate of additional payload traffic for large repositories.

| Build | Window | Writers | GET | Range | HEAD | LIST | PUT | POST | DELETE | Bytes in | Bytes out | Requests/receive |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 7031401 | 2 × 90 s | 1 | 171.4 | 17.6 | 17.5 | 38.6 | 94.4 | 2.1 | 0.0 | 174,277 | 193,498 | 341.6 |
| 83b9e63 | 2 × 90 s | 1 | 154.3 | 17.5 | 14.3 | 34.1 | 84.2 | 2.1 | 0.0 | 173,930 | 198,155 | 306.5 |
| Updated | 2 × 90 s | 1 | 124.4 | 16.3 | 9.6 | 25.5 | 70.0 | 2.1 | 0.0 | 167,538 | 197,179 | 247.9 |
| 83b9e63 | 2 × 90 s | 4 | 104.0 | 19.8 | 7.8 | 19.6 | 54.3 | 2.0 | 0.0 | 141,439 | 225,867 | 207.6 |
| Updated | 2 × 90 s | 4 | 83.8 | 18.1 | 4.7 | 15.6 | 45.0 | 2.1 | 0.0 | 138,604 | 247,426 | 169.4 |
| 83b9e63 | 2 × 180 s | 4 | 77.7 | 16.7 | 6.1 | 13.7 | 42.8 | 2.0 | 0.0 | 121,483 | 235,523 | 159.1 |
| Updated | 2 × 180 s | 4 | 80.8 | 17.3 | 4.8 | 15.8 | 44.6 | 2.0 | 0.0 | 120,024 | 196,676 | 165.4 |

The [proxy](../../scripts/e2e/benchmark_hosted_git.py) retains numeric
counters. Clock probes overlap GC and other categories. Marker and terminal
columns count PUT attempts, including branch creation. GC, Cellar and
clock columns count requests per receive.

| Build | Window | Writers | GC | Cellar | Clock | Marker | Terminal | PUT share of provider time |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 7031401 | 2 × 90 s | 1 | 69.7 | 53.3 | 29.0 | 2.0 | 1.0 | 98.0% |
| 83b9e63 | 2 × 90 s | 1 | 58.4 | 46.6 | 23.8 | 2.0 | 1.0 | 98.0% |
| Updated | 2 × 90 s | 1 | 44.8 | 36.9 | 15.9 | 1.1 | 0.1 | 97.7% |
| 83b9e63 | 2 × 90 s | 4 | 29.9 | 27.2 | 13.1 | 1.0 | 0.4 | 96.2% |
| Updated | 2 × 90 s | 4 | 20.0 | 23.0 | 7.6 | 0.8 | 0.2 | 96.1% |
| 83b9e63 | 2 × 180 s | 4 | 25.0 | 19.3 | 10.8 | 0.6 | 0.2 | 97.3% |
| Updated | 2 × 180 s | 4 | 20.5 | 22.8 | 7.7 | 0.7 | 0.1 | 97.3% |

### Explain the change from 133.8

The earlier four-writer run grouped 186 of 197 receives. Across the
four new windows the previous build grouped 111 of 145 and the update
grouped 78 of 127. Fewer pushes shared work and branch creation made
up a larger fraction of receives. The historical 133.8 included 13.4
Cellar and 8.6 transaction requests per receive. This time the update
needed 22.9 and 14.5, respectively. GC fell from the historical 21.7
to 20.3 and from 26.2 on the fresh baseline.

On the update with four writers, Cellar accounted for 34.6% of summed
provider time and GC accounted for 13.5%. Measure the time writers
spend waiting for their turn and the time spent on durable Cellar
writes separately. This would help distinguish pushes arriving too
far apart to group from delays after the group forms. The proxy
includes background work and cannot isolate either delay.

## Reproduce and verify

Use the [same toolchain and pinned ForgeMark build](forgemark-group-release-rustfs.md#reproduce)
on the shared M2 Max. Set `PRE`, `BASE` and `NEW` to the release binary
directories for `70314018b17`, `83b9e63b4a0` and `c3a6d832256`.
The benchmark binaries predate the rebase onto `1520cfc6c1a`. To reconstruct
the tested update, apply `9a8601130e5` to `83b9e63b4a0` in a scratch
checkout. All PR paths matched after rebase. Run the benchmark harness
from the updated checkout. The release builds completed with
symbol-stripping warnings. The instrumented pilots and short smoke test
are included separately in the raw file.

```sh
bench=crab/scripts/e2e/benchmark_forgemark.py
for target in git enroute; do
  python3 -B "$bench" --targets "$target" --writers 1 4 --seconds 60 --warmup 10
done
for bin in "$PRE" "$BASE" "$NEW" "$NEW" "$BASE" "$PRE"; do
  set -- 1 4
  if [ "$bin" = "$PRE" ]; then set -- 1; fi
  python3 -B "$bench" --targets crab --bin "$bin" --writers "$@" --seconds 90 --warmup 15
done
for bin in "$NEW" "$BASE" "$BASE" "$NEW"; do
  python3 -B "$bench" --targets crab --bin "$bin" --writers 4 --seconds 180 --warmup 25
done
```

Every completed comparison matched the advertised heads against a fresh
mirror and passed `git fsck --strict`. Crab restarted before cloning with
durable Cellar state intact. These runs do not cover loss of Cellar,
same-ref contention, production cloud performance or Xet/LFS migration.
