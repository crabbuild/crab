# Linked Format 2 capsule bundles on RustFS

**Keep rollout gated.** On December 21, 2026, all 80 immediate fetch and
pull samples used 17–30 requests. All 4,000 candidate pushes used exactly
four. Kubernetes push p95 rose 29.5 ms and crossed 200 ms. With a
[push update](#push-latency-follow-up) it measured 118.63 ms at a similar host
load. A Redis replay on a busier disk stayed above 200 ms with and without
bundles. More upload bytes and slower repacks also need attention.

## Reads before repack

Each range covers both fetch and pull. Counts include all requests observed
by the proxy, including admission writes and listing. The last column sums
the 40 immediate operations per repository and version, including extra
probes between bundles.

| Repository | Version | 96 updates | 128 | 250 | 500 | Total |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Redis | Baseline | 104–106 | 136–141 | 260–266 | 510–525 | 8,967 |
| Redis | Bundles | 18–20 | 22–24 | 23–26 | 23–30 | 946 |
| Kubernetes | Baseline | 104–106 | 138–144 | 260–266 | 510–516 | 8,928 |
| Kubernetes | Bundles | 18–22 | 24–27 | 23–26 | 25–30 | 949 |

| Repository | Version | GET | PUT | LIST | MiB | Median fetch | Median pull |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Redis | Baseline | 8,770 | 117 | 80 | 403.38 | 2.612 s | 3.313 s |
| Redis | Bundles | 752 | 114 | 80 | 298.45 | 2.150 s | 3.058 s |
| Kubernetes | Baseline | 8,735 | 113 | 80 | 291.25 | 2.817 s | 4.019 s |
| Kubernetes | Bundles | 752 | 117 | 80 | 217.82 | 2.791 s | 3.587 s |

Each median covers 20 operations. No HEAD or DELETE occurred in this set.
Fewer requests did not consistently reduce latency. At 128 pending updates
Kubernetes median pull went from 2.928 to 3.055 s. At 500 it fell from
5.307 to 4.976 s. Each of those comparisons has four observations per arm.

## One-shot push costs

Each row includes 4,000 GETs, 4,000 PUTs and zero other requests, retries or
background operations. The last column measures the immutable capsule bodies
uploaded before any later reclamation. Physical disk usage depends on storage
overhead, retention and GC.

| Repository | Version | Pushes/s | Median | p95 | p99 | Max ref | Total MiB | Capsules MiB |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Redis | Baseline | 14.15 | 46.50 ms | 107.40 ms | 327.90 ms | 1,796 B | 99.22 | 91.41 |
| Redis | Bundles | 16.94 | 47.52 ms | 104.62 ms | 324.68 ms | 1,796 B | 154.71 | 146.90 |
| Kubernetes | Baseline | 11.56 | 59.17 ms | 173.88 ms | 324.09 ms | 1,790 B | 75.88 | 68.07 |
| Kubernetes | Bundles | 11.92 | 59.41 ms | 203.37 ms | 349.94 ms | 1,791 B | 114.49 | 106.68 |

One baseline stall dominated each raw throughput comparison. Redis update
1,597 took 23.43 s and Kubernetes update 97 took 10.07 s, with 21 and 36 ms
of recorded proxy time respectively. Excluding the slowest pair per repository
as a sensitivity check gives 16.96 → 16.96 Redis pushes/s and 12.27 → 11.96
Kubernetes pushes/s. Removing the slowest 1% of pairs by the slower arm gives
17.93 → 17.51 and 13.08 → 12.70. All samples remain in the table.

The 56 bundle-bearing pushes per repository added a median 7.96 ms in Redis
and 6.30 ms in Kubernetes versus the same updates. Of 103 Kubernetes candidate
pushes at or above 200 ms, only three carried bundles. Median proxy time for
those 103 was 25 ms. Across all Kubernetes pushes, proxy p95 was 43 → 42 ms
and CLI internal p95 was 151 → 176 ms. This points to client work or scheduling.
It does not establish which caused the regression.

One-minute host load sampled every 25 pushes ranged from 3.34 to 11.41
(median 5.01) for Redis and 4.04 to 10.26 (median 7.73) for Kubernetes.
Sampled compiler and linker CPU peaked at 698% and 296% respectively.
Interleaving reduces exposure to drift but does not eliminate contention.

## Push latency follow-up

Most slow pushes waited on the client, not on storage. Of the 103 above, 101
spent more time in the client, as did 65 of the 68 slow baseline pushes. Both
versions had the same two delays:

- They read new commits, trees and blobs from the source pack one at a time.
  When the pack was not cached, each disk read waited for the one before it.
- 917 of the 4,000 updates started `git rev-list` to find the new commits.

[Push](../../../crates/crab-cli/src/git/capsule_push/mod.rs) now warms each
tree depth with up to eight parallel lookups before the verified reads. It
finds the new commits in process when that takes at most 1,024 commit reads.
All 4,000 updates selected the same commits and objects as before, and none
started `git rev-list`.

| Repository | Version | Pushes/s | Median | p95 | p99 | 200 ms or more |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Redis | Baseline | 9.91 | 66.84 ms | 241.00 ms | 611.77 ms | 126 |
| Redis | Bundles, updated push | 9.37 | 68.53 ms | 217.42 ms | 572.47 ms | 105 |
| Kubernetes | Baseline | 11.73 | 53.98 ms | 124.84 ms | 364.97 ms | 45 |
| Kubernetes | Bundles, updated push | 13.50 | 51.26 ms | 118.63 ms | 337.00 ms | 40 |

Kubernetes completed 2,000 pairs and met the 200 ms target. Redis was stopped
after 1,750 pairs, when other builds had raised the host load above 35. It
missed the target in both versions. Its disk was busier, and the same baseline
binary had measured 107.40 ms above.

Single stalls dominate raw throughput. Kubernetes update 84 took 26.0 s in the
baseline and 10.9 s with bundles. Redis update 1,574 took 13.7 s with bundles,
only 0.1 s of it inside the CLI. Removing the slowest 1% of pairs by the slower
arm gives 15.25 → 15.89 Kubernetes pushes/s and 10.95 → 10.88 for Redis.

Every push used four requests. With bundles, the 40 immediate Kubernetes fetch
and pull samples used 17–28 requests and the 38 Redis samples used 17–34. One
Redis pull exceeded 30. It spent four extra requests on two admission slots
that were already taken.

Bundles add one local write to most pushes, and a busy disk can hold up any
local write. In Redis, 1,698 pushes made that write. Of these, 66 took 100 ms
or more between the stored capsule and the audit record, against 31 for the
same updates in the baseline. The 52 pushes that carried a bundle skip the
write and showed no extra wait. Faster local reads offset the cost. Mean time
inside the CLI was 73.4 ms in the baseline and 73.2 ms with bundles (95%
interval of the difference −7.3 to 6.9 ms). On the quieter disk of the
Kubernetes run, the wait after the last upload had a p95 of 3.7 ms in the
baseline and 4.2 ms with bundles.

The target still depends on the host. Both versions had a p95 above 200 ms in
two of the eight 250-push stretches for Kubernetes and four of seven for Redis.
In a separate Kubernetes replay with load rising to 17.5, bundles without and
with the update had a p95 of 221.26 → 215.57 ms.

These replays follow the method below with two differences. Pairs pause while
the one-minute load is above 10, for 1,141 s in Redis and 505 s in Kubernetes.
Load otherwise ranged from 6.45 to 10.02 (median 7.98) and from 6.08 to 10.69
(median 7.53). Binaries are linked into the run directory instead of copied.
The updated push was built on `1bfdea10c4b`, with SHA-256
`c61dcef9ad26daf0c24380278f46bfb82e2692a1e0142bb6ee734aa0da909372`.

## Maintenance and recovery

| Repository | Repack requests, four runs | Repack MiB | Median repack | Median post-repack fetch | Median post-repack pull |
| --- | ---: | ---: | ---: | ---: | ---: |
| Redis | 2,071 → 2,143 | 340.29 → 355.55 | 3.00 → 3.74 s | 3.25 → 3.19 s | 4.02 → 4.03 s |
| Kubernetes | 2,062 → 2,110 | 301.43 → 318.21 | 6.30 → 7.42 s | 2.29 → 3.52 s | 3.83 → 4.94 s |

Repack verifies originals and uses range reads for runs over 1 MiB. The
first Kubernetes candidate repack took 74.87 s. Both releases used 67 requests
per repository GC and 13 per final cold clone before and after GC. Audit
verification and full Git checks passed. Remote fsck found no errors or repairs.
Kubernetes passed strict Git fsck. Redis strict fsck reported a zero-padded
mode in tree `1f9ef1b6556b375d56767fd78bf06c7d90e9abea` on both releases.
Its bytes matched the source tree exactly.

## Replay method

Both releases used linked Format 2. Build the CLI with
`cargo build --release --locked -p crab-cli --bin crab` and use that binary
for both `crab` and `git-remote-crab`. The baseline was `a8dc6710138` and
the candidate applied the [bundle writer](../../../crates/crab-write/src/capsule_protocol/bundle.rs)
and [verified reader](../../../crates/crab-metadata/src/capsule_protocol/run/bundle.rs)
to that tree. The SHA-256 digests stayed unchanged throughout both runs.

| Release | SHA-256 |
| --- | --- |
| Baseline | `a418eb6e47807b7ff957e780705bac00243d48220573a1c351687a8d4db40e55` |
| Bundles | `c483432eb423cfadabb9cb2c956ebdc2b9cc75bf97da0cb945a80b38f5fd146d` |

1. Use a fresh native RustFS instance on the internal SSD for each pair,
   independent prefixes, working copies and caches on the workspace volume,
   and separate [counting proxies](../../scripts/e2e/run_concurrent_push_smoke.py)
   for each writer, fetch and pull. Leave concurrent host workloads running.
2. Walk `git rev-list --first-parent --reverse --parents <tip>`. Use the
   first two commits for setup and grant registration, then repack. Exclude
   those two pushes (34 and 10 requests), the seed repack and client setup.
   Set `crab.autoMaintenance=false` in both repositories.
3. Alternate which version pushes first on every commit. Run one process per
   `crab push origin <oid>:refs/heads/main --json`. Assert one accepted ref,
   two GETs, one capsule PUT and one conditional ref PUT, all successful.
   Throughput divides 2,000 by total time inside that arm's push commands.
   Use nearest-rank p95 and p99. Body bytes include requests and responses.
4. Start independent `git fetch origin` and `crab pull --remote origin --branch main --json`
   clients concurrently for both releases at 96, 128, 250 and 500 pending
   updates. Add one probe per window at 18, 171, 110 and 52 respectively
   (Python random seed 1019). These probe positions informed the final
   spacing. They are regression cases, not independent holdout samples.
5. Repack only after each 500-update read. Measure a separate post-repack
   fetch and pull from the previous checkpoint. Catch up the other clients
   between windows. The [operation samples](capsule-bundles-rustfs.csv)
   exclude these catch-up calls. Range GETs are a subset of GETs.
6. Check each reader's tip, connectivity and complete reachable object set,
   plus a clean pull diff. Verify audit history after repack. Run remote fsck and check a
   fresh lazy clone before and after repository-scoped GC. Compare each final clone
   with the source object set and 32 sampled blobs. The GC run uses normal
   grace periods and does not demonstrate reclamation after expiry.

| Source | First-parent tip | Measured merges |
| --- | --- | ---: |
| Redis | `dee0b939fcd6650edfd8705f0685cd8430750085` | 162 |
| Kubernetes | `c93fb4e309aba8d8562dcd4c73cc162637278ac2` | 1,937 |

This exercise covers a single Git writer with a branch grant. Multiple writers,
a missing local cache, larger runs or reads late in a group can increase request
counts. For example, 60 individual pushes can follow a bundle before the next
one. No checkpoint or background worker ran inside a measured window.
The [storage guide](../../../crates/crab-cli/docs/storage.md#fetch-pending-updates-before-a-checkpoint)
describes cache limits and reader compatibility.
