# Where hosted Git and Crab commands spend time

Crab Server on local RustFS · 2026-12-19 · checkout `171428026b8`

**Start with push publication.** A one-byte edit sent under 1 KiB of HTTP
request bodies, yet a push spanned dozens of object-store writes. The
largest bandwidth opportunity is different. Crab's chunked upload saves
client bytes but still publishes a complete LFS object.

This investigation predates paired pin validation and push negotiation.
See the [push comparison](hosted-push.md) for those results.

[Measurements](hosted-transfers.json) · [Reproduction script](../../scripts/e2e/benchmark_hosted_transfers.py) · [Server architecture](../architecture/crab-server-git-performance.md)

## What the measurements mean

These are short diagnostic runs on a shared 32 GiB Apple M2 Max running
other builds and using swap. The clients and server used existing
Cargo dev binaries, Git 2.50.1 and Git LFS 3.8.1. The checkout identifies
the source reviewed. Binary provenance was not independently verified.
One isolated owner served a private repository behind Caddy over HTTPS.
A second Caddy proxy counted
calls to a local RustFS bucket. No production data or cloud endpoints were
used. No Enroute server was timed.

Each round changes one byte in a tree with 500 unchanged 8 KiB blobs.
Pushes alternate between clients. Separate readers fetch or pull the same
tip in alternating order, then four more fetch concurrently. Each tool
also fetches again with its tracking ref up to date. Client time includes
process launch, credential exchange, TLS, Git and local disk work.
The table shows medians. Six rounds cannot estimate p99.

### Results

| Command | Samples per run | A, ms | B, ms | Storage requests A / B |
| --- | ---: | ---: | ---: | ---: |
| Git push | 3 | 7,677 | 13,382 | 178 / 179 |
| Crab push | 3 | 7,620 | 16,160 | 183 / 203 |
| Git fetch, changed | 6 | 1,425 | 1,505 | 51.5 / 57 |
| Crab fetch, changed | 6 | 692 | 1,257 | 49.5 / 47 |
| Git pull | 6 | 443 | 1,307 | 35.5 / 46 |
| Crab pull | 6 | 769 | 1,451 | 49 / 71 |
| Git fetch, unchanged | 6 | 144 | 190 | 14 / 16.5 |
| Crab fetch, unchanged | 6 | 248 | 382 | 19.5 / 19 |
| Git clone | 4 | 1,018 | 1,681 | 55 / 40.5 |

Both tools use Git over HTTPS. The large timing swing between runs,
first-reader work after each push and different local checkouts preclude
ranking the clients by speed. In particular, the pull and fetch rows are
independent observations. Subtracting them cannot measure merge cost.

- Four simultaneous changed Git fetches completed at **3.81 and 2.32
  commands/s** across six bursts each, excluding pauses. Eight simultaneous
  unchanged fetches finished in 224 and 307 ms with 112 storage calls each.
- Four concurrent clones received 16.47 MB combined in 1.09 and 2.98 s
  (15.1 and 5.5 MB/s). Origin responses totaled 16.50 and 16.52 MB,
  close to four copies. For four identical authorized clones of a pack
  of size P, target one P of origin payload plus metadata. At 1 GiB
  that would save about 3 GiB per burst. Client traffic remains 4P.
- In the mixed burst, six readers finished in 0.73–2.88 s across both
  runs. The two writers took 13.78 and 18.25 s in A, 32.96 and 17.84 s
  in B. Each burst sent 8.24 MB upstream despite tiny edits.

### Why push costs so much

The [receive path](../../../crates/crab-server/src/git/receive/publish.rs)
recovers pending work, takes sorted leases, validates the incoming pack
and uploads immutable data. A local queue serializes the final checks and
publication on the loaded repository. Preparation can overlap for distinct
refs. An eight-client burst exercised separate branches. A competing
write to the same ref has different conflict semantics.

The [publication fence](../../../crates/crab-server/src/git/receive/fence.rs)
records pins in both garbage collection domains before the Repository
Cell decides. After materialization, the server records completion,
retires pins and records their retirement. Recovery depends on that order.
An HTTP success status alone cannot prove a Git push succeeded. The
fixture verifies the reported tips from a separate checkout.

Six one-byte pushes per run sent 406–707 bytes each. Median time inside
`git-receive-pack` was 96.5% and 97.5% of command time. Storage PUTs
overlapped 92.7% and 90.6%. Individual pushes took 3.63–19.96 s and
spanned 142–235 storage calls. These include background traffic.

| Run | GET | Range GET | HEAD | LIST | PUT | POST | DELETE | Total |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| A | 522 | 33 | 65 | 122 | 334 | 12 | 0 | 1,088 |
| B | 548 | 33 | 70 | 139 | 353 | 12 | 0 | 1,155 |

Average origin traffic per push window was 146 KB sent and 142 KB
received in A, 132 KB sent and 144 KB received in B. A first budget is
to remove at least one clock PUT/HEAD pair per tiny push, with no extra
idle work or retained data. At 10,000 pushes that saves 20,000 calls.
Measure actual latency separately since independent calls can overlap.

Run B added PUT categories. Of 353 PUTs, 107 went to Cellar paths,
93 to GC fences, 78 to locks, 51 to v2, 12 to publication pins and
12 to transfer admission. **Each push window included nine GC clock
PUTs and nine corresponding HEADs.** The [backend time probe](../../../crates/crab-coordination/src/push_lock.rs)
writes an empty object and reads its modification time. Trace these first.
[Acquisition](../../../crates/crab-coordination/src/gc_fence/writer.rs)
already shares time samples. The original [pinning path](../../../crates/crab-coordination/src/gc_fence/publication_pin.rs)
renewed each domain to rule out expiry during the write. Preserve the
global pin before the repository pin so recovery can discover both.
The [lease scope](../../../crates/crab-remote/src/publication.rs)
uses ordinary release for all outcomes. Its cheaper post-commit cleanup
requires proof that every upload is durably rooted. A Git rejection
can still return a successful HTTP response.

### Why an older branch can send the entire repository

Two clients branched from the same commit. The writer then advanced the
only advertised branch, `main`. Each client added a different five-byte
file. One pushed immediately and the other fetched before pushing.

| When the second client fetched | Stale push sent | Fetch received | Refreshed push sent |
| --- | ---: | ---: | ---: |
| Before either push (`branch-skew`) | 4,115,348 B | 13,479 B | 451 B |
| After the first push (`late-refresh`) | 4,115,347 B | 4,129,988 B | 453 B |

The early fetch saw only the main update. The late fetch also saw the
new branch. The benchmark reproduces the early variant. The exploratory
late run moved the same refresh between the two pushes. The pushes ran
in fixed order, with a second remote branch visible at the second push.
These measurements isolate a bandwidth risk. They do not establish a
speedup. In the early run, the refreshed push alone took 19.39 s versus
10.30 s for the stale push.

[Git send-pack](https://github.com/git/git/blob/v2.50.1/send-pack.c#L42-L53)
can exclude history behind advertised tips it has locally. If it has
none, even a tiny branch can carry the entire initial pack. A refresh
can also be expensive. Measure both directions before recommending it.

[Git's negotiation request](https://github.com/git/git/blob/v2.50.1/fetch-pack.c#L2057-L2064)
uses `wait-for-done` with haves and no wants. At the time of this benchmark,
Crab's [shared v2 parser](../../../crates/crab-read/src/upload_pack_wire.rs)
rejected both that argument and a missing want. The follow-up enables
[push negotiation](../../../crates/crab-server/docs/git.md#negotiate-a-push-from-an-older-branch)
without fetching the newer branches.

### Fetch, pull and clone

An unchanged fetch still authenticates and asks for current refs.
[Discovery](../../../crates/crab-server/src/repository/mod.rs) shares a
fresh capture among ready waiters, closing the group before reading
storage. Every hosted Crab invocation also verifies [account and repository
identity](../../../crates/crab-cli/src/cmd/hosted/repo.rs) and checks
[effective Git URLs and login generation](../../../crates/crab-cli/src/cmd/hosted/git.rs)
before invoking Git. Time outside HTTP includes scheduling and filesystem
work. Median time outside the proxy during unchanged fetches was 110
and 148 ms for Git, 206 and 311 ms for Crab. It cannot all be attributed
to these checks.

A changed fetch opens a [Git view](../../../crates/crab-server/src/git/mod.rs)
and resolves visibility before selecting the pack path. The shared
[planner](../../../crates/crab-read/src/upload_pack.rs) already has exact
incremental transitions, catalog filters and a bounded tip path.
[Pack generation](../../../crates/crab-remote-git/src/pack.rs) can reuse an
exact source pack. The server does not use the generated-response cache
that the [CLI helper](../../../crates/crab-cli/src/git/upload_pack_wire.rs)
uses for eligible requests without haves. Pull adds local integration and
can download file contents.

### Large files

After priming a 16 MiB file through Crab, Git LFS and then Crab each
overwrote the same 4 KiB region with different bytes. Values below cover
the whole command including Git, metadata and file transfer. MB is decimal.

| Push | Time A / B (s) | Client sent A / B (bytes) | Storage read A / B (MB) | Storage written A / B (MB) |
| --- | ---: | ---: | ---: | ---: |
| Git LFS | 9.52 / 26.17 | 16,778,119 / 16,778,120 | 16.93 / 16.94 | 16.89 / 16.96 |
| Crab Xet | 24.67 / 37.07 | 97,587 / 97,586 | 33.90 / 33.86 | 17.19 / 17.04 |

Both Xet receipts reported 77,355 uploaded chunk bytes. This saved
**99.4% of client request bytes** while increasing origin reads.
The two clients pulled about 16.79 MB per update. Git took 5.79 and
5.40 s. Crab took 7.32 and 10.27 s. Both runs verified the Xet object
ID and compared every restored file with the original bytes.
For a file of size F,
budget roughly 2F read and F written for this Xet path until verified
reuse changes the accounting. At 1 GiB that is roughly 3 GiB of origin
traffic per edit before retries, assuming the same reconstruction path.

This test exercises the hosted `crab-xet` Git LFS upload adapter.
Standalone native Crab pointers have a separate shard and xorb layout.
For local staging, the server [streams and chunks a known base](../../../crates/crab-server/src/git/lfs/xet.rs),
fills missing positions, then [publishes the reconstructed LFS file](../../../crates/crab-server/src/git/lfs/mod.rs).
[Git dependency proof](../../../crates/crab-read/src/dependency_proof.rs)
checks the authoritative object again through [origin verification](../../../crates/crab-lfs/src/object_store/mod.rs).
Those steps explain why a small client upload can still cost roughly
two object reads and one full write. The optional direct S3 configuration
uses a different path and needs its own measurements.

## Which Enroute ideas fit Crab?

Enroute's [write path](https://github.com/enroute-sh/enroute/blob/main/docs/internals/write-path.md)
can acknowledge layers up to 1 MiB by default from its replicated log
before they reach the bucket. That changes the recovery contract.
For Crab, keep overlapping immutable uploads across writers and shorten
the serialized step. Require durable Git objects, verified large-file
dependencies and a visible ref
transaction in the object store before acknowledging a push. Keep Cellar
responsible for decisions, owner fencing and recovery. Preserve durable
Cellar data for collaboration and outstanding decisions.

| Priority | Experiment | Acceptance check |
| --- | --- | --- |
| 1. Push | Trace wait, prepare, upload, policy recheck, each pin, Cell decision, ref activation and cleanup separately. Share clock samples across paired renewals where safe. | Reduce serialized storage rounds on a warm tiny push. Preserve pin order, expiry checks and conditional release. Replay lost responses and restart after every durable boundary. |
| 2. Large files | Reuse a verified immutable base locally. Test provider-side range composition or the existing [direct S3 path](../../../crates/crab-server/src/git/lfs/direct.rs). Bind any reusable verification proof to an immutable provider version, repository, size and content digest. | Count client and origin bytes independently. Reject a changed, missing or corrupt object before exposing refs. Git LFS clients must still retrieve the complete file. |
| 3. Repeated reads | Follow Enroute's [metadata planning and ordered pack reads](https://github.com/enroute-sh/enroute/blob/main/docs/internals/read-path.md). Try exact tip transitions before full visibility materialization for eligible requests. Coalesce identical authorized full-clone work, starting with in-flight fills. | Preserve authorization, snapshot, object format, wants, filters and shallow boundaries. Keep incremental negotiation per client. Compare origin bytes per clone and time to first pack byte. Test cancellation and revocation. |
| 4. CLI | Trace local Git subprocesses and the extra account check. Batch compatible config queries and reuse one per-command HTTP client. | Reduce unchanged fetch time without dropping the final remote rewrite, login or grant checks. |
| 5. Fleet | Borrow Enroute's [separation of compute and coordination](https://github.com/enroute-sh/enroute/blob/main/docs/internals/ledger-and-compute.md). Delegate verified pack assembly on pinned snapshots. Budget CPU, disk and network by tenant and operation. | Test 1, 4, 8, 16 and 32 clients across one hot repository and many repositories. Keep short reads responsive during clones and LFS transfers. Include owner loss and client cancellation. |

The current [deployment gate](../../../crates/crab-server/src/transfer_admission.rs)
shares four transfer tickets. Adding replicas alone leaves that deployment
limit in place. Measure queue time, ticket handoffs and rejections before
raising it. A full-clone cache fill should save repeated work before adding
persistent storage cost. Bound retained bytes, use demand-driven fills and
avoid polling idle repositories.

Enroute plans from a snapshot using commit reachability and per-commit
object sets. It walks selected entries in storage order, reusing encoded
bytes where the receiver can resolve every delta. In Crab, first measure
the existing catalog shortcut on a long history with a tiny latest edit.
Compare visibility entries examined, range reads and bytes repacked.
Fall back to full planning whenever permissions, shallow history, filters
or delta bases cannot be proved from the snapshot.

### Reliability and release criteria

Build on [receive fault tests](../../../crates/crab-server/src/git/receive/tests/faults.rs)
and the [migration fixture](../../scripts/e2e/hosted_interop.py). Adapt the
[Enroute history checks](https://github.com/enroute-sh/enroute/blob/main/docs/internals/jepsen.md)
to record completed Git operations across owners. Inject a lost reply,
owner pause, stale epoch, network interruption and storage throttling.
Require every acknowledged update to be recoverable, each atomic ref set
to be visible together, and every advertised tip to be fetchable with all
its dependencies. Include garbage collection and a CLI/server handoff.

Before setting production targets, repeat with locked release binaries on
dedicated machines against in-region storage. Vary ref count, pack depth,
object size, connection latency and cache state. Collect at least 1,000
samples per latency-sensitive workload, including errors and retries.
Report p50, p95, p99, first pack byte, useful MiB/s, queue wait, memory,
origin requests, retained bytes and cost per successful operation.

## Reproduce

From the repository root, use the [RustFS fixture prerequisites](../../scripts/e2e/run_serverless_git_rustfs.py)
and the [server build instructions](../../../crates/crab-server/docs/development.md#build-the-embedded-application-and-server).
Point both arguments at the builds under test. The example uses dev binaries.

```sh
TMPDIR="$HOME/Workspace" python3 -B crab/scripts/e2e/benchmark_hosted_transfers.py \
  target/debug/crab target/debug/crab-server

TMPDIR="$HOME/Workspace" python3 -B crab/scripts/e2e/benchmark_hosted_transfers.py \
  target/debug/crab target/debug/crab-server --branch-skew
```

The last record must contain `"verified": true`. Each window counts requests
completed during the command, including concurrent maintenance. Caddy
records HTTP body bytes, excluding headers. The storage categories are
path classifications. Storage writes count bytes sent, including metadata
and retries. They do not measure retained space. The duration fields count
overlapping intervals once per category except `receive_ms`, which sums
receive requests. HTTP and storage intervals overlap. Never add them or
treat overlap as proof the operation waited for every request.

The evidence groups records by run. `ms` lists command times in launch
order. `wall_ms` measures the whole group. For `mixed8`, the slots are Git
push, Crab push, Git fetch, Crab fetch and two Git/Crab pull pairs.
HTTP 401 challenges precede authenticated requests. Run A uses the same
byte field names as B in the evidence and omits the later `puts` and
`gc_clock` breakdowns.
