# Qualifying Crab Server Tables for large teams

**Recommendation.** Keep server SQL in preview. First make a selective read and a
full scan scale independently of file layout. Next make long queries survive
contention, disconnects and failure. Then qualify analytical SQL and branch
writes on the same pinned data. Start the job identity and lease work alongside
the reader. Require all three gates for a general-purpose team warehouse.

For implemented limits see [native distributed execution](iceberg-query.md#native-distributed-execution).
This proposal extends the [query design](iceberg-query.md),
[table contract](iceberg-tables.md) and [format qualification plan](iceberg-parity.md).
The opening sections report before and after measurements. The numbered
sections propose acceptance criteria for a target deployment.

## What failed on small inputs

Tested commit `1e2b0b70e1d` through the authenticated
`POST /api/repos/{owner}/{name}/tables/query` endpoint on one local debug
server with its real SQL subprocess, test identity and memory-backed storage.
Used PyIceberg 0.12 and PyArrow 26.0.1 to write v2 Parquet fixtures. Pin each
request to the committed revision and use a fresh UUIDv7. The [server qualification suite](../../../crates/crab-server/tests/qualify_iceberg.py)
repeats the fragmented table, small dimension and distributed read checks. These are functional observations, with no fleet or cloud
throughput inference.

| Probe | Observed response | What it isolates |
| --- | --- | --- |
| Identity partition by `id`, values 0–1,024, one file each, 612,950 bytes total, one manifest. Run `SELECT id FROM data WHERE id = 7 LIMIT 1`. | PyIceberg returned 7. Crab returned HTTP 400 for the file limit. | The planner counts entries in opened manifests before file pruning. |
| Same rows and file count, two appends of 1,024 and 1 files, two manifests. Repeat for 7 and 1,024. | Both lookups succeeded with one 598-byte data read each. Full `COUNT(*)` still failed. Both operations passed with one unpartitioned file. | Manifest pruning can hide the limit. A small result cannot guarantee cheap planning. |
| Join unique sequential IDs to a one-row table on `id`, returning only `COUNT(*)`. | 100,000 input rows returned 1. At 100,001 rows the join failed with HTTP 400. A standalone count passed on both. | Each join cursor has a selected physical row budget independent of output size. |
| Select 8,000 then 10,000 integer IDs. Repeat in background. | 64,328 bytes worked both ways. 80,520 bytes succeeded in foreground but HTTP 202 led to `result_too_large`. Limit 10,001 failed. | Acceptance, successful computation and retrievable output are separate outcomes. |
| Select repeated 512-byte strings. | 7,000 rows returned 3,612,360 bytes. 9,000 failed with HTTP 400. | The 4 MiB cap can bind before 10,000 rows. |
| Fetch one saved row after 0, 23 and 24 later successful foreground submissions. | HTTP 200, 200, 404. | A repository-wide 24-entry history also controls result lifetime. Idle results can persist indefinitely. |
| Three waves of eight simultaneous sums from one account on one replica. | Each wave returned two correct sums and six HTTP 503 responses. | The [local queue](../../../crates/crab-server/src/iceberg/query/admission.rs) includes waiters in its two-per-account limit. Multi-user capacity still needs measurement. |
| Try `AVG(id)`, `ROW_NUMBER() OVER (ORDER BY id)` and a scalar max subquery. | All returned HTTP 400. A filtered derived table succeeded. | SQL support depends on the plan shape. The same generic error can also indicate a size limit. |

## Results after the first planner changes

Local debug runs on 18 December 2026 used the [five-host test and three-host
native-scale fixture](iceberg-query.md#large-manifest-and-distributed-read-checks).
Hosts shared one Mac, a test object store and the same process for server
code. Each SQL worker ran in a separate process. The timings describe this
fixture only. They exclude table creation and upload.

| Operation | Checked outcome |
| --- | --- |
| One file with ten groups on five hosts | All ten groups contributed once. Four peers acknowledged work. Five reads fetched the small file once per participant. SUM was 435. |
| 1,025 one-file manifests on five hosts | SUM was 524,800. The scan reported 1,025 planned manifests across the whole job and 1,025 data reads. Four peers used the assigned pages. |
| One manifest with 1,025 identity partitions | The point lookup fetched 598 bytes in one data read. The unfiltered sum read 612,950 bytes in 1,025 data reads. |
| Direct join with 100,001 probe rows | Joining one dimension row returned 1. A separate check with 100,001 rows on both sides returned HTTP 400 at the product bound. |
| Three-host count and integer sum | 150,994,944 rows, 18 files, 144 groups, 180 logical reads and 1,297,292,760 data bytes. The sum matched DuckDB at −96,721,191,190,831,186,288,092. Two remote tasks processed 96 groups with no replay. Peak encoded window was 9,002,350 bytes. |

The large scan took 3.129 seconds. Three further requests pinned to the
same commit took 3.132, 2.696 and 2.540 seconds, with identical results,
read counts and zero replays. Shutdown reported zero active reader claims.
The first fixture attempt hit the PyIceberg writer's three-second multipart
timeout. A fresh run used a 60-second writer timeout. No server deadline
was relaxed.

## Larger scan, shuffle, delete and maintenance trials

These follow-up tests used the same local debug environment. The
[reproduction steps](iceberg-query.md#large-manifest-and-distributed-read-checks)
include an opt-in ten-host scan and the extended three-host fixture.

| Trial | Observation |
| --- | --- |
| Ten hosts, 270 distinct keys, 1,080 groups | 2,264,924,160 rows and a sum of 2,374,943,983,534,080. The query reported 18,429,714,000 bytes in 1,620 logical reads, 972 remote groups, nine remote tasks, zero replays and a 17,048,872-byte peak encoded window. It took 8.674 seconds. |
| Three hosts, four groups, 3,145,728 rows | Two remote mappers and two remote reducers. Exact counts and sums with 6,408 bytes of raw mapper IPC and 2,943 checkpoint bytes. Three data reads. The raw key column alone would have taken 24 MiB before IPC framing. |
| Eight appends with reads pinned to the preceding commit | All nine checks including the final head returned exact groups. Each used two remote reducers with zero replays. |
| Three hosts, 1,025 identity partitions and 100,001 global equality keys | 512 surviving odd values with sum 262,144. Across the fleet 4,109 reads fetched 4,456,589 bytes. All three hosts repeated delete planning. |
| Versioned v2 fixture, three successive snapshots with one new manifest each | The third append used two metadata GETs and seven HEADs including inventory. A cold verification used six GETs and three HEADs. The incremental walk passed after evicting individual projections. Same-size manifest corruption and a missing retained file were rejected. |
| Two scheduled compactions | 130 files became three, then one. All 130 row values matched after both passes. The test reconfigured the schedule between passes. |
| [Repository GC](../../../crates/crab-cli/src/cmd/gc/captured_index_tests/iceberg_tables.rs) during a range read and upload, in memory and on RustFS | The writer lease blocked the first attempt. A renewed reader capture deferred deletion until the read finished byte-for-byte. After release, three sweeps removed one, one and zero objects. The fixture advances object ages between sweeps. The tagged row and the active table's upload survived. |

The ten-host fixture uses distinct object keys sharing one immutable Parquet
buffer in memory. Each task fetches and decodes its assigned columns. The
reported bytes measure logical reads and exclude manifest I/O. They do not
measure cold storage throughput or the size of a unique resident dataset.

## External exchange, assignment reuse and background execution

The following checks used the authenticated endpoint, real worker processes
and local test stores on the same Mac. The tests check remote acknowledgements
and reject local fallback or replay. The bytes below exclude Cell replication.

| Trial | Observation |
| --- | --- |
| Two hosts, filtered background count and sum | HTTP 202, followed by completed history and a successful Arrow download in 115.67 seconds. The scan read 40,954,920,000 bytes (38.14 GiB) in 3,600 reads across 600 keys and 2,400 groups. The peer processed 1,200 groups. Excluding zero left 5,033,162,400 rows with sum 5,277,653,296,742,400. |
| Three hosts, same 100,001 equality keys over 1,025 files | The coordinator planned two manifests once. Total reads fell from 4,109 to 2,053 and bytes from 4,456,589 to 1,894,163. The count and sum remained 512 and 262,144. Grouping returned each surviving odd ID exactly once with the same read counts. |
| Three hosts, 88,500 unique strings and one key repeated 1,500 times per side | The join counted 2,338,500 pairs. Two peer scans and two peer reducers acknowledged work. The maps checkpointed 23,404,084 bytes, exceeding the 2,359,296-byte Cell-only limit for three slots. |

The strided integer case returned 9,600 distinct groups with exact counts
and sums. Every ID was divisible by 12. Both peer reducers acknowledged
work. With 84,000 of 90,000 probe rows on one dimension key, the skewed
join returned exactly 84,000 matches with 22,860,368 raw shuffle bytes and
12,117,798 checkpoint bytes. Both queries completed without a replay.

During a concurrent build, one 1.2 GiB foreground checksum returned the
correct result in 36.37 seconds but failed the distribution check. Neither
peer acknowledged and the coordinator replayed both tasks. Repeating
against the same committed files took 4.83 seconds with both peers and no
replays. A fresh full run after the build also passed, with both peers and
no replays in 2.76 seconds. The metrics do not distinguish admission refusal from timeout
or another peer failure. Count retries in any capacity or cost trial.

The two-host scan shares immutable backing bytes like the ten-host fixture.
It crosses the original 45-second deadline and the 90-second lease boundary.
It provides no evidence of cold throughput or sustained multi-tenant capacity.
The map barrier test checks one verification GET per private PUT and one
range GET with zero HEADs for a reducer. It rejects a wrong range and checks
that a stale owner cannot remove a successor's blocks.

Distributed scalar tasks admit 72 GiB each in background jobs and 2 GiB
each in foreground jobs before retries. Exchanges can use up to 16 slots.
A mapper shares 32 MiB across its buckets. A 16-way reducer stages up
to 512 MiB and returns at most 64 KiB. One hot key cannot span reducers.
Joins, split files and oversized or unbound
assignments can still repeat delete verification.

V2 history receipts avoid merging the unchanged prefix again, while the
number of HEADs and the inventory still grow with history. The current
compactor can fall behind continuous writes and GC still requires table
inactivity. These results do not satisfy the 1 TiB or 24-hour gates below.

## Wide shuffle and physical scan qualification

The following measurements predate the longer deadlines and queued SQL admission.

All participants ran on one Mac. Each replica had a separate server context,
mTLS transport and native worker subprocesses. The Cell and catalog used
test storage. These are correctness and local throughput measurements.

| Trial | Observed result |
| --- | --- |
| 16-way single-key `MIN(event), COUNT(*)` | PyIceberg wrote 16 files with 1,152 distinct seeded 8 KiB values per file and key 42 throughout. The minimum matched Python and the count was 18,432 in 7.066 and 8.231 seconds across two runs. All 15 remote maps and 15 remote reducers acknowledged without replay. |
| 16-way background `COUNT(event), SUM(id)` | 192 files, 52,804,269,888 bytes on disk. All 3,072 groups and 100,663,296 rows matched the reference. The provider served 52,813,019,904 bytes in 6,528 range GETs over 117.059 seconds. All 15 peers acknowledged without replay. |
| 16-way background scan, 400 files | 110,008,895,600 distinct file bytes (102.45 GiB). The aggregate over 6,400 groups returned count 209,715,200 and ID sum 21,990,232,450,662,400. The provider served 110,027,124,800 bytes in 13,600 range GETs over 211.681 seconds (495.7 MiB/s). All 15 peers acknowledged without replay. |

The hot key forced more than 8 MiB per mapper into one reducer. The scan
reported 151,272,448 bytes of raw IPC and 151,263,152 checkpoint bytes.
At this width budget 16 private PUTs, up to 16 verification GETs, 256 range
GETs and 16 DELETEs, excluding retries. Shutdown found no active reader
claims or private shuffle objects. This exercises skew within a 32 MiB
map allowance. It does not split a hot key.

The physical test creates unique, allocated Parquet files on disk and links
each once into the local provider. It publishes a snapshot via the catalog,
submits authenticated SQL at the pinned commit, polls history and decodes
the saved Arrow result. It checks the count and sum of consecutive IDs
against arithmetic, then compares reported data reads and bytes with the
provider. Each file used 34 ranges, two footer probes and two column ranges
per group. No data HEADs or full GETs were observed. The counters exclude
metadata and include overlapping ranges. Filesystem caching was enabled.

A repeat of the 400-file scan reached 299.985 seconds in history and
ended in the failed state with zero result bytes. A 192-file series
completed one pass in 113.871 seconds and then received HTTP 503 while
polling the next run. That run's final status is unknown.

In a separate 21-pass trial, 13 consecutive passes over the same 192 files
completed in 100.800–115.644 seconds each. Across those passes the provider
served 686,569,258,752 bytes in 84,864 range requests with no replay. Pass
14 ended in the failed state at 299.999 seconds with zero result bytes.
The test stopped there. These runs reached the five-minute deadline
without a more specific cause in history. The shared volume
also served other builds, so these trials cannot isolate the cause. At
240 seconds per background RPC a balanced 1 TiB scan needs about 4.27 GiB/s
aggregate throughput even before skew and protocol overhead.

### Concurrent accounts

Two clients signed in with different identities, published distinct
49,152-row tables in separate private repositories and queried the same
three local replicas. Each client alternated scalar and grouped queries
without a think interval. Every tenth request used background execution.
Each saved result was fetched by its owner and requested again with the
other session, which had to receive 403 or 404. Latencies include history
polling and that denial check for background submissions.

| Account | Queries | Background | p50 | p95 | p99 |
| --- | ---: | ---: | ---: | ---: | ---: |
| First | 1,191 | 120 | 426 ms | 1,186 ms | 2,058 ms |
| Second | 1,201 | 121 | 399 ms | 1,233 ms | 2,149 ms |

One 600-second run completed 2,392 exact responses, 4,784 remote scans,
2,392 remote reductions, zero replays and 241 denied cross-account reads.
Two earlier attempts stopped at HTTP 503 after 357 and 224 seconds of
test time. The first overlapped corpus generation and builds. In the second,
the second client had completed 345 queries before its foreground scalar
request returned a capacity error in 3.2 ms. Several admission paths share
that response. Do not assume a particular cause or treat the one successful
trial as an availability guarantee. Reproduce with admission reason metrics
on dedicated hosts. Separate repositories exercise account isolation but
do not establish organization quotas, billing fairness or 24-hour stability.

### Background deadlines and temporary pressure

A longer coordinator deadline alone still failed the scan. All 15 peers
returned unsuccessful responses near completion of a 363.516-second job.
The underlying Git operation checked its own five-minute deadline when
closing the pinned snapshot. A second issue was immediate refusal under
brief coordination stalls or bulk-read contention. The [execution limits](iceberg-query.md#native-distributed-execution)
and [admission behavior](iceberg-query.md#storage-pressure) describe the
updated paths.

- With 700 ms of extra latency per data request, the same 400-file
  scan completed in 381.064 seconds after extending the background Git
  operation. It read 110,027,124,800 bytes in 13,600 ranges with no data
  HEADs or full GETs. All 15 peers acknowledged without replay. The saved
  result returned count 209,715,200 and sum 21,990,232,450,662,400. The
  artificial delay exercises deadlines and renewal, independent of disk speed.
- A separate HTTP test injected a 5.5-second coordination stall, submitted
  a background count, then occupied available bulk slots for 400 ms during
  history polling. There was one run and its Arrow count was three.
- The earlier ten-minute comparison with the small in-memory tables
  completed 551 requests and replayed ten tasks. The earlier 503 was
  intermittent. A GET during development returned 503 alongside
  a cancelled Cellar actor task. That log did not identify the GET route
  or record the node outcome. Capacity exhaustion, failed ownership checks and sustained
  outages can still reject work.

The disk-backed concurrent workload gives each private repository three
different files and 1,572,864 rows. The clients alternate full-column
counts and sums with selective single-key groups. The first and every
tenth subsequent query save results. Both clients check the commit,
numeric answer and isolation of each saved result without HTTP retries.
Separate local test fleets share one host and volume. Within the
three-replica fleet both accounts share the same admission and workers.

Both concurrent trials below used the updated Git budget. The checksum
fleet read the same 102.45 GiB of files as in the original test. Two
unthrottled passes took 218.192 and 218.237 seconds. The separate
700 ms delay trial finished in 397.562 seconds. Each pass returned
the same exact count and sum, with 13,600 ranges, 15 acknowledged peer
scans and zero replays. The delay applied only to the checksum fleet.

| Concurrent checksum | Account | Queries | Saved | p50 / p95 / p99 (ms) |
| --- | --- | ---: | ---: | --- |
| Two unthrottled passes | First | 195 | 20 | 2,700 / 6,821 / 12,613 |
| Two unthrottled passes | Second | 200 | 20 | 2,646 / 6,111 / 7,615 |
| One delayed pass | First | 337 | 34 | 2,132 / 3,462 / 4,222 |
| One delayed pass | Second | 336 | 34 | 2,047 / 3,294 / 4,186 |

Each trial ran the two clients for 600 seconds. Across 1,068 verified
queries there were no HTTP 503s or reported scan replays. All 108
cross-account downloads were denied. During the unthrottled trial two
reducer RPCs returned unsuccessful responses. A missing acknowledgement
does not tell us whether reduction was repeated. The client tables
accounted for 163,480,684,022 bytes in 21,575 ranges and 278,247,749,004
bytes in 36,726 ranges respectively. Neither trial recorded data HEADs or
whole-file GETs. These are local provider counts, including filesystem
cache hits. A final 600-second small-table run completed 1,721 exact
queries with 173 denied cross-account reads and no HTTP 503s or scan
replays. The two clients recorded p99 latencies of 2,579 and 2,907 ms.
The runs overlapped other work on the same Mac. They do not establish
24-hour availability or a speedup over the baseline.

### History under full bulk-read admission

With every bulk slot held, the original server returned HTTP 503 with
`SQL history read capacity is busy` on the authenticated history GET.
The revised server passed the same test with both published Cellar 0.2.2
and a local build of 0.2.2 with [Cellar #429](https://github.com/crabbuild/cellar/pull/429)
applied. The slots stayed occupied through the Arrow download. A separate
test closed Cell admission and verified that the next poll returned 503.

The two-account test now reserves all but two bulk slots and runs a history
poller per account alongside both clients. Each poller waits 500 ms after
the previous response. A saturated sample means no bulk slot was free at
the start of the GET. The test requires overlap, checks every HTTP status
and fails on the first unexpected response. The extra polls belong to the
fixture. The server adds no idle polling or data-object requests.

Cellar 0.2.2 starts a detached actor effect and dispatches a second task
to join it. Closing the execution domain aborts both. The join can observe
cancellation before its own abort and panic. This is a shutdown race. It
does not establish why a specific node closed. A closed or fenced node
must still refuse history requests. The fixture drains tracked scans on
assertion failure and reports the Cellar shutdown outcome. The companion
change removes the second task in production. Crab now pins the published
[Cellar 0.2.4](https://crates.io/crates/cellar-main/0.2.4) with that fix.

#### Ten-minute local runs

The paired run used the published 0.2.2 source plus the production change
from [Cellar #429](https://github.com/crabbuild/cellar/pull/429). Two
accounts shared one three-replica fleet. The history totals below count
the extra pollers only. Each background query also polled for completion,
downloaded the saved result and checked denial to the other account.

| Build and account | Exact queries | Saved | Polls | Started at full bulk capacity | History p99 (ms) | Query p99 (ms) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Published, first | 453 | 46 | 1,134 | 1,079 | 406 | 4,066 |
| Published, second | 448 | 45 | 1,130 | 1,083 | 447 | 3,974 |
| Paired, first | 186 | 19 | 912 | 841 | 2,734 | 13,163 |
| Paired, second | 182 | 19 | 910 | 841 | 2,781 | 11,517 |

The run on the published pin used the three-replica workload alone.
It read 372,373,255,536 bytes in 49,152 ranges with no 503s or replays.
All 91 cross-account checks denied access. Teardown logged three
alarm-source warnings. Different competing loads prevent a direct
performance comparison. A separate checksum on the published pin with
the rebuilt worker passed across 16 replicas in 37.960 seconds with
2,176 ranges and no replay.

The paired clients read 151,921,870,192 bytes in 20,056 ranges. All
38 cross-account checks denied access. Neither client received a 503.
A separate 16-replica fleet ran eight and then twelve authenticated
checksums on the same volume. Each pass covered 64 distinct files
(16.39 GiB), 1,024 row groups and 33,554,432 rows. The ID sum was
562,949,936,644,096. Every pass used 15 peers and took 21.531–35.304
seconds. The 352,086,799,360 bytes in 43,520 ranges include rereads.
Neither workload reported data HEADs, full GETs or scan replays.

During the paired run two node renewals exceeded the 2.5-second attempt bound and returned
ambiguous outcomes. The wide fixtures also logged four internal HTTP
header timeouts. Cellar logged seven alarm-source warnings at teardown.
All nodes returned successful shutdown proofs. No task cancellation panic
was logged. These runs do not prove an availability or latency objective
under sustained storage loss. The host also ran unrelated builds.

#### Shared storage and lease renewals

Two fleets shared one local volume. One served separate accounts and
private repositories on three nodes. The other ran full checksums on
16 nodes. Each pass read 17,604,339,968 bytes in 2,176 ranges from the
same 64 files. The 16.39 GiB corpus is the distinct data size.
Both clients failed on the first unexpected HTTP response.

On 0.2.2, 107 queries and 576 additional polls finished in the 210-second
test. Of 657 complete history timing records including background polls,
98 exceeded 500 ms. All 98 spent over 500 ms in the Repository Cell read.
The slowest read took 2,964 ms. The separate fleet completed seven passes
but logged two internal header timeouts and ten ambiguous renewals.
All ten conditional writes committed. Eight committed after the caller
dropped. One spent 2,272 ms waiting for SQLite writer admission alone.

The development bucket serializes writers to one SQLite file. The
2.5-second renewal bound includes queuing, transaction, commit and delivery.
A delayed commit can outlive the caller. Never infer failure or extend
authority from a timeout. A timed-out internal HTTP header read has a
different cause. The pool could retain idle loopback connections for
90 seconds while Cellar waited 30 seconds for the next request. Crab
now retires them on a 10-second idle timer.

With 0.2.4, an intermediate 64 MiB read budget still allowed three
16.4 MiB windows per process. The wide fleet passed 20 checksums with
144 ambiguous renewals and no header timeouts. Some renewals stalled
during startup before the first wide scan. The account run failed after
567.55 seconds including setup and teardown. Background submission
returned 503 after 12 seconds of admission pressure. Two worker slots
were free. This was a SQL POST failure, distinct from a history GET.
Concurrent builds also used the volume.

The final process budget is one maximum frame (32 MiB) in flight for
groups over 2 MiB. It changes neither the range layout nor the number of
replicas. With the original 10-second RPC cutoff for assignments up to
1 GiB, peers processing 262 MiB files missed 29 acknowledgements that
required replay. Assignments larger than the shared window now use the
existing 35-second peer budget inside the 45-second foreground limit.

| Development bucket, 210 seconds | Exact queries | History polls | History p99 by account (ms) | Replays | Tenant ranges | Tenant bytes |
| --- | ---: | ---: | --- | ---: | ---: | ---: |
| 0.2.2 baseline | 107 | 576 | 2,047 / 1,962 | 0 | 5,879 | 44,585,307,350 |
| 0.2.4, 32 MiB with old RPC cutoff | 51 | 811 | 256 / 246 | 29 | 3,583 | 27,467,084,064 |
| 0.2.4, 32 MiB with revised RPC cutoff | 47 | 784 | 728 / 561 | 0 | 2,609 | 19,815,437,210 |

All three account tests passed. The final paired checksum fleet completed
three passes in 124.368–190.577 seconds each. It logged 17 ambiguous
renewals and no internal header timeouts. The earlier 32 MiB run had
zero ambiguous renewals over five passes. Both 32 MiB runs traded
throughput for shorter history tails. The baseline checksums took
32.007–38.196 seconds. Other work shared this volume and changed between
runs. These measurements cannot isolate the effect of one change or
establish an availability objective for the development bucket.
A subsequent ten-minute control on three nodes alone also failed during
competing builds. Two peer tasks hit their 35-second deadline and a
foreground scan reached its 45-second limit, returning 503.
A repeat recorded 11 ambiguous renewals. All three lease watchdogs fired.
A history GET returned 503 with `Repository access is temporarily unavailable`.
This refusal occurred at the access check after authority loss. Increasing
the history permit count cannot make a fenced owner authoritative.

#### Fleet durability on local RustFS

**Failed qualification.** Each node opened independent ordinary and
lease clients against an isolated RustFS 1.0.0-rc.1 instance. Both
fleets used the same volume as Parquet and other host work. The host
ran a debug build with the published Cellar 0.2.4.

- The 16-node fleet returned five exact checksums in 95.742–184.171
  seconds each, with 88,021,699,840 bytes in 10,880 range reads and
  no replays. It logged 69 ambiguous renewals. The three-node account
  fleet logged four. A slow log follower was evicted. The next background
  submission to hit the queue deadline returned 503 after 12 seconds,
  with two free worker slots. The ten-minute trial ended early.
- A repeat after this checkout's builds finished logged 35 and six
  ambiguous renewals respectively. Two wide workers hit the lease
  watchdog and another fenced on a lease mismatch. The background
  checksum failed. The account owner fenced on a mismatch and a
  foreground submission returned 503. Shutdown correctly failed the
  drain assertions. No internal header timeout appeared in either run.
  Incomplete HTTP messages and unreachable peers were still logged.
- On the account owner, two submitted renewals timed out. Readbacks
  returned the same generation. Two retries were rejected. The second
  retry reported the first candidate's expiry as its prior authority.
  The final stored record had the second candidate's expiry and an open
  log. This is consistent with observing two candidates in succession.
  The trace does not prove their write order or a provider defect.
  In 40 separate races of four conditional PUTs against the same ETag,
  exactly one writer succeeded each time.
- Even without the checksum fleet, one control run lost all three
  leases before publishing the account tables. The signed setup PUT
  returned 500. A second control run fenced a worker and later returned
  503 on a foreground query. Read concurrency alone cannot guarantee
  timely control writes on this host.

Do not treat a passing checksum as a lease or availability pass. Repeat
with the coordination store on independent storage, record each lease
readback and run the full mixed workload before promotion.

#### Durable admission with ordered limits

Two three-minute debug runs used the same three-host fixture with Cellar
0.4.0 on a shared Mac. Each tenant queried 49,152 in-memory rows in three
small Parquet files. RustFS backed Cellar only. The initial fixture
left alarm delivery disconnected. Under contention an accepted job expired
after two minutes on each backend. Connecting the owner's alarm receiver
to the normal SQL dispatcher let both runs finish with the same deadline.

| Cellar store | Tenant | Queries | Ordered | Durable | p50 ms | p95 ms | p99 ms | History p99 ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Development | 0 | 753 | 251 | 76 | 184 | 664 | 693 | 116 |
| Development | 1 | 677 | 225 | 68 | 179 | 660 | 701 | 60 |
| RustFS | 0 | 144 | 48 | 15 | 1,082 | 2,290 | 3,321 | 895 |
| RustFS | 1 | 133 | 44 | 14 | 1,064 | 2,775 | 4,231 | 1,563 |

Every ordered query used both peers. The mixed workloads averaged three
logical scan reads and 837 bytes per query with zero task replays.
All returned rows and pinned commits matched. History polls overlapped
full bulk admission 346 and 369 times respectively. RustFS coordination
showed long tail latency. Recheck on the deployed Cellar revision and
independent storage before setting a service objective. These small inputs
exercise scheduling and result integrity only.

#### Skewed files and background external sorting

The [HTTP tests](../../../crates/crab-server/src/iceberg/tests/preview/query.rs)
ran on one Mac with native worker processes and an in-memory object store.
Both checks require peer acknowledgements.

| Trial | Observed result |
| --- | --- |
| Three hosts, one 60-group file and one single-group file | Two peers participated. The plan read two manifests. Four data GETs covered the shared file on all three hosts and the other file on one host. All 61 groups contributed once and all 120 rows matched. |
| Two hosts, each input file containing the same 150,000 distinct keys, eight projected columns | Two sorted runs produced four private chunks. Verification and merge used eight shuffle GETs and zero HEADs. Publication wrote two result objects. Download read both without fetching the shuffle again. Each ID appeared twice in descending order across all 300,000 rows. |

The [coordinator loss test](../../../crates/crab-server/src/server/peer_e2e_tests/iceberg.rs)
passed four successive process kills in 565.70 seconds on local RustFS.
The fourth interrupted the second result PUT for an ordered export.
The partial export remained private. After 115 seconds without a client
retry the survivor reported both slots reused and returned all 300,001
IDs in descending order at the original commit.

A separate three-minute run on the small three-host fixture above
completed 218 queries per tenant with RustFS coordination. Each tenant
ran 72 ordered limits and 22 durable queries, with zero task replays.
Query p99 was 1,839 and 1,908 ms respectively. History p99 was 846
and 813 ms. The load mix used top-one queries for ordering. It does
not measure sustained external sort throughput.

These tests cover file imbalance and a multichunk merge. They do not
measure skew within a hash bucket or force DataFusion to exhaust its
in-memory sort pool. See [external sorting](iceberg-query.md#distributed-external-sorting)
for the run and staging limits.

#### Hot joins and bounded merge passes

The [native HTTP checks](../../../crates/crab-server/src/iceberg/tests/preview/query.rs)
used the same local setup. Each query required the expected number of
peer acknowledgements and zero task replays.

| Trial | Observed result |
| --- | --- |
| Two hosts, 798 copies of one key and two of another on each side | The 16-column join exceeded a single reducer's 64 MiB limit. Splitting the hot bucket produced 636,804 hot pairs and four cold pairs. The two reducers wrote ten chunks in total. Verification and merge used 20 shuffle GETs and no HEADs. |
| Five hosts, five interleaved sorted runs | One four-way merge, one carried run and a final two-way merge returned all 25,000 IDs in order. Inline checkpoints and local intermediate files needed no shuffle GETs or HEADs. |
| Two hosts, 150,000 rows per run, 60 projected integers | The download exceeded 128 MiB. All 300,000 IDs matched in ascending order. Aligning batches to 1,000 rows reduced each run from ten chunks to nine. Verification and merge fell from 40 to 36 shuffle GETs, with zero HEADs. |

The [worker checks](../../../crates/crab-server/src/sql_worker/tests.rs)
also forced a 160 MiB projected sort through the 128 MiB execution pool.
DataFusion reported spill writes, all 327,680 rows matched and tracked
disk usage returned to zero. A 16-run test checked null placement and
rejected a one-byte intermediate budget. Replaying the join helper with
either side split preserved the scalar result over odd-sized inputs.

The three-minute mixed workload above timed out on its first attempt.
On retry with RustFS coordination, the two tenants completed 42 and 39
queries with zero task replays. Query p99 was 7,082 and 15,410 ms on
the shared Mac. The 27 ordered queries used top-one limits. Measure
external sort throughput separately on dedicated hosts.

The join fixture has small inline maps. It does not measure the extra
range GETs for an external hot bucket. The coordinator loss test exercises
two runs and final publication. Failure of the join helper and coordinator
loss during an intermediate pass need separate drills.

#### Split group and sort worker recovery

A local process test drove the version 7 worker protocol with Parquet
input and read back streamed Arrow pages. Four map processes and four
reducers shared two hot buckets with opposite choices of split side.
The combine worker returned exactly four groups. Each hot key contributed
128,000 pairs and each helper's original key contributed 16. The integer
sums for keys 0, 1, 2 and 9 were 0, 128,000, 32 and 144.

The same driver killed a merge child after the first intermediate batch.
Only the five verified run files remained as inputs. A replacement child
returned all 25,000 IDs in order. The worker suite also interrupted each
of four intermediate groups in a 16-run merge before replay.

### Repeat locally

Build the debug server binary first. Use the [integrated fixture](iceberg-query.md#reproducing-the-integrated-check)
with a fresh `fleet_demo_server` and set `CRAB_ICEBERG_HOSTS=16` in both
shells. Run the Python phase `wide-shuffle` instead of `native-scale`.
Stop the demo with Ctrl-C to check cleanup.

For the disk fixture, choose a new directory on the test volume. The
default corpus needs about 103 GiB plus free space for staging. Use the
same Python environment with PyArrow installed.

```sh
export CRAB_ICEBERG_PHYSICAL_DIR="$HOME/Workspace/iceberg-physical"
export RUST_MIN_STACK=8388608
python3 crates/crab-server/tests/iceberg_physical.py "$CRAB_ICEBERG_PHYSICAL_DIR"
CRAB_ICEBERG_FILES=400 CRAB_ICEBERG_HOSTS=16 cargo test -p crab-server --locked --lib \
  iceberg::tests::preview::scale::physical_checksum -- --ignored --nocapture
CRAB_ICEBERG_LOAD_SECONDS=600 cargo test -p crab-server --locked --lib \
  iceberg::tests::preview::scale::two_repository_load -- --ignored --nocapture
```

With the corpus available, run the last two commands concurrently to
exercise disk contention. The two-account test uses the small in-memory
fixture if `CRAB_ICEBERG_PHYSICAL_DIR` is unset. Set
`CRAB_ICEBERG_RANGE_DELAY_MS=700` for the delayed checksum only. Use
`iceberg::tests::preview::scale::transient_pressure` with the same test
flags for the injected admission stall. For the 16.39 GiB variant, generate
64 files with `--files 64`, select `CRAB_ICEBERG_FILES=64` and keep 16
hosts. Run `CRAB_ICEBERG_RUNS=8` then `CRAB_ICEBERG_RUNS=12` on the
checksum command while the two-account test runs.

The two-account test mixes counts and sums, grouped counts and descending
top-1 queries. Every tenth request starting with the first goes through the
durable background queue. The test checks each commit and result, denies
cross-account exports and polls history during bulk saturation. Allow time
for at least one three-query cycle per tenant. Each `iceberg_load` JSON line
reports completed queries, peer assignments, ordered work, reducers,
replays, logical reads, bytes and end-to-end p50, p95 and p99 in milliseconds.
The latency includes polling and the access check for saved results.
Use the history timing lines to evaluate control-plane latency separately.

By default the tests use Cellule’s development bucket and `bucket` durability.
For fleet durability, use a dedicated local RustFS bucket with at least
three replicas in the test. Set `CRAB_HTTP_CELL_TEST_BUCKET`,
`CRAB_HTTP_CELL_TEST_ENDPOINT` and a nonempty `CRAB_HTTP_CELL_TEST_PREFIX`
in both shells. Supply credentials in the environment. Each fixture writes
under a fresh `cellar-<UUID>` prefix. These objects remain in the bucket
after shutdown. Parquet data still comes from the physical directory.
Run one test per process to capture `store` debug events. Count ambiguous
node lease attempts separately from readbacks and compare the
`local_store_put_phase` marks by operation for the development bucket.

Use `--files 4096` and `CRAB_ICEBERG_FILES=4096` on a sufficiently large
volume for a 1 TiB input. `CRAB_ICEBERG_RUNS` repeats the query against the
same files. Count repeated bytes separately from resident data. The
generator leaves its inputs in place for reuse.

## 1. Scale snapshot planning, execution and table upkeep

**Original baseline.** At 256 MiB per file, 100 GiB needs 400 files and
1 TiB needs 4,096. Even 512 MiB files exceed the 1,024-entry ceiling at 1 TiB.
[Manifest selection](../../../crates/crab-server/src/iceberg/dependencies/mod.rs)
also caps manifest descriptors before pruning and allows 4 MiB per manifest
and 16 MiB including the list. [Delete planning](iceberg-query.md#range-planning)
has its own 100,000-row, 32 MiB and 2,048-read limits.
[Distributed execution](iceberg-query.md#native-distributed-execution) assigns
whole files to at most four replicas for eligible plans. Workers can repeat
metadata and delete work. They divide the 1 GiB and 16,384 logical read budgets
per input. The worker pipe has a separate 1 GiB cumulative limit. Global
ordering, LIMIT and HAVING stay local. Adding replicas alone cannot admit
a broad scan. Reading 1 TiB in 45 seconds would require 22.8 GiB/s before planning or compute.

1. **Prove the reader first.** Bind all aliases once to one Git commit,
   table UUIDs, metadata identities, schemas and snapshots. Stream validated
   manifest descriptors and entries into bounded task pages. Prune by spec,
   partition, file statistics and row group only when safe. Index applicable
   deletes by sequence, partition and file. Carry field IDs, defaults, row
   offsets and immutable object versions through splits. Reject a changed file
   between range reads. Preserve [Iceberg scan semantics](https://iceberg.apache.org/spec/#scan-planning).
2. **Separate compute from Git serving.** Run many independently retryable
   row-group tasks per worker. Schedule by projected bytes and skew. Keep
   memory, spill, network and read limits per task plus explicit job and
   tenant budgets. Store immutable plan pages and shuffle blocks outside the
   Repository Cell. Commit only the accepted attempt's digest and references.
   Bound producer backlog, split hot partitions and clean abandoned attempts.
   Recheck sum overflow proofs when lifting the join and scan row bounds.
3. **Make steady writes sustainable.** Git versions table pointers. Managed
   object storage holds the data. Measure publication against growing retained
   history, including the current 100,000-reference limits. Reuse verified
   evidence only for matching immutable objects and schema, spec, sequence
   and delete context. Compare incremental validation against a full walk.
   Extend compaction beyond the [scheduled v2 subset](iceberg-tables.md#maintenance-and-cleanup)
   of 128 files and 128 MiB. Continuous writes can prevent three days of
   inactivity, and retained readers can defer collection. Prove bounded
   reclamation of eligible objects under continuous traffic while protecting
   active uploads, queries, Git history, tags and restore checkpoints. Report
   history-pinned bytes separately from garbage.

**Decision before expanding the scheduler.** Compare the native DataFusion
worker with a dedicated distributed engine reading the same pinned inputs
through Crab. Use identical resource limits, deletes, permission checks and
failure drills. Select one execution path for large jobs on correctness,
cost and operational burden before investing in a general distributed shuffle.
Keep Git resolution, authorization and publication in Crab. The trusted Spark
maintenance identity must never execute arbitrary user SQL.

**Exit gate.** Pass both fragmented fixtures, the join boundary, >1,024
manifests and a 1 TiB physical read verified by storage counters and a
data-dependent checksum. Match Spark with pruning enabled and disabled,
including deletes and evolved schemas. On a recorded deployment target p95
under 30 minutes for the cold full scan, at least 583 MiB/s aggregate, and
at least 1.5× throughput from 8 to 16 equivalent workers on an unsaturated
store. Show bounded coordinator memory as task count grows. Reject corruption
and stale attempts without partial output.

## 2. Make long jobs fair, recoverable and pageable

**Current limits.** [Foreground and background jobs](../../../crates/crab-server/src/iceberg/query/mod.rs)
have 45 and 720 seconds respectively. Background jobs have 600 seconds of
Unix worker CPU and 660 seconds per peer RPC. The owner renews a
[90-second lease within the 15-minute retry window](../../../crates/crab-server/src/cells/repository/iceberg_query.rs). The local queue admits two
coordinators per account, three per organization and eight per node.
The repository admission limit of four active queries is independent of scan width.
[History](../../../crates/crab-server/src/cells/repository/iceberg_history.rs)
streams local and disjoint exchange background results under a shared
1 GiB repository budget. Foreground output retains the 4 MiB limit. Comparisons retain up to 16 MiB.
Each account has 24 recent slots per repository, including up to six favorites.
Completed SQL exports remain accessible by ID after rollover. Recoverable SQL
can wait up to two minutes in a durable queue of eight jobs per repository,
with at most two waiting per account. The Directory ranks concurrent offers across hosts
by organization, weighted account time and age. Fleet limits still apply.
Results expire within 24 hours. Ordinary history expires after seven days.
The [UI client](../../../packages/ui/src/features/repository/table-query.ts)
buffers one Arrow page at a time unless the user requests all rows.

1. **Give each submission one durable ID.** Extend the existing Cell record
   with a fair queue, workload class, owner, cost ceiling, pinned inputs,
   renewable reader lease, task checkpoints and fenced completion. Bound
   interactive waiting separately from execution. Return the same ID on
   disconnect or retry. Separate queue, task, job and result expiration.
   Cancel through the worker and release pins, spill and permits on every exit.
2. **Isolate teams.** Reserve capacity for Git traffic and short queries.
   Schedule fairly across organizations, repositories and principals. Charge
   retries and spill. Show queue position or reason, estimated scan bytes,
   elapsed time, progress, cancellation and actionable errors in Tables.
   Return explicit quota errors with retry guidance when the queue is full.
   Compare [Athena workload capacity](https://docs.aws.amazon.com/athena/latest/ug/capacity-management.html).
3. **Separate results from recent history.** Seal ordered, encrypted Arrow
   chunks in private storage with a manifest, checksums, schema and expiration.
   Publish once. Recheck current access and ownership on every page and export.
   Bind opaque cursors to the result and chunk. Never rerun SQL to paginate.
   Virtualize the grid, load only visible pages and stream downloads. Offer
   explicit expiry, cancellation and retry states. Start with 24-hour retention
   under a per-tenant byte quota. Compare [Databricks statement execution](https://docs.databricks.com/api/statement-execution/v1/execute-statement).

**Exit gate.** Run a query past 45 seconds, close the tab, replace the
coordinator and reopen the same job. Page and export a 1 GiB result after
1,000 unrelated submissions. Verify exact row order for ordered SQL and
matching row multisets otherwise. Revoke access between pages, race cancel
with finish, lose a worker and expire a result mid-download. Require one
terminal outcome, no unauthorized reads, no leaked permits and no duplicate
pages. With 64 distinct users including eight heavy scans, target p95 under
two seconds for acceptance and five seconds to first page for partition-pruned
point lookups, including queueing. Keep Git push and fetch p95 regression
within 10% of a Git-only run. Track starvation and rejected work explicitly.

## 3. Qualify analytical SQL and branch-safe changes

**Baseline.** The [SQL worker](../../../crates/crab-server/src/sql_worker/mod.rs)
accepts a bounded read-only subset. The [catalog commit path](iceberg-tables.md#commit-protocol)
already supports table mutations. SQL writes need a governed connection to
that path. A compute grant alone cannot authorize publication.

1. **Analytical reads.** Start with grouped and global AVG using mergeable
   sums and non-null counts. Define null, decimal, overflow and rounding
   behavior. Then qualify CTEs, scalar and correlated subqueries, semi/anti
   joins and windows with partitioning, ordering, ties and explicit frames.
   Cover skew, external sort and spill. Show supported features and precise
   diagnostics in the editor. Never silently download physical files to
   execute a rejected statement in the browser.
2. **Append and DDL.** Start with INSERT and CREATE TABLE AS SELECT, then
   branch-scoped CREATE, ALTER and DROP. Show the target branch, expected
   head, estimated changes and destructive action confirmation. Require
   current write grants and branch rules at submit and publish. Reject tags
   and detached commits. Stage private outputs, validate and publish through
   the existing Git commit and idempotency protocol. Link to the resulting
   commit, snapshot and diff.
3. **Row mutations.** Start UPDATE and DELETE with copy-on-write and measure
   write amplification. Qualify MERGE and delete-file strategies separately.
   Detect concurrent changes to affected files and predicates, including
   newly matching rows. Reject stale plans unless safe revalidation succeeds.
   Preserve lineage, historical reads and [Iceberg conflict semantics](https://iceberg.apache.org/docs/latest/reliability/).

**Exit gate.** Compare supported SQL to Spark on nulls, duplicates, skew,
schema changes, partition evolution and deletes. Run 1, 8 and 32 writers
against one hot table and independent tables. Inject a lost commit response,
branch advance, permission change and process death after staging. Require
one visible commit per successful operation, no lost updates, explicit
conflicts, unchanged tagged reads and eventual cleanup of unreferenced files.

### Concurrent append check

Start a fresh [disposable demo server](iceberg-query.md#reproducing-the-integrated-check)
and export its environment. Run from the repository root. This phase creates
33 test tables on `dev` and writes 82 one-row appends after seeding them.
It can leave unreferenced files from conflicting attempts in the test store.

```sh
CRAB_ICEBERG_SERVER="$SERVER" CRAB_ICEBERG_S3="$S3" PYICEBERG_MAX_WORKERS=3 \
  python3 crates/crab-server/tests/qualify_iceberg.py writers
```

The [writer check](../../../crates/crab-server/tests/qualify_iceberg.py)
loads each writer's table before releasing a barrier. Waves of 1, 8 and 32
clients append to the same table, then to independent tables on one branch.
Each wave checks exact values, one snapshot per append, and the original
snapshot's contents. Times include retries and exclude setup and verification.
The test tables allow PyIceberg up to 32 commit retries on conflicts.
Keep unknown publication outcomes separate from explicit conflicts.

One run of this check on a single Mac used a debug Crab Server, RustFS and
PyIceberg 0.12.0 with three internal workers on an isolated branch. All 82
appends passed the row and snapshot checks. Retry counts are totals across
each wave, taken from the PyIceberg conflict log.

| Writers | Shared table | Shared retries | Independent tables | Independent retries |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 3.23 s | 0 | 2.74 s | 0 |
| 8 | 48.64 s | 28 | 18.85 s | 0 |
| 32 | 673.53 s | 489 | 75.43 s | 0 |

One writer needed 31 retries. Across the two contended waves, PyIceberg
reported 1,034 failed cleanup deletes. [Crab refuses client deletes](iceberg-tables.md#decisions)
to protect retained Git history. This check did not verify reclamation of
unreferenced files. Measure cleanup after the grace period and reduce
conflicts before increasing writer concurrency. These single trials do
not establish a production throughput target.

After adding the [branch queue conflict check](iceberg-tables.md#commit-protocol),
two runs on the in-memory demo server passed all six waves. In the second run
a PyIceberg HTTP response hook counted 115 successful table updates including
seeds, 66 early conflicts and 153 other conflicts. The early replies avoided
writer lease acquisition and table metadata reads for 30% of the 219 retries.
Clients still wrote manifests and retried.

#### Compare coordinated producers

Repeat the command on a fresh demo server with `coordinated-writers` in
place of `writers`. It shares one [PyIceberg appender](iceberg-tables.md#concurrent-pyiceberg-appends)
per table and sets commit retries to zero. Each returned snapshot ID must
appear in the correct table's history. A separate 34th table checks a
lost acknowledgement after publication, a rejected stale parent and an
unresolved request that must block the next batch.

Use `server-writers` on another fresh server to exercise the
[server queue](../../../crates/crab-server/src/iceberg/append.rs).
Each producer opens its own signed REST session and loads its table before
the barrier. The clients have no shared appender. Each refreshes inside
its turn and uses the ordinary Iceberg commit with retries disabled.

Each run completed 82 appends on one shared Mac using PyIceberg 0.12.
The RustFS pair used the same debug Crab Server binary with fresh storage
per run. The in-memory pair used the HTTP demo fixture. Times below cover
only the shared table. Each cell measures one wave, with other builds on
the host. Repeat on the target provider before estimating cloud costs.

| Storage | Producers | 1 | 8 | 32 | Conflict retries | Stored Avro files |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| RustFS | Independent handles | 2.61 s | 48.90 s | 496.04 s | 507 | 1,098 |
| RustFS | One appender | 2.20 s | 18.99 s | 75.83 s | 0 | 84 |
| RustFS | Independent sessions with server turns | 2.15 s | 17.40 s | 74.41 s | 0 | 84 |
| Memory | Independent handles | 0.06 s | 8.11 s | 22.54 s | 226 | 536 |
| Memory | One appender | 0.07 s | 0.63 s | 3.35 s | 0 | 84 |
| Memory | Independent sessions with server turns | 0.13 s | 0.79 s | 4.74 s | 0 | 84 |

On RustFS the 32 independent tables took 63.14 seconds with independent
handles, 64.98 seconds with one appender per table and 63.81 seconds with
server turns. All had zero conflicts. The benefit was specific to
contention on the same table.

In a separate RustFS trial, a producer acquired a turn and exited without
releasing it. Four independent Python processes appended one row each
with retries disabled. All four returned distinct snapshot IDs in 68.96
seconds including the wait for expiry. Reading the table returned exactly
the original row and the four new rows.

The server-turn trial ran separately on the updated debug binary. Its 41
shared-table appends added 41 acquire requests, 41 refreshes and 41 releases.
This trial used in-memory turns. The current implementation adds a Cell
mutation for each successful grant and release. Contended queues can also
read the grant while awaiting a remote release. Repeat the trial and measure
physical requests before drawing conclusions about provider billing.

The check paginates LIST under the shared table's metadata prefix once
per trial, including abandoned files. The 42 snapshots needed one
manifest and one manifest list each. On RustFS, coordinating producers
avoided 1,014 extra Avro uploads and 1,014 rejected cleanup DELETE attempts.
The appender adds one refresh on a lost reply or confirmed rejection
and no extra catalog read on ordinary success. These counts
exclude provider-internal requests and replication. Uncoordinated clients
and other engines can still conflict.

For a provider trial, point a disposable Crab Server at an isolated storage
prefix. Reserve two fresh branches in its test repository. Give the Python
client only the server's catalog and S3 gateway endpoints and a scoped Crab
write key. Provider credentials stay with the server. For each branch,
create the `qualification` namespace and call `writer_gate(catalog,
coordinated=...)` with its PyIceberg catalog, using `False` on the first
branch and `True` on the second. Record provider request counts and bytes
by prefix alongside wave times. Retire the isolated test deployment after
collecting the evidence.

### Mixed traffic during compaction failover

Use the same isolated RustFS, PyIceberg interpreter and server binary as
the [coordinator loss check](iceberg-query.md). Run from the repository root.

```sh
cargo test --locked -p crab-server --lib \
  server::peer_e2e_tests::iceberg::rustfs_iceberg_mixed_compaction_failover \
  -- --ignored --exact --nocapture
```

The [two-replica test](../../../crates/crab-server/src/server/peer_e2e_tests/iceberg.rs)
pins the original four rows with a Git tag. Two independent producers
append while a reader scans that tag and the moving branch. The test kills
the owner during the compacted Parquet PUT. After the peer takes over and
rebuilds the compaction, the test kills that peer after the storage commit
and before acknowledgement. Both recoveries use the normal maintenance
lease. Clients switch endpoints after each kill. Each producer keeps its
own [append journal](iceberg-tables.md#resume-a-producer-after-a-restart).
Reconnection can repeat an interrupted upload before submission. After
submission, a missing receipt permits only the exact keyed REST request.
The reader can restart a scan when its endpoint disappears.

The client stages two one-part uploads before the first kill. It leaves
one incomplete and drops the other completion reply after HTTP 200.
After the first complete wave on each survivor, it repeats both completion
requests with the original upload and part IDs. Check for matching ETags
and byte-identical downloads on both endpoints. The extra gateway traffic
per run is two initiations, two part PUTs, five completion requests and
four object GETs before retries. The two objects total 15 KiB.

Require three complete waves on each survivor. Do not pause between
these first samples. If maintenance finishes sooner, keep sampling the
returning owner before counting work for the next compaction.

After recovery, producers and readers continue through two more compactions.
Before each rewrite the test waits for three additional waves, then disables
and re-enables compaction in the isolated repository to advance the schedule.
Each rewrite must consume at least two files. The final branch must contain
exactly three replacement snapshots and each published row once. The
original tag must still return exactly the first four rows.

For an extended local run, set `CRAB_ICEBERG_MIXED_ENDURANCE=1` on the
same command. This continues the mixed workload for at least 23 minutes
in total within the 25-minute mixed-phase deadline. After the third
rewrite, leave the schedule alone. The ordinary ten-minute compaction
queue must produce a fourth replacement. The test requires at least three
complete waves in this additional phase. Use a disposable repository.
Each wave adds two attempted appends plus a full tag and branch scan.
The growing branch makes later scans more expensive.

Use `CRAB_ICEBERG_MIXED_ENDURANCE=1h` or `24h` for longer local RustFS
runs. Allow ten additional minutes for final checks. Both modes require
a complete wave at least every five minutes, a gap under 30 minutes
between rewrites after the first, and evidence that replay cleanup ran
without falling five minutes behind. The 24-hour fixture issues its own
two-day test credential. Discard this repository after testing.

To run only the mixed drill against a disposable loopback RustFS bucket,
build the server and its libtest executable as above. From the repository
root, set `SERVER_TEST` to that executable and run the following command.

```sh
"$CRAB_ICEBERG_PYTHON" -B crates/crab-server/tests/qualify_iceberg_recovery.py \
  "$SERVER_TEST" --mixed short --repeats 1
```

Use `--mixed 1h` or `--mixed 24h` for endurance. The runner needs `rustfs`
and the AWS CLI on PATH. It checks dashboard snapshot IDs and output file
counts against the branch and requires measured input and output bytes.
Long runs also verify that replay cleanup retired records under load.

The first successful maintenance GET after each kill measures recovery
of the status endpoint separately from data access. Check for the recovery
flag on both owners and a single completed history record for the same job.

The client prints HTTP status counts for keyed commit attempts, including
replays. For 5xx responses, use the request ID to find the server trace.
Transport failures before a response have no HTTP status. An append can be
confirmed from the snapshot history even if its original reply was lost.

The first acknowledged write includes producers already in flight at the
kill. It may confirm a previously committed snapshot. The first complete
wave started after each kill measures time from the
endpoint switch through both writes and scans, including any pause between
waves. In that same wave, `scan_ms` measures when both scans finished and
`first_append_ms` measures when the first append returned. These elapsed
times include client work and do not measure server downtime.
For each phase the test reports complete waves over attempted waves and,
with at least two successes, p50, p95 and p99 elapsed milliseconds for
complete waves. A wave runs a tagged and current scan alongside two
independent writes. The timings exclude the pause between waves. Review
the completion counts alongside percentiles because failures do not enter
latency samples. Each acknowledged snapshot must carry a distinct append
ID. An unresolved journal blocks the next batch and fails the test. The
set of published append IDs must exactly match acknowledged snapshots.

The earlier single-rewrite RustFS run sustained traffic for 381.8 seconds.
A successful wave requires both writes and both reads. One wave completed before
the first failure, 19 on the peer and 17 after the second failure.
All 74 acknowledged appends survived exactly once. The final scan returned
78 unique rows, the tag still returned four, and history contained one
replacement snapshot and one completed maintenance run. This test permits
transient request failures during handoff. It does not measure uptime.

A second local RustFS trial with the updated PyIceberg appender and an
existing debug server ran for 384.7 seconds under shared host load. All
68 acknowledged appends survived exactly once. The moving branch ended
with 72 unique rows and the tag retained four. Four waves were incomplete.

| Phase | Complete / attempted | p50 (ms) | p95 (ms) | p99 (ms) |
| --- | ---: | ---: | ---: | ---: |
| Before first interruption | 1 / 2 | — | — | — |
| Peer owns repository | 18 / 19 | 6,605 | 9,166 | 11,593 |
| Original owner returns | 15 / 17 | 7,419 | 11,516 | 11,718 |

The integrated three-rewrite trial used a local RustFS instance, two
debug replicas and two Tokio threads per process under shared host load.
The workload ran for 509.7 seconds. All 75 acknowledged appends appeared
exactly once, the branch contained 79 rows and the tag retained four.
The first complete waves after the kills took 22.4 and 46.4 seconds.

| Phase | Complete / attempted | p50 (ms) | p95 (ms) | p99 (ms) |
| --- | ---: | ---: | ---: | ---: |
| Before first interruption | 1 / 2 | — | — | — |
| Peer owns repository | 15 / 15 | 7,871 | 13,078 | 16,484 |
| Original owner returns | 13 / 14 | 7,604 | 10,901 | 11,555 |
| Second rewrite | 4 / 4 | 10,471 | 13,197 | 13,481 |
| Third rewrite | 4 / 4 | 9,919 | 12,604 | 12,915 |

Two waves were incomplete. PyIceberg reported denied metadata deletes.
The server owns orphan cleanup, which this trial did not measure.
The small samples, different host load and changed workload preclude
a latency comparison. Measure deployment latency on the target provider.

The extended local RustFS run lasted 1,263.8 seconds. The fourth
replacement came from the ordinary scheduler. All 188 acknowledged
appends appeared once, with 192 rows on the branch and four on the tag.
The first complete waves after the kills took 18.1 and 49.3 seconds.

| Phase | Complete / attempted | p50 (ms) | p95 (ms) | p99 (ms) |
| --- | ---: | ---: | ---: | ---: |
| Before first interruption | 1 / 2 | — | — | — |
| Peer owns repository | 15 / 16 | 8,463 | 10,195 | 10,425 |
| Original owner returns | 10 / 10 | 11,395 | 12,396 | 12,435 |
| Second rewrite | 4 / 4 | 13,278 | 16,017 | 16,071 |
| Third rewrite | 4 / 4 | 12,468 | 14,422 | 14,685 |
| Scheduled rewrite | 59 / 59 | 9,564 | 11,891 | 13,283 |

One append failed with a storage error before submission. Another had
an unknown outcome and no matching receipt at final reconciliation. The
client did not replay it. This run required an endpoint change to retry
opaque storage errors. A surviving gateway can retain the same address.

With one pre-submission retry through a fresh catalog session at the
same address, the standard three-rewrite trial ran for 491.8 seconds.
It completed 37 of 38 waves. No upload failed before submission. One
submitted append still had no receipt. All 75 acknowledged appends
appeared once, with 79 rows on the branch and four on the tag. The first
complete waves took 23.5 and 45.8 seconds. Both trials used local debug
servers. Neither establishes a handoff latency bound or uninterrupted
service. Resolving an uncertain submission still requires a durable
outcome or an explicit investigation before replay.

### Durable producer trials

Two more local debug runs used one journal per producer and the normal
scheduled fourth rewrite. Both retained the four tagged rows, published
each acknowledged row once and ended with zero uncertain submissions.

| Trial | Seconds | Complete waves | Acknowledged | Branch rows | Peer / return (s) |
| --- | ---: | ---: | ---: | ---: | ---: |
| Exact replay | 1,391.8 | 78 / 79 | 157 | 161 | 19.7 / 46.8 |
| Rebuild after proven rejection | 1,382.6 | 95 / 95 | 190 | 194 | 21.4 / 57.6 |

The first trial reported one definite conflict. In the second trial,
all 64 waves in the scheduled phase completed. Their p50, p95 and p99
durations were 10.3, 13.6 and 16.2 seconds. In the first complete wave
after failback, the scans finished at 46.0 seconds and the first append
at 50.2 seconds. These results establish recovery for those submissions.
They do not establish faster failback.

The [producer check](../../../crates/crab-server/tests/qualify_iceberg.py)
also interrupts submission on both sides of the REST request. Reopening
must recover identical request bytes and the same key or find the
original snapshot. A separate local run killed the Python producer
process before transmission and after publication. Both restarts
recovered the expected receipt with two rows in two snapshots.

### Shorter keyed publication leases

An instrumented three-rewrite run with 30-second leases saw the catalog
return after 9.8 seconds. Commit requests continued to return 503 before
the first success at 33.7 seconds. One proposal lost a conflict and the
first complete wave on the returning owner finished at 44.1 seconds.

The next local debug build used 15-second keyed publication leases
and held the append turn for up to two retries on a 503 with
`Retry-After: 1`. The two-table transaction recovery test passed. The
mixed test ran for 1,389 seconds through four replacements. All 114 waves
completed, including 71 during the scheduled phase. The branch had 232
unique rows, including all 228 acknowledged appends. The tag retained
four rows. The client trace counted 228 successful commit POSTs, one
409 and two 503s. Neither writer ended with an unresolved submission.

| First complete wave | Scans (s) | First append (s) | Both appends and scans (s) |
| --- | ---: | ---: | ---: |
| Peer takes over | 19.4 | 22.0 | 25.2 |
| Original owner returns | 9.9 | 18.2 | 22.2 |

Failback finished sooner than in the preceding extended trial. Initial
takeover took longer. Host load, kill timing and the fraction of a lease
remaining at interruption vary. Repeat on the target deployment before
setting a recovery objective.

### Six-second lease trial

A local debug build on the shared Mac used six-second serving and keyed
publication leases. The isolated RustFS run lasted 3,662.8 seconds.
All 99 waves completed through two owner kills and eight replacements.
PyIceberg verified all 198 distinct append receipts, 202 branch rows
and the original four tagged rows. The maintenance endpoint reported
completed cleanup and the oldest remaining deadline was less than five
minutes overdue. Transaction recovery and the data review gate passed
in separate repositories.

| After kill, seconds | Maintenance GET | Table GET | Commit POST | Full wave |
| --- | ---: | ---: | ---: | ---: |
| Peer | 5.77 | 5.78 | 11.51 | 23.45 |
| Return | 6.77 | 6.94 | 14.11 | 29.40 |

GET and POST columns use the first successful responses, including any
requests already in flight. The same client instrumentation recorded first
table GETs at 9.65 and 9.18 seconds and commit POSTs at 12.83 and 18.16
seconds in the preceding 15-second publication lease trial. In this run
both interruptions required a producer to restage an upload. The first
full wave after return finished later. Neither trial proves a latency bound.

The trace recorded 198 successful commit POSTs, seven 409s, one 503 and
one read timeout. No producer finished with an unresolved submission.
The 81 waves under normal scheduling took 34.73, 64.00 and 82.63 seconds
at p50, p95 and p99. The host had other active compiler jobs and over
40 GiB of swap in use. Rerun on isolated capacity for throughput comparisons.

### Repeat with client acknowledgement timing

One extended trial finished the recovering job after only two complete
waves on the returning owner. The test failed its three-wave minimum.
The fixture now waits for those samples before counting the next batch.

The repeat ran for 1,382.9 seconds on the same debug binaries. All 46
waves completed, including four on each survivor and 29 under normal
scheduling. PyIceberg matched 92 unique receipts to the published
snapshots, verified four replacements and read exactly 96 branch rows
and four original tagged rows.

| After kill, seconds | Maintenance GET | Table GET | Commit POST | Writer acknowledgement | Full wave |
| --- | ---: | ---: | ---: | ---: | ---: |
| Peer | 6.01 | 6.04 | 12.58 | 12.61 | 20.54 |
| Return | 6.94 | 6.98 | 14.57 | 14.61 | 22.94 |

The client recorded 92 successful commit POSTs, three 409s and four
HTTP 500 responses during scheduled traffic. PyIceberg treats a commit
500 as an unknown outcome. Both producers recovered their receipts.
The timing trace cannot identify the server-side cause. Correlate these
responses with publication and lease logs before setting a latency target.
Scheduled waves took 31.72, 47.72 and 70.00 seconds at p50, p95 and p99.

### Multipart replay during mixed traffic

On a shared Mac, a short RustFS trial with two debug replicas completed
only two full peer waves before failback. Both object checks succeeded,
but the run failed the three-wave minimum. A repeat with the same limits
completed all 16 waves in 424.8 seconds. Each survivor completed three.
Both returned identical ETags and bytes for the staged and replayed uploads.

| After kill, seconds | Maintenance GET | First write acknowledgement | First full wave |
| --- | ---: | ---: | ---: |
| Peer | 7.97 | 19.18 | 47.36 |
| Return | 7.26 | 22.23 | 57.55 |

The client observed 32 successful commit requests and three conflicts.
All 32 acknowledged writes had unique receipts. After three replacements
the branch held the expected 36 rows and the tag retained four. The short
trial does not establish a tail latency target or cover loss during
multipart assembly.

## Evidence required before promotion

- Run release builds on the target object store. Record versions, hardware,
  worker counts, network, region, quotas and data distribution. Compare
  100 GiB and 1 TiB at 128–512 MiB per file plus a small-file stress case.
  Report resident, projected, actually fetched and decompressed bytes separately.
  A metadata count cannot certify scan throughput.
- Run cold and warm trials plus a 24-hour mixed workload with compaction,
  uploads, Git traffic and long reads. Report sample sizes, p50/p95/p99,
  errors by reason, memory, spill, queue time, recovery time and cost per
  successful job including retries. Keep the deployment in preview for
  combinations without evidence.
- Budget storage requests explicitly. Assuming two footer/header GETs and
  sixteen 16 MiB range GETs per 256 MiB file, a broad scan costs about 7,200
  data GETs at 100 GiB or 73,728 at 1 TiB. Measure metadata, deletes, HEAD,
  paginated LIST, shuffle, retries and transferred bytes separately. A
  selective query should read no data files outside its qualifying ranges
  when statistics prove exclusion. Worker count should not multiply planning I/O.
- A proposed 1 GiB result in 16 MiB chunks needs 64 chunk PUTs and one manifest
  PUT, 65 GETs for one complete download and 65 logical deletes at expiry.
  Target zero LIST or HEAD for a known result. At 1,000 such jobs per day
  with 24-hour retention, budget 1,000 GiB steady state before replication,
  temporary attempts and cleanup lag. Verify expiration under sustained load.
