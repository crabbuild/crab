# Crab Server object-store group commits on RustFS

[Raw results](forgemark-group-release-rustfs.json) · [ForgeMark harness](../../scripts/e2e/benchmark_forgemark.py) · [Group publication](../../../crates/crab-server/DESIGN.md#group-independent-git-pushes)

**The PR completed 33 pushes versus 22 on main in the longer four-writer
run, a 50% increase.** Median latency fell from 23.16 to 17.22 seconds.
Both four-writer comparisons favored the PR. Throughput still fell well
short of the local disk controls. Two runs on a shared host provide
directional evidence only.

## Compare release builds

ForgeMark pushed one random 1,024-byte file per commit over loopback HTTPS
through Caddy. Each writer used a separate branch in the same repository.
These are Git smart-HTTP pushes. The Crab CLI created and authenticated the
private repository. The standalone object-store remote was outside this test.

Each level ran for 60 seconds after 10 seconds of warmup. ForgeMark divides
successful pushes by the measured window. Latencies cover successful pushes.
Load is the host's one-minute load average at the start of each server run.

| Server | Writers | OK/attempted | Pushes/s | p50 ms | p95 ms | Load |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Stock Git | 1 | 522/522 | 8.700 | 91.5 | 220.0 | 10.94 |
| Stock Git | 4 | 1924/1924 | 32.067 | 104.6 | 222.7 | 10.94 |
| Enroute dev | 1 | 1163/1163 | 19.383 | 25.2 | 174.6 | 13.74 |
| Enroute dev | 4 | 2834/2834 | 47.233 | 68.7 | 164.1 | 13.74 |
| Crab main | 1 | 12/12 | 0.200 | 4197.4 | 6004.3 | 6.31 |
| Crab main | 4 | 8/8 | 0.133 | 16318.8 | 40382.1 | 6.31 |
| Crab PR | 1 | 11/11 | 0.183 | 4143.1 | 5585.4 | 4.22 |
| Crab PR | 4 | 15/15 | 0.250 | 12447.8 | 21257.7 | 4.22 |

A single writer cannot form groups. It completed one fewer push on the PR
while its median fell by 54 ms. These samples are too small to establish
a single-writer change. The four-writer result motivated a longer repeat.

## Reverse the order with four writers

Each build started a fresh repository, warmed up for 25 seconds and ran
for 180 measured seconds. The PR ran first.

| Server | Writers | OK/attempted | Pushes/s | p50 ms | p95 ms | Load |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Crab PR | 4 | 33/33 | 0.183 | 17218.7 | 28996.5 | 6.59 |
| Crab main | 4 | 22/22 | 0.122 | 23162.7 | 36783.9 | 4.73 |

Every measured push succeeded. All six sweeps matched the advertised
branch tips against a fresh mirror and passed `git fsck --strict`. Each
Crab sweep restarted the server before cloning. This tests a restart with
durable state intact. Loss of the Cellar cluster was outside this test.

## Check object-store work

The proxy counted all RustFS traffic during each level, including warmup,
discovery, retries and background maintenance. The denominator is HTTP 200
receive-pack responses. These can include Git rejections. Range reads and
LIST are separate from GET. Bytes in and out are relative to RustFS.

| Build | Writers | Seconds | Receives | GET | Range | HEAD | LIST | PUT | POST | DELETE | Bytes in | Bytes out | Requests/receive |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| main | 1 | 60 | 15 | 122.3 | 15.5 | 13.5 | 21.4 | 72.1 | 2.1 | 0.0 | 155917.5 | 166442.7 | 246.9 |
| main | 4 | 60 | 14 | 159.3 | 26.9 | 15.0 | 23.9 | 77.5 | 2.1 | 0.0 | 174850.9 | 299973.7 | 304.7 |
| PR | 1 | 60 | 13 | 128.5 | 16.2 | 13.6 | 22.6 | 73.9 | 2.2 | 0.0 | 152331.8 | 179597.2 | 257.1 |
| PR | 4 | 60 | 21 | 121.1 | 19.4 | 12.1 | 17.5 | 62.0 | 2.1 | 0.0 | 158242.0 | 256612.9 | 234.3 |
| PR | 4 | 180 | 39 | 124.6 | 20.4 | 13.0 | 20.1 | 65.5 | 2.1 | 0.0 | 153840.6 | 261584.5 | 245.7 |
| main | 4 | 180 | 29 | 152.9 | 22.2 | 14.1 | 24.8 | 76.0 | 2.0 | 0.0 | 164786.9 | 232049.5 | 292.1 |

### Distinguish requests from stored objects

For four independent prepared pushes the PR needs four immutable intents,
four conditional ref heads, one preparing record, one visibility CAS and
one immutable marker. The [write-count test](../../../crates/crab-write/src/capsule_protocol/publication_scaling_tests.rs)
checks all 11 PUTs. Individual publication writes six objects or versions
per push and attempts another conditional marker PUT during receipt
validation. A conditional PUT to an existing marker adds a request.
Group receipts use the intent and marker for proof. Resolving a receipt
can write its terminal copy later.

| Four writers | Receives | Grouped pushes | Groups | Record PUTs | Marker PUTs | Terminal PUTs |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Main, 60 s | 14 | 0 | 0 | 28 | 28 | 14 |
| PR, 60 s | 21 | 13 | 6 | 28 | 22 | 8 |
| PR, 180 s | 39 | 24 | 10 | 50 | 40 | 15 |
| main, 180 s | 29 | 0 | 0 | 58 | 58 | 29 |

Across both four-writer runs the PR completed 48 pushes in 240 measured
seconds (0.200/s) versus 30 (0.125/s). Including warmup, 37 of 60 receives
shared 16 group commits. The other 23 had individual activations. The
proxy observed 78 record PUTs, exactly two per activation. The short run
covered five pairs and one triple. The longer run covered six pairs and
four triples.

Pooling storage counts across both four-writer levels, requests per
receive fell 18.4% from 296.2 to 241.7. PUTs fell from 76.5 to 64.3.
Average inbound bytes fell from 168,064 to 155,381. Outbound bytes rose
from 254,164 to 259,844. These ratios include unrelated maintenance and
the runs reached different history lengths. Grouping keeps each capsule
and ref head and shares the activation record and marker. The membership
map adds one fixed-size digest pair per branch. Retained bucket size was
not measured.

The longer PR run still averaged 125 full GETs and 65 PUTs per receive.
RustFS proxy request latency was 0.50 ms at p50 and 252 ms at p95,
compared with 0.45 ms and 242 ms on main. These timings cover overlapping
requests. They cannot be summed to attribute end-to-end latency. Trace
admission, discovery, GC fences, policy checks and durable writes separately
before targeting the next bottleneck. The raw `storage_ms` arrays report
p50, p95 and p99 in that order.

## Reproduce

Measured on a shared Apple M2 Max with 32 GiB on 2026-12-19. Main was
`8246b846b0c` and the PR implementation was `d980800dbd6`. Cargo completed
both optimized builds. On both, the symbol stripping tool reported a
missing LLVM dynamic library. The controls used Apple Git 2.50.1 through
a Python CGI adapter for `git http-backend` and
[Enroute 0.4.2](https://github.com/enroute-sh/enroute/releases/tag/v0.4.2)
in single-node dev mode. Both used local disk. Crab enforced authentication,
policy and dependency checks with durable Cellar and a RustFS counting proxy.
The configurations provide different durability and authorization guarantees.

Build the [pinned ForgeMark CLI](https://github.com/entireio/forgemark/tree/e5a1eb0d8f43fa429a5fb06a6603b9a437569a2a)
with `go build -o forgemark ./cmd/forgemark`. Put it, Enroute, Git, Caddy,
OpenSSL, AWS CLI and RustFS on PATH. Set TMPDIR on the workspace volume.
Build the UI and binaries in each checkout from its repository root.

```sh
npm ci --prefix packages/ui
npm run build --prefix packages/ui
cargo build --release --locked -p crab-server -p crab-cli --bin crab --bin crab-server
```

Set `MAIN_BIN` to the absolute path of main's `target/release`. Run the
updated harness from the PR checkout. Each invocation uses disposable
local repositories and a temporary CA. ForgeMark skips TLS verification
only against the isolated loopback targets.

```sh
python3 -B crab/scripts/e2e/benchmark_forgemark.py --targets git enroute --writers 1 4 --seconds 60 --warmup 10
python3 -B crab/scripts/e2e/benchmark_forgemark.py --targets crab --bin "$MAIN_BIN" --writers 1 4 --seconds 60 --warmup 10
python3 -B crab/scripts/e2e/benchmark_forgemark.py --targets crab --bin target/release --writers 1 4 --seconds 60 --warmup 10
python3 -B crab/scripts/e2e/benchmark_forgemark.py --targets crab --bin target/release --writers 4 --seconds 180 --warmup 25
python3 -B crab/scripts/e2e/benchmark_forgemark.py --targets crab --bin "$MAIN_BIN" --writers 4 --seconds 180 --warmup 25
```

This workload leaves same-ref contention, large payloads, Xet and LFS
reconstruction, regional failures and cloud capacity unmeasured. See the
[earlier dev measurements](forgemark-cellar-rustfs.md) for the preceding
implementation with separate object-store activations.
