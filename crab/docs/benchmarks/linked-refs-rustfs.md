# Standalone linked-ref publication on RustFS

Both continuous streams met the four push targets on December 21, 2026.
**Keep rollout gated.** Kubernetes missed p95 under concurrent build
load. The results cover direct Git-only pushes with registered grants,
local RustFS and checksum receipts. They do not establish remote-cloud,
large-file transfer or periodic-maintenance latency.

## Verify publication and recovery together

On macOS or Linux, build the CLI and put Git, Git LFS, RustFS and
the AWS CLI on PATH. Point `TMPDIR` at a scratch directory on the build
volume. The [qualification script](../../scripts/e2e/run_linked_refs_rustfs.py)
starts a private loopback RustFS with disposable credentials. Run from
the repository root.

```sh
python3 crab/scripts/e2e/run_linked_refs_rustfs.py target/debug/crab
```

The test verifies that a new repository uses linked format 2. It checks
that offline upgrade preserves the current ref epoch and refuses configured
replicas before making storage requests. After a checkpoint, it checks
128 consecutive one-shot pushes for two GETs, two PUTs and a ref body
of at most 4 KiB each. This budget excludes registration, large files
and maintenance. After the burst, a background checkpoint must clear
the pending updates and preserve the last tip. The proxy reports request
counts and body bytes separately for pushes and the full maintenance pass.

A competing push, repository GC and an in-place storage handoff each
invalidate a paused ref update. After the reverse handoff, explicit repack
and GC, a fresh clone must recover the final tip and exact Xet and LFS
bytes. The handoff uses two storage roots in the same bucket. It does
not qualify serving linked repositories through Crab Server.

## December 21 release replays

| Repository | Requests per push | Median | p95 | p99 | Largest ref | Updates/s |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Redis | 2.0040 | 12.44 ms | 48.35 ms | 118.10 ms | 1,795 B | 48.0 |
| Kubernetes | 2.0100 | 25.25 ms | 156.01 ms | 475.28 ms | 1,800 B | 19.8 |

The [provider trial](#rustfs-write-placement-and-verified-history-reuse)
informed the 1 MiB inline threshold. Leave Git compression unchanged.
The release SHA-256 was
`cb85499bf9060c94abd30b5360882f81c4437e60897c8879fbed81f2dacc1826`.
For both streams, use the [sources below](#full-replay-reproduction)
in separate fresh prefixes. Publish the parent of the seed on main,
repack, register main by pushing the seed and repack again. Seed setup
used the previous release. Clone the seed, check connectivity and run
step 6 on main for 5,000 commits without intermediate maintenance.
Stop local builds and tests before timing. Measure throughput across
the entire stream, including the harness between acknowledgments.

| Repository | GET | PUT | Sent / received bytes | Preparation p95 | Capsule PUT p95 | Ref PUT p95 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Redis | 20 | 10,000 | 532,029,841 / 25,784 | 29.69 ms | 5 ms | 4 ms |
| Kubernetes | 50 | 10,000 | 898,426,548 / 68,811 | 120.33 ms | 15 ms | 5 ms |

All 10,000 exact acknowledgments followed one conditional capsule create
and one conditional ref replacement. Only 35 updates also needed two
GETs. No HEAD, LIST, DELETE, multipart request or retry occurred during
the streams. Redis update 4,218 used two requests. Of 192 Kubernetes
updates at or above 200 ms, preparation dominated 170.

A separate run with concurrent compilation and 4 MiB inline storage
used release `88e17e932e59739d262a3258e57adc74dbcb17c92bcb48b4d6556f558c87ef69`
before fetch batching. Redis measured 23.28/134.42 ms median/p95
and 2.0092 requests. Kubernetes measured 51.63/309.62 ms and 2.0184
requests. Preparation dominated 299 of 381 slow Kubernetes pushes.
Both had a four-request maximum. Shared load and placement varied.
The full runs cannot isolate the effect of either change.

### One-commit follow-up fetch

Fetch main in the seed clone after all 5,000 pushes. Compare
`FETCH_HEAD` with the expected tip and run `git fsck --connectivity-only`.
Verify the writer's audit log. Commit the same tree with the final
tip as its sole parent, push it and repeat the fetch from a fresh
helper process. Intersect requested keys with all 5,000 capsule PUT
keys from the stream.

| Repository | First catch-up requests | Follow-up without retention | Follow-up with retention | Response bytes before → after | Local batch bytes |
| --- | ---: | ---: | ---: | ---: | ---: |
| Redis | 20,102 | 10,014 | 12 | 31,389,291 → 14,556 | 34,684,278 |
| Kubernetes | 21,023 | 11,002 | 13 | 40,865,453 → 15,693 | 43,735,640 |

The first trial precreated `CRAB_CACHE_DIR` with mode 0755. The private
cache rejected that directory and fetch used origin. For the repeat,
create the cache directory with mode 0700. Both trials used the same
batched reader. Cold catch-up still fetched the history, transferring
513,330,413 bytes for Redis and 965,758,159 bytes for Kubernetes in
the repeat.

Neither warm reader requested a historical capsule. Both used three
ordinary GETs including the absent replica-discovery probe, two LISTs
and two admission PUTs. The remaining GETs covered one checkpoint
range and four or five ranges of the new capsule. No HEAD or DELETE
was needed. A missing, evicted or invalid batch still requires origin
reads. The [retention contract](../../../crates/crab-storage/docs/transport.md#preserve-object-identity)
limits local storage and requires verification on every hit.

Clone again with a new, empty cache after the follow-up commit.
Both cold and incremental readers matched the expected tips and
passed Git connectivity checks. Sorted reachable object IDs at each
replay tip matched the source in both readers, covering 75,985 Redis
objects and 1,700,877 Kubernetes objects. Both writers verified
5,002 audit events before the follow-up. Both remote fscks reported
zero errors and no repairs.

Cold clones still pay for complete recovery and generated pack cache
fills. Redis used 26,809 requests and received 687,875,863 bytes.
Kubernetes used 26,980 and received 2,156,704,412 bytes. These totals
include multipart and admission traffic outside the push budget.

## December 20 continuous release streams

| Repository | Requests per push | Median | p95 | p99 | Largest ref |
| --- | ---: | ---: | ---: | ---: | ---: |
| Redis | 2.0184 | 49.09 ms | 171.08 ms | 515.33 ms | 1,706 B |
| Kubernetes | 2.0304 | 69.88 ms | 526.86 ms | 1,390.92 ms | 1,712 B |

The continuous build opened the existing [audit log](../../../crates/crab-cli/src/audit.rs)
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
in that trial retained at most 16 MiB of input, with separate 4 MiB limits for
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

## Follow-up experiments

These measurements isolate encoding and read costs. The full replays
above predate this change. Kubernetes p95 remains an open gate.

### Parallel encoding

For each of the 5,000 Kubernetes updates, list the incoming objects with
`git rev-list --objects --no-object-names <tip> ^<first-parent>`. Select
ranges above 4 MiB and through 32 MiB, with at most 1,024 objects and
no object above 4 MiB. Sort the IDs, load the objects and check each ID
before starting the timer.

Compare [serial and grouped encoding](../../../crates/crab-git/src/pack_writer.rs)
in a release harness. Run each twice, reversing the order on the second
pair and alternating the starting encoder by position. Use the mean time
per encoder per range. All four outputs matched byte for byte in each
[measured range](linked-refs-kubernetes-encoder.csv). The probe allowed
64 MiB of output to observe sizes. All outputs fit the CLI's 4 MiB cap.

| Aggregate input | Ranges | Serial median / p95 | Grouped median / p95 |
| --- | ---: | ---: | ---: |
| Above 4 through 16 MiB | 147 | 48.58 / 78.33 ms | 25.40 / 43.05 ms |
| Above 16 through 32 MiB | 66 | 106.07 / 163.80 ms | 46.02 / 70.08 ms |
| Combined | 213 | 61.83 / 139.81 ms | 28.57 / 56.07 ms |

Grouped encoding was faster in 211 ranges. This excludes traversal,
pointer inspection, reconstruction, sidecars and publication. The 66
additional ranges pass the size screen only. Native Git can use deltas
on these inputs, so switching to full entries can increase storage costs.

### Local object access

At positions 1, 11, …, 4,991, time the physical parent check, old-tip
existence check and child commit read with checksum verification. Use
the same alternating order as the encoding probe. Opening the database
for each step took 10.01 ms median and 13.62 ms p95. Sharing the handle
for those steps took 3.76 ms median and 5.97 ms p95, faster in 498 of
500 samples. Each push still opens a fresh handle. The probe excludes
the rest of the walk and audit append.

### Protocol v2 discovery and pull

Compare the continuous binary with follow-up release SHA-256
`178baeddda91db32a1a1256213a188bff009febe29090e11c3c0f253228fbde1`.
Use native RustFS 1.0.0-rc.1 on the shared volume. This setup differs
from the VM used for the full replays.

Use a new single-branch linked format 2 remote. Publish two empty-tree commits
to initialize and register the branch. Build 21 synthetic merges with
the previous tip and a new side commit as parents. The side tree contains
the incoming Kubernetes blobs named by object ID. The merge tree is
empty. From the ranges above 16 MiB select the first and every sixth
thereafter. Repeat from above 6 through 16 MiB with stride 12. Append
479 empty-tree commits and push sequentially without repacking.

Start both readers at the registration commit with empty Crab caches.
List refs, pull with `git pull --ff-only origin main`, then run
`git fetch origin`. Both readers used the same remote published by the
continuous build. Both matched the writer's tip and all 1,666 reachable
object IDs and passed `git fsck --strict --full`.

| Action | Requests before → after | GET | LIST | PUT | Response bytes before → after |
| --- | ---: | ---: | ---: | ---: | ---: |
| List refs | 174 → 7 | 170 → 3 | 2 → 2 | 2 → 2 | 925,437 → 2,482 |
| Pull 500 updates | 2,682 → 2,013 | 2,678 → 2,009 | 2 → 2 | 2 → 2 | 29,401,818 → 28,201,214 |
| Fetch unchanged | 176 → 7 | 171 → 3 | 2 → 2 | 3 → 2 | 925,690 → 2,482 |

The original unchanged fetch included a conditional conflict and retry.
A separate uncontended baseline took 174 requests. No action issued HEAD
or DELETE. The pull eliminated 167 duplicate suffix reads and 502
overlapping visibility reads. It still issued four ranges per new capsule
and three per seed capsule. Ref discovery and read admission still apply.
Single-run timings varied with disk load, so these are request counts
and byte measurements only.

### Paired merge pushes

Publish the same 21 merges to two fresh remotes with the two binaries
above. Alternate which writer publishes first at each position. Include
both initial stream startups, renewals and all storage waits through
the per-commit acknowledgment. Each writer used 11 four-request pushes
and 10 two-request pushes.

| Input group | Median wall time before → after | Request bodies before → after |
| --- | ---: | ---: |
| 11 larger merges | 1,826 → 1,123 ms | 14.03 → 26.17 MB |
| 10 smaller merges | 1,161 → 1,167 ms | 10.83 → 10.83 MB |
| All 21 | 1,607 → 1,123 ms | 24.87 → 37.00 MB |

The larger merges gained the most and cost an additional 12.14 MB
before maintenance. The new build was faster on 13 of 21 merges.
Median time inside publication minus the proxy's recorded HTTP time
fell from 636 to 183 ms. This approximation includes scheduling and
local transport. The median fraction of wall time spent forwarding
storage requests reached 77% with the new build. Builds and tests shared
the disk. These synthetic pushes cannot establish repository-wide p95.

### Consecutive 500-push checks

In separate streams, publish the same 500 IDs to independent prefixes.
Measure from submitting each ID to receiving the matching acknowledgment.
These timings include startup and renewals, excluding shutdown. Shared
disk load varied substantially. The later run was slower overall.

| Binary | GET | PUT | Mean requests | Median / p95 | Request / response MB |
| --- | ---: | ---: | ---: | ---: | ---: |
| Continuous | 70 | 1,000 | 2.140 | 562 / 1,651 ms | 29.67 / 0.061 |
| Follow-up | 98 | 1,000 | 2.196 | 773 / 2,838 ms | 41.81 / 0.085 |

All follow-up updates used two or four requests. Across the 500 updates
the median capsule PUT took 338 ms and the median ref PUT took 310 ms.
The median share of each push spent on these two requests was 96.4%.
Both PUTs are required for durable conditional publication.

Fetching the resulting branch took 2,013 requests and 40.34 MB of
response bodies. The baseline reader fetched 29.40 MB in 2,682 requests
with the earlier build and its smaller delta packs. The same-origin
comparison above isolates the read savings from the change in pack size.

Both writers verified all 502 audit events. The follow-up incremental
reader and an independent empty-cache clone passed strict Git fsck and
matched the tip and all 1,666 object IDs. Remote Crab fsck passed with
6,047 GETs and 11 LISTs, receiving 89.43 MB. The cold clone took 3,706
requests including 3,688 GETs, four LISTs, seven PUTs and seven multipart
operations. It sent 36.76 MB and received 44.27 MB. Neither operation is
part of the push budget.

### Repeated-tip safety check

The subsequent restore guard used release SHA-256
`5c1af3e5273f2727bc0295eaa890e95cb0e1ff464ceb2177b9a52a66d2b05e7f`.
Changing the counting proxy endpoint invalidated grant reuse. The first
streamed update at the changed endpoint took eight requests. Registering
with a one-shot push at a fresh endpoint took nine. Keeping that endpoint
fixed, submit three successors in the order A, A, B, C, C. Request counts
were 4, 2, 4, 2, 2. Each repeated tip read the head and root without a
write. The final tip, 59 audit events, remote fsck and a fresh clone with
strict Git fsck all verified. This smoke check did not repeat the timing
experiments.

### Conditional write costs

Repeat the 500-update fixture above on two fresh RustFS prefixes. Compare
the restore guard with the write-only release SHA-256
`e8d4592461370d43c95e5bd8388218ddd3f83b3b7fb4e26a0202bdf3f446d5b8`.
The second build shares the static-key S3 connection pool and defers
BLAKE3 until staging, conflict resolution or readback needs it.

| Stream | GET | PUT | Mean requests | Median / p95 | Sent / received MB |
| --- | ---: | ---: | ---: | ---: | ---: |
| Restore guard | 82 | 1,000 | 2.164 | 702 / 1,684 ms | 41.81 / 0.070 |
| Write changes | 70 | 1,000 | 2.140 | 547 / 1,677 ms | 41.80 / 0.061 |

Every update used two or four requests. The median fraction spent on
the two PUTs was 94.8% and 95.0% respectively. The second run's median
capsule and ref PUTs were 253 and 219 ms. Shared disk load varied.
The separate runs cannot attribute the median improvement to the client
changes. Neither run met the latency targets.

An isolated optimized Rust probe timed two BLAKE3 1.8.9 passes over the
same resident buffer. After four warmups, the median of 31 pairs was
24 µs at 10 KiB, 4.19 ms at 2 MiB and 65.55 ms at 32 MiB. These are
CPU work estimates for the passes removed on a verified origin create.
They exclude request signing, transport and provider durability waits.

Both streams verified 502 audit events, remote fsck, incremental fetch
and cold clone. Strict Git fsck passed and all 1,666 reachable IDs
matched the writer in both readers.

A separate trial alternated the first writer for each of the same 21
merges. Each writer sent 37.00 MB in 42 PUTs and issued 22 GETs. The
updated writer was faster on 10 pairs, with a median paired slowdown
of 9 ms. The two medians were 1,042 and 1,478 ms. Subtracting proxy
request time gave medians of 480 and 331 ms, including local scheduling.
Both tips matched and both writers verified 23 audit events.

### Fetch range consolidation

Compare the restore guard with the combined release SHA-256
`a21fe3b7f4d163b608d71e55d126cdae6e523616c1f8945dfb07b9728efa3753`.
Use the restore guard's remote after 502 publications and a fresh reader per pull.
Start at the registration commit for 500 updates or the penultimate
commit for one. List refs, pull main with fast-forward only, fetch
unchanged, then verify the tip, reachable IDs and strict Git fsck.

| Updates | Build | Range GETs | All requests | Response bytes | Wall time |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | Restore guard | 1,238 | 1,247 | 3,235,340 | 7.90 s |
| 1 | Combined | 1,005 | 1,014 | 2,980,140 | 7.46 s |
| 500 | Restore guard | 2,006 | 2,015 | 40,337,501 | 14.80 s |
| 500 | Combined | 1,602 | 1,611 | 40,349,028 | 30.14 s |
| 500 | Combined repeat | 1,627 | 1,636 | 40,353,493 | 15.95 s |

Each pull also issued four ordinary GETs, two LISTs and three PUTs,
including one conditional conflict. No HEAD or DELETE occurred. Unchanged
fetches used seven or nine requests depending on read admission retries.
Every reader verified the same 1,666 objects. An independent empty-cache
clone of the write trial's prefix also passed strict Git fsck and matched
the complete object set.

The single update avoided 232 unrelated index probes and fetched the
selected pack and index together. All 502 control and visibility pairs
still cost 1,004 ranges. Both large pulls combined 479 small packs with
their indexes. The bounded pack cache missed again for 77 and 102 bodies,
adding 13,755 and 18,220 range bytes. Reuse saves requests without
changing stored objects. Wall time varied and the 500-update runs were
slower than the baseline.

## RustFS write placement and verified history reuse

On December 21, 2026, compare three separate volumes in one four-vCPU,
4 GiB Colima VM with the same pinned RustFS 1.0.0 image. Leave durability
at its strict default. Rotate the first writer, send the same random bytes
to each provider with a conditional create and verify the SHA-256 receipt.
Follow each create with a 1,712-byte conditional replacement using the last
ETag. Read back the first and last payloads. Exclude three warmups and take
the median of 24 samples per size. Times include the local S3 client.

| Payload | 128 KiB inline | 1 MiB inline | 4 MiB inline |
| --- | ---: | ---: | ---: |
| 16 KiB | 7.17 ms | 5.93 ms | 5.55 ms |
| 256 KiB | 97.04 ms | 10.92 ms | 11.21 ms |
| 768 KiB | 93.27 ms | 16.71 ms | 14.81 ms |
| 1,536 KiB | 155.81 ms | 125.63 ms | 125.12 ms |
| 3,456 KiB | 166.60 ms | 181.97 ms | 199.02 ms |
| Ref replacement | 8.04 ms | 7.24 ms | 6.88 ms |

Use `RUSTFS_STORAGE_CLASS_INLINE_BLOCK=1MiB` for this replay fixture.
Both larger configurations stored the 1,536 and 3,456 KiB objects with a
separate part. RustFS also limits inline writes to one erasure block.
The provider warns above 128 KiB, so qualify memory and read costs on
the actual deployment. Crab leaves provider settings alone.

A second paired trial at 1 MiB compared buffered writes with
`RUSTFS_OBJECT_DIRECT_IO_WRITE_ENABLE=true`. Direct I/O raised the
median at 1,536 KiB from 168 to 239 ms and at 3,456 KiB from 221 to
264 ms. The 6 MiB medians were within 2 ms. Keep buffered writes.

## Full replay reproduction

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
   out files. Initialize a new remote prefix with `crab init` and enable
   local `crab.directRefGrants`. Keep the original repository read-only.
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
