# Crab Server Git reads on RustFS

Measured 2026-12-18 on one shared Apple M2 Max host with 32 GiB of memory.
Compared commit `7c59d4ff416` with the P0 changes in this checkout. Both
servers used the same locked Cargo dev profile and embedded UI.

Both used the **same baseline CLI executable**. A result here describes the server
change with that client. Production capacity requires a release build,
a dedicated host and representative network latency.

[Raw measurements](hosted-git-rustfs.json) · [Workload](../../scripts/e2e/benchmark_hosted_git.py) · [Design](../architecture/crab-server-git-performance.md)

The [release follow-up](hosted-git-release-rustfs.md) investigates the
first-call and hosted CLI regressions with separate process, proxy,
read and storage timings.

For example, compare the UI tree p95 at equal concurrency in the
[warmed runs](#warm-requests). Values below are milliseconds.

```text
Workers    Baseline    P0
      1       13.98    7.88
      4       23.45    8.98
```

## What changed

- **Warm UI tree.** One pinned page lookup, batched object metadata and
  the owner process's bounded cache improved throughput and p95 in all
  eight paired windows. At four workers, throughput rose 2.30× and p95
  fell 62%. Neither build issued range GETs in those four-worker windows.
  This is primarily a reduction in repeated server work. Overall S3
  traffic for the UI decreased just 1.7% across both loads.
- **Hosted CLI.** At four workers, throughput rose 15% and p95 fell 16%,
  but p99 rose from 190 to 268 ms. The first `chi` pair included a
  candidate window with 1,409 ms p95 and 79 Git range GETs. The reverse
  pair saw 115 ms and zero. One-worker throughput was nearly flat and
  p95 rose slightly. Total CLI S3 requests increased 2.4% across both
  loads. These runs do not establish a consistent CLI latency or cost win.
- **Git discovery.** Ref-only reads and local admission removed 3,989
  ticket requests over 800 warm `ls-refs` attempts. Total requests dropped
  33% and HTTP 429s fell from 14 to zero. Receive advertisements became
  faster with similar request counts. Real fetch and push transfers
  still need deployment tickets.
- **First calls.** The first batching implementation read across gaps in
  the pack. On `chi/middleware`, first CLI Git range bytes rose from
  122,880–127,133 to 237,434–240,597. Splitting sparse ranges brought
  those bytes down to 114,845–118,008 against 122,880–130,296 in the
  new baseline runs. Even with fewer range bytes, median first-call
  latency and total S3 calls increased for both UI and CLI. With four
  samples per side and other builds running on the host, the cause is
  unresolved. Before rollout, repeat on an isolated release host and
  trace foreground reads, owner startup, indexing and CLI launch separately.

## Warm requests

Each cell shows **before → after**. Rates count successful requests per
second. Timings in milliseconds include validation. Each number is the
median of four window statistics, one for each repository in each run.
Each window had 100 attempts after one warmup per worker.

Latency percentiles use nearest rank among successes within a window. They are
not pooled percentiles. Errors are totals across 400 attempts per side.
The final column counts paired windows with higher throughput and with
lower p95, respectively, out of four.

| Action | Workers | Success/s | p50 ms | p95 ms | p99 ms | Errors | Higher rate / lower p95 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| UI tree | 1 | 89.93 → 162.32 | 10.71 → 5.85 | 13.98 → 7.88 | 16.23 → 9.28 | 0 → 0 | 4 / 4 |
| UI tree | 4 | 271.28 → 625.23 | 12.83 → 5.93 | 23.45 → 8.98 | 27.55 → 10.95 | 0 → 0 | 4 / 4 |
| CLI read-dir | 1 | 14.02 → 14.17 | 66.24 → 61.24 | 84.27 → 86.13 | 128.76 → 193.78 | 0 → 0 | 2 / 3 |
| CLI read-dir | 4 | 31.98 → 36.88 | 111.34 → 99.47 | 164.81 → 138.51 | 190.02 → 268.15 | 0 → 0 | 3 / 3 |
| ls-refs | 1 | 1.59 → 2.29 | 604.92 → 398.86 | 1145.05 → 773.03 | 1487.66 → 1210.82 | 0 → 0 | 4 / 3 |
| ls-refs | 4 | 4.28 → 9.72 | 776.05 → 363.13 | 1707.40 → 767.62 | 2208.54 → 850.38 | 14 → 0 | 4 / 4 |
| Receive ad | 1 | 24.00 → 94.73 | 35.97 → 10.28 | 72.66 → 12.98 | 164.22 → 15.39 | 0 → 0 | 4 / 4 |
| Receive ad | 4 | 51.42 → 293.23 | 68.33 → 12.79 | 127.17 → 20.52 | 197.93 → 25.41 | 0 → 0 | 4 / 4 |

## RustFS traffic

Totals over the same 400 attempts per side. GET excludes LIST and range
GET. Tickets are a subset of the method counts. Bytes out are S3 response
body bytes. The raw rows also include request bytes, Git storage requests
under `v2/`, errors and elapsed seconds. Absent method keys count as zero.

| Action | Workers | Total | GET | Range GET | HEAD | LIST | PUT | DELETE | POST | Tickets | Bytes out |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| UI tree | 1 | 1324 → 1311 | 1265 → 1261 | 1 → 3 | 12 → 6 | 15 → 29 | 31 → 12 | 0 → 0 | 0 → 0 | 0 → 0 | 592749 → 442175 |
| UI tree | 4 | 1203 → 1173 | 1183 → 1165 | 0 → 0 | 3 → 2 | 11 → 2 | 6 → 4 | 0 → 0 | 0 → 0 | 0 → 0 | 380741 → 369297 |
| CLI read-dir | 1 | 2558 → 2593 | 2285 → 2292 | 29 → 44 | 30 → 32 | 118 → 109 | 96 → 116 | 0 → 0 | 0 → 0 | 0 → 0 | 1468182 → 1670148 |
| CLI read-dir | 4 | 2225 → 2305 | 2075 → 2126 | 89 → 79 | 3 → 8 | 31 → 59 | 27 → 33 | 0 → 0 | 0 → 0 | 0 → 0 | 1536042 → 1536513 |
| ls-refs | 1 | 7613 → 5614 | 4429 → 3832 | 11 → 14 | 101 → 85 | 1208 → 1093 | 1864 → 590 | 0 → 0 | 0 → 0 | 1593 → 0 | 3355269 → 3523779 |
| ls-refs | 4 | 6676 → 3959 | 3955 → 2976 | 0 → 0 | 23 → 9 | 878 → 846 | 1820 → 128 | 0 → 0 | 0 → 0 | 2396 → 0 | 1807759 → 1536538 |
| Receive ad | 1 | 3631 → 3609 | 2810 → 2804 | 0 → 0 | 4 → 0 | 807 → 801 | 10 → 4 | 0 → 0 | 0 → 0 | 0 → 0 | 1475131 → 1472839 |
| Receive ad | 4 | 3611 → 3603 | 2805 → 2802 | 0 → 0 | 0 → 0 | 801 → 800 | 5 → 1 | 0 → 0 | 0 → 0 | 0 → 0 | 1473700 → 1470599 |

The counting proxy observes the isolated RustFS instance, including
authorization, Cell work, admission, retries, asynchronous release and
background indexing. Windows end 100 ms after the load stops. Delayed
operations can cross window boundaries.

No idle traffic was subtracted.
Two-second idle samples ranged from 15 to 52 requests. A two-LIST ref inventory can still be
necessary on each discovery. Ticket counts track requests whose path
contains `http-transfer-admission`.

## First calls

The UI tree and CLI read-dir each get a separate restart in the tree runs.
Each value summarizes four individual
requests per side. These are first calls after process startup, with
background workers and OS caches active. Foreground attribution of range
reads is unavailable from the proxy. The last two columns include **all**
`v2/` range responses during those windows.

| Action | Median ms | Total S3 calls | Git range GETs | Git range bytes |
| --- | ---: | ---: | ---: | ---: |
| UI tree | 144.94 → 246.23 | 102 → 109 | 68 → 63 | 418582 → 390067 |
| CLI read-dir | 1931.26 → 4341.26 | 257 → 304 | 71 → 66 | 429161 → 400646 |
| ls-refs | 321.30 → 57.07 | 76 → 50 | 2 → 1 | 7416 → 3163 |
| Receive ad | 297.96 → 277.19 | 78 → 46 | 0 → 0 | 0 → 0 |

## Workload and reproduction

The test uses native RustFS 1.0.0-rc.1, AWS CLI, Caddy, OpenSSL, Python,
Git and one Crab Server with object-backed Cells. Its temporary directory
holds fresh storage, a private test identity provider, local TLS, CLI home
and test credentials.

The two real source checkouts were shallow.
`git commit-tree` gave each exact source tree a deterministic parentless
commit in a separate bare clone. The test pushes it to a private repo and
compares every selected entry with Git.

It checks the commit, directory
OID, paths, modes, object IDs and file sizes. It also checks `git ls-remote`,
a push dry run and a fresh bare clone against each server. Full history,
push publication speed, clone throughput and browser rendering are outside
these timings.

| Repository | Source commit | Directory | Entries |
| --- | --- | --- | ---: |
| golang-jwt/jwt | `d2cffb184933cab5b685db7e9eea56326f0acc0d` | root | 50 |
| go-chi/chi | `3d1777a1ef8881f7d1da0b02c76ca8f0a29cd2bc` | `middleware` | 55 |

- UI tree uses the session-authenticated HTTPS tree API with `rev=main`
  and a 100-entry limit. Git probes use authenticated smart HTTP v2
  `ls-refs` POST and receive advertisement GET. Each worker reuses HTTPS.
- CLI read-dir launches `crab repo read-dir -R alice/NAME --ref main --json`
  for each call with the selected directory. Process launch, account
  lookup, TLS and the hosted API round trip are included.
- Each invocation seeds both servers from one RustFS dataset. The harness
  switches the executable on restart, always testing the first repository
  baseline first and the second candidate first. Run twice with the
  repositories reversed to counterbalance the order. Each invocation starts
  a fresh RustFS instance. Source checkouts remain read-only.

Build each revision on the workspace volume in a separate checkout.
Preserve the two server executables and the baseline client. Use the
candidate checkout for the harness. Set `TMPDIR` to scratch space on
the same volume.

```sh
npm ci --prefix packages/ui
npm run build --prefix packages/ui
cargo build --locked -p crab-server --bin crab-server -p crab-cli --bin crab
```

```sh
jwt="$HOME/Workspace/Github/golang-jwt/jwt"
chi="$HOME/Workspace/Github/go-chi/chi:middleware"
python3 -B crab/scripts/e2e/benchmark_hosted_git.py "$CLI" "$BEFORE" "$jwt" "$chi" \
  --compare "$AFTER" --requests 100 --workers 1 4
python3 -B crab/scripts/e2e/benchmark_hosted_git.py "$CLI" "$BEFORE" "$chi" "$jwt" \
  --compare "$AFTER" --requests 100 --workers 1 4
```

The original paired passes (`results`, `reverse`) supply the Git discovery
and receive measurements. Their tree rows represent the initial batching
implementation. A final change to directory reads split sparse ranges.
The UI and CLI tables therefore use only the subsequent paired passes
(`trees`, `trees-reverse`) run with `--tree-only` appended to each command
and the updated executable.

The Git transport path was unchanged.
A preliminary reverse pass stopped on a hosted CLI HTTP 503. Its completed
windows and failed action appear under `incomplete` and are excluded from
the balanced comparison. The harness now counts CLI HTTP failures with
other unsuccessful requests.

A reverse tree pass completed both builds
for `chi` then failed while creating `jwt` (CLI transport error
`CRAB-E0001`, outcome unknown). Its observations are retained under
`incomplete-trees`. The paired tables use the full rerun on fresh storage.

The server and reader tests provide a more isolated storage check. The
single-head HTTP fixture permits two object reads on each advertisement
and zero for the empty probe.

The directory test disables object caching
and pack windows, checks pointer sizes against point reads and requires
zero warm pack GETs. The saturation test checks an actual Git client
against all four occupied transfer slots. Use `RUST_MIN_STACK=8388608`
for the debug server test binary as in workspace CI.

All 18 selected server tests passed with the CI stack size. The native
push test overflowed the default test thread stack on this host. The final
reader passed 19 selected integration tests, including the directory
case.

The server tests preceded the sparse-range adjustment. The final
server was exercised by the tree benchmark. Layout and formatting checks
passed. The full workspace suite was outside this run.

Baseline builds already warned about unreachable code in
`crates/crab-cli/src/cost/engine.rs:58` and unused code in
`crates/crab-cli/src/git/push.rs:2076`. Both are unchanged. The local
toolchain also reported a missing LLVM library for debug stripping and
a large unwind table at link time.
