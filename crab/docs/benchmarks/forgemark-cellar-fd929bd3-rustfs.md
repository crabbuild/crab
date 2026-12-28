# Crab Server Git over HTTPS with Cellar fd929bd3

**Crab beat stock Git on throughput and median latency in all 16 comparisons.**
It also beat Git at p95 and p99 in 13. Four concurrent pushes and one
four-client clone run missed the tail latency target. Replicated Enroute
led on all four metrics in both orders. The overall target failed.

[Machine-readable results and binary hashes](forgemark-cellar-fd929bd3-rustfs.json)
· [Cellar revision](https://github.com/crabbuild/cellar/commit/fd929bd3a47d457ac5027700b20ca8fca14d7ebb)
· [Pack sharing](../../../crates/crab-server/src/git/clones.rs)
· [Previous measurements](forgemark-cellar-7620a700-rustfs.md)

## Comparison

One comparison covers an operation, client count and order. Round one
ran Git, Enroute and Crab in sequence. Round two reversed the order.
Each win requires higher operations per second and lower p50, p95 and
p99. The JSON gives the full distribution summary and all misses.

| Operation | Round | Clients | Git ops/s | Crab ops/s | Enroute ops/s | Git p95 ms | Crab p95 ms | Enroute p95 ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Clone | 1 | 1 | 14.23 | 84.27 | 121.13 | 79.69 | 13.89 | 8.82 |
| Clone | 1 | 4 | 39.10 | 257.07 | 386.10 | 157.23 | 20.94 | 12.16 |
| Clone | 2 | 1 | 15.53 | 82.73 | 121.10 | 68.37 | 15.61 | 8.89 |
| Clone | 2 | 4 | 55.50 | 93.83 | 383.70 | 79.84 | 115.57 | 12.23 |
| Push | 1 | 1 | 17.27 | 72.17 | 92.73 | 64.01 | 25.24 | 15.00 |
| Push | 1 | 4 | 63.40 | 85.17 | 125.40 | 71.69 | 106.03 | 47.31 |
| Push | 2 | 1 | 16.90 | 72.70 | 91.97 | 64.10 | 25.62 | 14.86 |
| Push | 2 | 4 | 59.60 | 62.90 | 138.63 | 78.10 | 122.57 | 44.24 |
| Fetch | 1 | 1 | 10.50 | 14.68 | 23.44 | 103.69 | 75.56 | 47.00 |
| Fetch | 1 | 4 | 35.82 | 47.14 | 74.94 | 117.99 | 93.08 | 58.78 |
| Fetch | 2 | 1 | 11.34 | 13.81 | 22.27 | 94.25 | 85.44 | 49.16 |
| Fetch | 2 | 4 | 30.39 | 46.95 | 76.74 | 218.28 | 95.26 | 57.21 |
| Pull | 1 | 1 | 7.40 | 10.79 | 15.96 | 158.51 | 101.94 | 70.20 |
| Pull | 1 | 4 | 30.51 | 36.90 | 51.45 | 140.29 | 117.68 | 84.50 |
| Pull | 2 | 1 | 8.75 | 10.79 | 15.60 | 121.60 | 109.42 | 72.04 |
| Pull | 2 | 4 | 30.99 | 37.15 | 52.51 | 136.58 | 123.69 | 86.00 |

### Tail latency

With four writers, Crab's push p99 reached 199 and 201 ms. Git recorded
79 and 86 ms. Inside Crab, appending a push to the replicated log took
117 and 122 ms at p99. That phase alone exceeded Git's end-to-end p99.
The first run logged two expired grants. All pushes completed.
The [write path](../../../crates/crab-server/DESIGN.md#follow-the-end-to-end-write)
requires the replicated decision before success.

In the second four-client clone window, the host load rose above 14.
The p99 of a successful clone reached 177 ms against Git's 95 ms.
The pack remained local in both rounds. No object-store range GETs
were needed for the 10,527 timed four-client clones.

At four clients, Crab's p95 for upload-pack POSTs was 3.2 ms in both
fetch rounds and 3.9 and 3.2 ms during pull. Each timed Git command
made two successful POSTs. Client latency also covers Git startup,
credential handling, TLS and local repository work.

## Lower-load repetition

We repeated all push and clone trials with a maximum starting load of
six. Starting values ranged from 4.2 to 5.8. The binary hashes, workload,
three targets, warmup, durations and orders were unchanged. These 12
additional trials passed the integrity checks and remain separate from
the first 24 in `lower_load_comparison`.

At one client, Crab beat Git on all four metrics in both orders. At four
clients the only miss against Git was push p99 in round one. Replicated
append p99 varied from 101 to 45 ms. Crab beat Enroute on all four
metrics only in the second four-writer push trial. Lower starting load
alone did not eliminate the variation.

| Four clients | Round | Git ops/s | Crab ops/s | Enroute ops/s | Git p99 ms | Crab p99 ms | Enroute p99 ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Clone | 1 | 44.90 | 311.43 | 373.87 | 121.83 | 18.60 | 18.43 |
| Clone | 2 | 40.17 | 320.20 | 430.90 | 190.88 | 21.56 | 10.58 |
| Push | 1 | 50.20 | 59.17 | 130.20 | 136.83 | 203.70 | 54.36 |
| Push | 2 | 48.93 | 97.83 | 44.47 | 127.18 | 66.65 | 297.63 |

## Incremental pack sharing

Each fetch negotiates its own visible history. Requests with the same
snapshot, selected objects, common bases and thin-pack mode can then
[share the pack](../../../crates/crab-server/docs/git.md). A change
to the bases must separate thin packs, even when the tip matches.
[Regression test](../../../crates/crab-server/src/git/clones_tests.rs)

A separate trace used the same CLI binary before and after the change.
Four readers made 404 incremental requests including warmup. Both
servers planned all 404. The new server generated 101 update packs,
a **75% reduction**. Pack generation usually took less than 1 ms.
These unpaired runs used different Cellar revisions and host loads.
They establish work saved and do not isolate its latency effect.

| Build | Readers | Update packs | Fetches/s | Fetch p95 ms | Upload-pack p95 ms | Range GETs | All storage calls |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 7620a700 | 1 | 101 | 14.46 | 78.01 | 4.31 | 47 | 178 |
| fd929bd3 | 1 | 101 | 13.35 | 99.65 | 3.76 | 102 | 317 |
| 7620a700 | 4 | 404 | 48.36 | 90.66 | 4.95 | 62 | 418 |
| fd929bd3 | 4 | 101 | 50.88 | 87.42 | 3.05 | 50 | 389 |

The trace includes background storage calls that completed during timed
read bursts. Storage calls increased for one reader and fell for four.
The JSON gives verbs and body bytes under `fetch_diagnostics`. The phase
arrays contain sample count, p50, p95 and p99. The four-reader phase
includes a shared 625-object setup clone. Subtract it from
`object_count_packed_entries` to count updates. Each update had three objects.
The one-reader setup clone used `canonical_pack`.

## Integrity and storage traffic

All 24 trials verified expected tips and passed `git fsck --strict` on
a mirror. Crab restarted all three nodes before mirror verification.
No monitored Git route returned an HTTP server error and no node fenced
itself. The stock Git checks recovered six branch tips, verified 25
acknowledged pushes from other clients and confirmed five branch
deletions after restart.

In a separate private organization repository, five stock Git readers
started at different commits or with a shallow or blob-filtered clone.
All fetched the same tip and annotated tag, checked out identical bytes
and passed strict fsck. The mirror retained the tip and tag after restart.

The counts below include warmup, retries and background work during each
ForgeMark window. GET excludes range requests and listings. Bytes read
and written are response and request body bytes at the storage proxy.

| Operation | Round | Clients | GET | Range | HEAD | LIST | PUT | DELETE | POST | Bytes read | Bytes written |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Clone | 1 | 1 | 575 | 51 | 23 | 133 | 45 | 0 | 0 | 1,759,766 | 115,190 |
| Clone | 1 | 4 | 650 | 0 | 21 | 92 | 47 | 0 | 0 | 351,060 | 78,438 |
| Clone | 2 | 1 | 580 | 51 | 23 | 121 | 44 | 0 | 0 | 1,744,475 | 117,584 |
| Clone | 2 | 4 | 627 | 0 | 20 | 94 | 46 | 0 | 0 | 341,537 | 71,829 |
| Push | 1 | 1 | 2,894 | 889 | 202 | 589 | 1,181 | 0 | 1 | 151,990,064 | 193,463,292 |
| Push | 1 | 4 | 1,591 | 895 | 81 | 266 | 746 | 0 | 3 | 210,094,514 | 267,466,628 |
| Push | 2 | 1 | 2,768 | 884 | 199 | 588 | 1,155 | 2 | 1 | 166,675,552 | 210,630,782 |
| Push | 2 | 4 | 1,197 | 259 | 57 | 193 | 583 | 0 | 3 | 97,737,015 | 172,733,581 |

## Reproduce

Run the [three-node procedure](forgemark-cellar-7620a700-rustfs.md#reproduce)
with this checkout and its locked dependencies. The comparison used
`--nodes 3 --node-workers 2 --cellar-disk-gib 20 --writers 1 4`.
One-minute load averages at launch ranged from 4.9 to 8.7 on December 27,
2026 local time. Clients and servers shared a 12-core M2 Max Mac with
32 GiB of RAM and SSD test data. Two Tokio workers and a 20 GiB Cellar
disk budget per node leave CPU and RAM uncapped. These timings do not
qualify three dedicated 2-vCPU, 4 GiB machines.

The harness used HTTPS through Caddy for Git 2.50.1 via the CGI adapter,
replicated Enroute 0.4.2 and private authenticated Crab repositories.
Only Crab performed Crab sign-in and policy checks. RustFS 1.0.0 ran
in a local Linux VM for both fleets. No deployment used live user data.

To verify the pack counts separately, run the fetch command with
`crab_read::fetch_negotiation=info,crab_remote_git::telemetry=info`
added to the benchmark server's log filter. Count the `recorded_changes`
plans and `packed_entries` generation events for each reader level.
Keep raw logs private. The comparison itself used the standard log filter.
