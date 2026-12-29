# Crab Server Git over HTTPS with Cellar 7620a700

**Full clones beat Git in both orders at one and four clients. The overall
performance target failed.** All 24 trials passed the correctness checks.
Crab won 10 of 16 comparisons against Git on all four metrics. It won
none of the 16 against three-replica Enroute.

This build predates incremental pack sharing and the next Cellar update.
It includes shared full clones, local capability advertisement, the changes
to push admission and receipt cleanup, and the updated Crab credential helper.

[Results, failed comparisons and binary hashes](forgemark-cellar-7620a700-rustfs.json)
· [Cellar revision](https://github.com/crabbuild/cellar/commit/7620a70074545468ee85bfbe72d739de92cdcaa2)
· [Git transport](../../../crates/crab-server/docs/git.md)

## Throughput and latency

A win requires higher operations per second and lower p50, p95 and p99.
The table shows rate and p95. The JSON includes all four metrics and
the individual misses in `failures`.

| Operation | Round | Clients | Git ops/s | Crab ops/s | Enroute ops/s | Git p95 ms | Crab p95 ms | Enroute p95 ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Clone | 1 | 1 | 15.70 | 86.60 | 108.70 | 67.98 | 13.58 | 11.32 |
| Clone | 1 | 4 | 53.40 | 299.30 | 379.07 | 96.41 | 16.36 | 13.53 |
| Clone | 2 | 1 | 15.53 | 85.43 | 111.17 | 67.67 | 13.60 | 11.04 |
| Clone | 2 | 4 | 56.10 | 292.70 | 407.10 | 81.88 | 17.36 | 11.37 |
| Push | 1 | 1 | 18.70 | 74.63 | 76.30 | 59.93 | 26.39 | 19.52 |
| Push | 1 | 4 | 65.17 | 105.03 | 91.53 | 67.48 | 59.47 | 60.28 |
| Push | 2 | 1 | 13.43 | 41.57 | 79.07 | 123.10 | 46.19 | 17.48 |
| Push | 2 | 4 | 62.57 | 52.70 | 95.70 | 73.46 | 125.12 | 59.69 |
| Fetch | 1 | 1 | 10.64 | 11.83 | 23.48 | 103.00 | 131.03 | 48.04 |
| Fetch | 1 | 4 | 37.06 | 15.51 | 67.00 | 114.42 | 441.21 | 80.48 |
| Fetch | 2 | 1 | 10.00 | 13.29 | 22.96 | 120.46 | 94.02 | 52.00 |
| Fetch | 2 | 4 | 33.75 | 23.59 | 76.17 | 166.75 | 378.28 | 57.24 |
| Pull | 1 | 1 | 4.70 | 11.57 | 15.09 | 320.87 | 97.34 | 79.35 |
| Pull | 1 | 4 | 29.66 | 34.79 | 55.12 | 152.57 | 155.68 | 79.10 |
| Pull | 2 | 1 | 8.59 | 11.07 | 13.67 | 129.03 | 109.97 | 95.59 |
| Pull | 2 | 4 | 27.81 | 35.06 | 50.48 | 182.95 | 137.70 | 99.35 |

### Where Crab lost time

- **Push**. At four writers, round one missed Git at p99 by 27 ms.
  In round two, Crab lost on all four metrics. The replicated append
  p95 increased from 34 to 71 ms between rounds. The owner lookup
  p95 increased from 11 to 27 ms. Those percentiles cannot be added.
- **Fetch**. At four readers the p95 of a successful upload-pack POST
  reached 93 and 65 ms on Crab, 26 and 30 ms on Git, and 1.7 and
  1.1 ms on Enroute. Each timed command issued two such POSTs. The
  command times include process startup, HTTPS and credential handling.
- **Pull**. Crab beat Git on throughput in both orders. At four readers
  it missed Git on p95 and p99 in the first round. The upload-pack p95
  on Crab was 8.2 and 6.3 ms. The large differences from fetch on the
  same server make load on this shared host a source of uncertainty.

## Integrity and recovery

Each trial verified the expected branch tips and ran `git fsck --strict`
on a mirror. Crab restarted all three nodes before that check. No Git
route returned a server error and no Cellar node fenced itself. The
first Crab push trial logged one expired authority and the proxy logged
one HTTP 502 outside the Git routes. The timed writer levels recorded
no HTTP errors. The separate stock Git checks verified six branch tips,
then 25 acknowledged pushes from other clients, five deletions and the
one remaining branch after restart.

## Crab storage traffic

The four-client clone windows served 17,760 timed clones with zero range
GETs. The counts include warmup, retries and concurrent background work
in each window. GET excludes range reads and listings. Bytes read and
written are response and request body bytes at the object-store proxy.

| Operation | Round | Clients | GET | Range | HEAD | LIST | PUT | DELETE | POST | Bytes read | Bytes written |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Clone | 1 | 1 | 551 | 53 | 22 | 115 | 47 | 0 | 0 | 1,773,140 | 161,725 |
| Clone | 1 | 4 | 719 | 0 | 21 | 100 | 50 | 0 | 0 | 385,364 | 79,488 |
| Clone | 2 | 1 | 592 | 52 | 24 | 122 | 49 | 0 | 0 | 1,761,841 | 120,605 |
| Clone | 2 | 4 | 719 | 0 | 21 | 108 | 48 | 0 | 0 | 397,258 | 79,416 |
| Push | 1 | 1 | 2,790 | 731 | 198 | 554 | 1,146 | 0 | 1 | 154,170,287 | 194,344,798 |
| Push | 1 | 4 | 1,779 | 740 | 90 | 302 | 1,426 | 0 | 19 | 245,801,644 | 507,567,953 |
| Push | 2 | 1 | 2,104 | 555 | 145 | 445 | 785 | 4 | 1 | 81,974,352 | 108,464,793 |
| Push | 2 | 4 | 1,248 | 237 | 57 | 189 | 593 | 0 | 1 | 74,326,865 | 133,058,122 |

## Reproduce

Use the [build and workload commands](forgemark-cellar-09a8193e-rustfs.md#reproduce)
with this revision and the [VM store](forgemark-cellar-09a8193e-rustfs.md#use-the-vm-store).
The shared M2 Max Mac ran the clients, Git 2.50.1 via the CGI adapter,
Enroute 0.4.2 in replicated mode and the authenticated private Crab fleet.
All traffic used loopback HTTPS through Caddy. Enroute and Crab used
separate RustFS 1.0.0 containers on a two-vCPU, 2 GiB Linux VM.
The three server processes in each fleet used two Tokio workers each.
Cellar had a 20 GiB disk limit per node. CPU and RAM were unrestricted
on the Mac. The results do not establish performance on dedicated nodes.

1. Use the checkout based on `37e4852a0a7` with the above changes, the
   SDK and adapter pinned to `7620a700`, and the UI built before Cargo.
2. Add `--node-workers 2 --cellar-disk-gib 20` to the benchmark command.
   Run the stock and stock-session checks first.
3. Run fetch, pull, clone and branch in that order. Run Git, Enroute and
   Crab separately, then reverse the order for each operation. Launch only
   when the one-minute load average is at most nine. Observed starting
   values ranged from 4.0 to 8.9 on December 27, 2026 local time.
4. Check `verified_branches` and the process exit code before comparing
   timings. Each level used 100 measured read bursts or 30 measured
   seconds after warmup. Fetch and pull published a fresh 1 KiB change
   per burst on a 1 MiB seed. Every reader checked the commit, and pulls
   also checked the worktree bytes. ForgeMark timed full clones and
   independent 1 KiB branch pushes.
