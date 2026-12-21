# Managed Git pushes and idle Cellar writes

[Raw ForgeMark results](forgemark-managed-idle-rustfs.json) · [Previous comparison](forgemark-cellar-026-rustfs.md) · [Publication design](../../../crates/crab-server/DESIGN.md#group-independent-git-pushes)

**One writer completed 61 timed pushes versus 51 in the same 270 seconds,
up 19.6%.** Median latency improved in two of three pairs. Active storage
requests per HTTP 200 receive-pack response fell 13.8%, from 130.8 to 112.7.
The pooled rate of 0.226 pushes/s exceeded the earlier 0.148 before the
single-writer regression. The baseline also ran faster here than in the
previous study, so use the paired results to compare the changes.

**Four writers used 82.1 requests per receive**, down 7.4% from the paired
88.7 and 21.0% below the historical 103.9. All three pairs used fewer
requests. Throughput fell 4.7%, from 127 to 121 timed pushes. Grouped
receives fell from 90% to 70%, and mean PUT time rose from 221 to 248 ms.

The object store remains authoritative for committed refs and bytes.
Cellar still fences the owner and orders the commit. A successful group
requires the visibility CAS, immutable marker and ref epoch verification.

| Server | Writers | Seconds | OK | Pushes/s | Grouped/receives | Requests | Req/receive |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 60a111a | 1 | 270 | 51 | 0.189 | 0/63 | 8,241 | 130.8 |
| Updated | 1 | 270 | 61 | 0.226 | 0/71 | 8,005 | 112.7 |
| Git 2.50.1 | 1 | 90 | 623 | 6.922 | – | – | – |
| Enroute 0.4.2 | 1 | 90 | 1023 | 11.367 | – | – | – |
| 60a111a | 4 | 270 | 127 | 0.470 | 133/148 | 13,122 | 88.7 |
| Updated | 4 | 270 | 121 | 0.448 | 97/139 | 11,412 | 82.1 |
| Git 2.50.1 | 4 | 90 | 2084 | 23.156 | – | – | – |
| Enroute 0.4.2 | 4 | 90 | 1192 | 13.244 | – | – | – |

Each writer pushed one random 1 KiB file per commit to its own branch over
loopback HTTPS. ForgeMark used Git smart HTTP. Crab used a private repository
with authentication, policy, Cellar 0.2.6 and proxied RustFS. Git CGI and
Enroute dev mode used local disk. These are measurements of those configurations
on a shared Apple M2 Max. They do not isolate storage or protocol overhead.

## Where requests changed

[Webhook delivery](../../../crates/crab-server/src/server/webhooks.rs)
previously issued a durable command even for an empty claim. The Cell
persists a transport receipt for a rejected command. An idle repository
visited every ten seconds can avoid six such commands a minute. An existing
branch move with no active local hooks can also skip two reservations and
the associated worker wakeups. The subscription query is bounded by the
repository hook limit. Active queues still claim deliveries in the Cell.

The [projection sweep](../../../crates/crab-server/src/server/background.rs)
keeps recovering outboxes while maintenance is scheduled. It skips duplicate
source probes and respects the same 30-second deadline as repeated branch
moves. A large repository still sends up to 128 refs per projection batch.

Cellar PUTs per receive include transaction log files (LTX), node heartbeats,
capacity sampling and wake coordination. LTX includes multiple Cell workloads.
The proxy cannot assign a transaction to an individual command.

| Crab | Writers | LTX | Node | Capacity | Wake | Other | Cellar PUTs | All Cellar |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 60a111a | 1 | 8.00 | 1.79 | 1.02 | 0.16 | 0.05 | 11.02 | 22.71 |
| Updated | 1 | 2.37 | 1.75 | 0.87 | 0.17 | 0.04 | 5.20 | 10.68 |
| 60a111a | 4 | 3.66 | 0.90 | 0.45 | 0.08 | 0.00 | 5.08 | 10.51 |
| Updated | 4 | 1.39 | 1.12 | 0.47 | 0.07 | 0.00 | 3.06 | 5.87 |

[Transfer admission](../../../crates/crab-server/src/transfer_admission.rs)
skips locally occupied slots before a provider claim. Each available slot
still needs a storage CAS. A successful [receipt lookup](../../../crates/crab-metadata/src/capsule_protocol/plan.rs)
skips a redundant create and readback of a verified immutable marker.
A missing marker still requires a matching committed coordinator and a
verified repair. The [strict create](../../../crates/crab-storage/src/store/mod.rs) now
returns the first conflict to the caller. The previous retry loop repeated
the same precondition up to ten times on an occupied key, including during
derived index writes. A conflict now saves up to nine PUTs per contested
key, regardless of repository size. The caller must still verify or repair
the existing bytes. Transient failures keep transport retries. No new
durable objects are required.

| Crab | Writers | Transfer PUTs | Transfer 412 | Txn 412 | Manifest 412 | Cellar 412 | All 412 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 60a111a | 1 | 2.00 | 0.00 | 0.05 | 0.79 | 0.08 | 0.92 |
| Updated | 1 | 2.00 | 0.00 | 0.00 | 0.10 | 0.08 | 0.18 |
| 60a111a | 4 | 2.79 | 0.79 | 0.08 | 0.41 | 0.04 | 1.32 |
| Updated | 4 | 2.00 | 0.00 | 0.00 | 0.01 | 0.04 | 0.05 |

## Storage accounting

The [proxy](../../scripts/e2e/benchmark_hosted_git.py) counts completed storage
requests from warmup through 300 ms after ForgeMark exits, including discovery,
background work, retries and cleanup. The denominator is HTTP 200 receive-pack
responses over that window. A response can contain a Git rejection. Throughput
uses only successful timed pushes. Grouped counts include each member of an
accepted multi-push decision.

GET excludes ranges and LIST. POST includes batch deletes. KiB in and out
measure request and response bodies. Retained bytes were not measured.

| Crab | Writers | GET | RANGE | HEAD | LIST | PUT | POST | DELETE | KiB in | KiB out |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 60a111a | 1 | 59.1 | 11.8 | 2.4 | 15.3 | 38.2 | 4.0 | 0.0 | 100.1 | 97.5 |
| Updated | 1 | 49.4 | 12.4 | 2.3 | 13.6 | 31.1 | 4.0 | 0.0 | 60.7 | 84.8 |
| 60a111a | 4 | 39.3 | 16.8 | 1.1 | 8.4 | 21.9 | 1.2 | 0.0 | 72.1 | 185.3 |
| Updated | 4 | 36.1 | 14.4 | 1.2 | 8.6 | 20.4 | 1.5 | 0.0 | 54.1 | 167.4 |

The next table covers selected paths. Clock probes, marker writes, terminal
receipts and HTTP 412 responses overlap the path counts.

| Crab | Writers | GC | Pins | Transactions | Cellar | Clock | Markers | Terminal | 412 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 60a111a | 1 | 8.7 | 4.5 | 11.1 | 22.7 | 2.9 | 1.0 | 0.0 | 0.9 |
| Updated | 1 | 8.3 | 4.5 | 10.6 | 10.7 | 2.7 | 1.0 | 0.0 | 0.2 |
| 60a111a | 4 | 3.6 | 1.4 | 7.1 | 10.5 | 1.3 | 0.4 | 0.1 | 1.3 |
| Updated | 4 | 3.8 | 1.7 | 8.3 | 5.9 | 1.5 | 0.5 | 0.1 | 0.1 |

### After pushes stop

The next tables sum the additional 40 seconds after each level across runs.
All/receive includes both windows. Later work and restart verification fall
outside both windows.

| Crab | Writers | GET | RANGE | HEAD | LIST | PUT | POST | DELETE | Tail total | All/receive |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 60a111a | 1 | 458 | 90 | 42 | 170 | 200 | 0 | 0 | 960 | 146.0 |
| Updated | 1 | 400 | 48 | 34 | 157 | 148 | 0 | 0 | 787 | 123.8 |
| 60a111a | 4 | 407 | 62 | 34 | 155 | 139 | 0 | 0 | 797 | 94.0 |
| Updated | 4 | 512 | 186 | 42 | 170 | 186 | 0 | 0 | 1096 | 90.0 |

| Crab | Writers | LTX | Node | Capacity | Wake | Other | Cellar PUTs | All 412 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 60a111a | 1 | 26 | 51 | 24 | 4 | 0 | 105 | 11 |
| Updated | 1 | 14 | 42 | 24 | 4 | 0 | 84 | 3 |
| 60a111a | 4 | 26 | 37 | 24 | 4 | 0 | 91 | 1 |
| Updated | 4 | 16 | 56 | 24 | 4 | 0 | 100 | 2 |

Including this traffic, requests per receive fell from 146.0 to 123.8
at one writer and from 94.0 to 90.0 at four. Total four-writer traffic
during these idle windows increased by 299 requests, including 124 more
range reads. LTX writes fell from 26 to 16, while node writes rose from
37 to 56. Node renewal, capacity sampling and wake coordination remain
enabled. A 40-second window does not guarantee all maintenance has finished.

## Latency and variability

Provider time sums overlapping operations per receive. PUT share uses all
provider time. Mean PUT latency is per call.

| Crab | Writers | Mean PUT ms | PUT share | GC s | Cellar s | Transactions s | Clock s | PUT s |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 60a111a | 1 | 189 | 97.5% | 0.56 | 2.51 | 0.51 | 0.32 | 7.22 |
| Updated | 1 | 203 | 96.5% | 0.49 | 1.36 | 0.50 | 0.31 | 6.29 |
| 60a111a | 4 | 221 | 97.0% | 0.29 | 1.48 | 0.20 | 0.18 | 4.84 |
| Updated | 4 | 248 | 97.1% | 0.27 | 0.89 | 0.42 | 0.17 | 5.06 |

Each level ran for 90 seconds after 15 seconds of warmup. Load is the
one-minute host load at the start of each sweep. Latencies are per-run
percentiles.

| Run | Writers | OK | Pushes/s | p50 ms | p95 ms | Grouped/receives | Req/receive | PUT ms | Load |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| old-quietC | 1 | 9 | 0.100 | 7995 | 10448 | 0/11 | 173.9 | 330 | 4.8 |
| old-quietC | 4 | 14 | 0.156 | 12396 | 35083 | 13/19 | 130.2 | 379 | 4.8 |
| new-quietC | 1 | 15 | 0.167 | 5612 | 7518 | 0/19 | 121.1 | 235 | 4.0 |
| new-quietC | 4 | 38 | 0.422 | 7775 | 9593 | 30/44 | 83.7 | 264 | 4.0 |
| new-quietD | 1 | 12 | 0.133 | 5688 | 9481 | 0/14 | 143.3 | 312 | 8.6 |
| new-quietD | 4 | 30 | 0.333 | 8940 | 13549 | 25/35 | 89.1 | 293 | 8.6 |
| old-quietD | 1 | 15 | 0.167 | 5498 | 8212 | 0/18 | 140.2 | 207 | 7.3 |
| old-quietD | 4 | 37 | 0.411 | 7085 | 10324 | 37/42 | 92.4 | 229 | 7.3 |
| git-quietD | 1 | 623 | 6.922 | 98 | 332 | – | – | – | 6.5 |
| git-quietD | 4 | 2084 | 23.156 | 123 | 399 | – | – | – | 6.5 |
| enroute-quietD | 1 | 1023 | 11.367 | 74 | 152 | – | – | – | 8.8 |
| enroute-quietD | 4 | 1192 | 13.244 | 260 | 594 | – | – | – | 8.8 |
| old-quietE | 1 | 27 | 0.300 | 2888 | 5365 | 0/34 | 111.9 | 114 | 5.4 |
| old-quietE | 4 | 76 | 0.844 | 4216 | 6656 | 83/87 | 77.8 | 153 | 5.4 |
| new-quietE | 1 | 34 | 0.378 | 2421 | 4726 | 0/38 | 97.3 | 128 | 3.6 |
| new-quietE | 4 | 53 | 0.589 | 6247 | 8573 | 42/60 | 76.8 | 206 | 3.6 |

The updated build won on single-writer throughput in C and E. In D,
mean PUT latency rose from 207 to 312 ms and the updated build completed
three fewer pushes. Four-writer throughput and median latency improved
only in C. In E the baseline grouped 83 of 87 receives and the updated
build grouped 42 of 60. PUTs account for over 96% of summed provider time.
The next measurement should separate time waiting for a publication turn
from the cost of smaller batches under a controlled PUT latency.

All timed pushes in C through E succeeded. Control runs used one sweep
each. The final comparison uses `60a111a` and `9cebc38` with identical
metering. Host load and provider latency varied, and the first baseline
overlapped local testing. These data do not establish production rates.

### Earlier diagnostic runs

Runs A and B in the raw file used the same harness while other builds
were active. The intermediate server at `294c9fc` had the webhook, poll,
transfer and marker changes. It still retried occupied strict creates.
These runs exposed the repeated manifest conflicts and are excluded
from the final comparison.

| Diagnostic | Baseline | Intermediate |
| --- | ---: | ---: |
| One writer, pushes/s | 0.089 | 0.067 |
| One writer, requests/receive | 188.7 | 199.6 |
| Four writers, pushes/s | 0.083 | 0.156 |
| Four writers, requests/receive | 174.3 | 114.0 |

The single-writer intermediate runs issued 50 active and 20 additional
manifest HTTP 412 responses in the idle windows. The [strict-create test](../../../crates/crab-storage/src/store/tests.rs)
counts one failed PUT for an occupied key. The [receipt tests](../../../crates/crab-metadata/src/capsule_protocol/plan_tests.rs)
cover the two-read terminal hit and the verified repair path.

## Recovery checks

Each sweep compared advertised tips with a mirror and ran `git fsck --strict`.
Crab restarted before verification. A separate RustFS interoperability run
verified Git, native Xet and LFS history through direct and hosted recovery.

The [owner-loss scenario](../../scripts/e2e/hosted_team.py) started a second
server on the same storage root and killed the first after the initial push.
The first matching Git read returned after 11.91 seconds. Four independent
checkouts then verified pushes, pulls, fetches, clean worktrees and strict
fsck. This single recovery sample ran alongside the interoperability test
on a different root. It is outside the ForgeMark comparison.

| Operation after failover | Seconds |
| --- | ---: |
| Unchanged Git fetch, four readers | 0.16 |
| Incremental Git fetch, four readers | 1.11 |
| Git push | 6.08 |
| Git pull, four readers | 0.84 |
| Crab push, two observations | 6.41, 6.43 |
| Crab pull, four readers | 1.44 |
| Unchanged Crab fetch, four readers | 0.26 |

## Reproduce

Use the [pinned tools](forgemark-group-release-rustfs.md#reproduce) with the
same updated [harness](../../scripts/e2e/benchmark_forgemark.py) for both
builds. Set `BIN` to each release directory, first at `60a111a` and then
at the updated revision. Run three pairs and reverse the order for the second pair.

```sh
cargo build --release --locked -p crab-server -p crab-cli --bin crab --bin crab-server
python3 -B crab/scripts/e2e/benchmark_forgemark.py --targets crab --bin "$BIN" --writers 1 4 --seconds 90 --warmup 15 --settle-seconds 40
python3 -B crab/scripts/e2e/benchmark_forgemark.py --targets git enroute --writers 1 4 --seconds 90 --warmup 15
python3 -B crab/scripts/e2e/run_serverless_git_rustfs.py target/release/crab target/release/crab-server --interop
python3 -B crab/scripts/e2e/run_serverless_git_rustfs.py target/release/crab target/release/crab-server --failover
```

Preserve the full root including shared Xet objects and durable Cellar
state for pending decisions and collaboration. Mid-commit failover under load, mixed
versions, cloud latency and concurrent large-file batches remain unverified.
