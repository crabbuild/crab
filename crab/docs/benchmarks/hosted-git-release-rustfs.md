# Hosted directory reads in release builds on RustFS

Measured 2026-12-18. The [original debug comparison](hosted-git-rustfs.md)
found slower first calls and higher CLI p99 alongside a warm UI gain.
This run uses three server binaries and one unchanged release CLI.
[Window measurements](hosted-git-release-rustfs.json) · [Harness](../../scripts/e2e/benchmark_hosted_git.py)

```text
Compare the same release CLI across three server builds
  ├─ First call after restart → include startup effects
  └─ Warm calls               → compare repeated reads
```

## Findings

- **First read after readiness.** Against P0, median UI latency fell from
  20.37 to 11.96 ms and CLI latency from 61.76 to 45.57 ms. Native reads
  were faster in all 12 paired restarts for each client. End-to-end latency
  improved in 11 UI pairs and 8 CLI pairs. Server readiness itself took
  seconds and did not consistently improve.
- **Cold origin work.** Across both clients' 24 first calls, Git range GETs
  fell from 378 to 122, a 68% reduction. Git range bytes fell 5%. Total
  RustFS calls fell from 681 to 392. Across 6,400 warm attempts per build,
  calls stayed close to flat (26,704 to 26,708). Warm CLI Git range bytes
  increased from 22,248 to 736,072, concentrated in three windows with
  concurrent storage activity. The measurements include background work.
- **Warm four-worker CLI.** Median window p99 fell from 80.56 to 36.09 ms
  and throughput rose from 84.73 to 154.06 successful commands/s. Both
  improved in three of four paired windows. The fix also beat pre-P0 main
  on both measures in three pairs. The P0 build returned 52 HTTP 503s
  in the reverse `chi` window. All other calls succeeded. No S3 5xx
  responses were observed. The trace cannot identify the source of each 503.
- **Warm four-worker UI.** Median throughput rose from 1,441 to 1,725
  requests/s and p99 fell from 6.38 to 5.36 ms. Both measures improved
  in only two pairs against P0 and all four against main. The warm native
  read p99 was 0.42 ms for both P0 and the fix.

## What the traces identified

- [Hosted browse](../../../crates/crab-server/src/github/discovery.rs)
  previously used two full catalog responses to get and recheck one UUID.
  The native listing enumerates loaded repositories and reads branch and
  lifecycle settings. For a private personal repository, each authenticated
  lookup checks 17 catalog row heads even when the cached catalog is current.
  These are Cell queries. They do not each imply one S3 GET.
  The fix uses the exact grant established at ingress, keeps UUID-bound
  native dispatch, then checks the current name, UUID and membership
  again. Ordinary membership reads one catalog partition. Cross-partition
  forks also verify the upstream grant. No grant or token is cached.
- [Cold directory metadata](../../../crates/crab-remote-git/src/operation/directory.rs)
  previously inspected descriptors in filename order. A page without
  locator size proofs could repeatedly wait on separate 4 KiB windows.
  The reader now visits missing descriptors in pack order and combines
  adjacent required windows within a 64 KiB block. A gap containing a
  complete untouched window ends the group. Existing admission, CRCs,
  delta validation and per-entry limits still apply. Plain entries use
  their already parsed header and avoid a blocking worker round trip.
- The first CLI invocation also pays for local process and TLS setup.
  In a diagnostic P0 run during compilation, two first calls to
  `chi/middleware` spent 2,032 and 1,927 ms before the HTTPS proxy and
  78 and 39 ms in it. Each made one HTTP request. An isolated first
  `crab --version` took 729 ms with a 13 ms median over the next 120.
  A separate sampling run caught macOS dynamic loader fixups before
  the CLI entered application code. Sampling itself disturbs launch,
  so those timings are excluded. The host and the process loader can
  affect these measurements independently of the server build.

## First call after a server restart

Each row summarizes twelve independent process restarts across the two
repositories. All values are medians in ms except the maximum. Ready
measures process launch through the first successful session probe,
including probe polling. The request starts separately after a fixed
settling interval.

The proxy duration includes routing, authorization,
Cell access and native dispatch. Open and read are nested Server-Timing
phases. Before and after proxy are end-to-end time on either side of
that interval. Medians of separate phases need not sum to the total.

| Client | Server | Calls | Ready | End to end | Worst | Before proxy | Proxy | Open | Read | After proxy |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| UI | main | 12 | 3,239.22 | 15.66 | 559.54 | 2.28 | 12.58 | 2.89 | 7.36 | 0.31 |
| UI | P0 | 12 | 3,360.99 | 20.37 | 731.88 | 2.43 | 17.87 | 3.57 | 11.89 | 0.32 |
| UI | fix | 12 | 3,489.53 | 11.96 | 402.99 | 2.36 | 9.38 | 2.90 | 4.42 | 0.31 |
| CLI | main | 12 | 2,809.50 | 137.99 | 1,161.11 | 27.05 | 34.17 | 3.34 | 5.44 | 1.79 |
| CLI | P0 | 12 | 3,457.51 | 61.76 | 1,751.09 | 20.29 | 38.77 | 3.26 | 8.94 | 1.66 |
| CLI | fix | 12 | 3,066.30 | 45.57 | 1,903.43 | 20.36 | 18.51 | 2.79 | 3.39 | 1.59 |

## Warm requests

Each row reports the median of four 400-attempt windows per server,
one for each repository in each pass. Success and error counts sum
all four. Durations are ms. Each window uses nearest-rank percentiles
of successful calls. The rate includes time spent on failures. Proxy
and read percentiles can describe different requests from client p99.

| Client | Workers | Server | OK | Errors | Success/s | p50 | p95 | p99 | Proxy p99 | Read p99 |
| --- | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| UI | 1 | main | 1600 | 0 | 407.29 | 2.28 | 3.46 | 4.91 | 4.50 | 1.59 |
| UI | 1 | P0 | 1600 | 0 | 431.10 | 2.10 | 3.81 | 6.84 | 6.26 | 0.45 |
| UI | 1 | fix | 1600 | 0 | 560.92 | 1.65 | 2.57 | 3.26 | 2.88 | 0.30 |
| UI | 4 | main | 1600 | 0 | 1,093.14 | 3.41 | 5.19 | 7.09 | 6.38 | 3.11 |
| UI | 4 | P0 | 1600 | 0 | 1,441.20 | 2.62 | 4.72 | 6.38 | 5.77 | 0.42 |
| UI | 4 | fix | 1600 | 0 | 1,725.05 | 2.09 | 3.57 | 5.36 | 4.64 | 0.42 |
| CLI | 1 | main | 1600 | 0 | 28.35 | 29.06 | 33.91 | 131.37 | 43.27 | 1.73 |
| CLI | 1 | P0 | 1600 | 0 | 32.28 | 28.87 | 34.34 | 46.30 | 24.03 | 0.38 |
| CLI | 1 | fix | 1600 | 0 | 41.45 | 21.52 | 24.54 | 29.53 | 8.72 | 0.37 |
| CLI | 4 | main | 1600 | 0 | 79.25 | 42.24 | 61.53 | 146.20 | 118.42 | 4.97 |
| CLI | 4 | P0 | 1548 | 52 | 84.73 | 43.26 | 56.65 | 80.56 | 56.38 | 0.50 |
| CLI | 4 | fix | 1600 | 0 | 154.06 | 24.73 | 31.39 | 36.09 | 9.67 | 0.48 |

Single-worker calls can be associated with their individual proxy events
in order. For multiple workers only per-window distributions are known.

| Client | Server | Before p50 | Proxy p50 | Read p50 | After p50 | Before p99 | Proxy p99 | Read p99 | After p99 |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| UI | main | 0.07 | 2.02 | 0.77 | 0.18 | 0.17 | 4.50 | 1.59 | 0.37 |
| UI | P0 | 0.08 | 1.78 | 0.18 | 0.22 | 0.26 | 6.26 | 0.45 | 0.59 |
| UI | fix | 0.06 | 1.39 | 0.15 | 0.18 | 0.20 | 2.88 | 0.30 | 0.41 |
| CLI | main | 15.86 | 11.41 | 0.92 | 1.62 | 29.04 | 43.27 | 1.73 | 2.87 |
| CLI | P0 | 16.13 | 11.03 | 0.22 | 1.62 | 21.80 | 24.03 | 0.38 | 2.87 |
| CLI | fix | 15.72 | 4.22 | 0.21 | 1.53 | 19.41 | 8.72 | 0.37 | 2.87 |

### CLI tail latency by window

Each row shows 400 invocations of the fixed server and client combination.
For each worker count, the first two rows are the forward pass. The next
two are the reverse pass. S3 p99 is a percentile across completed RustFS
requests in the window. A single CLI command can make several S3 requests,
and background work can overlap it.

| Repository | Workers | Success/s | Client p99 | Proxy p99 | Read p99 | S3 p99 | S3 calls | Git ranges |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| jwt | 1 | 43.73 | 29.97 | 9.63 | 0.38 | 2.82 | 2134 | 1 |
| chi | 1 | 35.52 | 296.83 | 275.19 | 0.44 | 259.65 | 2336 | 34 |
| chi | 1 | 43.34 | 26.59 | 7.82 | 0.33 | 2.54 | 2139 | 1 |
| jwt | 1 | 39.57 | 29.09 | 7.74 | 0.37 | 319.67 | 2295 | 10 |
| jwt | 4 | 157.67 | 37.49 | 9.29 | 0.40 | 0.94 | 2027 | 0 |
| chi | 4 | 150.46 | 34.68 | 10.05 | 0.56 | 1.01 | 2007 | 0 |
| chi | 4 | 164.51 | 29.81 | 8.93 | 0.37 | 0.67 | 2007 | 0 |
| jwt | 4 | 92.99 | 496.73 | 474.32 | 0.79 | 0.86 | 2063 | 14 |

Two slow windows remain visible. The serial `chi` window had high proxy
and RustFS p99, while the four-worker `jwt` window had high proxy p99
with sub-millisecond read and S3 p99. In the latter, native total p99
was 3.36 ms.

This localizes the remaining delay outside the timed native
handler, but the traces do not separate scheduling, admission, access
checks and individual slow storage requests. A low S3 p99 can still
hide a few slow requests. These results do not guarantee a latency bound.

The worst first CLI command on the fix took 1,903 ms. Of this, 1,634 ms
elapsed before the proxy, 156 ms inside and 113 ms after. The nested
native read took 4.72 ms. The first-call maximum increased from P0 even
though the median decreased.

## Longer four-worker check

One more fresh run tested whether the CLI result held over longer
windows. Each row used 2,000 attempts at four workers directly after
priming, with no preceding one-worker window. All succeeded. These
measurements are separate from the paired results above and the
storage totals below. Durations are ms.

| Repo | Client | Server | OK | Success/s | p50 | p95 | p99 | Proxy p99 | Read p99 | S3 calls | Git ranges | Git range bytes |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| jwt | UI | P0 | 2000 | 1727.12 | 2.215 | 3.031 | 3.701 | 3.186 | 0.338 | 6003 | 2 | 7164 |
| jwt | CLI | P0 | 2000 | 91.05 | 41.373 | 53.703 | 124.224 | 73.888 | 0.449 | 10412 | 87 | 542014 |
| jwt | UI | fix | 2000 | 1583.61 | 2.327 | 3.711 | 4.677 | 4.175 | 0.377 | 6010 | 1 | 3163 |
| jwt | CLI | fix | 2000 | 131.56 | 27.514 | 44.009 | 65.107 | 14.809 | 0.443 | 10171 | 1 | 3163 |
| chi | UI | fix | 2000 | 1629.89 | 2.279 | 3.476 | 4.838 | 4.446 | 0.404 | 6064 | 3 | 12902 |
| chi | CLI | fix | 2000 | 112.31 | 30.817 | 46.153 | 108.471 | 41.695 | 0.632 | 10464 | 68 | 970934 |
| chi | UI | P0 | 2000 | 1522.98 | 2.309 | 4.49 | 6.891 | 6.122 | 0.524 | 6010 | 0 | 0 |
| chi | CLI | P0 | 2000 | 62.41 | 53.132 | 105.897 | 168.458 | 121.24 | 0.877 | 10386 | 2 | 7416 |

CLI p99 fell 48% on `jwt` and 36% on `chi`. CLI throughput rose 44%
and 80%, respectively. UI results split. On `jwt`, p99 rose 26% and
throughput fell 8%. On `chi`, p99 fell 30% and throughput rose 7%.
Combined CLI S3 calls fell slightly (20,798 to 20,635) and UI calls
rose slightly (12,013 to 12,074). Git ranges varied by window.

## RustFS requests and bytes

Totals for 12 first calls or 1,600 warm attempts per row. GET excludes
range GET and LIST. Git ranges count responses under `v2/` and are
a subset of ranges. Out and in are S3 response and request body bytes.

The proxy counts application traffic, auth, background work and retries
from the same isolated instance. Windows include 100 ms after the last
response. Background work may cross a boundary. No idle subtraction or
per-request assignment of background requests was attempted.
Two-second idle samples ranged from 16 to 29 calls.

| Workload | Server | Total | GET | Range | HEAD | LIST | PUT | DELETE | POST | Git ranges | Git range bytes | Out | In |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| UI first | main | 337 | 90 | 204 | 1 | 34 | 8 | 0 | 0 | 204 | 1246778 | 1295112 | 3025 |
| UI first | P0 | 351 | 105 | 192 | 1 | 42 | 11 | 0 | 0 | 192 | 1179690 | 1246542 | 4086 |
| UI first | fix | 174 | 80 | 62 | 0 | 28 | 4 | 0 | 0 | 62 | 1115706 | 1161048 | 1823 |
| CLI first | main | 343 | 107 | 200 | 1 | 32 | 3 | 0 | 0 | 200 | 1222978 | 1278123 | 2439 |
| CLI first | P0 | 330 | 108 | 186 | 1 | 32 | 3 | 0 | 0 | 186 | 1157442 | 1214799 | 2439 |
| CLI first | fix | 218 | 114 | 60 | 2 | 37 | 5 | 0 | 0 | 60 | 1108290 | 1169118 | 4065 |
| UI × 1 | main | 4907 | 4851 | 6 | 5 | 26 | 19 | 0 | 0 | 6 | 22248 | 1578662 | 4411 |
| UI × 1 | P0 | 4919 | 4858 | 6 | 8 | 26 | 21 | 0 | 0 | 6 | 22248 | 1584338 | 3790 |
| UI × 1 | fix | 4903 | 4850 | 6 | 6 | 26 | 15 | 0 | 0 | 6 | 22248 | 1578517 | 1083 |
| UI × 4 | main | 4788 | 4768 | 0 | 3 | 8 | 9 | 0 | 0 | 0 | 0 | 1515566 | 4499 |
| UI × 4 | P0 | 4784 | 4753 | 0 | 9 | 11 | 11 | 0 | 0 | 0 | 0 | 1530198 | 2608 |
| UI × 4 | fix | 4797 | 4781 | 0 | 6 | 0 | 10 | 0 | 0 | 0 | 0 | 1514563 | 3420 |
| CLI × 1 | main | 9080 | 8522 | 75 | 52 | 215 | 216 | 0 | 0 | 63 | 465874 | 4398369 | 473700 |
| CLI × 1 | P0 | 8840 | 8468 | 6 | 55 | 202 | 109 | 0 | 0 | 6 | 22248 | 4015226 | 64596 |
| CLI × 1 | fix | 8904 | 8468 | 46 | 51 | 186 | 153 | 0 | 0 | 46 | 398620 | 4161138 | 461085 |
| CLI × 4 | main | 8281 | 8132 | 44 | 10 | 70 | 25 | 0 | 0 | 44 | 267030 | 3199164 | 34698 |
| CLI × 4 | P0 | 8161 | 8084 | 0 | 6 | 52 | 19 | 0 | 0 | 0 | 0 | 2890583 | 19690 |
| CLI × 4 | fix | 8104 | 8053 | 14 | 1 | 25 | 11 | 0 | 0 | 14 | 337452 | 3215035 | 21846 |

## Reproduce

Use the [same local prerequisites and source trees](hosted-git-rustfs.md#workload-and-reproduction).
The server revisions are main (`39fe1f87976`, raw label `control`),
the initial PR (`4d14f292098`, `before`) and the fix (`89b9c788ab6`, `after`).
These builds predate the rebase onto `352e2d3bd0c`. The rebase includes
separate upstream hosted CLI changes.

To reproduce the measured sources
from the rebased PR, start with a disposable checkout of `39fe1f87976`.
Build main, apply the first patch and build P0, then apply the second
and build the fix. Both patches reproduce the measured Rust source
trees for the server and reader byte for byte.

```sh
git diff 352e2d3bd0c d8e9b2e93ef -- crates/crab-remote-git/src crates/crab-server/src | git apply
git diff d8e9b2e93ef 8c8ed6e23b6 -- crates/crab-remote-git/src crates/crab-server/src | git apply
```

Build each on the workspace volume, saving the executables separately.
Use the P0 CLI for every request. The release profile uses optimization
level 3. All servers embed the same UI. The local toolchain reported
a missing LLVM library while stripping debug information on every
build. All three builds completed with the optimized release profile.
Use the harness on the PR branch.

```sh
npm ci --prefix packages/ui
npm run build --prefix packages/ui
cargo build --locked --release -p crab-server --bin crab-server -p crab-cli --bin crab
```

```sh
jwt="$HOME/Workspace/Github/golang-jwt/jwt"
chi="$HOME/Workspace/Github/go-chi/chi:middleware"
python3 -B crab/scripts/e2e/benchmark_hosted_git.py "$CLI" "$P0" "$jwt" "$chi" \
  --control "$MAIN" --compare "$FIX" --tree-only --cold-runs 3 --requests 400 --workers 1 4
python3 -B crab/scripts/e2e/benchmark_hosted_git.py "$CLI" "$P0" "$chi" "$jwt" \
  --control "$MAIN" --compare "$FIX" --tree-only --cold-runs 3 --requests 400 --workers 1 4
python3 -B crab/scripts/e2e/benchmark_hosted_git.py "$CLI" "$P0" "$jwt" "$chi" \
  --compare "$FIX" --tree-only --requests 2000 --workers 4
```

Each invocation starts fresh RustFS storage. In the paired runs the first
repository runs main, P0, fix. The second runs fix, P0, main. The next
invocation swaps the repositories. The longer check drops main and uses
one restart per client per build and repository.

UI uses authenticated
HTTPS tree reads with persistent connections. CLI launches a new
`crab repo read-dir` for every request.
The test verifies the commit, tree and every returned path, mode, OID
and size against Git. It checks real push, discovery, push dry run and
fresh clone separately.

Cold refers to a new server process with existing
durable Cells and OS caches. After readiness the harness waits 4 s for
UI including a 2 s idle sample, and 2 s for CLI. Every window has an
additional 300 ms settling delay. Warm tests prime each worker before
measurement.

The shared M2 Max Mac used RustFS 1.0.0-rc.1, Caddy 2.11.7, Rust 1.100.1,
Python 3.15.2 and Git 2.50.1. The workload used two real Git trees re-rooted
as single commits from shallow checkouts. The UI measurements exclude
rendering. This run does not measure cloud latency, full-history traversal,
multi-owner failover, clone throughput or the serverless CLI.

## Validation

The focused reader suite passed 45 tests. Nine focused server tests
passed after rebase, as did formatting and layout checks. Strict library
Clippy reported ten errors in billing, dataset SQL and integrity files
verified identical to `352e2d3bd0c`. The full workspace suite was not run.

The separate hosted discovery test first stopped on a CLI transport
error during private organization repository creation. A fresh RustFS
run passed, including pinned pagination across a push, byte comparisons
against Git, and denial of tree and blob reads after access removal.

```sh
python3 -B crab/scripts/e2e/run_serverless_git_rustfs.py "$CLI" "$FIX" --discovery
```
