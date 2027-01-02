# Independent Git publication in release builds

A blocked branch no longer held up the second branch in the three final
fault drills. **The 150 ms client p95 goal remains open.** With MinIO and
four writers, one Crab Server met it in five of six windows. At sixteen
writers, the previous scheduler had higher throughput and more consistent
latency. This build needs more performance work before rollout.

[Measurement records](git-independent-rustfs.json) include release binary
hashes, each window, storage counts, publication confirmations and offline
snapshots. Both builds use `851d099a4ae5` plus the
[earlier changes](git-publish-rustfs.md) that require publication before
success. The baseline is the working tree immediately before splitting
live installations. A build of the base commit alone would acknowledge
earlier and would measure a different guarantee.

See the [sixteen-writer follow-up](git-tail-minio.md) for the scheduler,
local cache and Cell append experiments.

## What a blocked write proved

Three nodes served a private repository. After the seed push, the
[drill](../../scripts/e2e/qualify_git_bucket_recovery.py) rejected every
PUT to one branch head with HTTP 503 before storage could apply it. Only
then did stock Git push a different commit to a different branch. Times
include client startup and authentication. Each entry is one observation.

| Store | Previous scheduler | Independent scheduler |
| --- | --- | --- |
| RustFS | 5,147 ms, after fault release | 346 ms with the fault active |
| MinIO | 5,032 ms, after fault release | 85 and 92 ms with the fault active |

The baseline timed out at five seconds. The drill then released the fault
and verified all three successes offline. In each final run the second
push succeeded while the first client was waiting. The harness killed all
three servers and set aside their Cell disks. The standalone CLI saw only
main and the independent branch. After the offline checks, the new owner
replayed the pending decision and preserved the other branch's exact tip.

An intermediate build passed twice on RustFS but waited for fault
release three times on MinIO. One trace showed an 8 ms log append, about
5 s waiting for publication and only 10 ms of installer work. A maintenance
refresh could stop admission behind a stalled write. The
[worker](../../server/src/git/receive/push_log/worker.rs) now records the
last position known at refresh time. It continues serving independent
refs across that gap and drains for the refresh once the gap closes.
The [regression test](../../server/src/server/peer_e2e_tests/push_log.rs)
forces this ordering during an atomic branch and tag push.

The worker admits up to 32 live installations per repository under the
process-wide adaptive write limit. Each owns its predecessor versions
until its complete ref set is published. Ref, namespace and dependency
guards remain held through confirmation. The applied log position moves
only over contiguous successes. The 32 MiB view budget, outstanding log
limit and storage capacity can still block admission. See the
[publication design](../../server/DESIGN.md#publish-independent-branches).

## Client latency and throughput

ForgeMark pushed one 1 KiB file per commit to each writer's own branch
over loopback HTTPS. Two runs used three pairs of one-second windows,
first 4 then 16 writers, then the reverse order on a fresh repository.
Each level used new branch names and one second of tail sampling. No
warmup in this table. Run order was before, after, Gitaly, three nodes,
then Gitaly, after, before, three nodes.

Each row shows six windows. The p95 column gives the **median of the six
client p95s**, followed by their range. ForgeMark exports per-level
percentiles, so a pooled p95 is unavailable. Rate is successes divided
by nominal timed seconds. An operation can finish after its window.
One-second windows provide burst measurements only.

| Target | Writers | Successes | Pushes/s | Median p95 ms | Range ms | Windows below 150 ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Before, MinIO | 4 | 1,579 | 263.2 | 36 | 18–107 | 6/6 |
| After, MinIO | 4 | 1,501 | 250.2 | 30 | 20–305 | 5/6 |
| After, MinIO, three nodes | 4 | 1,200 | 200.0 | 98 | 21–794 | 3/6 |
| Gitaly | 4 | 53 | 8.8 | 386 | 326–837 | 0/6 |
| Before, MinIO | 16 | 3,397 | 566.2 | 76 | 71–94 | 6/6 |
| After, MinIO | 16 | 1,810 | 301.7 | 603 | 40–2,556 | 2/6 |
| After, MinIO, three nodes | 16 | 1,840 | 306.7 | 213 | 49–945 | 3/6 |
| Gitaly | 16 | 96 | 16.0 | 935 | 871–1,574 | 0/6 |

A separate sixteen-writer series used three one-second windows, each
after one second of warmup. The previous build scored 112 pushes/s and
296 ms median p95. The new build scored 65 pushes/s and 586 ms median p95.
Individual S3 request p95s ranged from 16–48 ms before and 56–164 ms
after. Sequential runs on this shared machine cannot isolate the cause
of the regression. All timed operations succeeded. During the two burst
series the server logged 2 expired push grants on one node and 15 across
the three-node trials. Both warmed builds logged 6. The clients still
received confirmed results.

The RustFS comparison used one second of warmup, five timed seconds and
two seconds of tail sampling. Each cell gives **pushes/s and client p95
in ms**. Gitaly used its own local disk in both comparisons.

| Writers | Before | After | Gitaly |
| --- | ---: | ---: | ---: |
| 1 | 7.8 / 205 | 6.2 / 652 | 4.8 / 225 |
| 4 | 6.4 / 920 | 6.6 / 899 | 8.8 / 1,107 |

On RustFS the after build saw individual storage request p95s of 192 and
208 ms. On MinIO the slowest single-node burst had 2,527 ms origin p95
and 28 ms append p95. A separate three-node burst had 693 ms append p95
and 13 ms origin p95. Trace both phases, provider retries and host I/O
on isolated machines before changing concurrency limits. Preserve the
conditional writes and the acknowledgment boundary.

## What the CLI recovered

All final comparisons used Bucket durability. The object store stayed
available. Each restart stopped every Crab Server in that trial and
removed its local Cell directory from service. The CLI used fresh homes,
the repository's physical prefix and the existing `crab://` layout.

| Final build check | Evidence before any managed restart |
| --- | --- |
| Six ForgeMark runs | 7,009 writer commits including warmup, plus six seeds. All six standalone mirrors matched advertised OIDs and passed strict fsck. |
| Three-node stock Git bursts | 58 independent pushes and the seed. The mirror matched all 59 client-generated OIDs. |
| Blocked ref | Two acknowledged refs at each of three crashes. No pending tip leaked. |
| RustFS direct and MinIO through the measuring proxy | Ten pushes and seven crashes per store. Exact refs, history, four payloads, atomic main/tag/delete and notes verified by a fresh CLI. |

The [benchmark](../../scripts/e2e/benchmark_forgemark.py) reconciles
successful client operations, receive responses including warmup and
branch progress. For these results every writer receive also had a
confirmed publication. The standalone helper cloned a mirror and checked
each writer's numbered history from zero. The managed mirror matched after
restart. The stock Git drill independently generated expected object IDs.
The timed trials check every reachable commit after the run. They do not
sample the instant after every reply. The crash drill checks each serial
reply and the complete concurrent burst. No test simulates loss of the
object store or a whole-machine power failure.

**Direct MinIO startup remains unresolved.** In two additional ten-push
attempts the first offline seed check succeeded but the three-node restart
failed. The instrumented attempt recorded a connection closing during
the conditional update in Cellule's startup probe. No further pushes
occurred. Using the same S3 counting proxy as the benchmark, the full
drill passed. The probe remains enabled. This does not qualify direct
MinIO restart.

Two exploratory runs of the intermediate build crossed ForgeMark's
128-commit orphan reset. They superseded 1,408 and 384 commits. Those
runs cannot establish complete recovery. The branch verification mode
now fails on any superseded generation. Repeat short levels on fresh
refs instead. Exploratory results also include a baseline window and a
Gitaly window with zero timed successes. None enter the final tables.

## Storage cost

Totals include the two burst series without warmup and one second of tail
traffic per level, including retries, maintenance and lease renewal.
GET excludes range reads and listings. Bytes are request and response
bodies at the counting proxy in decimal MB. POST count was zero in all
six rows. Setup, offline recovery and restart are outside these windows.

| MinIO run | GET | Range | HEAD | LIST | PUT | DELETE | MB in / out | PUT per success |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Before, 4 | 1,423 | 0 | 5 | 48 | 4,442 | 6 | 47.28 / 3.02 | 2.813 |
| After, 4 | 1,264 | 0 | 7 | 48 | 4,125 | 7 | 42.38 / 2.00 | 2.748 |
| Before, 16 | 1,177 | 0 | 6 | 38 | 7,718 | 8 | 76.67 / 1.00 | 2.272 |
| After, 16 | 685 | 0 | 7 | 41 | 4,090 | 8 | 40.73 / 0.96 | 2.260 |
| Three nodes, 4 | 1,215 | 1,815 | 12 | 79 | 3,349 | 8 | 34.12 / 16.08 | 2.791 |
| Three nodes, 16 | 963 | 4,432 | 12 | 92 | 4,180 | 8 | 41.32 / 47.65 | 2.272 |

At the measured mix, 1,000 single-node pushes cost approximately 2,748
PUTs with four writers or 2,260 with sixteen. Each independent update
still needs a leaf and a conditional head. Three-node range traffic
deserves separate attribution before scaling out. No new stored format,
persistent queue or polling loop was added. The proxy does not measure
retained storage or maintenance running after the tail window.

## Reproduce

Use the [tool and Gitaly build instructions](git-publish-rustfs.md#reproduce).
Build the UI first. Run from each Crab root with the same locked release
profile. The test host was a shared Apple Silicon Mac with 32 GiB, a USB
SSD, Apple Git 2.50.1, Caddy 2.11.7, RustFS 1.1.0 and MinIO
`RELEASE.2025-09-07T16-13-09Z` built with `go build -mod=readonly`.
Gitaly `4c2f7a651c71` used optimized Go binaries, system Git, a SmartHTTP
adapter and simulated GitLab callbacks. It had no Praefect or bucket
durability. Background builds and disk contention varied. These results
cannot establish performance against a production GitLab deployment.

Set `bin` to the absolute directory containing the two Crab executables,
put the benchmark tools on PATH and use a short private workspace for
`TMPDIR`. Repeat with the previous binaries for the baseline. The
baseline is expected to fail the blocked-ref assertion.

```sh
cargo build --release --locked -p crab-server -p crab-cli --bin crab-server --bin crab
bench=scripts/e2e/benchmark_forgemark.py
probe=scripts/e2e/qualify_git_bucket_recovery.py
export TOKIO_WORKER_THREADS=2 RUST_MIN_STACK=8388608
for levels in '4 16 4 16 4 16' '16 4 16 4 16 4'
do
  python3 -B "$bench" --strategy branch --targets gitaly --writers $levels \
    --warmup 0 --seconds 1 --settle-seconds 1
  for nodes in 1 3
  do
    python3 -B "$bench" --strategy branch --targets crab --bin "$bin" \
      --node-workers 2 --durability bucket --object-store minio --nodes "$nodes" \
      --writers $levels --warmup 0 --seconds 1 --settle-seconds 1 --verify-offline
  done
done
python3 -B "$bench" --targets crab --bin "$bin" --verify-offline --node-workers 2 \
  --strategy branch --writers 16 16 16 --warmup 1 --seconds 1 --settle-seconds 1 --object-store minio
python3 -B "$bench" --targets crab --bin "$bin" --verify-offline --node-workers 2 \
  --strategy branch --writers 1 4 --warmup 1 --seconds 5 --settle-seconds 2
python3 -B "$bench" --targets gitaly --strategy branch --writers 1 4 --warmup 1 --seconds 5
python3 -B "$bench" --targets crab --bin "$bin" --verify-offline --node-workers 2 \
  --nodes 3 --strategy stock --object-store minio --writers 1 4 8 16 16 8 4 1 --settle-seconds 2
python3 -B "$probe" --bin "$bin" --durability bucket --gap
python3 -B "$probe" --bin "$bin" --durability bucket --object-store minio --gap
python3 -B "$probe" --bin "$bin" --durability bucket
python3 -B "$probe" --bin "$bin" --durability bucket --object-store minio --count-storage
```
