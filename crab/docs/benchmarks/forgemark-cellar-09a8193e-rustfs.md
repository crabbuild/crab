# Crab Server Git over HTTPS with Cellar 09a8193e

**Crab beat stock Git on full clones. The overall target failed.**
Crab missed the push, fetch and pull targets. Three-replica Enroute
beat Crab on throughput and all three latency percentiles in every
verified comparison with native RustFS. Two Crab runs failed the availability checks.
With RustFS in a VM and two Tokio workers per node, Crab also beat Git on
[branch pushes](#two-workers-per-node) in both orders.

[Results, counts and failed attempts](forgemark-cellar-09a8193e-rustfs.json)
· [Cellar revision](https://github.com/crabbuild/cellar/commit/09a8193ea391025498803668b59ab0990dc6d65a)
· [Git protocol](../../../crates/crab-server/docs/git.md)

## Results with native RustFS

In both orders, full clones beat Git at one and four clients on rate
and p50, p95 and p99 latency. At four clients, Crab served 5,503 timed
clones with **zero object-store range reads** across the two warm windows.

Push throughput at four writers was 21–23/s, below Git's 31–49/s.
The replicated append phase alone reached 199 and 167 ms at p95.
Receive-pack reached 351 and 286 ms at p95. Phase percentiles do not
add up to end-to-end latency.

The first fetch run returned all 500 expected commits. A node's lease
watchdog fired and restart failed before mirror verification. The first
pull run lost all three nodes to their lease watchdogs and a setup push
returned HTTP 502. Neither run qualifies. The reverse runs passed the
correctness checks but missed the performance target.

Separately, stock Git recovered all six expected branch tips after a
restart. In a second test, other clients fetched 25 acknowledged pushes
and matched both commit IDs and file bytes. After five branch deletions
and a restart, only the original main branch remained.

| Operation | Round | Clients | Git ops/s | Crab ops/s | Enroute ops/s | Git p95 ms | Crab p95 ms | Enroute p95 ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Clone | 1 | 1 | 7.27 | 25.90 | 41.07 | 238.23 | 102.15 | 52.27 |
| Clone | 1 | 4 | 19.63 | 86.20 | 132.73 | 322.64 | 88.96 | 55.88 |
| Clone | 2 | 1 | 10.10 | 42.37 | 76.57 | 133.38 | 45.63 | 18.64 |
| Clone | 2 | 4 | 30.13 | 97.23 | 183.07 | 173.54 | 60.25 | 34.39 |
| Push | 1 | 1 | 10.30 | 7.47 | 26.03 | 134.96 | 332.82 | 87.95 |
| Push | 1 | 4 | 31.23 | 21.13 | 34.33 | 175.51 | 448.04 | 230.81 |
| Push | 2 | 1 | 14.07 | 16.67 | 24.53 | 93.21 | 129.24 | 95.64 |
| Push | 2 | 4 | 48.87 | 23.47 | 32.60 | 113.65 | 358.17 | 234.87 |
| Fetch | 1 | 1 | 8.90 | Failed | 8.85 | 137.55 | Failed | 165.37 |
| Fetch | 1 | 4 | 28.56 | Failed | 42.81 | 166.64 | Failed | 162.12 |
| Fetch | 2 | 1 | 8.33 | 7.64 | 14.50 | 177.47 | 230.48 | 117.30 |
| Fetch | 2 | 4 | 25.03 | 23.70 | 44.70 | 206.69 | 357.91 | 177.35 |
| Pull | 1 | 1 | 3.21 | Failed | 4.68 | 497.83 | Failed | 473.02 |
| Pull | 1 | 4 | 17.88 | Failed | 10.35 | 417.14 | Failed | 901.78 |
| Pull | 2 | 1 | 4.74 | 2.47 | 10.54 | 305.03 | 768.26 | 154.47 |
| Pull | 2 | 4 | 12.45 | 7.95 | 23.68 | 428.25 | 1090.39 | 264.75 |

## Storage traffic with native RustFS

Calls include retries, background work, warmup and 300 ms after each
ForgeMark window. Each range GET counts only in the range column. Bytes
exclude headers. Later cleanup and retained storage are outside the
measurement. The one-client window warms the repository for four clients.

| Operation | Round | Clients | GET | Range | HEAD | LIST | PUT | DELETE | POST | Bytes read | Bytes written |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Clone | 1 | 1 | 615 | 103 | 29 | 128 | 75 | 0 | 0 | 4,638,905 | 173,647 |
| Clone | 1 | 4 | 627 | 0 | 21 | 108 | 50 | 0 | 0 | 369,720 | 80,637 |
| Clone | 2 | 1 | 619 | 53 | 27 | 127 | 98 | 0 | 0 | 2,933,644 | 199,466 |
| Clone | 2 | 4 | 627 | 0 | 19 | 93 | 51 | 0 | 0 | 371,779 | 77,203 |
| Push | 1 | 1 | 755 | 177 | 41 | 167 | 216 | 0 | 1 | 9,613,681 | 18,052,668 |
| Push | 1 | 4 | 791 | 257 | 26 | 120 | 311 | 0 | 1 | 25,967,999 | 52,480,564 |
| Push | 2 | 1 | 999 | 219 | 63 | 217 | 329 | 0 | 1 | 22,937,757 | 39,618,906 |
| Push | 2 | 4 | 789 | 79 | 31 | 129 | 305 | 0 | 1 | 30,112,205 | 63,587,953 |

## Full clone pack reuse

ForgeMark's go-git client does not request `sideband-all`. Previously the
server generated a separate pack each time. A full clone can start its
packfile section right away and send empty data packets while waiting
for a shared pack. Each client still proves its wants against its visible
refs. Shallow clients without `sideband-all` still build separate packs.
[Implementation](../../../crates/crab-server/src/git/mod.rs)
· [Cache and visibility tests](../../../crates/crab-server/src/git/clones_tests.rs)

On Cellar `368c00a8`, four pairs compared the builds before and after pack
reuse, reversing the order every pair. Only pair 3 passed both checks.
Its four-client window followed the one-client window on the same
repository. All four-client payload reads came from the local pack on the
updated build. The cache targets 64 packs and expires them after five
minutes. Disk pressure can evict them sooner.

| Build | Clients | Clones/s | p95 ms | Git range GETs | Git bytes read | Total storage calls |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Before | 1 | 34.23 | 55.37 | 1,158 | 1,216,560,431 | 2,018 |
| After | 1 | 43.90 | 35.18 | 14 | 2,278,518 | 864 |
| Before | 4 | 110.60 | 85.02 | 3,836 | 4,075,193,780 | 4,639 |
| After | 4 | 90.30 | 73.47 | 0 | 0 | 827 |

Pair 1 lost the updated fleet to lease watchdogs after timing. Pair 2
hit an AWS CLI timeout checking the local RustFS instance on the updated
build. The earlier build lost one node to the watchdog but its mirror
passed. The harness now rejects any self-fencing. Pair 4 failed startup
on the updated build and lost two nodes on the earlier one. The storage
saving is substantial. The rates do not establish a consistent speedup.

The [earlier measurements](forgemark-cellar-368c00a8-rustfs.json)
include the initial comparison, all four clone pairs, and a separate
two-worker experiment on `368c00a8`. It set `TOKIO_WORKER_THREADS=2`
on each Crab and Enroute process and a 20 GiB Cellar disk limit.
For fetch and pull, Git supplied a URL-scoped Basic header on all three
targets, bypassing credential-helper startup. The server still verified
Crab credentials. Both orders passed correctness checks but missed the
target. Worker counts do not enforce CPU quotas.

## Push comparison with RustFS in a Linux VM

Both fleets also ran against the [Compose RustFS image](../../../crates/crab-server/deploy/compose.quickstart.yaml)
in a local two-CPU, 2 GiB Colima VM. Each trial got a fresh Docker volume.
Only object storage ran in the VM. The Git servers and clients stayed on
the Mac. RustFS changed from 1.1.0 to 1.0.0 and host load varied, so this
comparison cannot isolate a single cause.

All six trials passed the integrity checks. Crab beat Git at one writer
in round 1. Four-writer throughput exceeded Git in round 1 only. At four
writers, Crab had the lowest median latency in both rounds and the highest
p95 and p99. Its replicated append p95 fell to 85 and 62 ms.

| Round | Writers | Git ops/s | Crab ops/s | Enroute ops/s | Git p95 ms | Crab p95 ms | Enroute p95 ms |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 1 | 9.57 | 26.90 | 49.57 | 145.23 | 86.65 | 32.09 |
| 1 | 4 | 39.07 | 46.60 | 48.13 | 130.87 | 180.68 | 119.23 |
| 2 | 1 | 11.00 | 16.40 | 39.97 | 130.93 | 143.56 | 35.02 |
| 2 | 4 | 57.77 | 55.07 | 55.63 | 92.38 | 119.67 | 113.71 |

A separate 15-second diagnostic enabled Cellar replication logs at the
default limit of four outstanding append requests. With four writers,
the p95 for a follower disk sync was 8.9 ms, for a replication round
23 ms and for a push log append 49 ms. Each statistic describes a
different population. Several pushes can share one round.

### Two workers per node

The second VM comparison set `TOKIO_WORKER_THREADS=2` for both fleets
and a 20 GiB Cellar disk budget. All six runs passed the restart or
mirror checks. Crab beat Git on rate, p50, p95 and p99 in all four
comparisons. Enroute beat Crab on those same metrics. Load averages at
startup ranged from 4.0 to 11.9. These trials changed several conditions
and do not establish the effect of thread count alone.

| Round | Writers | Git ops/s | Crab ops/s | Enroute ops/s | Git p95 ms | Crab p95 ms | Enroute p95 ms |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 1 | 16.10 | 77.90 | 99.53 | 77.64 | 21.30 | 13.85 |
| 1 | 4 | 47.60 | 65.17 | 176.43 | 131.29 | 102.87 | 34.19 |
| 2 | 1 | 11.90 | 77.93 | 90.57 | 114.32 | 21.52 | 16.24 |
| 2 | 4 | 38.97 | 67.50 | 154.30 | 153.96 | 106.79 | 41.57 |

### Concurrent appends

A separate measuring build varied the number of outstanding Cell commands
per session. It used the VM store, default worker and disk settings, and
extra replication logging. Three rounds tested limits 1, 2, 4 and 8,
reversing the middle round. Each level ran for 15 seconds after five
seconds of warmup, at 1, 4, 16 and 64 writers. Load at startup ranged
from 15.3 to 33.6 on the shared host.

All 12 trials passed verification with 51,782 timed pushes. No other
limit beat four on throughput and all three latency percentiles in
every paired comparison. At 64 writers p95 ranged from 590 ms to
22.8 seconds. Logs recorded up to 527 expired grants in one level.
These are internal retries. No grant expired at one or four writers.

The JSON includes the measuring binary digest, trial order and selected
counters under `docker_rustfs_1_0_0_experimental`. The release binary
uses four and has no runtime switch. This experiment predates the owner
change to refresh grants before submitting an ineligible group.

### Fetch and pull diagnostics

These short runs verified the instrumentation. Each backend passed a
mirror check. Each timed command made two successful upload-pack requests.
Caddy measured individual requests, including ref listing and pack delivery.
Git command times also include client startup, TLS, credentials, discovery
and local repository work. Only full command times count for qualification.

| Four readers | Git | Crab | Enroute |
| --- | ---: | ---: | ---: |
| Fetches/s | 30.39 | 31.84 | 59.79 |
| Fetch p95 ms | 149.23 | 150.53 | 74.17 |
| Upload-pack p95 ms during fetch | 33.14 | 5.80 | 1.68 |
| Pulls/s | 24.39 | 31.91 | 44.97 |
| Pull p95 ms | 172.17 | 138.11 | 91.67 |
| Upload-pack p95 ms during pull | 32.89 | 8.00 | 2.04 |

Both used the VM store, two workers and 20 GiB per Cellar node. They
used the same server as the previous push comparison, with the updated
credential helper before its worker-count change. Fetch ran Git first,
pull ran Crab first. Each used 16 seed files of 4 KiB, one warmup and
three timed bursts at one and four readers. Twelve timed commands at
four readers cannot establish tail latency or a win in both orders.

Separately, Git Trace2 timed helper subprocesses for five fetch bursts
on Crab at each level. The updated CLI ran first. At four readers the
median total time in helpers was 19.58 ms versus 35.99 ms with the
original CLI. The no-op store call took 5.03 ms versus 17.76 ms.
Host load varied. See `read_diagnostics` in the JSON for binary hashes,
HTTP counts and timings. Profile arrays give count, p50, p95 and p99.

## Reproduce

The base commit was `37e4852a0a7` with the Cellar SDK and adapter pinned
to `09a8193e`, the Git discovery and clone changes, and the original
credential helper. On December 27, 2026, a shared M2 Max
Mac with 32 GiB RAM ran all clients and servers with test data on its
internal SSD. One-minute load averages at the start of each trial ranged
from 6.1 to 24.7. These processes had no CPU or RAM caps.
The main comparisons used the default 32 GiB Cellar disk limit.
These results cannot predict throughput on dedicated 2-vCPU nodes.

All three targets used loopback HTTPS through Caddy 2.11.7. Stock Git
2.50.1 (Apple Git-155) served a bare repository through the harness CGI
adapter and `git http-backend`. Enroute 0.4.2 (`b21941e7`) used three
replicas. Crab used three Cellar nodes in fleet mode, an authenticated
private repository and a counting proxy for storage. Enroute and Crab
used separate disposable RustFS 1.1.0 instances. Git and Enroute did
not require Crab's sign-in or policy checks.

Build the [embedded UI](../../../crates/crab-server/README.md) first.
Install the above tools, AWS CLI and ForgeMark `e5a1eb0d` on PATH.
From the repository root, set TMPDIR to a dedicated path on the test
disk and run the following commands. Keep failed outputs with the
exit status. The second order reverses the first.

```sh
cargo build -p crab-server -p crab-cli --release --locked --bin crab --bin crab-server
export PATH="$(git --exec-path):$PATH"
bench=crab/scripts/e2e/benchmark_forgemark.py
measure_crab_git() {
    python3 -B "$bench" --bin target/release --nodes 3 --writers 1 4 "$@"
}
for check in stock stock-session; do
    measure_crab_git --targets crab --strategy "$check" --seed-files 256 --seed-bytes 4096 --clone-depth 0
done
for op in clone branch fetch pull; do
    for target in git enroute-fleet crab crab enroute-fleet git; do
        set -- --targets "$target" --strategy "$op"
        if [ "$op" != branch ]; then
            set -- "$@" --seed-files 256 --seed-bytes 4096 --clone-depth 0
        fi
        measure_crab_git "$@" --seconds 30 --warmup 5 --read-rounds 100
    done
done
```

Each writer pushes a 1 KiB change on a dedicated branch. Clones use
a 1 MiB seed. ForgeMark times pushes and clones after five seconds of
warmup. Stock Git clients fetch or fast-forward one new 1 KiB change
per burst, with one warmup and 100 measured bursts. Read timings include
client startup and credential handling. They exclude publication and
verification. Each reader must see the published commit, and each pull
must also update the worktree bytes.

The harness restarts Crab before the mirror comparison. All targets
must pass `git fsck --strict` and tip checks. A win requires higher
throughput and lower p50, p95 and p99 against each control at each
concurrency in both orders. This three-target study omits the extra
Git fsync and single-node Enroute controls in the
[full qualification](../../scripts/e2e/qualify_forgemark.py).

### Use the VM store

The VM trials used the RustFS image from the quickstart instead of a
native process. The following equivalent launcher assumes a local Docker
VM with a Unix socket and the Compose manifest at this revision. It saves
the socket address before the test isolates HOME. Each run uses a fresh
anonymous volume and removes it when the harness stops the container.

```sh
image=$(awk '/image: ghcr.io\/rustfs\/rustfs:/ {print $2; exit}' crates/crab-server/deploy/compose.quickstart.yaml)
docker pull "$image"
tools=$(mktemp -d "$TMPDIR/bench.XXXXXX")
docker context inspect --format '{{.Endpoints.docker.Host}}' > "$tools/host"
printf '%s\n' "$image" > "$tools/image"
cat > "$tools/rustfs" <<'SH'
#!/bin/sh
set -eu
cd "$(dirname "$0")"
host=$(cat host)
case "$host" in unix://*) ;; *) exit 2 ;; esac
case "$3" in 127.0.0.1:*) ;; *) exit 2 ;; esac
id=$(docker --host "$host" run -d --rm --cap-drop=ALL \
    --security-opt=no-new-privileges:true --mount type=volume,destination=/data \
    -p "$3:9000" -e RUSTFS_ACCESS_KEY -e RUSTFS_SECRET_KEY \
    -e RUSTFS_CONSOLE_ENABLE -e RUSTFS_OBS_LOG_DIRECTORY=/data/logs "$(cat image)")
trap 'docker --host "$host" stop -t 3 "$id" >/dev/null' EXIT
trap 'exit' INT TERM
while sleep 1; do :; done
SH
chmod +x "$tools/rustfs"
export PATH="$tools:$(git --exec-path):$PATH"
```

With that PATH, repeat the branch commands above. For the two-worker
trials, add `--node-workers 2 --cellar-disk-gib 20` inside
`measure_crab_git`. Both fleets use the same worker setting.

To run the full qualification for one operation with all controls,
use the same PATH and a release build. The report records both node
settings. Replace `fetch` with `pull`, `clone`, `branch` or `session`
and choose a separate output file for each.

```sh
python3 -B crab/scripts/e2e/qualify_forgemark.py --bin target/release \
    --strategy fetch --node-workers 2 --cellar-disk-gib 20 --out "$TMPDIR/fetch.json"
```
