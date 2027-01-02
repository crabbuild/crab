# Crab Server at Gitaly scale

Design review of Crab `382629d3b07` and Gitaly `4c2f7a651c71`.
The [local experiment](#what-the-local-probe-found) uses an earlier measured build.
This is the pre-change review. See [publication and benchmark results](../benchmarks/git-publish-rustfs.md) for the implementation based on `851d099a4ae` and the Gitaly control.
The [release comparison](../benchmarks/git-independent-rustfs.md) tests
independent completion during a failed ref write and standalone recovery.

**Keep one Repository Cell per repository UUID. Make a successful Git push
readable by a fresh Crab CLI before any server replays its log.** Keep the
existing shared Git storage format. Start scaling reads with cheaper shallow
fetches, shared streaming and isolated delivery. Add remote pack builders
only when measurements show a CPU bottleneck.

Keep baseline, recovery and push work (M0–M2) together. Pull admission
and cache measurements from M5–M6 forward. Prototype M3's immutable
read plan locally. For a CI storm of identical requests, test M4 delivery
before remote assembly.
For distinct CPU-heavy fetches, reverse that order. Use M7's recovery
checks throughout. Start with the same server binary in each role.

## Which guarantee does a push buy?

| Path | Guarantee at the reviewed revision | Consequence of losing every server disk |
| --- | --- | --- |
| Logged push, default Bucket | A durable Cellule log transaction in object storage and the owner's live view. Git installation can follow success | Managed recovery can replay. A direct reader can still see the previous ref |
| Logged push, Fleet | A replicated decision can precede bucket persistence | Surviving peer disks may be required. Exclude from a bucket-only promise |
| Server publication outside the push log | Fences outstanding log work and publishes Git storage before reporting success | Audit dependency closure and ambiguous outcomes separately. Use this path as a control |
| Standalone `crab://` | The remote helper reads and publishes the shared storage format under storage credentials and writer coordination | No Cellule or server required for independently owned repositories |

See [durability selection](../../server/src/config.rs),
[Fleet](../../server/CELLAR.md#fleet-durability),
[push routing](../../server/src/git/receive/publish.rs) and
[the fence](../../server/src/git/receive/fence.rs).
[Quorum numbers](../benchmarks/quorum-ref-rustfs.md) describe an experiment.
The reviewed revision had no selectable Quorum mode. The
[subsequent implementation](../../server/docs/quorum.md) includes one.

**Enterprise traffic needs its own baseline.** The fast path in
`may_use_log` excludes billed organizations, forks, mirrors and imports,
among other cases. Ref shape, changes to HEAD and workflow policy also matter.
Capture the actual route and reason on every push. Compare identical changes
on personal and billed repositories. Time accounting, fencing and policy
separately. Preserve reservations, finalization and recovery when optimizing
the billed path. Check web edits, merges, imports, S3 and Hub writes against
the same publication boundary. See [current eligibility](../../server/DESIGN.md#log-branch-and-tag-pushes-in-the-cell).

### What the local probe found

Single server, two Tokio workers, loopback HTTPS, native RustFS 1.1.0,
Git 2.50.1, shared Mac. The release binary hashes matched the
[durability evidence](../benchmarks/git-durability-rustfs.json). That build
uses the [older spelling of Bucket](../benchmarks/git-durability-rustfs.md#scope-and-reproduction).
These observations test a mechanism. They do not qualify the current Cellule
revision or establish tail latency.

- In a timing probe, three one-file fast-forwards took 109, 128 and 97 ms.
  Each started after the prior tip reached storage. Immediately after exit,
  HTTPS advertised the new tip and the direct helper advertised its parent.
  The storage proxy recorded the ref PUTs about 1,215, 1,057 and 1,071 ms
  **after** client exit. These offsets include observation delay.
- A fourth push succeeded. After SIGKILL and removing the local state from
  service, a standalone mirror passed `git fsck --strict` at the **old** tip.
  A fresh server restored the acknowledged tip from the whole bucket. Both
  interfaces then verified it. This demonstrates a visibility gap. No loss
  was observed after replay.
- The original three-node test required the old branch before replay of
  an atomic update. The [current drill](../../scripts/e2e/qualify_git_bucket_recovery.py)
  checks the acknowledged update before any server replays its log.
  The [published trials](../benchmarks/git-durability-rustfs.md#recovery-with-empty-server-disks)
  cover two Bucket restores and two blocked Fleet restores after disk loss.
  [Server tests](../../server/src/server/peer_e2e_tests/push_log.rs)
  cover replay of interrupted decisions separately.

The [diagnostic](../../scripts/e2e/benchmark_git_origin.py) reproduced the
stale tip twice with the server down and recovered it on restart. In the
[recorded run](../benchmarks/git-origin-rustfs.json), two of three further
pushes still showed the parent on the first direct check. The other was
already visible by the time the helper checked. Timing varies with load.

The clone fixture uses two commits with 128 deterministic 128 KiB blobs. Four
process restarts used 1, 4, 4 and 1 simultaneous clients. Each wave cloned
to new bare repositories, repeated, then cloned at depth one. All 30 passed
strict fsck and exact tip checks. OS and storage caches could stay warm.

| HTTPS wave | Capsule response bytes per wave across four trials | Interpretation |
| --- | ---: | --- |
| First full after restart | 16,816,349 | About one payload even for four clients |
| Identical repeat | 0 | Pack reuse already pays off. Other storage requests remained |
| Depth one | 33,439,172–33,453,365 | 16,652,382 repeated bytes in every wave |

An independent range trace found overlapping reads of the same large capsule.
Four ranges covered `[3696,16656063)` and two covered `[442,16524942)`.
Of 33,176,867 response bytes, 16,521,246 were repeats. Request boundaries can
vary. An earlier cold wave also fetched two whole capsules. Attribute work
by phase before extrapolating. A warm repeat sometimes took longer despite
zero capsule reads.

| Offline mirror, same fixture | GET | Range GET | LIST | HEAD | PUT | POST | DELETE | To / from store, bytes |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| First | 10 | 8 | 4 | 0 | 11 | 2 | 0 | 16,788,232 / 16,842,426 |
| Repeat | 9 | 2 | 4 | 0 | 5 | 0 | 0 | 478 / 16,823,410 |

Five PUTs each were for read admission. The first clone also uploaded
16,787,256 bytes under generated packs. The second still downloaded a
pack. A direct recovery plan that grants only GET and LIST needs a separate
tested path.

To repeat with current release binaries, run from the repository root.
Use Git, RustFS, AWS CLI, Caddy and OpenSSL on PATH and temporary storage
on the workspace volume. The harness starts isolated services.

```sh
TMPDIR="$HOME/Workspace" python3 -B crab/scripts/e2e/benchmark_git_origin.py --bin target/release
```

Read `acknowledged_tip_visible` before `recovered`. The diagnostic records
both possible publication timings. It fails on an unexpected tip, invalid
clone or failed restore. Counts are proxy totals for each window, including
concurrent work and retries. RANGE and LIST are separate from GET. Missing
optional counters mean zero. `in_bytes` and `out_bytes` count request and
response bodies respectively. Wall time covers the wave, excluding fsck.
The three push offsets above came from a separate timing run.

## Make success independently recoverable

Use one ordered decision per repository. Keep per-ref serialization,
expected old OIDs, namespace and atomic-group checks, policy versions,
billing and effect identities with the owner. Identity and catalog Cells
retain their own authority. Keep bulk payloads out of Cell transactions.
The proposed order extends the [existing log](../../server/src/git/receive/push_log/mod.rs)
and [installer](../../crates/crab-write/src/capsule_protocol/logged/mod.rs).

```text
authorize, reserve, verify closure and pin dependencies
    → Bucket Cell decision (durable, replayable, internally ordered)
    → install immutable data and conditional v2 ref transaction
    → prove canonical visibility for this decision
    → expose committed result, release eligible effects, send Git OK
```

1. **Prepare concurrently.** Validate pack, object graph and every pointer
   dependency including staged chunks, shard terms, xorbs and LFS bytes.
   Protect bases and borrowed content through installation and recovery.
   The log already externalizes larger leaves above 1 MiB. Test overlapping
   immutable uploads with policy checks for larger pushes. Budget abandoned
   bytes and grace-period collection. Never expose a ref during preparation.
2. **Order once.** Recheck owner, placement, writer generation where enrolled,
   policy and old refs at decision. Keep `Bucket` as the durability floor.
   The pending decision is irrevocable. Preserve it for replay, even on
   disconnect. Release scarce preparation capacity before waiting for I/O.
   Preserve lock ordering and serialize conflicting successors.
3. **Prove installation.** Bind the result to repository UUID, physical
   placement, owner and ref epochs, log session, sequence and transaction
   identity. Include predecessor, complete atomic ref outcome and dependency
   closure. Reuse conditional writes and authoritative readback on ambiguity.
   A later proved successor can supersede an update. Comparing today's OID
   alone fails on deletion, recreation and force-push. Keep the contiguous
   applied watermark for safe retirement and GC.
4. **Close every success path.** The original [worker](../../server/src/git/receive/push_log/worker.rs)
   could gather for a second. The live session could serve accepted state first.
   A generic `flushed()` wait can also end on closure or session removal.
   A [receipt](../../server/src/cells/repository/git_log/record.rs)
   establishes acceptance. Neither proves installation. Audit retry lookup,
   owner changes, empty pushes and the no-op path. An advertised pending tip
   lets a second client conclude “up to date” without sending an update.
   Serve a published view to discovery, fetch and external effects while
   sequencing later writers against the internally ordered view.
5. **Resolve uncertainty.** A pre-decision rejection can return a normal
   Git rejection. After a decision, retry installation idempotently. On
   deadline or lost ownership, terminate without claiming success or a
   definitive rejection. Reconcile from the durable decision and storage
   before reapplying or releasing pins. Ensure replay cannot duplicate
   billing, hooks or CI. Measure through Git report-status and client exit.
   [Git pack protocol](https://git-scm.com/docs/gitprotocol-pack)

### How much latency can fit?

The first experiment should wake installation immediately on a lone push,
then group only work already waiting within the measured deadline. Keep
the current batch completion boundary initially. If a slow unrelated branch
blocks acknowledgments, return proofs per completed dependency component.
The [ordering code](../../crates/crab-write/src/capsule_protocol/logged/order.rs)
already connects ref conflicts, namespace conflicts, delta bases and lenders.
Never split an atomic update. Serial clients cannot batch future pushes
while waiting for the previous acknowledgment.

Three batching decisions already exist. [Appends](../../server/src/git/receive/push_log/appends.rs)
allow four requests in flight and groups of up to 32 pushes or 2 MiB.
Cellule can combine several appends in one storage transaction. The installer
forms runs later and already [adapts origin writes](../../crates/crab-write/src/capsule_protocol/logged/writes.rs)
between 16 and 128. Trace their group sizes independently. Increasing the
append limit cannot fix the installer timer or a slow head write. Keep
runtime group commit and replication tuning in Cellule.

| Warm case | Additional canonical Git writes after the Cell decision | Ideal serial store rounds |
| --- | --- | ---: |
| One small new run, known predecessor | One capsule PUT and one conditional head PUT | 2 |
| Compatible same ref set, within current 64-entry / 896 KiB limits | Potentially two PUTs for a single-ref group, amortized across members | 2 |
| B disjoint single-ref runs | About 2B PUTs, subject to concurrency limits | At least 2 |
| One atomic run changing k heads | Capsule, prepare, k parallel heads, commit and marker, k + 4 PUTs | At least 5 |

These are best cases from [logged writes](../../crates/crab-write/src/capsule_protocol/logged/writes.rs)
and [transaction publication](../../crates/crab-write/src/capsule_protocol/mod.rs).
They move existing work onto the response path. Shorter batches can increase
total writes. Budget zero additional Git GET, HEAD, LIST and DELETE on a
known single-ref happy path. Account separately for Cellule, pins, preflight,
multipart, contention, timeout verification, retained bytes and compaction.

For example, 1,000 small, independent, ungrouped updates could require
2,000 canonical PUTs. The [previous proxy window](../benchmarks/git-durability-rustfs.md#storage-traffic)
reported **311.5 total PUTs per 1,000 HTTP 200 responses** at sixteen
writers. It included batching and excluded later drain. Compare at equal
ref distribution through quiescence and use verified Git successes as the
denominator. Test across the logged checkpoint triggers of 1,024 pushes
on one branch and 4,096 across branches.

At 20 ms added per serial request that is at least 40 or 100 ms of added
delay on the critical path, before queueing or computation. The earlier
[Bucket study](../benchmarks/git-durability-rustfs.md) already saw p95
188.04 ms at four writers and 231.38 ms at sixteen with injected delay,
before requiring synchronous installation. Do not add percentiles.
Measure a joint trace. The proposed 150 ms p95 needs low-latency placement
and a separate WAN target. Acknowledge less work only by proving an
equivalent direct-reader contract.

## Keep the CLI independent

| Use case | Authority and conditions |
| --- | --- |
| Independent bucket | Preserve ordinary standalone read, push, fetch and GC with the existing helper and provider credentials. No server discovery, peer cache or new manifest dependency |
| Managed Git recovery | Trusted operator reads the canonical physical prefix. Keep an independently accessible inventory of UUID, bucket, placement, shared content roots and writer generation. A rename may leave the prefix unchanged |
| Planned change of writer | Drain decisions, verify content, switch publication generation once, then move clients. Verify the old writer fails and the new writer can push and re-clone |
| Loss of the managed tier | Permit verified recovery reads. Restore and reconcile pending decisions and pins before a writer transfer. A timeout or an empty server directory grants no authority |

The [documented handoff](../../cli/docs/storage.md#hand-off-a-live-repository)
uses `crab storage copy-content --live prepare`, `--live activate --generation`
and `--live status`. Returning to standalone currently needs a running server
during the switch. Git and LFS keys stay in place. Native Xet shards and
xorbs may move between the server's storage-root `.crab` and the bucket's
`.crab`. A successful Git mirror proves neither hydration nor completeness of
historical content. Verify old and new versions with a clean client. If
offline hydration must always work, first make the CLI resolve the recorded
managed content root under explicit operator authorization, or co-locate
the roots from provisioning. Avoid a second synchronous copy on every push.

The [generation fence](../../crates/crab-coordination/src/gc_fence/writer.rs)
applies to participating, enrolled roots. It cannot distinguish two writers
using the same root or prevent a privileged client from rewriting keys.
Enforce bucket policy. Raw storage access bypasses managed authorization.
Never infer permission to push to a managed repository from permission to
recover it. Preserve [Cellar state, configuration and keys](../../server/docs/git.md#git-storage-and-recovery)
for identity, policy, issues and pending changes.

Today [read admission](../../crates/crab-coordination/src/read_admission.rs)
coordinates readers with GC. [Pack generation](../../crates/crab-remote-git/src/pack.rs)
can populate a shared cache for qualifying no-have requests. Test recovery on
an isolated consistent copy with scoped scratch writes. For strict GET/LIST
credentials, design a frozen, immutable snapshot reader with local scratch,
no cache publication and an enforced lifetime excluding concurrent GC.
Prove zero PUT, POST and DELETE with denied writes. Disabling admission on
a mutable root could race reclamation.

## Where Gitaly helps

The comparison below uses the local Gitaly revision. The upstream deployment
guides describe configurable behavior. Verify the actual benchmark settings.

| Gitaly mechanism | Opportunity in Crab Server |
| --- | --- |
| [Praefect routing](https://gitlab.com/gitlab-org/gitaly/-/blob/4c2f7a651c712783f4ce1f5cca452552ab3c131e/internal/praefect/router_per_repository.go) filters by health and consistency | Route authorized immutable work to capable nodes. Leave freshness, policy and conflicting updates with the owner. No full mutable replica required on each worker |
| [Pack hook](https://gitlab.com/gitlab-org/gitaly/-/blob/4c2f7a651c712783f4ce1f5cca452552ab3c131e/internal/gitaly/service/hook/pack_objects.go) keys on repository, arguments, protocol and request input. [Stream cache](https://gitlab.com/gitlab-org/gitaly/-/blob/4c2f7a651c712783f4ce1f5cca452552ab3c131e/internal/streamcache/cache.go) supports independent readers while filling | Count bytes generated versus served. Join an in-progress spool without waiting for the entire pack. Benchmark the optional [pack cache](https://docs.gitlab.com/administration/gitaly/configure_gitaly/) both ways |
| [Adaptive limiter](https://gitlab.com/gitlab-org/gitaly/-/blob/4c2f7a651c712783f4ce1f5cca452552ab3c131e/internal/limiter/adaptive_calculator.go) reacts to resource pressure | Apply additive increase and multiplicative decrease inside hard safety limits. Include origin throttling, spool space and queue age alongside [CPU and memory](https://docs.gitlab.com/administration/gitaly/concurrency_limiting/) |
| [Bundle strategy](https://gitlab.com/gitlab-org/gitaly/-/blob/4c2f7a651c712783f4ce1f5cca452552ab3c131e/internal/bundleuri/strategy_occurences.go) tracks demand | Gate bundles on repeated compatible full clones. Explicit [Git clone bundle URIs](https://git-scm.com/docs/git-clone) conflict with depth options. Measure shallow CI separately |
| [Object storage implementation](https://gitlab.com/gitlab-org/gitaly/-/blob/4c2f7a651c712783f4ce1f5cca452552ab3c131e/ee/mvcc/objectstorage/objectstorage.go) and [publication lock](https://gitlab.com/gitlab-org/gitaly/-/blob/4c2f7a651c712783f4ce1f5cca452552ab3c131e/internal/git/mvcc/publishlock.go) | Stage immutable work before serialized publication. Treat [scaling Git](https://handbook.gitlab.com/handbook/engineering/architecture/design-documents/scaling-git/) as design work. A new global manifest CAS would couple disjoint refs and require coordinated CLI changes |

Gitaly's own MVCC decisions identify two useful test cases. Publication
from the receive-report hook depends on the client requesting a status
report. Test Crab's completion boundary with and without that capability.
The routing decision also describes unfinished routing work. Separate that
target from the existing Praefect code when benchmarking.
[Visibility decision](https://gitlab.com/gitlab-org/gitaly/-/blob/4c2f7a651c712783f4ce1f5cca452552ab3c131e/doc/mvcc/decisions/0005-publish-is-visibility.md)
and [routing decision](https://gitlab.com/gitlab-org/gitaly/-/blob/4c2f7a651c712783f4ce1f5cca452552ab3c131e/doc/mvcc/decisions/0006-route-do-not-relay.md)

### Remove repeated work first

1. **Instrument shallow planning.** In [upload-pack](../../crates/crab-read/src/upload_pack.rs),
   trace metadata hits and reconstructed bytes in the 32-object traversal
   batches, then compare with source selection and 8 MiB pack read waves.
   The overlapping ranges suggest a planner read followed by a writer read.
   Confirm with phase and range counters. Compare the planner's locator-only
   `pinned_object_metadata` with [`pinned_object_kinds`](../../crates/crab-remote-git/src/operation/mod.rs),
   which can also use [authenticated pack sidecars](../../crates/crab-remote-git/src/reader/mod.rs)
   for eligible non-root leaves. Keep full verification on missing proofs,
   explicit wants and size-dependent filters. If reads persist, pass bounded
   verified ranges to the writer. Target ≤1.2 payloads on this fixture
   without increasing cold GETs or peak memory. Test the shared CLI and SDK.
2. **Keep discovery cheap.** A [warm capture](../../crates/crab-read/src/capsule_protocol/mod.rs)
   outside a live session can still require a root GET and P head LIST pages.
   A cold capture can require two listings plus changed heads and activation
   records. A stable root ETag alone misses ref movement. Measure authorized
   hot-session hits, owner forwards, catalog and Cell costs separately. Aim
   for zero incremental Git-origin work on hot discovery and no pack reads
   on no-op fetch. Verify direct writes and handoffs invalidate stale views.
3. **Join earlier, stream safely.** Today's [owner](../../server/src/git/mod.rs)
   admits transfers ahead of coalescing. [Clone reuse](../../server/src/git/clones.rs)
   already keeps up to 64 completed results for five minutes. [Small replies](../../server/src/git/replies.rs)
   have a distinct ≤4 MiB path. A follower can release its permit yet wait for
   completion while the leader streams. After authorization and negotiation,
   elect one producer per exact result, charge one build permit and charge
   each reader for egress. Give readers independent offsets into a bounded
   spool. Disconnecting the leader must leave other readers running. Drop
   slow readers at the retention limit. Withhold successful completion on
   producer failure. Only promote a verified complete pack to reusable cache.
4. **Budget by work saved.** Keep immutable ranges locally under a byte cap
   with space reserved for receive. Use owner affinity before cross-node
   copies. For C identical clients and a pack of size S, one build still
   serves C × S bytes. Sending it independently to W workers can cost W × S
   at origin. At 512 clients and 1 GiB, a single 10 Gbit/s owner needs at
   least 440 seconds just for egress. Measure cache fill PUTs, multipart
   POSTs, hits, eviction LIST/DELETE, retained byte-hours and cross-zone
   traffic. Skip persistent artifacts for unique haves or cheap source reuse.

### Scale delivery and construction independently

```text
client → ingress ── authorize and negotiate ──→ Repository Cell owner
            │                                    │
            └─ stream ← local producer or worker ←┘ pinned plan
                               ↓
                     immutable object ranges
```

- **Egress saturated, CPU available.** Deliver directly from ingress or an
  authorized worker. A pack built elsewhere and relayed through the owner
  keeps the same owner bandwidth limit. Preserve smart HTTP, sidebands,
  cancellation, backpressure and final errors. Treat optional
  [packfile URIs](https://git-scm.com/docs/protocol-v2) as separate negotiated
  work. The [wire implementation](../../crates/crab-read/src/upload_pack_wire.rs)
  needs explicit support before relying on it.
- **Distinct requests saturate CPU.** Dispatch whole pack jobs first. The
  owner binds UUID, placement, epochs, published ref transaction, immutable
  sources, object visibility, normalized wants and haves, shallow boundaries,
  filters, tags, thin/delta options, output format, expiry and pin lifetime.
  Reauthorize each request, including cache hits. Never infer access from
  object possession. Reject hidden refs, stale grants and expired plans.
  A live session may still point to transient leaves. Resolve workers' sources
  from installed runs or keep that request local.
- **Keep dispatch bounded.** One million raw SHA-1s already cost 20 MB.
  Send verified manifest references plus bounded negotiation inputs, with
  explicit membership constraints. Shadow selected requests locally. Compare
  reachable objects, refs, shallow boundaries and Git validity. Compression
  choices can differ. Renew pins through the last reader and release on
  completion, cancellation or safe expiry. Retry elsewhere only before
  streaming starts. Split a single job only after profiling, preserving
  delta ordering, offsets, one pack header and trailer.

### Limits a bigger fleet cannot fix

[Upload-pack budgets](../../crates/crab-read/src/upload_pack.rs) include
a 16 GiB response, 64 GiB fetched, 128 GiB inflated and two hours.
[Visibility](../../crates/crab-metadata/src/git_visibility/mod.rs) budgets
10 million objects and 100,000 refs. [Receive](../../server/src/git/receive/mod.rs)
caps a request at 8 GiB and checks at most 1,024 pointer dependencies.
The [receive operation](../../server/src/git/receive/publish.rs)
budgets five million logical objects. A 100 GB history
whose required pack exceeds 16 GiB cannot pass a normal full clone today.
A 1 TB logical LFS/Xet checkout is a separate test.

Profile object-count memory, delta expansion, local disk and time to first
byte. [Native pack fallback](../../crates/crab-remote-git/src/pack.rs)
can stage a whole inventory. Bound its cost relative to missing content.
Test partial and incremental fetches on a huge history before raising any
limit. Require bounded traversal, spill and reservation accounting, plus
explicit supported client behavior for oversized transfers.

[Server capacity](../../server/src/server/capacity.rs) already
separates some push and transfer work. Isolate discovery, build CPU, response
bandwidth, origin concurrency, LFS, maintenance and disk reservations.
Limit each tenant and hot repository inside node budgets. Reserve capacity
for owner renewal and draining decisions. Shed excess work before accepting
an irreversible update. Track expired grants, retries and queue time against
the [500 ms log grant](../../server/src/cells/repository/git_log/mod.rs).

Charge background traffic to the action that kept a session open. At two
gate reads per ten seconds for five minutes, 10,000 simultaneously retained
sessions would cost about 2,000 reads/s and 600,000 reads total. This is a
sizing scenario from the [worker](../../server/src/git/receive/push_log/worker.rs),
not a measured idle rate. Verify zero recurring per-repository traffic after
retirement and measure checkpoints, compaction, GC and lease traffic separately.

## What to build and how to decide

Earlier [ForgeMark trials](../benchmarks/forgemark-cellule-f104f938-rustfs.md)
won all four reported metrics against stock Git in 16 of 18 cases and
against replicated Enroute in 4 of 18. Four-client fetch p95 was 113.04
and 85.23 ms while individual upload-pack p95 was under 3 ms. Trace client
startup, credentials, TLS, discovery, forwards, negotiation, first byte,
last byte and local Git work before prioritizing pack CPU. Breakdown by
request is essential because a single fetch can issue two upload-pack calls.

The [Bucket runs](../benchmarks/git-durability-rustfs.md#matched-pushes)
achieved 425.75 and 592.65 pushes/s with sixteen independent writers.
They measure a different completion point. A zero-delay proxy control
also had 42 expired grants and a 2.23 s p99. Use sustained tests with
maintenance before setting capacity.

| Order | Work and owner | Exit criterion |
| --- | --- | --- |
| 0 | [ForgeMark](../../scripts/e2e/benchmark_forgemark.py) and [storage counters](../../scripts/e2e/benchmark_hosted_git.py) | Count client-confirmed ref outcomes, errors and uncertain results. Split logged, billed and other paths. Trace acceptance → proof → reply → drain |
| 1 | Repository Cell, push log, shared writer and recovery harness | Establish exact installation proof and enforce the disk-loss gate below. Compare immediate wake, bounded grouping and direct publication at equal durability |
| 2 in parallel | Shared read planner, server admission and clone spool | Reduce duplicate ranges, keep repeat origin bytes at zero, show follower first bytes before producer completion, bound slow-client costs |
| 3 | Transport, placement and cache | Demonstrate owner egress relief for identical clones or CPU relief for distinct negotiations. Keep workers disposable. Promote each change only if cost per successful operation stays within budget |
| 4 | Large repository limits and qualification | Publish supported sizes by operation. Run multi-host trials and recovery under load. Reject parity claims if success, durability or tail latency differs |

### Recovery gate

1. Exercise logged and billed pushes, tags, deletion/recreation, conflicting
   writers, atomic updates, borrowed bases and historical LFS/Xet content.
   Record successful refs, dependencies, logical order and payload hashes
   outside the cluster. Preserve a known live tip for each tested history.
2. Inject faults before and after decision, capsule, prepare, each head,
   commit, marker and response. Include a lost PUT response, owner change,
   client cancellation and GC. Kill **all** nodes immediately on sampled
   successes. Discard every local disk and cache.
3. Before starting a replacement, use the standalone helper from a fresh
   home. Compare every expected ref and peeled tag, verify reachability,
   strict fsck and hydrated hashes. Require all successes or valid later
   successors. Uncertain updates may be wholly present or absent, never
   torn. Resolve them against recovered decisions. No retry side effects.
4. Restore the complete deployment from storage and operator keys. Verify
   policy, identity, collaboration, usage and effects. Perform the supported
   writer handoff in both directions and reject stale writers. Also run a
   purely standalone push, fetch, repack and GC cycle without any server.

### Performance gate

- **Controls.** Stock Git with recorded fsync settings, standalone Gitaly,
  three-node [Praefect](https://docs.gitlab.com/administration/gitaly/praefect/),
  current Bucket, proposed Bucket and Fleet as a separate durability class.
  Separate Git service microbenchmarks from authenticated GitLab and Crab
  end-to-end comparisons. Pin revisions, Git protocol, client and credential
  handling, TLS, node resources, storage, replication, cache and network.
- **Workloads.** Full, depth-one, blobless with subsequent hydration, no-op
  and small fetch, same-branch contention, independent and atomic pushes,
  CI bursts and mixed browse/LFS traffic. Vary 10 MB, 1 GB, 10 GB and
  100 GB histories independently of ref count, object count and change size.
  Add 1 TB logical content and 10,000 active/idle repositories. Include
  handoff, cold disks, compaction, throttling and delayed storage.
- **Method.** Randomize at least three paired rounds at 1, 4, 16, 64, 128
  and 512 clients. Add fixed arrival rates to expose queues. Separate warmup,
  sustained load and drain. Report p50/p95/p99, sample sizes, successful
  operations/s, bytes/s, errors, queue age, CPU, RSS, disk, network, every
  provider verb, retries and retained bytes. Price requests, transfer and
  storage using deployment rates per verified success, including background
  work. Require stable backlog and enough samples to interpret p99.
- **Proposed targets.** Same-region warm p95 ≤20 ms discovery, ≤50 ms no-op,
  ≤100 ms small fetch and ≤150 ms independently recoverable small push
  with p99 ≤300 ms. Match the equivalent Gitaly workload at equal resources
  and report durability differences. Test hot-read scaling of 1×, 2×, 4×
  and 7× at 1, 3, 6 and 12 nodes, separately for identical and distinct
  requests. Keep unrelated p95 regression ≤20%. Zero lost acknowledgments,
  partial transactions, unauthorized results or corrupt content.
