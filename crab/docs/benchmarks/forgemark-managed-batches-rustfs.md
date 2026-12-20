# Managed Git push batches on RustFS

[Raw ForgeMark runs](forgemark-managed-batches-rustfs.json) · [Publication design](../../../crates/crab-server/DESIGN.md#group-independent-git-pushes) · [Previous comparison](forgemark-push-cleanup-rustfs.md)

**Four writers used 11.6% fewer storage requests per receive and completed
17.6% more pushes. One writer used 1.5% fewer requests and completed 19.4%
fewer pushes.** The update won two of four paired throughput comparisons
with four writers. The final run accounted for the pooled throughput gain.
One writer was slower in all four pairs.

| Server | Writers | Seconds | OK | Pushes/s | Grouped/receives | Requests | Req/receive |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| fdccf9c | 1 | 540 | 67 | 0.124 | 0/80 | 20,158 | 252.0 |
| Updated | 1 | 540 | 54 | 0.100 | 0/64 | 15,892 | 248.3 |
| Git 2.50.1 | 1 | 180 | 1775 | 9.861 | – | – | – |
| Enroute 0.4.2 | 1 | 180 | 3486 | 19.367 | – | – | – |
| fdccf9c | 4 | 540 | 182 | 0.337 | 178/203 | 28,716 | 141.5 |
| Updated | 4 | 540 | 214 | 0.396 | 215/239 | 29,884 | 125.0 |
| Git 2.50.1 | 4 | 180 | 5069 | 28.161 | – | – | – |
| Enroute 0.4.2 | 4 | 180 | 2951 | 16.394 | – | – | – |

Each row pools successful timed pushes over measured seconds. Storage
counts use a different denominator. The [proxy](../../scripts/e2e/benchmark_hosted_git.py)
counts completed RustFS requests during the whole level, including discovery,
warmup, retries, cleanup and overlapping maintenance. The harness samples
300 ms after ForgeMark exits. Later work and restart verification are outside
the sample. A receive is an HTTP 200 response to Git receive-pack and can
include a Git rejection. Grouped receives count members of accepted
multi-push decisions. All comparison windows passed mirror verification.

## What the changes save

- [GC pinning](../../../crates/crab-coordination/src/gc_fence/renewal_tests.rs)
  for four writers on the same two slots now takes 8 calls, down from 14.
  Two pin PUTs, four ownership GETs and a PUT/HEAD clock probe protect the
  decision. Retirement also deletes two pins instead of eight. A singleton
  still needs eight pinning calls. Separate slots require separate checks.
- [Cellar](../../../crates/crab-server/src/cells/repository/git_publication.rs)
  applies recent push and attribution data with the accepted decision.
  This removes up to two extra commands per eligible writer. The number of
  RustFS calls per Cellar command varies.
- [Ref capture](../../../crates/crab-metadata/src/capsule_protocol/store_ref_capture_tests.rs)
  shares one GET across eight simultaneous reads of a selected terminal
  transaction in the cold-cache test. Every capture still checks fresh
  inventories and group membership.
- [Managed preparation](../../../crates/crab-write/src/capsule_protocol/publication_scaling_tests.rs)
  defers optional folding. A full 64-segment frontier still requires a
  foreground merge. This can leave more runs to read between checkpoints.

## Provider costs per receive

RANGE and LIST are separate from GET. KiB in and out describe request
and response bodies at the storage proxy. Retained storage was not measured.

| Crab | Writers | GET | RANGE | HEAD | LIST | PUT | POST | DELETE | KiB in | KiB out |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| fdccf9c | 1 | 127.9 | 17.3 | 9.4 | 25.5 | 69.8 | 2.1 | 0.0 | 190.5 | 238.5 |
| Updated | 1 | 121.5 | 19.4 | 9.6 | 27.4 | 68.3 | 2.1 | 0.0 | 147.1 | 148.5 |
| fdccf9c | 4 | 69.5 | 17.1 | 3.5 | 12.2 | 37.1 | 2.1 | 0.0 | 124.4 | 258.1 |
| Updated | 4 | 59.4 | 18.6 | 3.1 | 10.9 | 32.3 | 0.7 | 0.0 | 96.9 | 267.8 |

Clock probes, marker and terminal PUTs, and precondition responses (412)
overlap the path counts. Marker PUTs include individual publications.
One intent and conditional head per member still accompany the shared CAS.

| Crab | Writers | GC | Pins | Transactions | Cellar | Clock | Markers | Terminal | 412 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| fdccf9c | 1 | 44.7 | 2.9 | 17.8 | 37.4 | 15.8 | 1.1 | 0.1 | 5.2 |
| Updated | 1 | 43.4 | 3.0 | 17.4 | 36.8 | 15.2 | 1.1 | 0.1 | 5.4 |
| fdccf9c | 4 | 15.5 | 2.3 | 10.8 | 16.8 | 5.8 | 0.4 | 0.1 | 4.2 |
| Updated | 4 | 14.6 | 1.0 | 9.1 | 12.9 | 5.2 | 0.4 | 0.1 | 4.7 |

Service times are summed across overlapping requests. PUT share is the
fraction of summed storage time. Mean PUT latency is per call.

| Crab | Writers | Mean PUT ms | PUT share | GC s | Cellar s | Transactions s | Clock s | PUT s |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| fdccf9c | 1 | 208 | 98.3% | 2.70 | 5.53 | 0.59 | 1.44 | 14.51 |
| Updated | 1 | 288 | 98.2% | 3.64 | 7.90 | 1.05 | 2.07 | 19.68 |
| fdccf9c | 4 | 217 | 97.9% | 1.14 | 2.44 | 0.20 | 0.60 | 8.05 |
| Updated | 4 | 207 | 98.5% | 1.02 | 1.98 | 0.22 | 0.56 | 6.68 |

### Interpret the timings

With one writer, PUTs fell from 69.8 to 68.3 per receive. At the previous
208 ms mean, that would save about 0.3 seconds of summed service time.
Instead, the observed mean rose to 288 ms and summed PUT time grew by
5.17 seconds per receive. Cellar accounted for 7.90 seconds of summed
storage time, up from 5.53. Both older and newer builds ran on a shared
host. These results cannot separate a code regression from changes in
RustFS latency or the mix of requests.

With four writers, the two short runs together improved from 38 to 44
pushes. In the first long pair the update grouped only 28/38 receives
against 52/56 and finished 34 pushes against 52. In the reverse pair both
grouped over 95% of receives. Requests fell from 129.4 to 110.2, mean PUT
time fell from 173 to 136 ms and the update completed 136 pushes against
92. Without that last pair the totals were 78 against 90. The pooled
125.0 requests per receive beats the [earlier 133.8](forgemark-owner-release-rustfs.md)
in a different sample. It remains far above five.

Fewer Cellar operations and pins helped the grouped path. Range GETs rose
from 17.1 to 18.6 per receive and response bytes grew 3.7%. The next
comparison should isolate optional folding and measure Cellar PUT latency
under fixed backend delays. Enroute's single-writer result also ranged
from 1.89 to 36.84 pushes/s. These runs cannot establish server capacity.

## Run details

Each fresh repository used one branch per writer. Short runs used 15 seconds
of warmup and 90 measured seconds per level. Long and single runs, including
their reverse-order repeats, used 25 and 180 seconds respectively. The load
column gives the one-minute host load average at the start of each run.

| Run | Writers | OK | Pushes/s | p50 ms | p95 ms | Grouped/receives | Req/receive | PUT ms | Load |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| fdcc-b | 1 | 11 | 0.122 | 6975 | 11655 | 0/14 | 246.1 | 191 | 9.0 |
| fdcc-b | 4 | 23 | 0.256 | 11099 | 16009 | 18/28 | 161.5 | 184 | 9.0 |
| updated-a | 1 | 9 | 0.100 | 7955 | 15534 | 0/11 | 242.7 | 268 | 5.4 |
| updated-a | 4 | 10 | 0.111 | 24972 | 32551 | 6/12 | 220.6 | 382 | 5.4 |
| git-durable | 1 | 783 | 8.700 | 90 | 252 | – | – | – | 3.0 |
| git-durable | 4 | 2437 | 27.078 | 132 | 238 | – | – | – | 3.0 |
| enroute-durable | 1 | 170 | 1.889 | 337 | 1658 | – | – | – | 21.1 |
| enroute-durable | 4 | 1273 | 14.144 | 102 | 1490 | – | – | – | 21.1 |
| updated-b | 1 | 3 | 0.033 | 17506 | 28190 | 0/5 | 349.4 | 478 | 3.7 |
| updated-b | 4 | 34 | 0.378 | 6514 | 23166 | 34/38 | 126.7 | 202 | 3.7 |
| fdcc-c | 1 | 5 | 0.056 | 17306 | 20013 | 0/8 | 290.1 | 324 | 6.5 |
| fdcc-c | 4 | 15 | 0.167 | 16925 | 27089 | 12/19 | 185.2 | 243 | 6.5 |
| updated-long | 4 | 34 | 0.189 | 17950 | 25479 | 28/38 | 152.0 | 325 | 5.1 |
| fdcc-long | 4 | 52 | 0.289 | 11944 | 22211 | 52/56 | 138.1 | 298 | 3.4 |
| enroute-repeat | 1 | 3316 | 36.844 | 23 | 38 | – | – | – | 3.0 |
| enroute-repeat | 4 | 1678 | 18.644 | 76 | 858 | – | – | – | 3.0 |
| git-repeat | 1 | 992 | 11.022 | 83 | 135 | – | – | – | 1.7 |
| git-repeat | 4 | 2632 | 29.244 | 121 | 256 | – | – | – | 1.7 |
| fdcc-single | 1 | 24 | 0.133 | 5355 | 11448 | 0/27 | 264.3 | 205 | 9.1 |
| updated-single | 1 | 18 | 0.100 | 7062 | 24901 | 0/19 | 258.6 | 347 | 5.5 |
| updated-reverse1 | 1 | 24 | 0.133 | 7511 | 10386 | 0/29 | 226.3 | 203 | 4.8 |
| fdcc-reverse1 | 1 | 27 | 0.150 | 6139 | 12209 | 0/31 | 234.1 | 183 | 3.3 |
| fdcc-reverse4 | 4 | 92 | 0.511 | 6815 | 13216 | 96/100 | 129.4 | 173 | 2.2 |
| updated-reverse4 | 4 | 136 | 0.756 | 5068 | 8383 | 147/151 | 110.2 | 136 | 3.1 |

All timed attempts in the table succeeded. The HTTP proxy still observed
two 429 responses in `updated-a`, one in `updated-long` and two in
`fdcc-long` during the four-writer levels. The counters cover more than
the timed attempts. No completed comparison recorded a storage 5xx.

The diagnostic run `fdcc-a` overlapped compilation. One writer succeeded
3/3 times. Four writers succeeded 7/9 times with two HTTP 408 responses.
The subsequent ref advertisement returned 502 before restart verification.
The raw data retains this incomplete run separately. The matched comparison
started after both release builds finished. Other jobs shared the machine.

## Reproduce

Use the [tool versions and build instructions](forgemark-group-release-rustfs.md#reproduce)
on the shared Apple M2 Max. Run the [harness](../../scripts/e2e/benchmark_forgemark.py)
from the repository root. Set `BIN` to each build's absolute release directory.
The baseline was `fdccf9ce77a`. The updated binaries used `5e6aa667c57`,
rebased as `224bf66041b` with identical server and shared crate changes.
The rebase picked up desktop and CLI terminal changes.

```sh
python3 -B crab/scripts/e2e/benchmark_forgemark.py --targets crab --bin "$BIN" --writers 1 4 --seconds 90 --warmup 15
python3 -B crab/scripts/e2e/benchmark_forgemark.py --targets crab --bin "$BIN" --writers 4 --seconds 180 --warmup 25
python3 -B crab/scripts/e2e/benchmark_forgemark.py --targets crab --bin "$BIN" --writers 1 --seconds 180 --warmup 25
python3 -B crab/scripts/e2e/benchmark_forgemark.py --targets git enroute --writers 1 4 --seconds 90 --warmup 15
```

ForgeMark pushes one random 1 KiB file per commit over loopback HTTPS.
The CLI sets up the private Crab repository. Git smart HTTP carries the
pushes. Stock Git uses CGI and Enroute uses single-node dev mode on local
disk. Crab also pays for authentication, repository policy, durable Cellar
and proxied RustFS. This measures the listed configurations on one machine.

The harness compares a fresh mirror with advertised heads and runs strict
Git fsck after each sweep. Crab restarts before cloning. A separate
[interop run](../../scripts/e2e/hosted_interop.py) passed direct and
hosted recovery of Git, native Xet and LFS history on RustFS.

```sh
python3 -B crab/scripts/e2e/run_serverless_git_rustfs.py target/release/crab target/release/crab-server --interop
```

Keep the whole storage root, including shared Xet objects. Pending decisions
and collaboration still require durable Cellar state. The interoperability
run does not measure concurrent large-file batches, cloud performance or
multi-node failover.
