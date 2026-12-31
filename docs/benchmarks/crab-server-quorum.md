# Crab Server Git pushes on Colima

**Keep Quorum experimental.** Compare modes within the same release binary.
The [ref benchmark](quorum-ref-rustfs.md) isolates a different workload.

## Release results

The provisional target for each pair was at least 80% of Fleet throughput
and at most 1.25 times Fleet p95. Times are nearest-rank milliseconds.
Groups count successful Repository log appends. A group can contain several
pushes. The largest group counts accepted pushes, independent of installation
batching.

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

## Reproduce the test

Follow the [Colima procedure](../../server/docs/quorum.md#three-containers-in-colima)
from the workspace root. The measured build included the publication wait
from [PR #1201](https://github.com/crabbuild/crab/pull/1201). Use
`--ack installation` with that behavior. This branch alone uses `--ack log`.
The rebased code also uses a newer Cellule revision and adds Billing and
Agent Cells. These measurements predate the rebase.

Use `--writers 12 --rounds 8` for 96 pushes,
`--writers 12 --rounds 32` for 384 and `--writers 4 --rounds 4` for 16.
Use a fresh directory for every trial. Keep logs and private keys local.

- Linux arm64, Rust 1.97.1, Cellule `f104f938`,
  `cargo build --release --locked -p crab-server -j4`. The frozen server
  binary had SHA-256
  `abdd03f45791206ef5936a77292e1a4f9be8d5c7a3b924873f744dd0fa0a3edb`.
  Later worktree edits were outside the measurement.
- One Colima VM with eight CPUs and 16 GiB RAM. Each of three servers had
  two CPUs, 4 GiB RAM without swap and a separate 20 GiB ext4 filesystem.
  RustFS 1.0.0 ran in a fourth container. Git ran on the shared Mac under
  memory pressure. The servers shared a kernel, network and physical storage.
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

## Why pushes slowed down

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

## Why recovery stalled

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

## Restart regression and fix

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

## Recovery evidence

All three 96-push Quorum trials and the 384-push trial passed the full
drill. Both survivors advertised every head 13.74–14.91 seconds after
owner loss. A single new push on the majority was visible through the
other survivor. The lone voter refused Git discovery with HTTP 503.
Restarting on retained disks recovered all heads, excluded the rejected
branch, and returned the exact 192 KiB failover blob in a fresh clone
that passed `git fsck --full`. Reusing a voter identity on a blank disk
failed as required. Only Bucket was restored on three empty disks.

**Resume qualification with a fresh release build.** The rebuild with the
readiness and entry-size fixes was stopped before completion. Focused
checks exercised the two fixes in isolation. Rerun the four-writer restart
drill first, then repeat the paired workloads above with both modes
on the new binary. Require a successful exit and final recovery JSON in
addition to `traffic.json`.

The second build’s acknowledgement waits for installation, so owner loss after the
timed workload does not guarantee a pending page. The large reply probe
isolates transport. Still test a crash with a known uninstalled backlog,
an in-flight minority write, policy revocation under delay, replacement,
archive restore and independent hosts before production. See the
[release blockers](../../server/docs/quorum.md#release-blockers).
