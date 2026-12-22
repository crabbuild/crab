# Crab Server Cellar decision batching on RustFS

See the [release comparison](forgemark-group-release-rustfs.md) for the
subsequent shared object-store commit implementation.

[Raw ForgeMark results](forgemark-cellar-rustfs.json) · [Harness](../../scripts/e2e/benchmark_forgemark.py) · [Publication design](../../../crates/crab-server/DESIGN.md#group-independent-git-pushes)

Measured on a shared Apple M2 Max with 32 GiB of memory on 2026-12-19.
Both Crab builds use the locked Cargo dev profile. Main is `8246b846b0c`
and the branch is `67eb14a9937`.
The controls are Apple Git 2.50.1 via a Python CGI adapter for
`git http-backend` and [Enroute 0.4.2](https://github.com/enroute-sh/enroute/releases/tag/v0.4.2)
in single-node dev mode. Both use local disk. Crab serves a private
repository with object-durable Cellar and RustFS through a counting proxy.

**No consistent throughput improvement.** Across three 180-second
four-writer runs per build, main completed 49 of 52 measured pushes
(0.091/s) and the branch completed 48 of 50 (0.089/s). Batching reduced
observed storage requests per receive by 10.8%. Median latency improved
in one pair and worsened in two. The 32 GiB host ran other builds,
including our test compilation during the first two pairs. The one-minute
load average at run start ranged from 5.58 to 34.79. Repeat on dedicated
hardware before rollout.

## Compare the same Git workload

Each level uses one repository, one branch per writer and a random
1,024-byte file change per commit. ForgeMark measures smart-HTTP pushes
over loopback HTTPS through Caddy. It excludes local commit creation.
The controls have no production authentication or policy hooks.
Crab verifies credentials, permissions, locks, dependencies and durable
publication. This comparison cannot predict production capacity.

Each window below lasts 60 seconds after 10 seconds of warmup.
Latency percentiles cover successful pushes only. The two-sample
four-writer branch window prompted the longer trials below.

| Server | Writers | OK | Pushes/s | p50 ms | p95 ms |
| --- | ---: | ---: | ---: | ---: | ---: |
| Stock Git | 1 | 709 | 11.817 | 80 | 112 |
| Stock Git | 4 | 1915 | 31.917 | 101 | 253 |
| Enroute dev | 1 | 616 | 10.267 | 81 | 159 |
| Enroute dev | 4 | 1238 | 20.633 | 175 | 348 |
| Crab main | 1 | 8 | 0.133 | 6272 | 8401 |
| Crab main | 4 | 12 | 0.200 | 12967 | 18418 |
| Crab branch | 1 | 9 | 0.150 | 6397 | 10626 |
| Crab branch | 4 | 2 | 0.033 | 19074 | 30018 |

## Repeat with four writers

Each row uses a fresh repository, 25 seconds of warmup and 180 measured
seconds. The branch runs first in pair one. Main runs first in pairs
two and three. The last column counts
members in accepted groups of two or more divided by receive-pack HTTP
200 responses, including warmup. Each group shares a Cellar decision.
Each member still writes its own Git activation and receipt.

| Server | OK/attempted | Pushes/s | p50 s | p95 s | Grouped |
| --- | ---: | ---: | ---: | ---: | ---: |
| Crab branch | 30/30 | 0.167 | 17.54 | 29.60 | 27/37 |
| Crab main | 18/18 | 0.100 | 33.38 | 60.54 | 0/24 |
| Crab main | 12/15 | 0.067 | 31.78 | 73.15 | unavailable |
| Crab branch | 8/9 | 0.044 | 53.47 | 78.55 | unavailable |
| Crab main | 19/19 | 0.106 | 31.25 | 40.67 | 0/24 |
| Crab branch | 10/11 | 0.056 | 44.63 | 64.37 | 8/15 |

The last pair ran after the local test build. The HTTP proxy recorded
one HTTP 429 on main and two on the branch, including warmup. The branch
still passed the post-restart mirror check for all five refs. ForgeMark
reported no compare-and-swap conflicts or cancellations. The available
counters cannot tie individual push errors to a specific HTTP request.

### Object-store cost per receive

These averages pool the three longer runs for each version. Counts include
warmup, discovery, retries and overlapping maintenance. Range GETs and
LISTs are separate from GET. Bytes in and out are relative to RustFS.

| Build | Receives | GET | Range | HEAD | LIST | PUT | POST | DELETE | Bytes in | Bytes out |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| main | 64 | 168.4 | 22.0 | 16.0 | 29.7 | 83.9 | 2.1 | 0.0 | 161675.1 | 222931.6 |
| branch | 64 | 150.1 | 19.5 | 14.2 | 26.4 | 75.0 | 2.1 | 0.0 | 160231.3 | 222310.8 |

Total requests per HTTP 200 receive fell from 322.1 to 287.3. The
denominator includes warmup and can include a Git rejection inside an
HTTP 200 response. These are workload ratios. They include background
traffic and are sensitive to the number of pushes completed per window.
Group commit shares the LFS scan, policy lease and decision. Per-push
admission, pinning, plan receipts and ref writes remain. Measure these
stages separately before prioritizing the next optimization.

## Reproduce

Build the [pinned ForgeMark CLI](https://github.com/entireio/forgemark/tree/e5a1eb0d8f43fa429a5fb06a6603b9a437569a2a)
with `go build -o forgemark ./cmd/forgemark`. Put it and `enroute` on PATH
alongside Git, Caddy, OpenSSL, AWS CLI and RustFS. Set TMPDIR to a directory
on the workspace volume. Build the embedded UI as in the server README.
Run from the Crab repository root.

```sh
cargo build --locked -p crab-server -p crab-cli --bin crab --bin crab-server
python3 -B crab/scripts/e2e/benchmark_forgemark.py --writers 1 4 --seconds 60 --warmup 10
python3 -B crab/scripts/e2e/benchmark_forgemark.py --targets crab --writers 4 --seconds 180 --warmup 25
```

Use `--bin` to select another directory containing both Crab binaries.
The harness creates disposable loopback targets and uses a temporary CA.
ForgeMark skips TLS verification on these local targets. Stock Git clients
verify the CA. After each sweep the script compares advertised refs to a
fresh mirror and runs `git fsck --strict`. Crab restarts between advertisement
and clone. In the second long pair, the original harness stopped on push errors
before checking the mirrors or collecting group sizes. It now attempts
verification on partial failures and still exits with a failure status.
Two preliminary baseline runs failed credential lookup during verification
outside the seed checkout and are excluded.

The workload does not exercise same-ref races, large payloads, Xet or LFS,
cold reconstruction, cross-region storage or replica failover.
