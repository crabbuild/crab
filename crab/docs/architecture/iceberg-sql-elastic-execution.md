# Elastic distributed SQL execution for Crab Server

**Implementation proposal for Crab Tables.** Baseline `1d99cafea` (#1145).
SQL remains in preview. This plan extends [SQL-A through SQL-G](iceberg-sql-production.md),
especially worker isolation, distributed execution and operations. The
[current implementation](iceberg-query.md#native-distributed-execution)
and [recorded trials](iceberg-scale-qualification.md#skewed-files-and-background-external-sorting)
describe the evidence available at the baseline. All new limits, protocols,
deployment roles and acceptance targets below are proposals.

**Design decision.** Keep the Repository Cell as the authority for a query.
Give each piece of work a durable identity independent of the machine that
executes it. Adding, draining or losing workers must change only who runs
unfinished work. The accepted Git commit, input coverage and SQL semantics
stay fixed.

Start with read-only SQL over managed Iceberg v2 Parquet on self-hosted S3.
Preserve the embedded server, existing routes, foreground limits and shared
worker consumers. Qualify v3, additional storage providers and other SQL
operators separately. SQL writes, a new catalog, cross-repository joins and
billing activation are outside this plan.

## Delivery decisions

| Priority | First usable increment | Exit decision |
| --- | --- | --- |
| [P0](#p0-distributed-execution) | Share one hot join bucket and merge sorted runs in bounded passes on the existing fleet | More logical tasks than slots, bounded exchange, recovery without changing input coverage |
| [P1](#p1-dedicated-compute-and-elasticity) | Run an identical task on a dedicated Linux worker with a reservation and a drain deadline | Add and remove compute without moving repository ownership or starving Git |
| [P2](#p2-production-qualification) | Reproduce a release run on separate machines and an isolated bucket | Promote only the tested combinations of operator, topology, scale and storage |

Start the P2 harness and baseline measurements with P0. P1 protocol work can
start once task identities are agreed. Enable automatic scaling only after
manual resize, resource accounting and failover pass. Keep the initial
16 concurrent partitions per query until the wider deployment passes P2.

### What constrains the current system

| Boundary at #1145 | Consequence for implementation |
| --- | --- |
| [Placement](../../../crates/crab-server/src/iceberg/scheduler/placement.rs) chooses up to 16 slots including the coordinator. [Scan planning](../../../crates/crab-server/src/iceberg/dependencies/scan/mod.rs) can split one dominant file. | A fast peer can take pending work on takeover. A slow running slot still determines stage latency. More peers cannot divide an already assigned bucket. |
| [Exchange](../../../crates/crab-server/src/sql_worker/exchange.rs) has 32 MiB across a mapper's buckets. Equal keys go to one reducer. | A frequent join key can dominate after perfectly balanced reads. Grouped partial counts and sums already reduce some skew. |
| [Ordered merge](../../../crates/crab-server/src/sql_worker/ordered.rs) reads one disk stream per slot. Each run gets eight 8 MiB chunks. | A two-slot job can fail on one 65 MiB run with most of the total 1 GiB checkpoint envelope unused. |
| [Query ledger](../../../crates/crab-server/src/cells/repository/iceberg_query.rs) stores a bounded slot vector and supports a scan plus optional exchange. | Increasing the slot constant enlarges receipts, retries and shuffle fan-out together. Page task state first. |
| [Admission](../../../crates/crab-server/src/cells/directory/sql_quota.rs) limits concurrent coordinators to two per account and three per organization. Each repository allows four active jobs. | A 16-way job and a local job can each hold one coordinator reservation. Add task and byte accounting before growing the fleet. |
| [Result storage](../../../crates/crab-server/src/cells/repository/iceberg_outputs.rs) charges 1 GiB per repository including incomplete uploads and pending deletion. [Streaming](../../../crates/crab-server/src/iceberg/query/streaming.rs) caps results at 4,096 pages of up to 1,000 rows. | More scan or sort capacity does not increase deliverable result size. A full 1 GiB plaintext export needs separate quota and page-index work. |

## Execution contract

### Trace one recoverable query

A member submits `POST /api/repos/{owner}/{name}/tables/query?background=true&recover=true`
with a fresh request UUID, revision, input alias `t` and
`SELECT id FROM t ORDER BY id DESC`. The following flow is the target for
a distributed plan. A small eligible query may complete locally.

```text
Client -> repository owner -> Repository Cell (job, pin, tasks, result)
                 |         -> Directory Cell  (fairness and reservations)
                 |         -> worker registry (availability and limits)
                 |
                 +-> worker supervisor -> isolated DataFusion child
                         |                         |
                         +-> verified reads <--- range requests
                         +-> private run objects -> merge tasks
                                                       |
Client <- authorized pages <- sealed result <- final Arrow stream
```

1. The [submission handler](../../../crates/crab-server/src/iceberg/query/queued.rs)
   checks access and persists the request, retained Git capture and queue
   entry before HTTP 202. A matching retry returns the original ID. Moving
   the branch cannot change the input. Record the client request UUID and
   returned job ID separately. Use the former for retries and the latter
   for status and delivery.
2. The owner wins quota, binds every alias to the pinned table metadata
   and publishes a verified plan. Assignments name logical tasks. Only
   supervisors can resolve them to storage paths and authorized ranges.
3. Workers sort disjoint input slices and checkpoint private runs. A worker
   may disappear after uploading. Only a receipt accepted by the Repository
   Cell can make that output visible to a downstream task.
4. Merge tasks consume sealed runs. The owner validates the final stream
   and commits one result manifest under the active lease. Polling
   `GET /api/repos/{owner}/{name}/tables/queries/{id}` shows completion.
   Download through `GET /api/repos/{owner}/{name}/tables/queries?result={id}`.
5. Repeat with a process kill during the second result PUT. Expect no
   partial download, the same ID and commit, all committed runs reused and
   every ID in descending order. Extend the [real process drill](../../../crates/crab-server/src/server/peer_e2e_tests/iceberg.rs).

### Invariants shared by all phases

- **One input.** Retain the exact Git view across queueing, work and takeover.
  Bind table UUID, snapshot, schema, partition spec, sequence, field IDs,
  defaults, object generation, deletes and physical row offsets. Abort if
  any required proof expires. Never resume at the branch head.
- **One winner.** Execution may repeat. Accept at most one output for each
  logical task and one terminal result per job. Validate the actor, owner
  epoch, placement, job lease, stage generation and task grant at commit.
  A successful network response alone cannot close a task.
- **One budget.** Split, retry and speculative attempts consume the same job
  and tenant budgets. Charge actual duplicate work. Reserve control-plane
  capacity for Git, Cell replication, pin renewal, cancellation and cleanup.
- **Private outputs.** Keep table files, exchange objects and results in
  separate namespaces. Reauthorize before dispatch, on renewal and during
  delivery. A worker may stage output. Only the owner may publish a result.
- **Bounded lifetime.** Keep the two-minute queue ceiling, 90-second job
  lease, 30-second heartbeat, 720-second background execution limit and
  original 15-minute request binding initially. Use the earliest applicable
  deadline. A new attempt cannot reset the clock.

## P0 Distributed execution

### P0.1 Measure and version the work

**Change first.** Extend [timing](../../../crates/crab-server/src/iceberg/query/timing.rs),
[scan metrics](../../../crates/crab-server/src/iceberg/dependencies/scan/mod.rs)
and [worker frames](../../../crates/crab-server/src/iceberg/scan_plan.rs).
Reuse the phase and error names from [SQL-G](iceberg-sql-production.md#sql-g-diagnostics-and-operations).

1. Attribute planning, queue, read, decode, shuffle, spill, merge and
   publication time separately. Record projected and actual rows and bytes,
   maximum and median partition cost, idle slot time, retries and peak scratch.
   Separate waiting for storage from worker CPU.
2. Classify terminal and retryable failures before retrying. Treat stale
   ownership, revoked access, invalid plans, integrity failures and exhausted
   hard budgets as stop conditions for that attempt. Reconcile ambiguous
   writes through receipts. Retry transient unavailability only inside the
   remaining time and cost allowances.
3. Bind the child protocol, planner, hash function, sort semantics, split
   algorithm, Arrow format and limits to a versioned plan fingerprint.
   Reject incompatible peers before opening data. Preserve the dataset SQL
   and comparison frame contracts. Test malformed and truncated messages.
4. Capture matched local and fleet baselines for uniform files, one large
   file, one hot key, an ordered export and a selective lookup. Add controls
   that require actual peer acknowledgements and reject silent local replay.
5. Measure time from submission to the durable enqueue separately from
   enqueue to dispatch. The current handler can wait up to two seconds
   after enqueue for a running status. Return the committed job ID promptly
   and expose the queued state through polling. Test that losing the HTTP
   response or disconnecting before dispatch leaves one runnable job.

**Gate.** The existing corpus gives identical results. A lost reply, a full
disk and a child exit have distinct observable outcomes. Routine metrics
contain no SQL, key values, user identifiers, paths or per-task labels.

### P0.2 Split hot join work safely

**Owners.** [Mapper and reducer](../../../crates/crab-server/src/sql_worker/exchange.rs),
[placement](../../../crates/crab-server/src/iceberg/scheduler/placement.rs)
and [dispatch](../../../crates/crab-server/src/iceberg/scheduler/mod.rs).

1. Start with plain inner equijoins and additive scalar results. Include
   per-side row counts and encoded sizes per bucket in the accepted map
   receipt. Aggregate after every map has committed. Compute the checked
   product of left and right row counts per bucket as an upper bound on
   candidate pairs. Hash collisions can make the estimate too high.
2. Initially share only one dominant bucket with the lightest reducer.
   Trial trigger of at least 65,536 candidate pairs and twice the combined
   remaining work. Require the helper's own input plus the extra reads,
   scratch, decoded rows and projected output to fit. Cap the reread at
   one additional hot bucket. Prefer ordinary reduction if the cost is
   ambiguous or the projected saving is small.
3. Order the accepted blocks by stable map and batch order. Divide the
   larger side by row ordinal within that stream, alternating between
   the original reducer and its helper. Each sees the complete smaller side.
   The helper also processes its original disjoint bucket once. Bind the
   chosen side, helper and split rule to the sealed inputs on every retry.
4. Every matching pair has exactly one owner because its larger-side row
   has exactly one owner. For 9,000 matching probe rows and 25 build rows,
   expect 112,500 pairs per half and 225,000 total. Preserve null equality
   rules, residual predicates, duplicates, deleted rows and cold keys.
   Keep existing join cardinality and sum overflow proofs.
5. After P0.4, distinguish a hot **key** from a hot **bucket**. Collect a
   bounded candidate summary per map, verify candidates against the sealed
   blocks and refine only overloaded buckets. Repartition colliding cold
   keys with a second deterministic hash. For one heavy key, split the
   probe into bounded ranges and replicate the smaller side within budget.
   If both sides are large, tile the two sets of ranges and execute each
   pair of ranges once. Limit tile count and reread bytes before launch.
6. Preserve a single owner for each final group. Combine associative partial
   states for eligible counts, sums and averages, carrying sum and non-null
   count through the final average. A split grouped join requires another
   combine stage. Keep distinct or non-mergeable states unsplit until their
   semantics and spill limits have separate proof. Never add partial distinct
   counts or average partial averages.

**Gate.** Test uniform, 50%, 90% and 99% hot keys on either side, distinct
keys colliding in one bucket, all-equal and null keys, filters and deletes.
Compare full row multisets and scalar answers against one worker and Spark.
Kill the helper after upload and lose its acknowledgement. Require exact
pairs, bounded extra reads and no second result for a key. For balanced
inputs require no helper reads. For a dominant equal-key fixture require
the busiest half to process at most half the probe rows rounded up.

### P0.3 Merge external sorts in bounded passes

**Owners.** [Ordered worker](../../../crates/crab-server/src/sql_worker/ordered.rs),
[checkpoint streaming](../../../crates/crab-server/src/iceberg/query/streaming.rs)
and [disk reservations](../../../crates/crab-server/src/local_disk.rs).

1. Preserve the eligible single-table background ORDER BY subset and the
   separate [top-N path](../../../crates/crab-server/src/sql_worker/top_n.rs).
   Pool the current 128 checkpoint chunks across the selected width. For
   width W, initially cap each slot at `floor(128 / W)` chunks of 8 MiB
   including framing. Two slots can each use 512 MiB and sixteen retain
   64 MiB each. Leave ordinary reducer limits unchanged.
2. Reserve verified input bytes and a separate bounded allowance for
   intermediate files before starting. Include IPC framing, possible
   dictionary expansion, spill, output buffers and open file limits in
   admission. Charge encoded writes as they happen. Fail closed on overflow,
   short reads, corrupt blocks, schema mismatch or disk exhaustion.
3. Start with fan-in four. Merge groups of up to four sorted Arrow streams,
   carry a lone input forward and repeat until the final group fits. Open
   only the active group as width grows. Apply the same key ordinals,
   direction and null order on every pass. Five runs need one intermediate
   merge and a final merge. Sixteen need four intermediate merges and one
   final merge. Stream the last pass directly into the result writer.
4. Preserve the verified source checkpoints through result publication.
   First use private local intermediates and rebuild them on takeover.
   For more than two levels reserve peak concurrent file bytes separately
   from cumulative spill writes. Reclaim superseded local groups only after
   the successor is complete and the old readers have closed.
5. After P0.4, represent a large merge tree as explicit tasks. Persist a
   level only when its expected replay cost justifies another object write
   and read. Bind each node to ordered child digests, schema, comparator,
   byte lengths and row counts. Reuse sealed nodes after a crash. A root
   must cover every leaf exactly once. Keep the final page, result byte
   and retention ceilings independent of intermediate capacity.

**Gate.** Test 0 rows and 1, 2, 4, 5, 15 and 16 runs, then 17 and 65 logical
runs after paging. Force an actual DataFusion spill and a run exceeding
64 MiB. Check order across page and object boundaries, multiple keys,
aliases, null placement, ties, duplicates and all-empty inputs. Require
byte-independent row equality with a unique final sort key. Otherwise
verify monotonic keys and the full multiset. Interrupt each pass and the
final upload. Local passes add zero object requests on a successful attempt.

### P0.4 Separate logical tasks from worker slots

**Owners.** Extend the [Repository ledger](../../../crates/crab-server/src/cells/repository/iceberg_query.rs),
[reader](../../../crates/crab-server/src/iceberg/snapshot.rs) and
[scheduler](../../../crates/crab-server/src/iceberg/scheduler/mod.rs).
A task is a logical unit of work. A slot is temporary capacity for one
attempt. Start with 256 tasks on four slots, then 4,096 on sixteen.

| Proposed durable record | Contents and bound |
| --- | --- |
| Job root | Existing request binding, actor, pin, plan digest, resource ceiling, stage roots, active lease, deadlines and terminal reference |
| Immutable plan page | Ordered file or row-group ranges, delete references, schema and validator proofs. Up to 128 descriptors or 1 MiB, whichever comes first |
| Stage root | Operator, generation, sealed parent digests, task-page directory, coverage totals and pending, running and completed counts |
| Mutable task page | Up to 128 states subject to the measured Cell document limit. Attempts, grant expiry, worker generation, winner and output reference. Split earlier on byte limit |
| Output receipt | Logical task ID, accepted attempt, input digest, result schema, counts, immutable block index digest and resource charge |
| Cleanup entry | Artifact owner, exact generation, consumer references, earliest reclaim time, charge and deletion progress |

1. Plan from the retained snapshot once. Stream selected inputs into bounded
   pages. Store large immutable descriptors in private storage and commit
   their roots in the Cell. Include file-relative offsets and delete
   coverage. Verify page digests before I/O. Preserve the full-plan
   verification route when a usable generation proof is unavailable, or
   decline the split when equivalence cannot be established.
2. Derive logical IDs from job, stage generation, input digest and exact
   range or bucket. Keep the coordinator lease, worker generation and
   execution attempt **outside** logical identity. A takeover must reuse
   completed work from the old owner while rejecting its late writes.
3. Add bounded claim, renew, complete, retire, seal and cancel commands.
   Batch only compatible commands and check the lease on every mutation.
   Keep a paged ready index and due-time index. Rebuild a dispatch window
   from the first ready pages and expired grants, without loading all tasks
   or listing object storage.
4. Commit a claim before sending it. Each completion atomically selects
   one winner, updates page counters and records references. An identical
   replay returns the winning receipt. Reject a different digest from the
   same attempt. Inspect the receipt before redispatch on a lost reply.
5. Seal only after all live tasks have winners and exact input coverage
   is proved. Check disjoint ranges and totals against the plan, including
   zero-row work. For replicated join inputs check coverage of the pair
   space. Record a stage digest before issuing dependent tasks.
6. Introduce the paged path for scalar reductions first, then top-N,
   ordered runs and exchanges. Compare plans in shadow mode before enabling
   execution. Keep the old format readable until active jobs drain. Never
   execute both schedulers against one live job.

**Worked scan.** For a 1 TiB input of 4,096 distinct 256 MiB files, assume
one task per file and a supported scalar reduction. With 16 slots each
worker would read 64 GiB under even placement. If four slots disappear,
redistribute only pending files. Check remaining bytes and time before
continuing. The survivors may exceed their original per-slot allowance.
Keep the original aggregate limits in the job root and issue bounded
shares from the remainder. Never give each new task a fresh 72 GiB,
16,384 reads or the full row limit. Carry forward spent credits on
takeover and reserve retry work separately within the same ceiling.

```text
pending -> leased -> accepted -> included in sealed stage
   ^          |
   +----------+  expired or returned without a winner

pending -> retired + disjoint pending children  (one transaction)
any unsealed stage -> fenced on cancel or invalidated plan
```

**Gate.** Randomize claim, crash, timeout, split, cancel and completion
ordering with controlled clocks. Test page boundaries, malformed pages,
missing winners and duplicate receipts. With 4,096 tasks and one failed
worker, verify exact coverage, no reread of accepted tasks and bounded
coordinator memory. Measure Cell command bytes, transactions per task,
replication delay and peak page reads during takeover.

### P0.5 Dispatch by available capacity

1. Start with coordinator push over the existing private mTLS route.
   Feed a bounded window of runnable tasks into [peer dispatch](../../../crates/crab-server/src/iceberg/scheduler/mod.rs).
   A free worker can take an unclaimed task from another worker's preferred
   queue. Only the owner can grant it. Keep slot zero optional for a future
   coordinator with no local scan capacity.
2. Start with projected bytes plus row cost. Target a few seconds of work
   per task, then update the estimate from observed bytes per second,
   decode time, delete work and spill by operator and host class. Favor
   locality only if it saves more time than waiting. Bound task creation
   by the job's page and request budgets.
3. Split only unclaimed ranges at verified row-group boundaries. Atomically
   replace the parent with disjoint children and prove their union equals
   the parent. Leave accepted tasks and the sealed exchange partition
   function unchanged. A single oversized group gets an explicit error
   when no eligible machine fits.
4. Add speculation last, disabled by default. Trial one duplicate for a
   deterministic read-only task exceeding twice its comparable peers'
   p95 after at least 20 samples. Require spare quota and a healthy provider.
   Cap additional bytes at 5% of the job budget. Atomically choose one
   winner, fence the loser, cancel its child and reconcile both costs.
   Never speculate result publication or table maintenance.
5. Bound transient retries to two per logical task initially, with jitter,
   independent job-wide retry limits and the original deadline. Keep a
   failed peer out of the current dispatch round. Delay work on fleet-wide
   storage pressure instead of multiplying retries.

**Gate.** Inject a slow peer and double then halve available slots during
a scan. Verify the next unclaimed tasks move, accepted tasks stay fixed and
the watermark for in-flight bytes holds. Under contention, speculation must
yield to ordinary runnable work. Compare p95 completion and cost with
static placement on the same workload.

### P0.6 Bound shuffle, recovery and cleanup

**Owners.** [Shuffle storage](../../../crates/crab-server/src/iceberg/scheduler/shuffle.rs),
[worker exchange](../../../crates/crab-server/src/sql_worker/exchange.rs),
[reader renewal](../../../crates/crab-server/src/iceberg/query/retention.rs),
[wake index](../../../crates/crab-server/src/cells/repository/iceberg_wakes.rs)
and [result publication](../../../crates/crab-server/src/iceberg/query/output.rs).

- Keep tiny replies inline within a fixed stage budget. Pack larger map
  blocks into immutable attempt-specific objects. Store a sparse index of
  nonempty bucket ranges, row counts, checksums, encoded and decoded lengths.
  Share the map allowance across buckets. Never allocate the entire
  mapper-by-reducer matrix on the coordinator.
- Decouple reducer count from scan task count. Select bucket count before
  mapping, subject to the predicted nonempty range GET budget. Split hot
  consumers only through the sealed split plan. Reduce small adjacent
  buckets together where key ownership allows it. Coalesce adjacent ranges
  only within an explicit overfetch allowance.
- Preserve the map barrier. Read one bounded window of accepted blocks per
  reducer under byte credits. Verify identity, offsets, lengths and digest
  before decoding. Release credits as batches drain. Stream or spill
  instead of collecting a stage. Reserve downstream scratch and publication
  capacity so completed maps cannot deadlock the job.
- Reserve object bytes and record write intent before upload. Track live,
  superseded, abandoned and deletion-pending generations. Keep an upstream
  checkpoint until no downstream retry can need it. On terminal commit or
  cancellation enqueue exact object IDs for idempotent deletion. Charge
  pending deletes until confirmed. Preserve the staging sweeper's grace
  period for unacknowledged writes and verify it exceeds the live replay
  horizon before increasing any deadline.
- Give renewals independent scheduling and bounded timeouts under pressure.
  Acknowledge each new reader revision through the Cell. Stop new I/O when
  ownership, retention or quota is uncertain. Resolve ambiguity before
  takeover. A replacement owner must reauthorize, validate parent digests,
  recover accepted work and issue fresh grants only for missing tasks.
- Fence cancel before signalling workers. Terminate and reap children,
  close files, drop permits and release retained readers in that order
  once consumers are gone. Persist unfinished cleanup for alarm-driven
  retry. Keep committed downloads protected through their reader lifetime.

**Gate.** Corrupt one block, truncate an index, lose a PUT reply, reject a
DELETE and restart during cleanup. Require explicit failure or verified
recovery, no partial result, eventual reclamation and no deletion of a
referenced generation. Compare retained bytes and requests with the
[storage budgets](#storage-and-coordination-budgets).

## P1 Dedicated compute and elasticity

### P1.1 Separate service roles

Keep [Crab Server](../../../crates/crab-server/src/server/mod.rs) as the
public entry point. Introduce a compute-only supervisor in the same
package. Reuse the [isolated child](../../../crates/crab-server/src/sql_worker/mod.rs)
and server-owned range reader in both deployment modes.

| Role | Responsibilities | Boundary |
| --- | --- | --- |
| Repository owner | Authenticate, pin, admit, plan, dispatch, recover, seal and serve | Owns Cell mutations and user-visible results |
| Interactive pool | Selective reads and bounded foreground work | Warm floor and short deadlines |
| Background pool | Bulk scans, shuffle, merge and exports | Elastic slots within tenant and provider budgets |
| Maintenance pool | Separately reserved rewrite and validation work | Existing maintenance owner retains commit authority |
| Compute supervisor | Verify grants, acquire resources, run children and stage immutable blocks | No public API, Git ref writes, catalog mutation or terminal publication |
| SQL child | Execute one validated DataFusion task using bounded pipes | No cloud credentials, user paths, direct table functions or fleet authority |

1. Add a worker registry with expiring advertisements under the private
   control plane. Record node ID, boot generation, pool, locality, engine
   capabilities, healthy slots, free scratch and load. Paginate beyond
   today's first 32 Cellar entries. Keep disposable workers out of Cell
   ownership and durability follower placement. Verify a lost worker
   cannot remove an acknowledged Cell log replica.
2. Negotiate a mutually supported task version before dispatch. Bind an
   assignment to destination generation, job, actor scope, stage, attempt,
   input digests, allowed block ranges, expiry and resource grant. Resolve
   storage access in the trusted supervisor through a job-scoped reader.
   Check current authorization on renewal. If scoped reads cannot be
   established, decline the assignment before opening the source.
3. Implement bounded start, progress, renew, cancel, finish and drain
   messages. Accept block references only from the granted attempt.
   Enforce maximum frame sizes and credits in both directions. A dropped
   connection triggers receipt inspection and bounded cancellation.
4. On Linux isolate CPU, memory, process count and scratch by supervised
   job. Budget the DataFusion pool, decode, IPC, compression, shuffle and
   other allocations together. Test forced termination and restart cleanup.
   Preserve [dataset SQL](../../../crates/crab-server/src/api/datasets/sharded/sql.rs)
   and [row comparison](../../../crates/crab-server/src/sql_worker/compare.rs)
   behavior as shared protocol consumers.

**Gate.** Run the same corpus embedded and on dedicated workers. Verify
identical answers, no public worker routes, no credential inheritance,
bounded process exit and no leaked scratch. Disconnect a worker, replace
its generation and reject the old completion. Test certificate rotation
and a protocol mismatch before the first data GET.

### P1.2 Reserve resources per tenant and task

1. Extend [fleet quotas](../../../crates/crab-server/src/iceberg/query/quota.rs)
   and [node capacity](../../../crates/crab-server/src/server/capacity.rs).
   Keep the current coordinator ceilings. Grant a small renewable batch of
   task credits per job under account and organization ceilings. Spend
   them through the Repository Cell so unrelated task completions do not
   serialize on the Directory's shared fairness record.
2. Account for concurrent slots, peak memory, [scratch](../../../crates/crab-server/src/local_disk.rs),
   CPU time, scan and shuffle bytes, object requests, egress and retained
   output. Separate instantaneous reservations from cumulative usage.
   Acquire tenant, repository and host reservations in order, undo in
   reverse and reconcile uncertain releases by grant ID. Child grants
   cannot outlive their parent. Do not reissue expired capacity until
   the old worker has stopped or its enforced deadline has elapsed.
3. Preserve organization fairness, per-account FIFO, weights 1–8 and
   aging for recoverable work. Reconcile estimates using measured work
   across all attempts. Bound each job's outstanding tasks. On a one-slot
   host yield between tasks. Keep interactive capacity available and cap
   bulk SQL separately from compaction, Git and renewal traffic.
4. Run accounting in observation mode first. Simulate saturation of the
   Directory offer board, worker loss and partial reservation replies.
   Move per-tenant counters to their owning authority only if measured
   contention requires it. Keep one authoritative writer per counter
   through migration.
5. Expose queue reason, task progress, retries, spill, cancellation and
   expiry in the [Tables workbench](../../../packages/ui/src/features/repository/table-workbench.tsx).
   Preserve HTTP 429 for quota and 503 for temporary capacity pressure
   with retry guidance. Accepted jobs keep their IDs. Never send users
   private worker addresses or object keys.

**Gate.** Saturate at least four organizations through different owners.
Verify no double grants or negative balances. At equal cost and sustained
contention, compare weight 1 and 3 service shares over ten-minute windows,
targeting a ratio of 2.4–3.6 while both remain eligible and aging is
inactive. Test aging separately. Publish oldest wait and all refusals.

### P1.3 Add and remove workers safely

Implement manual resize first in the [Helm deployment](../../../crates/crab-server/deploy/helm/crab-server/README.md).
The existing server CPU autoscaler changes application replicas. Give
each compute pool a separate deployment, desired count and single scaling
authority. Keep minimum and maximum capacity, target drain time and cost
ceilings in the existing deployment configuration.

1. Register a boot generation, validate its storage and protocol capabilities,
   run a readiness task, then advertise free slots. Count starting workers
   separately. Late heartbeats cannot restore a retired generation.
2. Every 15 seconds estimate eligible backlog in slot-seconds from pending
   work **after** quota and dependency checks. As a starting controller use
   `needed slots = busy slots + ceil(backlog seconds / target drain seconds)`.
   Divide by measured slots per healthy worker and round up. Clamp by pool
   limits, pending starts, provider capacity and budget. For 8 busy slots,
   120 slot-seconds queued, a 30-second target and 4 slots per worker,
   request 3 workers total.
3. Trial scale-out after two consecutive overloaded samples. Gate it on
   queue age and healthy storage and Cell latency. Do not scale out for
   quota-blocked jobs, a single unsplittable task or storage throttling.
   Keep a warm floor if startup would exceed the queue deadline. On missing
   metrics hold capacity and alert.
4. Trial scale-in after ten quiet minutes. Drain one generation at a time,
   remove it from dispatch, finish or return grants within a deadline,
   fence unfinished attempts, reap children and retire. Never terminate
   the only eligible worker for a live plan without a replacement.
5. Compare shadow recommendations to manual scaling under load. Enable
   only the background pool first. Add interactive scaling after cold-start
   trials. Keep maintenance on a separately measured cap until publication
   and Git latency gates pass.

**Gate.** Resize 4 → 16 → 4 workers under a live job, interrupt a drain,
then repeat with 32 registered workers. Require unchanged pinned results,
no lost grants, no movement of Cell ownership due to compute resize and
no scale-out loop during a simulated provider slowdown. Record time to
first new task, idle cost and cost per completed query.

### P1.4 Admit work beyond the initial time and output limits

Keep this change separately reversible. Start only after P0 recovery and
P1 reservations pass. Do not advertise a larger service tier by raising
the worker timeout or result constant alone.

1. Separate the request deduplication deadline, maximum queue age, job
   deadline, attempt lease, task grant and result expiry in versioned
   records. Persist an absolute service deadline at acceptance. Retain
   the submission binding at least through that deadline plus the agreed
   client retry interval. Update pruning, wake selection and takeover
   checks together. Existing jobs keep their original deadlines.
2. Admit longer jobs only when retained-reader renewal, quota renewal,
   storage request limits, staging grace and cleanup cover the new
   lifetime. Refresh short task grants within the remaining job time.
   Keep per-task CPU and RPC bounds. Schedule another task only if it
   can safely finish or checkpoint before expiry. Exercise an owner loss
   on each side of the old 15-minute boundary.
3. Page the [result index](../../../crates/crab-server/src/iceberg/query/result_pages.rs)
   under an immutable root. Reserve projected ciphertext, per-page
   overhead, index bytes and retry overlap before dispatch. Enforce actual
   charges incrementally. Add independent job, repository and tenant
   ceilings. Preserve access checks, ordered download, cancellation,
   download leases and cleanup across index pages.

**Gate.** Run for longer than the original binding, then kill the owner.
Reopen the same job, verify the full 1 GiB plaintext export against the
reference and reclaim it after expiry. A replay before or after the old
deadline cannot create a second accepted job within the new binding.

## Storage and coordination budgets

Use the [current request accounting](iceberg-query.md#storage-and-coordination-cost)
as the control. Count logical requests and actual provider operations,
including range GETs, conditional retries, version retention and failed
attempts. Measure metadata, Git capture, Cell durability and data traffic
separately. The following examples are planning budgets before retries.

| Operation | Budget and example |
| --- | --- |
| Idle scheduling | Zero table GET, HEAD, LIST, PUT or DELETE. Measure registry heartbeats, due alarms and bounded repair work separately. |
| Planning | One metadata GET, one manifest-list GET and one GET per selected manifest on a cold basic scan. Three GETs with one manifest. Count deletes, footer probes and proof fallback separately. No per-peer full manifest walk on verified pages. |
| Task pages | For 4,096 tasks at 128 per page, 32 full descriptor pages if the byte limit permits. At most one PUT and one verification GET per immutable page. Count one GET per distinct page per cold consumer, plus eventual DELETE. Measure repeated fetches. |
| Broad scan | At 256 MiB per file with two header and tail reads plus sixteen 16 MiB data ranges, 100 GiB costs 7,200 data GETs and 1 TiB costs 73,728. Shared footers, large footers, masks and retries are additional. |
| Ordinary shuffle | For M external map packs and B nonempty map-to-bucket edges, budget M PUTs, up to M verification GETs, B range GETs and M DELETEs. With 256 packs and 16 dense buckets that is 4,096 range GETs. A two-way helper adds at most 256 more for one bucket in this layout. |
| Ordered checkpoints | K private chunks cost K PUTs, up to K verification GETs, K merge GETs and K DELETEs. For 128 full chunks, retain 1 GiB before replicas. A failed local merge can reread 128 chunks. Charge persisted intermediate levels by the same formula for their own chunk counts. |
| Result delivery | For 16 objects, allow 16 PUTs, up to 16 verification GETs, 16 GETs per cold full download and 16 logical DELETEs. A page confined to one object needs one range GET. Account for the Cell manifest separately. |
| Known immutable blocks | Zero HEAD and LIST on the normal lookup path. Record paginated sweeper LISTs, cleanup retries and retained old versions outside the successful lookup budget. |

Track data transferred, decompressed bytes, peak and cumulative scratch,
object byte-hours and cross-zone traffic. At 1,000 jobs a day averaging
256 MiB stored for 24 hours, plan for 250 GiB across the fleet before
overlap, stale versions and incomplete attempts. Reserve against each
repository's own ceiling. Do not infer that a single repository can retain
that load.

Instrument claim batch size, renewals, completion writes, seal latency,
replicated bytes and outstanding cleanup per job. A batch of 32 claims
would need at least 128 claim mutations for 4,096 tasks. Measure actual
fill and completion traffic. Reject designs that rewrite the full graph
on each completion, introduce per-file HEAD requests or make idle work
proportional to repository count. Add request-count assertions at the
[storage observer](../../../crates/crab-server/src/iceberg/dependencies/versions.rs)
and command-count assertions at the Cell boundary.

## P2 Production qualification

### P2.1 Build a reproducible test ladder

Pin the server revision, lockfile, SQL engine, Cellar, reference engine,
generator seed and expected results. Use a disposable storage root.
Separate results for local emulation, separate processes on one host
and physically separate machines.

| Level | Extend | Required evidence |
| --- | --- | --- |
| State machines | [Ledger](../../../crates/crab-server/src/cells/repository/iceberg_query.rs), [scheduler](../../../crates/crab-server/src/iceberg/scheduler/tests.rs) and [worker tests](../../../crates/crab-server/src/sql_worker/tests.rs) | Randomized state transitions, exact pair and range coverage, deterministic retries and bounded readers |
| Authenticated HTTP | [Native query fixtures](../../../crates/crab-server/src/iceberg/tests/preview/query.rs) and browser workbench | Real children, remote task counts, visible job state, downloads, fresh and revoked grants, no fallback masking a test |
| Process failures | [Recovery suite](../../../crates/crab-server/tests/qualify_iceberg_recovery.py) and [peer tests](../../../crates/crab-server/src/server/peer_e2e_tests/iceberg.rs) | Kill real processes at each commit boundary, verify storage request counts, cleanup, restore and the original Git revision |
| Physical input | [Corpus generator](../../../crates/crab-server/tests/iceberg_physical.py) and [scale tests](../../../crates/crab-server/src/iceberg/tests/preview/scale.rs) | Independent data files, full decoded checksums, measured range bytes, tenant and Git controls |
| Release fleet | [Deployment qualification](../../../crates/crab-server/tests/qualify_cellar_kubernetes.py) and [architecture workflow](../../../.github/workflows/architecture.yml) | Release builds, production TLS, durable Cell storage, separate workers, isolated S3, both versioning modes and retained machine-readable reports |

For a baseline smoke test, run from the repository root with the
[server build prerequisites](../../../crates/crab-server/README.md#from-source).
These commands select existing tests at #1145. They do not exercise
dedicated worker deployment.

```sh
npm ci --prefix packages/ui
npm run build --prefix packages/ui
cargo build -p crab-server --locked --bin crab-server
cargo test -p crab-server --locked --bin crab-server sql_worker::
cargo test -p crab-server --locked --lib cells::repository::iceberg_query
RUST_MIN_STACK=8388608 cargo test -p crab-server --locked --lib \
  -- --ignored --test-threads=1 \
  distributed_skew_splits_the_dominant_file_beside_an_intact_neighbor \
  distributed_external_sort_interleaves_runs_across_chunks_and_keeps_duplicates
```

Require both ignored cases to execute. Add the new P0 and P1 cases by
exact name to CI with a zero-test guard. Run the provider and process
drills separately. Link raw evidence to the build and publish summarized
results in the [qualification report](iceberg-scale-qualification.md#evidence-required-before-promotion).

### P2.2 Run the release matrix

1. **Controls.** Measure Git alone, Git with idle compute, one embedded SQL
   worker, fixed-width distributed execution and elastic execution on the
   same hardware. Record worker processes separately from machine count.
   Keep the control-plane topology and object-store region constant.
2. **Scale.** Use 3, 8, 16 and 32 physical worker hosts. Compare 1, 4 and
   16 concurrent workers where capacity permits. Use 32 for concurrent
   jobs and churn before enabling wider single queries. Compare 100 GiB
   and 1 TiB of distinct Parquet objects at 128–512 MiB per file plus
   small files, uneven group sizes, deletes and changing branches.
   Treat 10 TiB as a separate extension after the 1 TiB gates.
3. **Check feasibility first.** A 1 TiB full scan in 720 seconds needs
   at least 1.42 GiB/s sustained before overhead. Today's 72 GiB per
   independent background partition cannot cover it at width four. Use
   equal admissible inputs for speedup comparisons. Record budget
   rejections. Prove cumulative scan, row, request, reader and retry
   limits before enabling more tasks or longer jobs. Never extrapolate
   throughput from a metadata count.
4. **Correctness.** Compare embedded, pooled and recovered results at the
   same snapshot against Spark using the [Iceberg parity plan](iceberg-parity.md).
   Include averages, overflow boundaries, delete masks, field evolution,
   filtered joins, empty partitions, repeated values and every ordering
   mode. Compare types, nulls and row multiplicities. Declare numeric
   tolerances only where the SQL contract allows them.
5. **Throughput.** Run at least five cold and five warm repetitions per
   size and width, reporting each trial, median throughput, speedup,
   efficiency, saturation point and cost per successful query. Use larger
   request populations for percentiles. Stop widening when marginal
   throughput no longer justifies measured cost.
6. **Soak.** Run 24 hours with 64 active users across at least four
   organizations, eight simultaneous heavy scans, one noisy tenant,
   weighted queues, interactive lookups, external sorts, Git pushes and
   fetches, appends, tagged reads, compaction, result rotation and expiry.
   Use enough distinct repositories to respect hard quotas. Include a
   burst above those quotas. Repeat with a slow provider.
7. **Result boundary.** Exercise the largest admissible export, then one
   page and one byte over the configured ceilings. Reopen by ID after
   restart and 1,000 later submissions. Gate the full 1 GiB export target
   on [SQL-B](iceberg-sql-production.md#sql-b-results-and-history) supporting
   the encrypted size, temporary overlap and page count. Until then record
   this target as blocked and publish the tested smaller limit.

### P2.3 Fault and recovery drills

| Inject | Required outcome |
| --- | --- |
| Lose HTTP 202, change the branch, retry the same request | One accepted job at the original commit. A different body conflicts. |
| Kill a mapper before receipt, then after receipt but before reply | Only missing work retries. The accepted map is reused. Orphan bytes drain. |
| Kill the coordinator after the map barrier, in a merge pass and during publication | Original job and sealed inputs survive. No partial export. One winning manifest. |
| Partition a worker past expiry, then reconnect its old generation | New owner progresses and rejects the old completion. No quota overshoot. |
| Lose a reader renewal reply during compaction or GC | Resolve the acknowledged revision or stop safely. No referenced input is collected. |
| Exhaust scratch, hit a memory limit, throttle storage or stall Cell replication | Bound retries and buffers, classify the failure, preserve control work, reap the child. |
| Revoke a grant between pages or race cancellation with finish | Deny further unauthorized reads. The durable terminal winner determines delivery. |
| Restore a consistent backup into isolated storage | Fence the previous deployment. Revalidate ownership, pins, encryption keys, manifests, byte charges and cleanup before reopening. |

### P2.4 Promotion criteria and operations

Use the [SQL service targets](iceberg-sql-production.md#proposed-acceptance-targets)
with the following additional gates. A percentile includes queue time
where applicable. Report attempts, completions, refusals, cancellations
and timeouts separately. Dropping slow clients invalidates a trial.

| Signal | Proposed pass condition |
| --- | --- |
| Correctness and authority | Zero unexplained differences, missing or duplicate rows, stale publications, unauthorized reads or lost acknowledged jobs |
| Interactive service | Background durable acknowledgement p95 below 2 s. Selective lookup to first usable page p95 below 5 s. At least 1,000 samples per class |
| Recovery | With spare capacity, p95 below 120 s from owner loss to resumed work across at least 30 injections. Also report time to completion and worst case |
| Git impact | Push and fetch p95 each regress less than 10% relative to matched Git-only runs |
| Scaling | On a compute-bound 100 GiB control, target at least 2.5× throughput at four workers versus one. Enable larger widths only with a recorded benefit and accepted cost ceiling |
| Fairness | No quota overshoot, starvation or expired eligible waiters inside advertised capacity. Check weighted shares and oldest age by class |
| Cleanup | No outstanding child, reader or permit after drain and lease expiry. Reconcile failed deletes within one hour of becoming eligible with healthy storage. Verify retained versions separately |
| Durability | Pass the applicable [Cellar fleet recovery requirements](../../../crates/crab-server/CELLAR.md#fleet-durability) and restore drill for the exact deployment |

Expose bounded counters and histograms through [server metrics](../../../crates/crab-server/src/metrics/mod.rs).
Record queue age, ready versus leased tasks, reservation failures, worker
starts, exit classifications, p95 stage latency, read amplification, spill,
wasted attempts, renewal margin, drain age and cleanup bytes. Keep task
identifiers in access-controlled diagnostics. Report p50, p95, p99, counts,
timeouts and cost per successful job including failed attempts. Record
hardware, topology, network, region, provider pricing assumptions and
quotas with each run.

| Operator signal | First action |
| --- | --- |
| Queue age rises with healthy provider and spare tenant budget | Check compatible slots and starting workers, then raise the pool within its cap |
| Lease margin falls below one renewal interval or storage retries spike | Pause speculation and new bulk dispatch, protect renewals, inspect Cell and provider latency separately |
| Spill or deletion backlog approaches its reservation | Stop new large sorts, reconcile exact object references and verify scratch cleanup |
| Digest mismatch, unauthorized read or conflicting winner | Stop affected admissions and delivery, preserve evidence, fence owners and pause uncertain deletion |

## Review and rollout order

| Review | Deliverable | Prerequisite and proof |
| --- | --- | --- |
| 1 | Instrumentation, protocol fixtures and cost baselines | Run existing local, peer, browser and recovery controls |
| 2 | One hot bucket and one helper | Review 1. Exact pair counts and helper failure drill |
| 3 | Pooled sort chunks and bounded local passes | Review 1. Five-way merge, forced spill and interrupted upload |
| 4 | Paged graph, claims and scalar scheduling | Review 1. Shadow coverage, then 256 tasks on four slots |
| 5 | Credit-limited exchange and durable cleanup | Reviews 2–4. Sparse ranges, stale writes and cleanup restart |
| 6 | Adaptive dispatch, hot-key refinement and durable merge levels | Reviews 4–5. Prove each operator independently with 4,096 tasks before speculation |
| 7 | Dedicated supervisor and private capability protocol | Review 4. Embedded parity and generation replacement |
| 8 | Tenant reservations and manual pool resize | Reviews 5 and 7. Quota, drain and Git isolation trials |
| 9 | Background autoscaling and interactive canary | Reviews 6 and 8. Shadow decisions, burst and scale-in drills |
| 10 | Longer jobs and paged result indexes | Reviews 5 and 8. Cross the old expiry and verify the larger export before enabling this tier |
| 11 | Deployment evidence and recovery runbook | Reviews 1–9 and 10 for the larger tier. P2 matrix, 24-hour soak and restore |

**Cutover.** Use a coordinated fleet upgrade for any change to the
[private Cellar envelope](../../../crates/crab-server/CELLAR.md#private-peer-envelope).
Worker capability negotiation alone cannot make mixed Cellar versions
safe. Deploy compatible record readers and cleanup first. Canary one
repository and operator at a time. Compare the same pinned inputs before
expanding to one organization and then the qualified pool.

**Rollback.** Stop new admissions to the affected mode and disable scaling.
Drain compatible jobs or fence them. Keep the matching readers, worker
version, result keys and cleanup process until the last dependent artifact
expires or migrates. Route only new queries that fit embedded limits to
local execution. Restore the prior binary after compatibility is proved.
Publish a support matrix of tested operators, byte limits, concurrency,
storage and deployment modes. Everything else remains in preview.
