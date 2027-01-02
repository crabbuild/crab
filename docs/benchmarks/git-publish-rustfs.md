# Git publication, standalone recovery and shared reads

Crab Server now waits for a push's exact Git publication before returning
success. The standalone Crab CLI still reads the existing capsule-v2 layout.
Retain the whole storage root and the repository's physical prefix.
The [recovery guide](../../server/docs/git.md) explains shared content,
catalog state and writer handoff. This change adds no bucket format or
server discovery requirement to the CLI.

## Findings

**The baseline lost standalone visibility after an acknowledged push. The
changed build passed the same crash checks.** The measured push tradeoff
is substantial. The Git ref reached the bucket sooner, while a client had
to wait longer for the final Git status. The proposed 150 ms p95 small-push
goal remains open.

See the [release comparison](git-independent-rustfs.md) for independent
branch installation, the blocked-write drill and the effect of storage
latency on that target.

[Measurement records](git-publish-rustfs.json) cover baseline `851d099a4ae`,
the working tree based on it, Gitaly `4c2f7a651c71` and stock Git. Tests used
a shared Apple Silicon Mac with 32 GiB RAM, RustFS 1.1.0, Apple Git 2.50.1,
Caddy 2.11.7 and Cellule 0.5.0. The Crab binaries used the locked dev
profile. Concurrent builds caused heavy swapping. The initial push pair
also overlapped the interop drill. Use these runs to check semantics and
I/O costs. Recheck absolute rates and tail latency on isolated release hosts.

### Can the CLI recover an acknowledged push?

| Trial | Evidence with every Crab Server stopped |
| --- | --- |
| Before, one server | Both fresh mirror directories showed the previous tip. Managed replay recovered the new tip. |
| Before, three Bucket nodes | The first all-down check failed. The standalone helper missed the acknowledged seed branch. |
| After, one server | Both mirrors had the new tip before replay. Both passed strict fsck. |
| After, three Bucket nodes | 10 pushes across 7 crashes. All 7 offline snapshots passed with each node's disk set aside. |
| After, three Fleet nodes | Same 10 pushes and 7 checks. The managed restart reused the disks. |
| After, three Quorum voters | The first clone recovered main and its tag. The final clone recovered 20 refs and the 192 KiB failover payload, including 16 timed branch pushes with 16 confirmed installations. |
| After, stock Git burst | All 11 branch tips matched the clients' OIDs, including the seed. |
| After, second ForgeMark pair | 193 logged installations including warmup. The standalone mirror had the six expected heads and passed strict fsck. The restarted mirror matched those OIDs and the client progress check. |
| After, third ForgeMark pair | 163 confirmed installations including warmup. The standalone mirror contained every numbered commit for all five writers across both levels. No orphan resets. |
| After, three Bucket nodes under load | Four writers, 96 confirmed installs including warmup. All three nodes killed, disks set aside. The standalone mirror recovered all 96 numbered commits, five heads and passed strict fsck. |

The ten-push drill covers an initial branch, a 2 MiB payload, a small successor,
a temporary branch, four concurrent branches, an atomic main/tag/delete and a
direct notes publication. Each sequential success and the complete concurrent
burst have an offline snapshot. The CLI checked four generations of payload
bytes and the peeled tag. The separate interop scenario recovered native
Xet and historical LFS content using its documented content transfer.

These checks cover reachable Git state. A push later superseded by a deletion
or a force push has no permanent retention guarantee. The timed load test
checks final heads and reachable history after the run. ForgeMark starts
an orphan every 128 changes. The offline check reports superseded commits
separately. Only the crash drill samples each serial reply immediately.
Collaboration recovery still depends on the selected Cell durability mode.

**Provider limit.** A preliminary direct-path trial used a 120-character
branch suffix. RustFS rejected the 267-byte encoded head filename with
HTTP 400 InvalidArgument. Git returned failure. The final drill exercises
the direct path through `refs/notes/builds`. Long ref support on this
provider remains unresolved.

### Push latency and cost

For eight isolated sequential pushes in the final pair, the timer starts
before spawning Git. The counting proxy records the successful main head
PUT. Log delivery can lag the write. The direct CLI check independently
verifies the exact tip.

| Median or count | Before | After |
| --- | ---: | ---: |
| Git process exit | 143 ms | 467 ms |
| Head PUT observed | 1,280.5 ms | 462.5 ms |
| First standalone lookup current | 1/8 | 8/8 |

ForgeMark sent a new 1 KiB file per change, one branch per writer, for
12 seconds after 2 seconds of warmup. Cells below show pushes/s and p95
milliseconds. The first pair ran before → after, then the next two
reversed order. Controls use the same workload in separate windows.

| Pair | Writers | Before | After | Gitaly | Git fsync |
| --- | ---: | ---: | ---: | ---: | ---: |
| First | 1 | 12.67 / 214 | 3.67 / 508 | 2.33 / 816 | 7.92 / 170 |
| First | 4 | 22.75 / 437 | 7.08 / 866 | 5.58 / 1,489 | 20.42 / 372 |
| Second | 1 | 15.08 / 157 | 6.50 / 252 | — | — |
| Second | 4 | 24.33 / 344 | 7.58 / 1,487 | — | — |
| Third | 1 | 15.42 / 162 | 4.17 / 618 | 3.75 / 500 | 12.17 / 106 |
| Third | 4 | 21.42 / 444 | 6.58 / 1,343 | 5.17 / 1,484 | 46.08 / 109 |

The third pair's four-writer p99 was 1,721 ms before and 1,697 ms
after, versus 1,698 ms for Gitaly. The Git fsync control more than
doubled its rate between runs. These short, noisy trials do not establish
production parity. The original acknowledgment contract also performed
less synchronous work than the current one.

The separate three-node Bucket run reached 6.25 pushes/s at four writers
with 1,210 ms p95. Across warmup, load and tail it used 241 whole GETs,
160 ranges, 10 HEADs, 49 LISTs, 306 PUTs and no POSTs or DELETEs.
It moved 2,467,025 bytes in and 1,829,060 bytes out through the proxy.

The second pair's storage counts include warmup, retries, background work
and a two-second tail. The denominator is logged acceptances in that
window. Each matched a successful receive. Raw HTTP counts also include
authentication challenges and availability probes during restart.

| Build / writers | Accepted | GET / range / HEAD / LIST | PUT / POST / DELETE | Ref PUTs | PUTs per push | Bytes in / out |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Before / 1 | 203 | 308 / 0 / 9 / 29 | 266 / 0 / 0 | 12 | 1.31 | 5,718,365 / 97,718 |
| After / 1 | 80 | 186 / 0 / 6 / 27 | 274 / 0 / 0 | 80 | 3.43 | 2,158,097 / 102,653 |
| Before / 4 | 383 | 326 / 0 / 4 / 28 | 292 / 0 / 0 | 40 | 0.76 | 13,441,410 / 10,231,639 |
| After / 4 | 113 | 350 / 0 / 4 / 25 | 331 / 0 / 0 | 113 | 2.93 | 3,745,630 / 2,788,529 |

Ref locks held through installation prevent successive successful pushes
on one branch from sharing a later head write. Ten independent stock
pushes still used six installs, including two groups of three. At four
writers in the second pair, p95 wait for installation was 961 ms against
304 ms for the batch's origin work. These distributions have different
denominators. Investigate waiting behind earlier batches and slow disjoint
heads before raising concurrency. Keep atomic groups and borrowed bases
ordered. Do not restore early success to improve this number.

### Read amplification and throughput

The [origin probe](../../scripts/e2e/benchmark_git_origin.py) restarts the
server before each wave of 1, 4, 4 and 1 clients. Each wave does full,
repeat and depth-one clones of the same two-commit, 16 MiB repository.
All 30 clones per build checked the tip, shallow state and strict fsck.

| Depth-one total in final pair | Before | After |
| --- | ---: | ---: |
| Capsule bytes | 133,779,545 | 67,161,389 |
| Overlapping capsule bytes within a wave | 66,609,528 | 0 |
| Capsule whole GET / range GET | 2 / 21 | 1 / 5 |
| All GET / range / HEAD / LIST | 60 / 21 / 8 / 12 | 47 / 6 / 5 / 11 |
| All PUT / POST / DELETE | 30 / 0 / 0 | 21 / 0 / 0 |

Both builds read about 67.3 MB across first full clones and zero capsule
bytes on repeats in that pair. An earlier changed-build four-client wave
still overlapped 17,828,941 bytes. The proxy includes concurrent work.
Treat the final pair's 49.8% byte reduction as a fixture result.

Separate public HTTPS trials used three measured clone waves after warmup
and four incremental fetch waves. Rates divide successful operations by
the sum of their wave durations. Parentheses give client p95 in ms.
Warm clones can reuse completed packs. The growing-file tests isolate
early delivery and cancellation.

| Operation, four readers | Before | After | Gitaly | Git fsync |
| --- | ---: | ---: | ---: | ---: |
| Full clone | 3.43 (1,293) | 6.56 (905) | 3.45 (1,604) | 2.90 (1,747) |
| Depth one | 5.21 (1,468) | 5.05 (1,275) | 3.30 (1,406) | 2.48 (1,793) |
| Fetch | 51.16 (86) | 39.28 (147) | 23.73 (198) | 11.68 (412) |

## What changed

| Path | Change | Verification |
| --- | --- | --- |
| [Receive](../../server/src/git/receive/push_log/mod.rs) | Hold the ref locks until the worker confirms the exact sequence. Keep uncertain decisions recoverable. | [Held writes and lost owners](../../server/src/server/peer_e2e_tests/push_log.rs) |
| [Installation](../../server/src/git/receive/push_log/worker.rs) | Start immediately, gather independent appends during writes and publish one view per completed batch. | Count Cell appends, storage batches and confirmed waits separately. |
| [Shallow planning](../../crates/crab-read/src/upload_pack.rs) | Resolve known blob leaves through authenticated kind indexes. Read bodies for missing proof, explicit roots and size-dependent decisions. | [Count capsule reads](../../crates/crab-read/src/capsule_protocol/tests.rs) |
| [Large clones](../../server/src/git/clones.rs) | Eligible followers read the same growing file at independent offsets. A disconnect cancels the producer only when its last reader leaves. | [Read before completion, cancel and fail a shared build](../../server/src/git/clones_tests.rs) |

A Cell append authorizes an update. The installer finishes the capsule,
conditional ref heads and any group activation before the owner advances its
view. A writer that loses the reply can still have committed. An older
position can be missing when a newer disjoint one completes, so a maximum
sequence number would give false success. See the [publication order](../../server/DESIGN.md#log-branch-and-tag-pushes-in-the-cell).

## Reproduce

Use a private, disposable volume. The tools start isolated services with
temporary credentials. They need Git, OpenSSL 3, Caddy, RustFS, AWS CLI,
Python 3.11 or later, and both Crab binaries. Build the UI and the locked
Cargo development binaries in each checkout per the [build guide](../../server/README.md).
Run all trials with the same updated scripts. Set `before` and `after` to
directories containing `crab` and `crab-server`. Point `TMPDIR` at a short
path on the scratch volume for Unix sockets.

Build [ForgeMark](https://github.com/entireio/forgemark/tree/e5a1eb0d8f43fa429a5fb06a6603b9a437569a2a)
with `go build -o "$bin/forgemark" ./cmd/forgemark` from its module.
Set `bin` to an absolute directory on PATH. From the Crab root, set
`gitaly` to a disposable copy of [Gitaly](https://gitlab.com/gitlab-org/gitaly/-/tree/4c2f7a651c712783f4ce1f5cca452552ab3c131e).
The following commands build the test binaries with the local Git executable.

```sh
adapter="$PWD/scripts/e2e/gitaly_bench.go"
(
  cd "$gitaly" || exit 1
  mkdir -p _build/bin
  cp "$(xcrun --find git)" _build/bin/gitaly-git-system
  go build -mod=readonly -o ./_build/bin/ ./cmd/gitaly-hooks ./cmd/gitaly-gpg ./cmd/gitaly-ssh ./cmd/gitaly-lfs-smudge
  go build -mod=readonly -o "$bin/gitaly" ./cmd/gitaly
  go build -mod=readonly -o "$bin/gitaly-bench" "$adapter"
)
```

The [loopback adapter](../../scripts/e2e/gitaly_bench.go) serves one disposable
project. It calls Gitaly's SmartHTTP RPCs, including the upload-pack
sidechannel. GitLab authorization and pre/post-receive callbacks return
fixture responses. There is no Praefect, GitLab application or object-store
durability in this control. The Git control runs `git http-backend` with
`core.fsync=all`. Both use local disk. Crab performs its own policy checks
and writes RustFS through a counting proxy. Keep these test ports private.

Run from the Crab root. HTTP 200 can carry an error. Stock Git checks
process exit, ref IDs and integrity. ForgeMark measures push service time
and the harness checks final branch progress and a fresh mirror.

```sh
bench=scripts/e2e/benchmark_forgemark.py
run_levels() {
  python3 -B "$bench" "$@" --strategy branch --writers 1 4 --warmup 2 --seconds 12 --settle-seconds 2
  for depth in 1 0; do
    python3 -B "$bench" "$@" --strategy stock-clone --writers 1 4 --seed-files 128 \
      --seed-bytes 131072 --read-rounds 3 --clone-depth "$depth" --public-reads
  done
  python3 -B "$bench" "$@" --strategy fetch --writers 1 4 --read-rounds 4 --public-reads
}
run_levels --targets git-fsync gitaly
for binaries in "$before" "$after"; do
  run_levels --targets crab --node-workers 2 --durability bucket --bin "$binaries"
done
python3 -B "$bench" --targets crab --node-workers 2 --bin "$after" --strategy stock \
  --writers 1 4 4 1 --settle-seconds 2 --verify-offline
python3 -B "$bench" --targets crab --node-workers 2 --bin "$after" --strategy branch \
  --writers 1 4 --warmup 2 --seconds 12 --settle-seconds 2 --verify-offline
python3 -B "$bench" --targets crab --nodes 3 --node-workers 2 --durability bucket --bin "$after" \
  --strategy branch --writers 4 --warmup 2 --seconds 12 --settle-seconds 2 --verify-offline
python3 -B scripts/e2e/benchmark_git_origin.py --push-rounds 8 --bin "$before"
python3 -B scripts/e2e/benchmark_git_origin.py --push-rounds 8 --bin "$after" --require-published
python3 -B scripts/e2e/qualify_git_bucket_recovery.py --bin "$after" --durability bucket
python3 -B scripts/e2e/qualify_git_bucket_recovery.py --bin "$after" --durability fleet --keep-disks
python3 -B scripts/e2e/run_serverless_git_rustfs.py "$after/crab" "$after/crab-server" --interop
```

The [three-node drill](../../scripts/e2e/qualify_git_bucket_recovery.py)
kills every Crab Server after each sequential push and after one four-client
burst. It waits for process exit, sets aside Bucket disks, then uses a fresh
CLI home for a direct clone, strict fsck, exact refs and historical payloads
before a server restarts. Fleet retains its disks for managed recovery.
The [Quorum runner](../../server/docs/quorum.md) can exercise a separate
three-voter deployment with `--ack installation --cli "$after/crab"`.

### Regression checks

The focused runs passed 115 server tests, 299 reader tests, all 268
`crab-remote-git` tests, the CLI shallow-planning test and 47 Python tests.
The server tests overflowed the default worker stack on this Mac. Use
the 8 MiB stack from [Rust CI](../../.github/workflows/rust.yml).
Run from the Crab root after building the embedded UI.

```sh
RUST_MIN_STACK=8388608 cargo nextest run -p crab-server --lib --locked -j 2 \
  -E 'test(git::clones::tests) | test(git::receive::push_log::) | test(peer_e2e_tests::push_log::) | test(logged_pushes::)'
RUST_MIN_STACK=8388608 cargo nextest run -p crab-server --lib --locked -j 1 \
  -E 'test(native_receive_replays_an_identical_wire_request_from_its_receipt) | test(receive_faults_preserve_exact_commit_outcomes_and_repair_on_restart)'
cargo nextest run --locked -p crab-read -p crab-remote-git
cargo nextest run --locked -p crab-cli -E 'test(capsule_shallow_planning_does_not_inflate_proven_blob_leaves)'
(cd scripts/e2e && python3 -B -m unittest test_benchmark_forgemark)
(cd scripts/e2e/quorum && python3 -B -m unittest test_server)
```
