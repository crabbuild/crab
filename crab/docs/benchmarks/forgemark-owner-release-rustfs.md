# Managed push admission on RustFS

[Raw ForgeMark results](forgemark-owner-release-rustfs.json) · [Admission design](../../../crates/crab-server/DESIGN.md#admit-managed-git-pushes) · [Previous comparison](forgemark-group-release-rustfs.md)

**Four writers used 35.2% fewer requests per receive and completed
90.1% more pushes in equal time.** Across 240 measured seconds the
baseline completed 91 pushes (0.379/s) and the update completed 173
(0.721/s). Median latency in the longer run fell from 8.88 to 5.01 seconds.
The updated server remains much slower than either local-disk control.

The prior report measured 241.7 requests per receive. The same code
remeasured here used 206.4. Compare the new 133.8 against the fresh
baseline because provider latency, group sizes and maintenance vary.
The historical difference of 44.6% includes that variation.

**One writer saw no consistent speedup.** Requests fell 2.9% from 241.5
to 234.6. Pooled throughput fell 12.5% from 56 to 49 pushes. The short
run regressed as storage p95 doubled. The longer run improved from 35
to 38 pushes. A single writer never shares GC admission or a commit.

## Measure Git pushes

ForgeMark sent one random 1 KiB file per commit over loopback HTTPS. Each
writer pushed a separate branch in one repository. The Crab CLI authenticated
and created the private repository. These numbers measure Git smart HTTP
to Crab Server. Standalone Crab remotes were outside the comparison.

| Server | Writers | Seconds | OK/attempted | Pushes/s | p50 ms | p95 ms | Load |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Stock Git | 1 | 60 | 512/512 | 8.533 | 82.7 | 270.9 | 3.78 |
| Stock Git | 4 | 60 | 2927/2927 | 48.783 | 77.1 | 101.9 | 3.78 |
| Enroute dev | 1 | 60 | 640/640 | 10.667 | 35.0 | 375.8 | 6.05 |
| Enroute dev | 4 | 60 | 2531/2531 | 42.183 | 79.0 | 173.3 | 6.05 |
| Crab before | 1 | 60 | 21/21 | 0.350 | 2647.7 | 3709.6 | 6.36 |
| Crab before | 4 | 60 | 15/15 | 0.250 | 11806.5 | 17047.9 | 6.36 |
| Crab after | 1 | 60 | 11/11 | 0.183 | 3884.6 | 9970.5 | 3.37 |
| Crab after | 4 | 60 | 38/38 | 0.633 | 5493.2 | 8754.0 | 3.37 |
| Crab after | 4 | 180 | 135/135 | 0.750 | 5009.4 | 6763.0 | 5.13 |
| Crab before | 4 | 180 | 76/76 | 0.422 | 8881.7 | 11882.1 | 4.31 |
| Crab after | 1 | 180 | 38/38 | 0.211 | 4805.1 | 6227.1 | 3.14 |
| Crab before | 1 | 180 | 35/35 | 0.194 | 5394.9 | 7931.5 | 2.62 |

Warmup took 10 seconds for short windows and 25 seconds for longer ones.
The longer pairs ran in reverse build order. Latency covers successes.
Load is the host one-minute average at the start of each invocation.
The first Git window overlapped the end of focused tests. This shared
host ran other workloads throughout. Treat timing as directional.

## Count provider requests

The proxy counted all RustFS traffic during each level including warmup,
background work, retries and discovery. Divide totals by HTTP 200
receive-pack responses, which can include Git rejections. Timed throughput
uses successful pushes divided by measured seconds. The denominators differ.

| Build | Writers | Seconds | Receives | Requests | Requests/receive | Storage p95 ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Crab before | 1 | 60 | 26 | 5692 | 218.9 | 96.7 |
| Crab before | 1 | 180 | 42 | 10731 | 255.5 | 166.0 |
| Crab after | 1 | 60 | 12 | 3089 | 257.4 | 198.8 |
| Crab after | 1 | 180 | 43 | 9814 | 228.2 | 168.8 |
| Crab before | 4 | 60 | 23 | 4892 | 212.7 | 179.1 |
| Crab before | 4 | 180 | 90 | 18430 | 204.8 | 166.6 |
| Crab after | 4 | 60 | 45 | 6233 | 138.5 | 185.3 |
| Crab after | 4 | 180 | 152 | 20125 | 132.4 | 166.6 |

Pool provider counts across windows for each build and writer count. Range
and LIST are separate from GET. Bytes in and out are relative to RustFS.

| Build | Writers | GET | Range | HEAD | LIST | PUT | POST | DELETE | Bytes in | Bytes out | Requests/receive |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Crab before | 1 | 119.4 | 16.2 | 13.0 | 19.6 | 71.2 | 2.1 | 0.0 | 185,611 | 298,755 | 241.5 |
| Crab after | 1 | 116.0 | 16.5 | 11.4 | 20.3 | 68.3 | 2.0 | 0.0 | 187,979 | 291,759 | 234.6 |
| Crab before | 4 | 102.9 | 19.7 | 11.3 | 14.1 | 56.4 | 2.0 | 0.0 | 156,481 | 338,363 | 206.4 |
| Crab after | 4 | 64.5 | 17.8 | 5.0 | 9.2 | 35.4 | 2.0 | 0.0 | 137,112 | 389,861 | 133.8 |

### Locate the savings

The [proxy](../../scripts/e2e/benchmark_hosted_git.py) classifies requests
by key or LIST prefix and retains only counters. The following selected
categories are disjoint. Policy covers branch ruleset locks. Transfer
covers deployment-wide tickets. Cellar covers storage paths with that name.

| Build | Writers | GC | Pins | Transactions | Ref heads | Policy | Transfer | Cellar |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Crab before | 1 | 58.9 | 3.5 | 23.3 | 16.6 | 4.0 | 3.8 | 29.7 |
| Crab after | 1 | 52.1 | 2.6 | 19.8 | 17.5 | 4.0 | 3.8 | 31.2 |
| Crab before | 4 | 52.8 | 3.3 | 23.6 | 13.0 | 2.5 | 5.9 | 19.8 |
| Crab after | 4 | 21.7 | 2.2 | 8.6 | 10.4 | 1.2 | 6.1 | 13.4 |

With four writers, overlapping pushes shared global and repository GC
claims. Pinning still proved live ownership against backend time. The
largest reduction was GC at 31.1 fewer requests per receive, followed by
transaction reads and writes at 15.0 fewer. The Cell selects recent
activations for verified reuse. Fresh inventories, per-ref locks and
conditional writes remain necessary for standalone interoperability.

Group formation also changed. Including warmup, 71 of 113 baseline
receives shared 28 group decisions. The update grouped 186 of 197
receives in 49 decisions. These are whole-path results. The experiment
does not isolate the effect of each change.

Four-writer inbound bytes fell 12.4% per receive while outbound bytes
rose 15.2%. The faster runs built longer histories in the same time.
Transfer tickets still cost about six requests per receive. Policy
leases remain necessary for operations outside the Repository Cell.
The Cell retains at most 64 activation IDs (4 KiB of IDs before encoding).
No additional polling or Git payload copies are required.

## Verification and limits

Each comparison run matched advertised heads against a fresh mirror and
passed `git fsck --strict`. Crab restarted before cloning with durable
Cellar state intact. These checks do not cover loss of Cellar, multi-node
failover, production cloud latency, same-ref contention or Xet/LFS migration.

The first post-reboot baseline attempt failed verification. One storage 5xx
and a Git 503 preceded repeated 502 responses. Only four timed pushes
succeeded before the endpoint became unavailable. The cause is unresolved.
The raw file includes this failed attempt, the pre-reboot pilot and a
two-writer smoke check separately. The tables use the complete rerun and
its matched comparisons. A pre-reboot long pilot was interrupted before
any metrics were recorded.

## Reproduce

Use the [pinned tools and release build instructions](forgemark-group-release-rustfs.md#reproduce)
on the shared M2 Max. Before is `70314018b17` and after is `f01cd2a0500`.
Both Cargo release builds completed with symbol stripping warnings.
Git 2.50.1 used CGI and Enroute 0.4.2 ran in single-node dev mode on local
disk. Crab used authentication, dependency checks, durable Cellar and
RustFS. These differ in authorization and durability.

From the updated checkout set `OLD_BIN` to the prior release directory
and put the tools on PATH. Use a fresh disposable service per invocation.

```sh
bench=crab/scripts/e2e/benchmark_forgemark.py
for server in git enroute; do
  python3 -B "$bench" --targets "$server" --writers 1 4 --seconds 60 --warmup 10
done
for bin in "$OLD_BIN" target/release; do
  python3 -B "$bench" --targets crab --bin "$bin" --writers 1 4 --seconds 60 --warmup 10
done
for writers in 4 1; do
  for bin in target/release "$OLD_BIN"; do
    python3 -B "$bench" --targets crab --bin "$bin" --writers "$writers" --seconds 180 --warmup 25
  done
done
```
