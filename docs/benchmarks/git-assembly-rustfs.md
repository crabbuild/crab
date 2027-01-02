# Crab Server peer Git assembly on RustFS

**Keep pack generation local by default.** Across both comparisons,
delegating a distinct pack increased owner CPU versus local generation. The
[M3 gate](../architecture/crab-server-git-hosting-plan.md#m34-verify-before-releasing-bytes)
requires at least 25% less CPU per successful fetch including verification
and at most 10% higher p95 for both first pack byte and completion.

## Owner CPU after batching peer reads

On 2027-01-01 we compared the same local binary, the previous peer build
(`5a437388ee9`) and [the revised verifier](../../crates/crab-git/src/incoming_pack/mod.rs)
(Rust sources at `6b51e85fa78`) on the workload below. All three releases
used the same embedded UI.
Subsequent rebases changed only the website and embedded UI sources.
[Individual trials](git-assembly-owner-cpu-rustfs.csv) include build order,
warm repeats and the separate forwarded follow-up.

**Owner CPU fell in 11 of 12 comparisons with the previous peer build.**
The reduction on distinct selections was 15.9% direct and 15.0% forwarded.
The revised peer still used 2.12 times local CPU on direct requests and
2.04 times local on forwarded requests. The latency gate also failed.

| Route | Build | Owner CPU ms/fetch | Fetches/s | First pack byte p95 ms | Completion p95 ms |
| --- | --- | ---: | ---: | ---: | ---: |
| Direct | Local | 26.44 | 50.86 | 20.53 | 70.13 |
| Direct | Previous peer | 66.60 | 9.48 | 1,105.01 | 1,110.22 |
| Direct | Revised peer | 55.99 | 11.17 | 1,115.55 | 1,119.89 |
| Forwarded | Local | 29.47 | 52.33 | 22.59 | 73.79 |
| Forwarded | Previous peer | 70.87 | 12.63 | 984.53 | 998.83 |
| Forwarded | Revised peer | 60.23 | 4.61 | 4,273.50 | 4,288.41 |

The six rounds covered every build order per route. Each row pools 120
distinct selections. Warm repeats required zero producers. Their owner
CPU changed from 11.17 to 11.14 ms direct and 14.35 to 14.55 ms forwarded.
Two previous-build setups for the fourth direct round failed before timing,
one during the seed push and one when the probe ran locally. Fresh isolated
deployments completed that round. No timed sample was discarded.

### Forwarded latency remains unresolved

One revised deployment took nearly 15 seconds for five four-client bursts.
The largest two took about five seconds each. The slowdown remains in the
table. A separate six-pair untraced repeat alternating the two peer builds
reduced CPU in every pair, from 65.32 to 56.70 ms on average. Throughput
rose from 27.59 to 30.73 fetches/s and completion p95 fell from 186.81 to
142.93 ms. Those runs did not explain or reproduce the long tail.

Four additional paired traces measured 80 distinct selections per build.
Median transfer time changed from 30.84 to 30.41 ms and median verification
from 36.13 to 33.88 ms. These are elapsed intervals. The CPU measurements
above cover the whole owner process, including verification and delivery.
The traces cannot attribute the CPU savings to a single stage.

All 1,440 timed fetches in the three-build comparison and 480 in the
forwarded repeat passed the integrity checks below. All 720 eligible cold
peer fetches completed remotely with no refusal or local rebuild. For the
next trial, capture disk wait and the time of each fresh checkpoint along
with verification and transfer on an isolated host.

## Earlier release comparison

Measured on 2027-01-01 at `2de3f46467e`. [Results per pair](git-assembly-rustfs.csv).
Each cell compares local → peer over 100 timed fetches per build.
Cold means a different selection on the same snapshot. Warm repeats the
selection immediately. Object caches can be warm in either case.

| Route | Selection | Owner CPU ms/fetch | Fetches/s | First pack byte p95 ms | Completion p95 ms |
| --- | --- | ---: | ---: | ---: | ---: |
| Direct | Cold | 25.04 → 60.50 | 69.74 → 25.43 | 16.58 → 273.84 | 52.63 → 281.54 |
| Direct | Warm | 10.43 → 10.65 | 188.80 → 190.14 | 2.58 → 3.79 | 22.54 → 21.88 |
| Forwarded | Cold | 27.46 → 63.20 | 79.03 → 15.62 | 19.56 → 712.17 | 69.22 → 721.46 |
| Forwarded | Warm | 13.23 → 13.74 | 140.44 → 140.00 | 3.88 → 4.82 | 29.54 → 29.23 |

Earlier peer measurements at `f8fbde80584` reached 1.54 direct and 1.52
forwarded cold fetches/s at 86.62 and 90.13 ms of owner CPU per fetch.
The local baseline also changed between runs. Use the paired results above
for rollout. The shared Mac showed substantial tail variation. Forwarded
cold peer completion p95 ranged from 126 to 981 ms across deployments.

## Where time went

Separate direct traces compare `f8fbde80584` with timing probes against
`2de3f46467e`. Each column is a single deployment. The first fetch
established the base and the owner. The next 20 selections ran in five
bursts of four. All 20 reused a live worker claim on the new build.

| Mean wall time in ms | Earlier peer | Revised peer |
| --- | ---: | ---: |
| Snapshot retention | 148.47 | 3.94 |
| Dispatch to response headers | 175.55 | 29.27 |
| Worker adoption or reuse within dispatch | 144.00 | <0.001 |
| Pack generation within dispatch | 28.08 | 26.46 |
| Transfer, private staging and response digest | 102.92 | 50.24 |
| Owner pack verification | 148.56 | 29.98 |
| Request to completion | 667.23 | 126.16 |

The revised first fetch still spent 35.03 ms on retention and 28.13 ms
on worker adoption. Only a live claim for the exact snapshot can skip
registration. The owner still checks the GC barriers and current view,
then verifies the staged file before releasing any pack bytes.

Five separate forwarded traces with 100 distinct selections measured p95
of 4.27 ms for retention, 109.55 ms for dispatch, 87.03 ms for transfer
and 125.38 ms for verification. These intervals belong to different
requests. Completion p95 was 275.29 ms. The traced runs did not reproduce
the largest untraced delays. Use
[`--trace-fetch`](../architecture/crab-server-git-hosting-plan.md#profile-peer-assembly)
to inspect these phases in ForgeMark.

## Measurement and integrity

- One shared M2 Max with 12 cores and 32 GiB, RustFS 1.1.0, Git 2.50.1
  and Rust 1.100.1. Two native Cellule nodes per isolated Bucket deployment.
  Compare locked release builds with and without `git-assembly-qualification`.
- A local diagnostic driver used the [hosted fixture](../../scripts/e2e/hosted_git.py)
  with authenticated Git v2 over loopback HTTP, mutual TLS between peers
  and tracing off. Five pairs per route alternated build order. A base
  fetch identified the owner. Requests then targeted that node or its peer.
- Each of 20 tips shared a tree of 100 deterministic 102,400-byte blobs.
  Each pack held 103 objects in about 10.25 MB. Rates use total successes
  divided by summed burst wall time. CPU uses owner process user and system
  time over each burst. Nearest-rank latencies start at the upload-pack POST
  and end at the first channel-1 pack byte or response completion. Client
  indexing and ingress TLS are outside the timed interval.
- All 800 responses passed. All 200 cold peer requests completed remotely
  with zero refusals or local rebuilds. Repeats generated zero packs.
  Distinct packs passed `git index-pack --strict` and exact comparison with
  `git rev-list --objects`. Repeats matched SHA-256. Mirror clones passed
  strict fsck and matched branch refs and symbolic HEAD.

The full response still crosses the owner and undergoes complete verification.
The next experiment should compare selections with expensive delta generation
against these mostly reusable compressed entries. Keep the same integrity,
authorization and latency gates and report both workloads.
