# Managed Git push costs with exclusive GC pins

[Measurements](forgemark-managed-pin-transfer-rustfs.json) · [Previous PR benchmark](forgemark-managed-push-handoff-rustfs.md) · [Publication design](../../../crates/crab-server/DESIGN.md#group-independent-git-pushes)

**Four writers reached 13.78 pushes/s, up from 7.92 on the previous
PR head. Stock Git reached 48.40.** One writer reached 4.10, up from
2.86. Both Linux run orders improved, with 2,145 successful timed
pushes on the new build. The native Mac runs were less consistent.
The object store still determines when refs are visible.

On disk-backed Linux RustFS, four-writer requests per receive fell
22.2%, from 63.30 to 49.25. Range reads fell from 17.93 to 5.90 and
pin PUTs from 1.01 to 0.51. Including the idle window brings the new
total to 49.35. The five-request goal remains open.

Mean four-writer PUT time fell from 9.8 to 6.2 ms on the shared host.
The code and storage latency both changed. Response data rose from
835.8 to 898.8 KiB per receive as the faster run accumulated more
history. The next targets are the 27.35 GETs and 11.00 PUTs per receive.
With 99.5% already grouped, a longer batching delay offers little room.

## ForgeMark results

ForgeMark drove stock Git smart HTTP over loopback HTTPS. Each writer
pushed one random 1 KiB file per commit to its own branch. Rates count
successful pushes in 60 timed seconds per run, after 10 seconds of warmup.
Crab served private repositories with Cellar 0.2.6 and counted RustFS.
Git CGI and Enroute single-node dev mode used local disk.

- **linux** pools two pairs on the [CLI study's disk-backed RustFS configuration](linked-refs-rustfs.md#rustfs-write-placement-and-verified-history-reuse).
  VM2 ran the old PR first. VM3 reversed the order.
- **native-all** includes all three pairs on the shared Mac. I started a
  separate VM during new-linkB. That run recorded two HTTP 429s including
  warmup, no accepted groups and just three timed successes at each level.
  **native** reports A and the reverse-order repeat C, excluding both sides
  of B. Four-writer throughput rose in A and C. Single-writer throughput
  fell in both. Including B reverses the four-writer result.
- **reset** preserves the first Linux pair with the default branch policy.
  ForgeMark [resets its repository every 128 commits](https://github.com/entireio/forgemark/blob/e5a1eb0d8f43/internal/bench/agent.go#L97-L101)
  and force-pushes an orphan history. The old build recorded exactly 128
  successful receives per writer including warmup, consistent with that reset. ForgeMark
  classified 132 and 362 timed rejections as CAS failures. The updated
  run stayed below that boundary. These rates cannot measure contention.
  The corrected Linux fixture permits rewrites only on disposable load
  branches. All native runs were below the boundary.

Grouped is the percentage of HTTP 200 receive-pack responses in accepted
multi-writer decisions. Calls and PUTs divide observed storage operations
by all such responses, including warmup. An HTTP 200 can include a Git
rejection. Calls+idle includes 20 extra seconds after each writer level.

| Fixture | Server | Writers | OK/tries | Pushes/s | Grouped | PUT | Calls | Calls+idle |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| native | 7b61578 | 1 | 43/43 | 0.358 | 0.0% | 27.42 | 96.58 | 105.42 |
| native | Updated | 1 | 35/35 | 0.292 | 0.0% | 25.79 | 88.13 | 100.62 |
| native | 7b61578 | 4 | 98/98 | 0.817 | 92.7% | 15.06 | 72.24 | 77.11 |
| native | Updated | 4 | 136/136 | 1.133 | 94.6% | 13.66 | 53.99 | 58.21 |
| native-all | 7b61578 | 1 | 86/86 | 0.478 | 0.0% | 25.80 | 89.15 | 96.02 |
| native-all | Updated | 1 | 38/38 | 0.211 | 0.0% | 28.58 | 99.62 | 114.22 |
| native-all | 7b61578 | 4 | 190/190 | 1.056 | 94.4% | 14.08 | 68.95 | 72.92 |
| native-all | Updated | 4 | 139/139 | 0.772 | 91.5% | 14.96 | 59.39 | 65.26 |
| linux | 7b61578 | 1 | 343/343 | 2.858 | 0.0% | 21.70 | 72.15 | 72.50 |
| linux | Updated | 1 | 492/492 | 4.100 | 0.0% | 19.55 | 61.47 | 62.30 |
| linux | 7b61578 | 4 | 950/950 | 7.917 | 99.1% | 11.64 | 63.30 | 64.17 |
| linux | Updated | 4 | 1653/1653 | 13.775 | 99.5% | 11.00 | 49.25 | 49.35 |
| controls | Git 2.50.1 | 1 | 762/762 | 12.700 | – | – | – | – |
| controls | Enroute 0.4.2 | 1 | 2078/2078 | 34.633 | – | – | – | – |
| controls | Git 2.50.1 | 4 | 2904/2904 | 48.400 | – | – | – | – |
| controls | Enroute 0.4.2 | 4 | 2451/2451 | 40.850 | – | – | – | – |
| reset | 7b61578 | 1 | 94/226 | 1.567 | 0.0% | 14.58 | 53.20 | 53.43 |
| reset | Updated | 1 | 85/85 | 1.417 | 0.0% | 20.13 | 62.71 | 63.40 |
| reset | 7b61578 | 4 | 369/731 | 6.150 | 58.0% | 9.12 | 49.90 | 49.98 |
| reset | Updated | 4 | 228/228 | 3.800 | 98.2% | 11.53 | 49.34 | 51.91 |

## Storage costs

GET excludes RANGE and LIST. POST includes batch deletes. HTTP 412
conflicts are already counted in the corresponding verbs. KiB-in and
KiB-out are request and response bodies per receive. The active sample
starts before warmup and ends 300 ms after ForgeMark exits. It includes
ref discovery, background work, retries, rejects and cleanup. Idle totals
include delayed maintenance. Setup, restart and verification are outside
the cost window. No persistent objects were added. Retained disk usage
was not measured.

| Fixture | Crab | Writers | GET | RANGE | HEAD | LIST | PUT | POST | DELETE | 412 | KiB-in | KiB-out |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| native | 7b61578 | 1 | 42.52 | 10.31 | 1.56 | 10.77 | 27.42 | 4.00 | 0.00 | 0.04 | 54.2 | 66.9 |
| native | Updated | 1 | 42.85 | 3.97 | 1.77 | 11.64 | 25.79 | 2.10 | 0.00 | 0.00 | 48.1 | 44.7 |
| native | 7b61578 | 4 | 30.52 | 18.10 | 0.70 | 6.74 | 15.06 | 1.12 | 0.00 | 0.01 | 43.9 | 160.4 |
| native | Updated | 4 | 27.72 | 5.27 | 0.55 | 6.16 | 13.66 | 0.64 | 0.00 | 0.03 | 39.0 | 99.1 |
| native-all | 7b61578 | 1 | 38.92 | 9.97 | 1.16 | 9.31 | 25.80 | 4.00 | 0.00 | 0.02 | 64.0 | 77.7 |
| native-all | Updated | 1 | 48.53 | 4.33 | 2.36 | 13.69 | 28.58 | 2.13 | 0.00 | 0.02 | 48.1 | 47.9 |
| native-all | 7b61578 | 4 | 29.04 | 18.05 | 0.54 | 6.15 | 14.08 | 1.08 | 0.00 | 0.01 | 45.7 | 217.1 |
| native-all | Updated | 4 | 30.38 | 5.57 | 0.76 | 7.01 | 14.96 | 0.71 | 0.00 | 0.04 | 40.0 | 99.4 |
| linux | 7b61578 | 1 | 31.33 | 9.22 | 0.17 | 5.73 | 21.70 | 4.00 | 0.00 | 0.00 | 88.4 | 234.7 |
| linux | Updated | 1 | 30.16 | 4.06 | 0.13 | 5.58 | 19.55 | 2.01 | 0.00 | 0.00 | 97.1 | 270.5 |
| linux | 7b61578 | 4 | 28.12 | 17.93 | 0.07 | 4.53 | 11.64 | 1.01 | 0.00 | 0.02 | 74.9 | 835.8 |
| linux | Updated | 4 | 27.35 | 5.90 | 0.05 | 4.45 | 11.00 | 0.51 | 0.00 | 0.02 | 80.5 | 898.8 |

Selected PUTs per receive, mean PUT milliseconds and share of summed
storage service time follow. Concurrent operations overlap. The categories
exclude other writes such as individual ref leases, heads and leaf uploads.

| Fixture | Crab | Writers | Pins | Plan | Policy | LFS | Txn | Cellar | Transfer | PUT-ms | PUT-share |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| native | 7b61578 | 1 | 4.00 | 2.00 | 2.00 | 2.00 | 3.00 | 4.60 | 1.04 | 154.1 | 97.8% |
| native | Updated | 1 | 2.10 | 2.00 | 2.00 | 2.00 | 3.00 | 4.74 | 1.08 | 217.3 | 97.7% |
| native | 7b61578 | 4 | 1.12 | 2.00 | 0.62 | 0.62 | 0.94 | 1.74 | 1.03 | 205.4 | 96.1% |
| native | Updated | 4 | 0.64 | 2.00 | 0.58 | 0.58 | 0.87 | 1.28 | 1.03 | 190.0 | 98.7% |
| native-all | 7b61578 | 1 | 4.00 | 2.00 | 2.00 | 2.00 | 3.00 | 3.91 | 1.04 | 119.8 | 97.8% |
| native-all | Updated | 1 | 2.13 | 2.00 | 2.00 | 2.00 | 3.00 | 5.87 | 1.09 | 289.7 | 98.4% |
| native-all | 7b61578 | 4 | 1.08 | 2.00 | 0.59 | 0.59 | 0.89 | 1.40 | 1.01 | 174.9 | 96.7% |
| native-all | Updated | 4 | 0.71 | 2.03 | 0.63 | 0.63 | 0.94 | 1.77 | 1.08 | 237.5 | 98.9% |
| linux | 7b61578 | 1 | 4.00 | 2.00 | 2.00 | 2.00 | 3.00 | 2.23 | 1.00 | 6.4 | 58.9% |
| linux | Updated | 1 | 2.01 | 2.00 | 2.00 | 2.00 | 3.00 | 2.17 | 1.01 | 7.0 | 67.9% |
| linux | 7b61578 | 4 | 1.01 | 2.00 | 0.51 | 0.51 | 0.77 | 0.60 | 1.00 | 9.8 | 42.4% |
| linux | Updated | 4 | 0.51 | 2.00 | 0.51 | 0.51 | 0.76 | 0.56 | 1.00 | 6.2 | 44.9% |

The [GC test](../../../crates/crab-server/src/server/peer_e2e_tests/fence_requests.rs)
requires one pin create and one retirement per domain for a complete
eligible cohort. Branch creation still needs two pairs. Partial cohorts
also need separate decision pins. An uncertain command retains its pair
for recovery. The group drains all plan intent writes and the preparing
record before staging any head. The visibility CAS, immutable marker and
final ref epoch verification still precede success.

Small leaf uploads can reuse the CLI's checksum proof. A missing or
ambiguous receipt still requires verification by readback. Verified
capsules up to 64 KiB can supply subsequent sections from the bounded
cache. Larger bodies still use normal range reads. Pushes on larger
repositories may see fewer hits, more listing pages or more compaction.

**Remaining floor.** Each writer still claims and releases both plan
and ref locks, stores a leaf and intent, and conditionally writes its own
head. That is seven writes before shared work. The CLI's registered
Format 3 grants and direct linked-ref CAS cannot replace the managed
Format 2 replay protocol. Closing the gap needs a durable shared decision
and receipt format that readers, recovery and GC all understand.

## Per-run checks

Percentiles in milliseconds cover successful pushes. Each Crab test
restarted the server and compared a mirror against the advertised tips.
All runs verified six branches and passed strict Git fsck. These checks
do not cover same-branch contention, production cloud services or large
file throughput. Direct and hosted Git, native Xet and LFS recovery passed
separately. Preserve the entire object-store root including shared Xet
data and durable Cellar state for outstanding decisions and collaboration.

| Run | Writers | OK/tries | Pushes/s | p50-ms | p95-ms | PUT-ms | Receives | Grouped |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| old-linkA | 1 | 17/17 | 0.283 | 2993 | 8832 | 184.1 | 19 | 0 |
| old-linkA | 4 | 28/28 | 0.467 | 5663 | 10328 | 254.1 | 33 | 29 |
| new-linkA | 1 | 15/15 | 0.250 | 2182 | 15227 | 260.2 | 17 | 0 |
| new-linkA | 4 | 63/63 | 1.050 | 3106 | 4318 | 201.1 | 68 | 64 |
| new-linkB | 1 | 3/3 | 0.050 | 17555 | 22952 | 549.7 | 6 | 0 |
| new-linkB | 4 | 3/3 | 0.050 | 39640 | 42675 | 595.8 | 5 | 0 |
| old-linkB | 1 | 43/43 | 0.717 | 1129 | 2411 | 80.1 | 47 | 0 |
| old-linkB | 4 | 92/92 | 1.533 | 2355 | 4105 | 138.1 | 104 | 100 |
| new-linkC | 1 | 20/20 | 0.333 | 2766 | 3746 | 181.5 | 22 | 0 |
| new-linkC | 4 | 73/73 | 1.217 | 3157 | 4142 | 179.8 | 80 | 76 |
| old-linkC | 1 | 26/26 | 0.433 | 1741 | 4341 | 130.9 | 29 | 0 |
| old-linkC | 4 | 70/70 | 1.167 | 3181 | 4469 | 178.4 | 76 | 72 |
| old-linkVM2 | 1 | 80/80 | 1.333 | 507 | 2068 | 10.8 | 96 | 0 |
| old-linkVM2 | 4 | 341/341 | 5.683 | 584 | 1148 | 13.3 | 432 | 427 |
| new-linkVM2 | 1 | 132/132 | 2.200 | 278 | 922 | 13.8 | 167 | 0 |
| new-linkVM2 | 4 | 841/841 | 14.017 | 234 | 520 | 5.9 | 976 | 970 |
| new-linkVM3 | 1 | 360/360 | 6.000 | 150 | 259 | 4.2 | 415 | 0 |
| new-linkVM3 | 4 | 812/812 | 13.533 | 261 | 381 | 6.4 | 979 | 975 |
| old-linkVM3 | 1 | 263/263 | 4.383 | 212 | 324 | 4.9 | 313 | 0 |
| old-linkVM3 | 4 | 609/609 | 10.150 | 325 | 670 | 7.8 | 736 | 731 |
| git-linkA | 1 | 762/762 | 12.700 | 73 | 110 | – | – | – |
| git-linkA | 4 | 2904/2904 | 48.400 | 78 | 106 | – | – | – |
| enroute-linkA | 1 | 2078/2078 | 34.633 | 23 | 64 | – | – | – |
| enroute-linkA | 4 | 2451/2451 | 40.850 | 72 | 247 | – | – | – |
| old-linkVM1 | 1 | 94/226 | 1.567 | 221 | 707 | 8.1 | 260 | 0 |
| old-linkVM1 | 4 | 369/731 | 6.150 | 326 | 536 | 8.4 | 874 | 507 |
| new-linkVM1 | 1 | 85/85 | 1.417 | 533 | 1449 | 15.3 | 106 | 0 |
| new-linkVM1 | 4 | 228/228 | 3.800 | 930 | 2187 | 20.0 | 278 | 273 |

Idle requests below are totals, summed over the runs in each row.

| Fixture | Crab | Writers | GET | RANGE | HEAD | LIST | PUT | POST | DELETE | Calls |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| native | 7b61578 | 1 | 212 | 42 | 16 | 73 | 81 | 0 | 0 | 424 |
| native | Updated | 1 | 217 | 95 | 17 | 76 | 82 | 0 | 0 | 487 |
| native | 7b61578 | 4 | 241 | 105 | 20 | 66 | 99 | 0 | 0 | 531 |
| native | Updated | 4 | 273 | 153 | 20 | 81 | 98 | 0 | 0 | 625 |
| native-all | 7b61578 | 1 | 330 | 59 | 25 | 112 | 127 | 0 | 0 | 653 |
| native-all | Updated | 1 | 297 | 107 | 25 | 106 | 122 | 0 | 0 | 657 |
| native-all | 7b61578 | 4 | 382 | 178 | 30 | 106 | 150 | 0 | 0 | 846 |
| native-all | Updated | 4 | 420 | 185 | 30 | 119 | 145 | 0 | 0 | 899 |
| linux | 7b61578 | 1 | 69 | 4 | 8 | 44 | 20 | 0 | 0 | 145 |
| linux | Updated | 1 | 160 | 185 | 14 | 59 | 64 | 0 | 0 | 482 |
| linux | 7b61578 | 4 | 187 | 676 | 14 | 67 | 69 | 0 | 0 | 1013 |
| linux | Updated | 4 | 96 | 5 | 8 | 51 | 30 | 0 | 0 | 190 |

## Reproduce

Use the [pinned tools and build steps](forgemark-group-release-rustfs.md#reproduce).
From the repository root, set `BIN` to the release directory of
`7b615787bc5` or `c73b4649061` and use the same harness for both. The
updated build includes main through `1e78ada97dd`. This compares PR heads
and includes intervening upstream work. VM2 and VM3 used the harness
from `70b1e6fede3`. Native runs and VM1 used its parent.

```sh
python3 -B crab/scripts/e2e/benchmark_forgemark.py --targets crab --bin "$BIN" --writers 1 4 --seconds 60 --warmup 10 --settle-seconds 20
python3 -B crab/scripts/e2e/benchmark_forgemark.py --targets git enroute --writers 1 4 --seconds 60 --warmup 10
python3 -B crab/scripts/e2e/run_serverless_git_rustfs.py target/release/crab target/release/crab-server --interop
```

For the Linux runs the local launch wrapper replaced the native
`rustfs server --address HOST:PORT DATA` with the following container in
a dedicated four-vCPU, 4 GiB Colima VM. The harness supplied ephemeral
credentials and a loopback address. Each invocation used a new anonymous
disk volume. Stop the container on termination. Storage durability and
conditional writes stayed enabled.

```sh
docker run --rm -p "$ADDRESS:9000" -e RUSTFS_ACCESS_KEY -e RUSTFS_SECRET_KEY \
  -e RUSTFS_CONSOLE_ENABLE -e RUSTFS_STORAGE_CLASS_INLINE_BLOCK=1MiB \
  ghcr.io/rustfs/rustfs@sha256:bffcab0c9d647aab0055d1c69d340b202d0909966b385932d4ead1aeb7602858
```
