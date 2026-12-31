# Crab Server Git pushes on Colima

**Keep Quorum experimental.** Compare modes within the same release binary.
The [ref benchmark](quorum-ref-rustfs.md) isolates a different workload.

## Release results

On December 31, 2026, **all 21 trials passed the correctness checks**.
Quorum met both performance targets in the four-writer trial. At 12 writers
it missed the latency target in all six comparisons with Fleet.

The [run data](crab-server-e6b0c19.json) covers one Linux arm64 release
binary matching `e6b0c1953e1` ([#1224](https://github.com/crabbuild/crab/pull/1224)).
Git success followed a durable log append. The runner waited for installation
at the origin **after** timing each batch.

| Writers | Pushes | Mode | Pushes/s | p50 ms | p95 ms | p99 ms |
| ---: | ---: | --- | ---: | ---: | ---: | ---: |
| 4 | 16 | Bucket | 71.57 | 53.27 | 59.89 | 59.89 |
| 4 | 16 | Fleet | 59.42 | 58.42 | 98.85 | 98.85 |
| 4 | 16 | Quorum | 59.02 | 61.41 | 80.99 | 80.99 |
| 12 | 96 | Bucket | 120.33 | 95.83 | 115.11 | 125.50 |
| 12 | 96 | Fleet | 103.40 | 105.98 | 186.40 | 202.84 |
| 12 | 96 | Quorum | 69.76 | 148.32 | 264.32 | 290.48 |
| 12 | 384 | Bucket | 68.33 | 169.18 | 258.76 | 295.63 |
| 12 | 384 | Fleet | 69.19 | 165.43 | 253.96 | 308.28 |
| 12 | 384 | Quorum | 56.82 | 186.53 | 362.72 | 714.22 |

Each mode ran once at 16 pushes and three times at each larger size.
Each cell shows the median of the run rates or of the per-run nearest-rank
percentiles. For each matched repetition, Quorum must reach at least 80%
of Fleet throughput and at most 1.25 times Fleet p95. At 384 pushes the
ratio of median rates reached 82.1%, but only one pair met the throughput
target and none met both targets.

### Append queueing

At 384 pushes, median sender queue p95 was 57.93 ms for Quorum, 6.86 ms
for Fleet and 5.13 ms for Bucket. Median append command p95 was 70.86,
64.89 and 77.53 ms respectively. These timings cover the sender of each
committed group. A group can accept several pushes.

The longest gaps between successful Quorum group appends in the first two
long runs were 644 and 591 ms. All nine grant expirations fell in those
gaps. The third run had no expirations and the highest push p95 (413 ms).
Trace waiting time and Cell command execution alongside installation before
attributing the pauses to a specific cause.

### Recovery checks

All 4,368 timed pushes reached the log and installed at the origin, with
zero direct uploads. All three endpoints advertised the expected tips.

- Bucket recovered the initial branch, tag and blob from RustFS alone in
  all seven trials after all three servers lost their local state. Fleet
  and Quorum restarted on retained disks.
- All seven Quorum drills passed, including the four-writer restart that
  failed in the earlier build. After owner loss, the median time to verify
  every head on both survivors was 13.92 seconds.
- A majority accepted a new push. The lone voter returned HTTP 503 during
  Git discovery. Restart recovered the exact heads and 192 KiB blob,
  passed `git fsck --full` and excluded the rejected branch. A voter with
  a blank disk refused to start under its old identity.

Owner loss followed installation drain. Before production, test owner loss
with a known backlog, a minority write already in flight, policy revocation
under delay, disk replacement, archive restore and independent hosts.
See the [release blockers](../../server/docs/quorum.md#release-blockers).

## Reproduce the test

Follow the [Colima procedure](../../server/docs/quorum.md#three-containers-in-colima)
from the workspace root at `e6b0c1953e1`. Use Rust 1.97.1, Cellule
`95b8b82e` and `cargo build --release --locked -p crab-server -j1`.
The run data records the binary digest, build provenance and trial order.

Use `--ack log` with each of `--mode bucket`, `--mode fleet` and
`--mode quorum`. Run `--writers 4 --rounds 4` once per mode, then
`--writers 12 --rounds 8` and `--writers 12 --rounds 32` three times each.
Use a fresh directory per trial. Require a successful exit and final
recovery JSON in addition to `traffic.json`. Keep logs and private keys local.

- One Colima VM with eight CPUs and 16 GiB RAM. Each of three servers had
  two CPUs, 4 GiB RAM without swap and a separate 20 GiB ext4 filesystem.
  RustFS 1.0.0 ran in a fourth container. Git 2.50.1 ran on the Mac.
  The servers shared a kernel, network and physical storage.
- The [runner](../../scripts/e2e/quorum/server.py) creates a live organization
  and repository with authentication disabled. It pushes a 4 KiB random blob,
  branch and tag, then kills all servers. Bucket starts on empty disks.
  Fleet and Quorum retain their disks. A fresh clone must match both tips and
  bytes, pass `git fsck --full` and accept another push before timing starts.
- [Stock Git clients](../../scripts/e2e/quorum/traffic.py) push precomputed
  commits sharing one tree to distinct branches through all three endpoints.
  Timing includes process startup, discovery, upload and acknowledgement.
  All endpoints must advertise exactly the expected timed tips. Verification,
  restarts and failure drills are outside the timer. This measures small
  independent pushes. It does not characterize large packs or hot refs.

## Earlier release with installation acknowledgement

This earlier build included the publication wait from
[PR #1201](https://github.com/crabbuild/crab/pull/1201). It used
`--ack installation` and Cellule `f104f938` on a Mac under memory pressure.
The Linux arm64 build used Rust 1.97.1 and
`cargo build --release --locked -p crab-server -j4`. Its SHA-256 was
`abdd03f45791206ef5936a77292e1a4f9be8d5c7a3b924873f744dd0fa0a3edb`.
Compare modes within each build because the acknowledgement point changed.

Two of three 96-push pairs met both targets. The 384-push and 16-push
pairs missed both. At 12 writers over 96 pushes the median of three run
rates was 55.31 pushes/s for Quorum and 63.45 for Fleet. The median of
run p95s was 285.07 ms and 311.98 ms respectively. These are separate
summaries, not pooled percentiles.

| Mode and run | Pushes | Pushes/s | p50 | p95 | p99 | Groups | Largest |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Quorum 1 | 96 | 53.90 | 199.91 | 408.18 | 463.63 | 39 | 6 |
| Fleet 1 | 96 | 63.45 | 169.89 | 311.98 | 341.74 | 80 | 8 |
| Fleet 2 | 96 | 65.30 | 164.70 | 236.37 | 289.86 | 93 | 3 |
| Quorum 2 | 96 | 62.38 | 185.52 | 244.13 | 297.87 | 42 | 8 |
| Quorum 3 | 96 | 55.31 | 201.21 | 285.07 | 290.55 | 30 | 8 |
| Fleet 3 | 96 | 50.78 | 223.07 | 339.36 | 394.41 | 78 | 8 |
| Bucket | 96 | 60.23 | 190.52 | 259.14 | 291.45 | 79 | 8 |
| Fleet, four writers | 16 | 33.60 | 106.02 | 147.42 | 147.42 | 16 | 1 |
| Quorum, four writers | 16 | 23.86 | 116.43 | 260.83 | 260.83 | 14 | 3 |
| Quorum, long | 384 | 27.87 | 337.64 | 1027.50 | 1668.96 | 160 | 10 |
| Fleet, long | 384 | 37.62 | 291.14 | 577.37 | 850.92 | 354 | 8 |

The four-writer Quorum trial failed during the later restart drill. Both
upper percentiles select its slowest push. On the long run Quorum sender
queue p95 was 101.77 ms against 4.63 ms for Fleet. Command p95 was
151.76 vs 103.22 ms, and installation wait p95 was 114.35 vs 148.16 ms.
The queue and command samples cover groups, installation covers pushes.
Do not add their percentiles. Investigate queueing and grant age on a
quieter host before claiming sustained parity.

### Why pushes slowed down

The original development build managed 0.73 pushes/s with 23,233.83 ms p95
at 12 writers. Fleet reached 51.69 pushes/s with 384.84 ms p95 and Bucket
53.54 pushes/s with 326.44 ms p95. Only five of 96 Quorum pushes used the
log. There were 42 grant expirations and 91 direct uploads. A repeat stopped
on a Git error with 51 expirations and forwarding 503s. At four writers
Quorum managed 1.70 pushes/s with 6,029.78 ms p95 against Fleet at 32.31
and 140.34 ms. These development results cannot establish a release speedup.

An expiry reported in the append queue can begin **before enqueue**. Traced
organization policy reads took 0.7–1.34 s under load. The [grant](../../server/src/cells/repository/git_log/authority.rs)
lasts 500 ms and needs more than 100 ms left to start a group. Repeated
losses send traffic to direct publication, which holds back the log.

1. The [sender](../../server/src/git/receive/push_log/appends.rs)
   keeps one Quorum append in flight per session. Waiting pushes can share
   the next replicated command. Fleet and Bucket keep four slots. Every push
   retains its own authority, ref ordering and owner checks.
2. In an intermediate release with grouping, all 96 Quorum pushes logged
   without expirations, yet throughput was 20.94 pushes/s against Fleet's
   72.52. A separate trace showed similar median append times (21.3 vs
   20.0 ms), but Catalog view reads took 36.9 vs 2.0 ms and organization
   policy reads 20.1 vs 1.3 ms. Native fetch serialized those reads as commands.
3. The second release uses [Cellule linearizable queries](../../server/src/cells/quorum/queries.rs)
   for Catalog views, organization rules and tenant bindings, reusing the
   application checks. Established names reuse immutable history identities.
   The [client](../../server/src/cells/client.rs) can combine
   identical waiting requests before dispatch. Owner proofs still cross the
   durable gate. No extension to the grant or new object-store polling is
   needed. SDK archive and lease I/O was not metered.

The first release acknowledged a durable log append. The second
build also waits for the contiguous installed prefix in all modes.
The installer starts promptly instead of accumulating a one-second backlog.
Several things changed together, so these trials cannot attribute the
improvement to a single optimization.

### Why recovery stalled

Both first-build Quorum trials verified 96 tips before owner loss,
then failed to recover within the discovery retry window. The Repository
[Load command](../../server/src/cells/repository/git_log/mod.rs)
(operation 519) returned HTTP 500 with `Refused(Overloaded)`. A pending
page could exceed Cellule's default 64 KiB command result. Increasing only
the result budget left remote fetches subject to the 128 KiB peer response
limit. A 520,000-byte probe passed locally and failed remotely until the
[transport](../../server/src/cells/quorum/limits.rs) changed.

Crab bounds both entry admission and recovery pages against the 1 MiB
command limit and reserves 32 KiB for framing. A page stops before the
first entry that will not fit. An unreadable first entry fails closed.
The peer lane allows 6 MiB requests and 2 MiB replies with aggregate limits.
The [HTTP forwarder](../../server/src/server/http/owner.rs)
can refresh ownership and resend a bounded Git request once after a definite
pre-handler refusal or connection failure. Ambiguous writes cannot be replayed.

### Restart regression and fix

All timed pushes were logged and installed. The long Quorum run needed
eight grant retries. The 16-push run failed after minority refusal. All
three servers exited with `Catalog(Cell(Runtime { source: Failed(Runtime(NotReady)) }))`
before reopening the repository. That trial establishes no recovery result.

Cellule can refuse read admission while a retained voter establishes its
first read barrier. The follow-up patch retries only a typed `NotReady` for
history resolution and read-only queries, with backoff from 25 to 500 ms
inside one deadline. It also counts the widest sequence number and JSON
framing before admitting a large log entry. Omitting those bytes could
admit an entry just over the usable recovery budget.

### Recovery evidence

All three 96-push Quorum trials and the 384-push trial passed the full
drill. Both survivors advertised every head 13.74–14.91 seconds after
owner loss. A single new push on the majority was visible through the
other survivor. The lone voter refused Git discovery with HTTP 503.
Restarting on retained disks recovered all heads, excluded the rejected
branch, and returned the exact 192 KiB failover blob in a fresh clone
that passed `git fsck --full`. Reusing a voter identity on a blank disk
failed as required. Only Bucket was restored on three empty disks.
