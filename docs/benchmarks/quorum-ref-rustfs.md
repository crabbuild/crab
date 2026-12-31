# Fleet and Quorum for repository ref updates

This experiment runs [one repository cell](../../scripts/e2e/quorum/ref_cell.rs)
on Cellule 0.5.0 at the [Crab workspace pin](../../Cargo.toml).
It isolates ref admission and receipts. It omits Git transport, pack storage,
authorization, owner fencing, publication and other Crab cells. Its rates
count synthetic ref updates. See the separate [Crab Server qualification guide](../../server/docs/quorum.md) for native Git traffic.

## What survives

| Mode | When the runtime can acknowledge | Recovery dependency |
| --- | --- | --- |
| Fleet | All installed followers confirm, or the bucket proof completes | The owner lease can require follower logs after a crash |
| Quorum | Two of three voters persist the Raft entry | Two voters must be available for new commits |
| Bucket | The bucket proof completes | A complete bucket includes the cell log and unpublished state |

Cellule documents the [Fleet output gate](https://github.com/crabbuild/cellar/blob/f104f93858d2877ca4ff40c5dee4701af2e67c56/docs/design/fleet-durability.md)
and [Raft replication](https://github.com/crabbuild/cellar/blob/f104f93858d2877ca4ff40c5dee4701af2e67c56/docs/design/multi-raft/README.md).
Quorum permits the archive to lag. A separate Raft policy can require both a
quorum and an object-store proof. Neither this benchmark nor a successful
leader replacement proves recovery after losing all disks.

## Measurements

**Keep grouping pushes when evaluating Quorum.** With one outstanding
request, Quorum handled 27–29 individual updates/s. Adding independent
writers to the same cell increased queueing. At 16 writers Fleet handled
112–131 updates/s and Quorum handled 22–25. Preassembling 16 independent
updates into each transaction reversed the ordering in both pairs of trials.
Quorum handled 560–602 updates/s at 37 ms p95 per group. Fleet handled
333–377 at 70–74 ms p95 per group.

All 5,640 timed updates succeeded without client retries. Latencies cover
one call. The 30 calls in each grouped sample make its p99 the observed
maximum. Run order and shared hardware limit comparisons between short
samples.

| Run | Mode | Writers | Refs/call | Refs/s | p50 ms | p95 ms | p99 ms | Retries |
| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | Quorum | 1 | 1 | 26.75 | 29.84 | 95.74 | 157.04 | 0 |
| 2 | Fleet | 1 | 1 | 17.64 | 38.76 | 78.21 | 958.99 | 0 |
| 3 | Fleet | 1 | 1 | 24.97 | 36.70 | 64.40 | 100.21 | 0 |
| 4 | Quorum | 1 | 1 | 28.77 | 26.79 | 52.24 | 153.90 | 0 |
| 1 | Quorum | 4 | 1 | 28.07 | 124.46 | 273.91 | 484.28 | 0 |
| 2 | Fleet | 4 | 1 | 40.69 | 90.20 | 151.89 | 171.17 | 0 |
| 3 | Fleet | 4 | 1 | 41.83 | 88.68 | 143.11 | 172.17 | 0 |
| 4 | Quorum | 4 | 1 | 26.83 | 138.93 | 234.76 | 266.44 | 0 |
| 1 | Quorum | 16 | 1 | 24.77 | 611.52 | 1204.30 | 1843.05 | 0 |
| 2 | Fleet | 16 | 1 | 130.93 | 112.85 | 159.90 | 381.98 | 0 |
| 3 | Fleet | 16 | 1 | 111.55 | 117.79 | 207.49 | 846.20 | 0 |
| 4 | Quorum | 16 | 1 | 21.58 | 616.15 | 1844.54 | 2667.93 | 0 |
| 1 | Quorum | 1 | 16 | 601.72 | 23.91 | 36.93 | 39.07 | 0 |
| 2 | Fleet | 1 | 16 | 332.99 | 41.67 | 73.98 | 117.52 | 0 |
| 3 | Fleet | 1 | 16 | 376.72 | 38.83 | 70.48 | 90.20 | 0 |
| 4 | Quorum | 1 | 16 | 559.92 | 30.23 | 36.79 | 37.85 | 0 |

### Crash results

Both survivors served all measured tips and final receipts in every run,
then accepted and served a new update. The first verified read after
process exit took 3.355 and 2.630 seconds for Quorum and 3.812 and 4.511
seconds for Fleet. These times include polling. Quorum also waits for
both survivors to report a live leader. They measure client recovery under
this procedure. Election duration was not measured separately.

After a second voter exited in each Quorum run, the remaining process
answered the readiness probe but gave no successful write response.
A timeout alone cannot prove that a command will never commit. Preserve
the operation ID across retries.

## What the test exercises

Three processes on one shared M2 Max Mac use separate data directories, loopback
listeners and a fresh RustFS 1.0.0 bucket per trial. The Fleet host uses
ordered streams, an eight-append window and a 4,096-page checkpoint limit.
The Raft host provisions one group with three voters. Both use two worker
threads per host and the same application. Other work on the Mac can
affect latency. Repeat on separate disks and networks before sizing a fleet.

1. Exercise replay after a newer update, a conflicting receipt ID, a stale
   old tip and a valid update in one group. Verify both branches and the
   missing receipt for the stale update through each node.
2. Warm up with 29 more writes. Rotate requests across all three nodes,
   using a fresh HTTP connection per request and one outstanding call per
   writer. Each accepted update stores a synthetic 40-digit tip and its
   receipt with a 768-byte payload in the same synchronous storage transaction.
3. Send 150, 300 and 480 updates at one, four and sixteen writers. Then send
   30 preassembled groups of 16 updates from one writer. Each mode runs
   twice in reverse order. Count all accepted updates per elapsed second.
   Latency uses nearest-rank percentiles of client request times. Group
   latency excludes the time a real push would wait for its peers.
4. Read every final branch tip and corresponding last receipt through each
   endpoint. Stop the current leader or the sole Fleet node marked
   `may_have_fleet_acks`. The marker proves exposure to follower
   acknowledgements, but it does not identify which proof won each race.
5. Require both survivors to serve all 37 measured tips and last receipts.
   Write through one survivor and read through the other. For Quorum,
   stop a second voter and check that the last process remains reachable
   without acknowledging the next update.

### Interrupted trials

A preliminary run with 16 concurrent writers stopped on three ambiguous
dispatch deadlines. The client could not tell whether those writes had
committed. The measured runs allow one retry with identical IDs and data
after a timeout, transport failure or HTTP error. The whole group must
return either new successes or matching receipts. Retry time counts toward
latency and throughput. Stale or conflicting outcomes fail the run.

### Group size limit

The first group of 16 with 1 KiB per receipt exceeded the
[fixture’s 16 KiB input limit](https://github.com/crabbuild/cellar/blob/f104f93858d2877ca4ff40c5dee4701af2e67c56/tools/perf/primitive_raft.rs#L219).
It returned HTTP 500 with `Overloaded`. The measurements above use 768 bytes
for every update in both modes. The largest group body was 14,960 bytes.
Crab allows up to 32 pushes and 2 MiB of leaf text per group. Size admission
against the encoded command and its resulting page changes before reusing
that limit with Raft.

## Git recovery drill

The [Git drill](../../scripts/e2e/quorum/qualify_git.py) uses stock Git
and a local pre-receive hook. The [test cell](../../scripts/e2e/quorum/git.rs)
loads Crab's [repository schema](../../server/src/cells/schema.sql)
and uses the same [grant checks](../../server/src/cells/repository/git_log/authority.rs)
as the server. Its buffered fetch command stores a small Git pack, a receipt
and the ref changes together. This is a single-repository fixture with
an 8 KiB inline pack limit. It bypasses Crab's HTTP listener, identity
provider, publication worker and pack storage.

1. Submit a branch and annotated tag with `git push --atomic`. Stop the
   elected leader after Git reports success.
2. Check receipt replay through a survivor. Reject conflicting reuse of the
   receipt, an old owner, a grant from another process and a stale tag
   comparison. Verify that the rejected group left the branch untouched.
3. Push another commit. Kill both survivors immediately after acknowledgement.
   Rotate the three process generations and reopen each original voter disk
   with `LogOpenMode::Resume`. Never bootstrap a new history on this path.
4. Fetch both receipts through all three frontends. Rebuild a new bare
   repository from the receipts alone. Check both refs, run `git fsck --strict`,
   clone without local optimizations and compare the exact branch and tag bytes.
5. Push through the restarted cluster. Stop the followers, require the next
   push to fail and verify that the reachable receiver's refs did not advance.

The [SDK assigns the routing epoch](https://github.com/crabbuild/cellar/blob/f104f93858d2877ca4ff40c5dee4701af2e67c56/crates/cellule/application/consensus/native_cell.rs#L792-L797)
to `CellIdentity.epoch`. A leader replacement left that value unchanged in the
drill. [Crab retires sessions by epoch order](../../server/src/git/receive/push_log/mod.rs).
The fixture therefore persists a separate increasing owner epoch when
a new activation opens the repository. The process check alone cannot
distinguish two activations in the same process.

### Local qualification result

The three-process run passed all five steps. The owner epoch advanced from
1 to 2 after leader loss and to 3 after all processes restarted. The routing
epoch stayed at 1 across leader loss. The last voter still answered HTTP
readiness while Git refused a new push. The server must check majority
availability separately from process health.

The host used the pinned SDK release library and Rust 1.100.1 with
optimization level 1. Its SHA-256 was
`42af00cea1f9e32ed5268f34abd13b6e619b0f725e84e1f7a9573b03dace5ef3`.
This qualifies a retained-disk restart on one machine. The test did not
replace a disk, restore a lost majority from the archive, or exercise
independent failure zones.

## Reproduce

Use Python 3, Git, tar, Docker, the AWS CLI and the Cellule build toolchain.
Run from the Crab root. Set `CELLULE` to a local Cellule repository
containing the revision in [prepare.py](../../scripts/e2e/quorum/prepare.py).
The script exports that revision into a new directory and adapts its
performance hosts for loopback. The source checkout stays untouched.
The runner uses temporary credentials and a local disposable container.
Use an isolated test host because the TLS certificates are public fixtures.

```sh
work=$(mktemp -d "$HOME/Workspace/CrabBuild/ref-durability.XXXXXXXX")
export TMPDIR="$work"
bench=scripts/e2e/quorum
python3 "$bench/prepare.py" "$CELLULE" "$work/lab"
(cd "$work/lab" && cargo build --locked --profile lab -p cellule --bin cellule-perf-raft)
python3 "$bench/compare.py" "$work/lab" "$work/results"
python3 "$bench/qualify_git.py" "$work/lab" "$work/git"
```

Use `--quick` for three requests per writer and one trial per mode. The
[runner](../../scripts/e2e/quorum/compare.py) prints rates and failure checks.
Each trial directory retains node logs, disks and sorted request times in
`<writers>x<group size>.json`. The bucket disappears when the trial ends.

The original throughput benchmark predates the Git drill. Its binary used `rustc 1.100.1` with optimization level 2 and 16
codegen units, linked directly against the cached release build of the pinned
Cellule SDK. Its SHA-256 was
`5891396b7f3acf476f7e9f2316d252fa8532767415e191bb404c3a9922c7c6ec`.
The normal Cargo lab profile above can produce different timings. Use
`--binary` to select an already built host.

## Release gates for Crab Server Quorum

1. Exercise the [native voter runtime](../../server/src/cells/quorum/mod.rs)
   with dynamically created names and retained disks. Keep existing deployments
   on their current authority until a fenced migration verifies the destination.
2. Bind the [push session and authorization deadline](../../server/src/cells/repository/git_log/mod.rs)
   to the active authority. A deadline measured since one process started
   cannot be compared on another process. Test a leader change while the old
   session has an in-flight write and reject stale publication.
3. Preserve [grouped admission](../../server/src/git/receive/push_log/appends.rs),
   individual retry outcomes and the unpublished ref overlay. Measure
   group fill, queue time and commit time separately using real Git pushes.
4. Test an acknowledged push during leader loss, disk replacement and
   archive recovery. Verify branch and tag tips, clone bytes and strict
   Git integrity. Keep bucket durability when every server disk is disposable.
