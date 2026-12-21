# Standalone linked-ref publication on RustFS

**Rollout remains blocked.** Redis met all four targets in one continuous
stream on December 20, 2026. Kubernetes exceeded the 200 ms p95 limit.
Both missed that limit when replayed in ten rounds on the shared Apple
Silicon host. Each replay covers 5,000 first-parent updates. These are
direct Git-only pushes with registered grants and verified checksum
receipts. They do not establish remote-cloud or large-file transfer latency.

## Continuous release streams

| Repository | Requests per push | Median | p95 | p99 | Largest ref |
| --- | ---: | ---: | ---: | ---: | ---: |
| Redis | 2.0184 | 49.09 ms | 171.08 ms | 515.33 ms | 1,706 B |
| Kubernetes | 2.0304 | 69.88 ms | 526.86 ms | 1,390.92 ms | 1,712 B |

The latest build opened the existing [audit log](../../../crates/crab-cli/src/audit.rs)
for append on each update, creating the directory only if needed. Reopening
keeps log rotation effective. The write still precedes acknowledgment.
In 125 paired local 512-byte append probes this reduced p95 from 80.54
to 55.57 ms. The replay also changed the maintenance schedule and host
load varied, so the complete runs do not isolate this change.

All 10,000 acknowledgments matched the submitted commit. Every update
used one capsule PUT and one conditional ref PUT. Redis needed an
additional pair of GETs 46 times, Kubernetes 76 times. No push exceeded
four requests. Redis sent 531.70 MB and received 0.13 MB. Kubernetes
sent 812.41 MB and received 0.20 MB. These totals exclude creating and
registering the second branch, which cost 36 and 51 requests respectively.

| Time at p95 | Redis | Kubernetes |
| --- | ---: | ---: |
| Preparation | 57.55 ms | 240.15 ms |
| Capsule upload | 21.46 ms | 37.49 ms |
| Conditional ref write | 18.89 ms | 14.32 ms |
| Response through acknowledgment | 74.17 ms | 87.35 ms |

Preparation alone exceeded 200 ms for 288 Kubernetes pushes. Of 556
updates taking at least 200 ms, preparation dominated 344, acknowledgment
126, conditional writes 46 and upload 40. Across the continuous and
ten-round trials, 288 of the same commits took at least 200 ms both times.
Of these, 264 produced capsules of at least 512 KiB in the continuous run.

The seed and final fetches matched the expected commits. Both incremental
clones passed Git connectivity checks. Both writers verified 10,104 audit
events including the earlier replay and setup. The incremental clones
already had the objects from main. The cold clone evidence below applies
to the ten-round runs.

## Release results with maintenance every 500 pushes

| Repository | Merges | Requests per push | Median | p95 | p99 | Largest ref |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Redis | 493 | 2.0528 | 66.85 ms | 262.92 ms | 688.09 ms | 1,795 B |
| Kubernetes | 4,773 | 2.0364 | 66.23 ms | 502.29 ms | 1,319.42 ms | 1,799 B |

The last 1,000 pushes measured 61.85 / 228.78 ms median / p95 for Redis
and 63.93 / 710.76 ms for Kubernetes. The [500-push windows](linked-refs-rustfs.csv)
include three earlier Redis runs. Rows marked `final` use the ten-round
16 MiB input build. Rows marked `audit` use the newer continuous release.
Blank fetch and repack cells mean those operations did not run at that boundary.

Every scored update produced one successful capsule PUT followed by one
successful ref PUT with `If-Match`. Redis used 264 GETs and Kubernetes
used 182 GETs. Each pair captured root and ref at startup or renewal.
The remaining 4,868 Redis and 4,909 Kubernetes updates required only
the two writes. No scored push issued HEAD, LIST, DELETE, multipart
requests or foreground compaction. Initial publication and branch
registration are separate actions. Registration took nine requests.

| Time at p95 | Redis | Kubernetes |
| --- | ---: | ---: |
| Preparation | 111.88 ms | 419.06 ms |
| Capsule upload | 54.82 ms | 47.57 ms |
| Conditional ref write | 31.15 ms | 23.89 ms |
| Response through acknowledgment | 102.36 ms | 27.51 ms |

Of 658 Kubernetes updates taking at least 200 ms, 610 spent the most
time in preparation. Redis had 414 such updates, including 198 dominated
by preparation and 153 dominated by acknowledgment. Concurrent builds
and other workloads shared the host and USB SSD. Their effects were not
isolated. The slowest Redis push took 13.08 s even with two requests.

## Costs outside publication

| Operation across all ten rounds | Redis requests | Redis MB | Kubernetes requests | Kubernetes MB |
| --- | ---: | ---: | ---: | ---: |
| Push | 10,264 | 532.4 | 10,182 | 812.8 |
| Fetch | 26,769 | 527.3 | 26,759 | 818.9 |
| Repack | 16,874 | 3,917.1 | 16,983 | 8,352.7 |

MB includes request and response bodies in decimal units. Fetch used
26,728 / 26,717 GETs, 21 / 22 PUTs and 20 LISTs respectively.
Repack used 16,729 GETs and 20 LISTs for each project, with 31 / 20
PUTs and 94 / 214 multipart operations. Moving compaction to explicit
maintenance leaves substantial read and rewrite costs at this cadence.

## Integrity

All 20 incremental fetches matched their expected tips and passed
connectivity checks before repack. Both projects passed remote Crab
fsck at the seed and after the last repack. Each writer verified all
5,102 audit events including setup.

| Independent clones | Cold / warm time | Reachable object IDs per clone | Sampled blobs per clone |
| --- | ---: | ---: | ---: |
| Redis | 83.78 / 22.77 s | 75,985 | 32 |
| Kubernetes | 229.99 / 79.71 s | 1,700,877 | 32 |

All four tips, complete object sets and sampled bytes matched the sources.
Kubernetes passed strict Git fsck. Redis strict Git fsck exited 4 on the
source and clones for `zeroPaddedFilemode` in tree
`1f9ef1b6556b375d56767fd78bf06c7d90e9abea`. The tree bytes and diagnostic
matched exactly. Ordinary full Git fsck passed. This strict failure
remains visible in the qualification result.

## Where the time went

The initial Redis release measured 86.68 ms median and 312.85 ms p95
across 5,000 fresh processes. Of these, 4,999 used four requests. The
vector-sets merge at position 4,218 used 525, taking the mean to 4.1042.
Its 61,372,503-byte blob fit the per-object bound, but the verified walk
read 71,028,767 bytes and exhausted the cumulative 64 MiB budget.
Catalog reads, multipart upload and readback followed.

- The [direct writer](../../../crates/crab-cli/src/git/capsule_push/mod.rs)
  now allows 128 MiB of cumulative candidate reads. The per-object
  allocation limit for the probe stays at 64 MiB. Incomplete probes
  still require catalog evidence.
- For direct creates the [S3 adapter](../../../crates/crab-storage/src/s3_upload.rs)
  can send up to 128 MiB in one conditional PUT. A missing checksum
  receipt still requires verification. Larger writes retain multipart
  handling. Other immutable creates retain the 32 MiB threshold.
- [Streams](../../../crates/crab-cli/docs/storage.md#stream-consecutive-git-updates)
  can resume an existing grant at startup or renewal. The first update
  uses fresh root and ref reads. Only an acknowledged predecessor can
  authorize a successor without those reads. Every publication still
  needs an exact conditional write.

In an intermediate release the Redis merge used two writes, including
a verified 57.8 MB capsule. Across the entire stream, the default RustFS
configuration measured 26.57 ms median and 226.11 ms p95. Upload was
the largest phase in 176 of 289 updates at or above 200 ms. Median
upload time rose from 4 ms below 128 KiB to 51 ms for 128–256 KiB. The same release with
a 1 MiB inline limit measured 17.45 ms median and 61.96 ms p95 across
5,000 updates. Shared host load varied between runs.

### Kubernetes preparation

An intermediate Kubernetes trial measured 307.07 ms p95 over its
first 1,000 updates. It was stopped after 1,042 acknowledgments and
excluded from the completed runs. The [verified Git pack builder](../../../crates/crab-cli/src/git/capsule_push/small_pack.rs)
now retains at most 16 MiB of input, with separate 4 MiB limits for
one object and the compressed pack. The 1,024-object cap, full pack
reconstruction and pointer inspection remain in place.

This trades bytes for less local work. The first 1,000 Kubernetes
capsules grew from 118.1 to 129.4 MB. In an isolated comparison on
25 affected merges, median in-process encoding and verification took
71 ms after the object walk. Native `git pack-objects --revs --stdout`
alone took 333 ms. The resulting packs totaled 28.0 versus 17.2 MB.
These selected cases measure generation cost only. The comparison
does not establish an end-to-end speedup across the repository.

Caching decoded objects did not consistently improve paired walks.
A separate local pack without deltas required another 935 MiB and
also showed no consistent gain. Neither optimization was adopted.

For a separate compression probe, select every fifth Kubernetes capsule
of at least 512 KiB in the continuous replay. Of 80 Git revision ranges,
49 fit the in-process input limits. Alternating the encoder order twice
per input, fast zlib reduced median encoding time from 48.18 to 20.48 ms.
Output grew from 54.19 to 83.44 MB, which would increase transfer and
retained storage. The release keeps the existing compression level.

### Kubernetes tuning trial

On the same volume, restart RustFS with
`RUSTFS_STORAGE_CLASS_INLINE_BLOCK=4MiB`. Run
`git config --local pack.compression 1` only in the disposable writer.
Repeat the continuous
procedure on `refs/heads/continuity`. The setting affects native Git
pack generation. The in-process encoder remains unchanged.

| Pushes | Requests per push | Median | p95 | p99 | Largest ref |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 5,000 | 2.0240 | 55.97 ms | 404.26 ms | 1,174.91 ms | 1,712 B |

All updates used two PUTs, with two additional GETs on 60 updates.
Preparation measured 189.17 ms at p95 and dominated 294 of the 457
slow updates. Upload p95 was 59.85 ms. Capsule bodies grew from 806.02
to 878.78 MB. The changes ran together under varying load, so neither
setting can be credited individually. Neither is a new default.

The final fetch matched the source tip and passed Git connectivity
checks. It took 3,345 requests with both continuous histories present.
The writer verified all 15,106 audit events.

Matching by commit ID, 257 updates took at least 200 ms in **all three**
full Kubernetes replays. Of those, 248 had capsules of at least 512 KiB
in the first continuous run. The 200 ms target allows only 250 such
delays across the entire sample. Further work needs to reduce the cost
of large merge preparation as well as local and storage waits.

## Reproduction

Build from the working tree on `f775c396414` with
`cargo build --release --locked -p crab-cli --bin crab`. Use the same
executable for `git-remote-crab`. The ten-round binary SHA-256 was
`1672718eafca5940a3667f1cc4e35a50b4e9508ecccf6b56f5bc1596d98d3c7f`.
The continuous binary SHA-256 was
`8580ee1e39e68071e2fef4cc8985eea32d93ade7fb39310cb719b69a72d387ff`.

Use Apple Git 2.50.1 with the Command Line Tools directory first on
`PATH`. The macOS Git launcher added around 10–12 ms per child process
in paired configuration and revision-list probes. Use the arm64 RustFS
1.0.0 image from the [5,000-update qualification](capsule-v2-kubernetes-5000-rustfs-ga.md)
on a four-vCPU, 4 GiB Colima VM with a disk-backed volume. For the
tuned runs set `RUSTFS_STORAGE_CLASS_INLINE_BLOCK=1MiB` on the disposable
object store. Keep checksum verification, conditional creates, ref
preconditions and storage durability settings unchanged.

| Source | Seed | Last commit |
| --- | --- | --- |
| Redis | `71295ee305345fba9a73766b6fc084b2c15bc303` | `38087a9f7f900eeb490297096c6a24b85f8e7d97` |
| Kubernetes | `26135216e7c82d1d30b5725582d8db5c45cfe281` | `eaef64acb64570986153721cfdac4a390432addc` |

1. Create a disposable shared Git clone of the source without checking
   out files. Use a new remote prefix, enable local `crab.directRefGrants`
   and [upgrade the empty repository](../guides/repository-recovery.md)
   to linked refs. Keep the original repository read-only.
2. Publish the 101st first-parent ancestor of the seed and repack.
   Register the branch with the next push, advance another 100 updates
   and repack at the seed. Clone into an empty client cache, check Git
   objects and run remote `crab fsck --jsonl`.
3. Replay the final 5,000 commits from `git rev-list --reverse --first-parent`
   in ten groups of 500. Advance the disposable local main before each
   measurement. For a fresh process use
   `crab push --json origin main:refs/heads/main`. For streaming run
   `crab push origin --stdin refs/heads/main` once per group and wait for
   the exact `ok <oid>` acknowledgment before sending another ID. Include
   startup on the first update, admission renewals and exit on the last.
4. After each group, fetch from the incremental clone, compare
   `origin/main` with the source commit, run Git connectivity checks and
   only then run `crab repack --json`. Keep fetch and maintenance outside
   push timing. Count their requests and bytes separately.
5. Clone twice into new directories with `crab clone --lazy`, first with
   an empty cache and then with the same cache. Compare the tip, full
   reachable Git object set and 32 sampled blob contents per clone against
   the source. Run full strict Git fsck and remote Crab fsck.
6. For the continuous trial, use the newer build on the same repository.
   Push the seed's first parent and then the seed to a new branch,
   `refs/heads/continuous`. Fetch and verify the seed. Submit the same
   5,000 full commit IDs to one `crab push origin --stdin refs/heads/continuous`
   process. Wait for each exact acknowledgment. Include startup, renewal
   and shutdown. Leave the local main unchanged. Fetch that branch once
   at the end, compare `FETCH_HEAD`, run `git fsck --connectivity-only`
   and verify the writer with `crab audit verify --json`.

Use the [HTTP request counter](../../scripts/e2e/run_concurrent_push_smoke.py)
with monotonic timestamps before and after forwarding each request.
Count all attempts, including retries, range requests and multipart calls.
Measure wall time from process start or input submission through exit
or acknowledgment. Use the median and nearest-rank p95 across individual
updates. Preparation includes local work before the capsule PUT, after
any origin reads. It can include scheduling and local transport time.
Phase percentiles do not add up to an end-to-end percentile.
