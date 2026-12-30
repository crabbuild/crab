# Production plan for server-side SQL in Crab Tables

**Status — first implementation in progress.** Baseline `0e36518a7` on the Iceberg
development branch. Server SQL remains in preview. New endpoints, records,
limits and service objectives below are proposed until demonstrated on a
recorded deployment.

Crab Server should let a team submit a query against a Git revision, close
the browser, lose a coordinator, and reopen the same job to download the
correct rows. A long scan must leave capacity for Git publication, repository
ownership and other teams' interactive queries.

Start with read-only SQL over managed v2 Parquet on self-hosted S3. Preserve
the current v3 preview and qualify v3 separately. Keep DataFusion, Arrow,
the native Iceberg reader and Repository Cells. Use the same execution
contract for a single server and a dedicated compute fleet.

## Scope and release order

The [worker design](iceberg-query.md#native-worker-preview) describes the
current protocol. This plan sets the implementation order for the proposed
asynchronous workflow. The [catalog design](iceberg-tables.md) covers publication, access policy,
table maintenance and retention.

| Milestone | First reviewable change | Dependencies | Promotion evidence |
| --- | --- | --- | --- |
| [SQL-A](#sql-a-durable-jobs-and-recovery) | Persist recoverable local jobs at acceptance | Current Cell and retained reader | Restart immediately after HTTP 202 |
| [SQL-B](#sql-b-results-and-history) | Seal and page private Arrow output | A job identity and fencing | Download after history eviction and owner loss |
| [SQL-C](#sql-c-admission-and-isolation) | Account for queued and running work across replicas | A queue, G measurements | Mixed tenants and Git under pressure |
| [SQL-D](#sql-d-independent-compute-workers) | Negotiate capabilities and drain a remote worker | A leases, C reservations | Rolling upgrade and worker loss |
| [SQL-E](#sql-e-distributed-execution) | Separate logical tasks from concurrent slots | A checkpoints, C budgets, D protocol | Retry one split in a physical 1 TiB scan |
| [SQL-F](#sql-f-sql-coverage-and-correctness) | Add typed AVG with reference answers | Start locally now, qualify each distributed form with E | Spark differential suite |
| [SQL-G](#sql-g-diagnostics-and-operations) | Classify worker failures and measure queue time | Start before A | Failure drills and release report |

Ship A, B, C and G together for the first reliable single-server background
service. Gate the distributed service on D and E. Enable each F feature only
for execution modes that pass its correctness and resource tests. Keep
writes, cross-repository joins, arbitrary functions, JDBC/ODBC and shared
result caching outside this release. A compute grant conveys no write access.

### Implemented increments

The [native worker preview](iceberg-query.md#native-worker-preview) tracks
the implemented subset. SQL-G adds bounded exit reasons and phase timings.
SQL-A covers opt-in local restart, owner-scoped receipt lookup and
cancellation. The [SQL wake index](../../../crates/crab-server/src/cells/repository/iceberg_wakes.rs)
shares the Repository alarm with issue transfers and Actions. A bounded
dispatcher handles due work independently of table maintenance. The Cell fences late publication and
the workbench refreshes the winning state. Per-attempt progress, immediate
peer interruption and durable cleanup tracking remain open. SQL-B streams local background SQL and eligible distributed groups and joins in up to 4,096 independently decodable
Arrow pages of at most 1,000 rows. The shared 1 GiB repository budget
includes encrypted chunks and pending deletion. Favorites, individual deletion and background comparisons
share the private history window. The workbench requests one page at a
time with an explicit full export. Repository alarms reclaim interrupted
uploads, expire results after 24 hours and expire ordinary receipts and
statements after seven days. Favorites preserve metadata only. Encrypted SQL objects survive
rollover by run ID. The Cell records upload intent, publication, byte charges
and retryable deletion. Archived history pagination,
comparison storage and backfill for inactive pre-upgrade accounts remain open.
Opted-in background jobs persist their own reader revision and renew it
on the job heartbeat and on takeover. A stalled or ambiguous renewal can
still stop the job. Independent renewal scheduling remains open.
SQL-C reserves interactive capacity and adds fleet-wide account and
organization coordinator limits through the Directory Cell. Recoverable SQL
uses a durable per-repository queue with per-account ordering and a two-minute
wait limit inside the five-minute capture lifetime. The Directory ranks concurrent offers across hosts
by organization and weighted account time with aging. It reconciles
the estimate on release. Task resource accounting and per-tenant
sharding remain open. SQL-D versions child startup. SQL-E
refills available peers as tasks finish and streams disjoint reducer checkpoints into private results. SQL-F adds integer
column averages with mergeable sum and count checkpoints for eligible
single-table scalar queries. Grouped averages exchange the input rows.
Single-table [ordered limits](iceberg-query.md#native-distributed-execution)
merge bounded candidates from independent scans. Eligible background
[external sorts](iceberg-query.md#distributed-external-sorting) merge
checkpointed Arrow runs from local disk in passes of up to four inputs.
The 1 GiB checkpoint budget is divided among active sort slots.
Placement splits a dominant file into row groups and considers remaining
row capacity. Eligible joins can
[share multiple hot buckets](iceberg-query.md#sharing-a-hot-join-bucket)
using disjoint pairs of reducers. A final worker recombines grouped counts
and integer sums. An idle peer can accept a slot declined
before execution. With more than four ordered runs, only the smallest runs
needed to reach the final fan-in pass through intermediate files. A lost
child can restart once from verified local runs before the final pass.
The [elastic execution plan](iceberg-sql-elastic-execution.md) covers
key-level collision detection, more logical tasks than slots and sustained mixed-fleet
qualification. These remain open.
All release gates below remain open.

### Constraints at the baseline

| Path | Existing behavior | User-visible consequence |
| --- | --- | --- |
| [Submission](../../../crates/crab-server/src/iceberg/query/mod.rs) | Recoverable SQL commits the queue entry and binding before worker admission. Other modes acquire capacity first. | Git capture and queue limits can still reject a request before HTTP 202. |
| [Recovery](../../../crates/crab-server/src/cells/repository/iceberg_query.rs) | A registered distributed plan can resume. Local execution and the period before plan registration lack that checkpoint. The lease is 90 seconds and request retry window is 15 minutes. | Repeating a lost acknowledgement can return the original run ID even when the job is interrupted. |
| [History](../../../crates/crab-server/src/cells/repository/iceberg_history.rs) | 24 entries per account and repository, active entries and six favorites protected. | SQL exports survive rollover by ID. Comparison results can rotate early. Ordinary history expires after seven days. |
| [Worker](../../../crates/crab-server/src/sql_worker/mod.rs) | One child per execution, one DataFusion target partition, 128 MiB operator pool, 512 MiB spill reservation. Foreground results buffer up to 10,000 rows and 4 MiB. Local and disjoint exchange background output streams. | A valid analytical query can exhaust a worker or finish without a usable background result. |
| [Admission](../../../crates/crab-server/src/iceberg/query/admission.rs) | Four active runs and eight queued per repository. Two executing per account and three per organization across the fleet. | Waiting limits are per repository. Fleet scores share one bounded Directory document. |
| [Scheduler](../../../crates/crab-server/src/iceberg/scheduler/mod.rs) | Up to 16 partitions for selected scalar reductions and hash exchanges. Other plans can stay local. | A large input or skewed key can overload one task. |
| [SQL validation](../../../crates/crab-server/src/sql_worker/mod.rs) | One read-only statement, one or two inputs, 8 KiB of SQL, restricted expressions and joins. | Dataset SQL and Iceberg SQL expose different subsets through the shared worker. |

The [scale trials](iceberg-scale-qualification.md#wide-shuffle-and-physical-scan-qualification)
recorded 102.45 GiB of distinct files and 13,600 range reads on a local
fixture. An [earlier mixed RustFS trial](iceberg-scale-qualification.md#fleet-durability-on-local-rustfs)
lost leases on Cellar 0.2.4. Repeat on the pinned release candidate with
independent capacity for control writes. Neither result establishes current
cloud availability.

### Trace a background query

1. A user selects `dev` and submits a join. Resolve both tables from one
   retained Git view. Persist the request identity, actor, exact commit,
   recoverable input and queue entry before returning the run ID.
2. An authorized coordinator claims a renewable attempt, reopens the
   captured view and binds each table UUID, schema and snapshot. Record
   the plan fingerprint before dispatch. A later push to `dev` cannot
   change the input.
3. Workers consume only assigned ranges. A replacement owner validates the
   pin and fingerprint, reuses verified checkpoints and retries missing
   work. A local job without checkpoints restarts from the pinned inputs.
4. The winning attempt publishes one result manifest through the Cell.
   An authorized user reads the same pages after reconnecting. Expiry
   closes delivery before cleanup removes the bytes.

```text
Browser → SQL API → Repository Cell → queue → coordinator
                         ↑                       │
                   fenced receipts         planned tasks
                         │                       ↓
                  private results ← Arrow ← workers
                                               │
                                    authorized range reads
                                               ↓
                                   retained Iceberg snapshot
```

## SQL-A Durable jobs and recovery

**Owners.** [Routes](../../../crates/crab-server/src/iceberg/browser.rs),
[coordinator](../../../crates/crab-server/src/iceberg/query/mod.rs),
[Cell ledger](../../../crates/crab-server/src/cells/repository/iceberg_query.rs),
[batching](../../../crates/crab-server/src/iceberg/query/batch.rs) and
[retained views](../../../crates/crab-server/src/iceberg/snapshot.rs).

### A1. Separate a job from its execution attempts

Keep the existing UUIDv7 request key for idempotency. Give the job one
stable public run ID independent of every coordinator lease. Preserve the
IDs of existing background receipts. Use Cell time for all durable deadlines.

| Proposed record | Required fields and invariant |
| --- | --- |
| Request binding | Repository, ownership epoch, placement generation, issuer and subject, request ID, canonical digest, run ID and retry expiry. Reject changed SQL, inputs, mode or retention options under the same key. |
| Job | Version, run ID, commit, retained capture identity, workload class, state, revision, cancellation flag, submission time, queue and execution deadlines, resource ceilings and terminal outcome. |
| Execution input | Private, encrypted SQL and bindings for active recovery. Record the input digest and execution semantics version. Remove after terminal settlement independently of optional statement history. |
| Attempt | Monotonic generation, lease ID, owner generation, expiry, heartbeat, attempt count, retry time, reservations and last bounded error. Only the live owner can change execution state. |
| Plan and tasks | Immutable fingerprint, per-alias UUID, metadata identity, schema, snapshot, ordered task page digests, accepted outputs and progress counters. |
| Indexes | Ordered due work, actor history, request expiry, result expiry and cleanup debt. Update affected indexes in the same transaction as the job. |

Keep job summaries small. The current Cell document ceiling is 128 KiB.
Store large plans, output and shuffle payloads outside the summary. Page
indexes and inspect only bounded batches. Preserve batched claim and finish
isolation when a sibling request fails. Register new commands in repository
[schema](../../../crates/crab-server/src/cells/repository/schema.rs) and
[dispatch](../../../crates/crab-server/src/cells/repository/dispatch.rs).

### A2. Make acceptance recoverable

1. Validate the request, current membership, compute and S3 access. Apply
   bounded submission admission before Git capture. Check for an existing
   request before expensive work, then recheck atomically at insertion.
2. Use the current visible Git view, including accepted pushes awaiting
   installation. Acquire a provisional retained capture under the existing
   GC barriers. Give it an expiry and a unique identity for this submission.
3. Commit the binding, job, recovery input, capture reference, queue entry
   and next wake together. Acknowledge only after the durability gate.
   On competing submissions release only the losing provisional capture.
   On an ambiguous commit read the binding before releasing protection.
4. Extend [reader retention](../../../crates/crab-coordination/src/read_retention.rs)
   to support durable handoff and renewal through queueing, retries and
   execution. Verify a successor's protection before retiring its predecessor.
   Bound queued pin age. If continuous protection cannot be proved, stop
   reads and fail the job with `INPUT_EXPIRED`. Never resolve the branch again.
5. Reauthorize before binding, dispatch, recovery, completion and each
   delivery. Bind explicit time travel to the recorded snapshot schema.
   Persist the resolved identities before any data task. Reject drift on
   replan, including changed file generations or a reused table name.

The active recovery input can include SQL literals even when statement
history is disabled. Explain that distinction at submission. Keep it
inaccessible to history readers. If policy forbids storing executable SQL,
offer foreground execution only. Audit the policy decision without literals.

#### Keep the reader claim alive across owner loss

Reuse `ReadRetentionLease::renew_acknowledged` and the
[retention runtime](../../../crates/crab-coordination/src/read_retention_runtime.rs).
The provider TTL is 300 seconds. A holder stops relying on a claim after
150 seconds and ordinarily starts renewing after about 50 seconds. Losing
a coordinator just before renewal and waiting another 90 seconds for its
job lease can leave less than ten seconds for claim takeover.

- Persist each acknowledged incarnation and sequence under a fenced pin
  owner. Schedule renewal separately from execution. Give a replacement
  pin owner a proposed 20-second takeover deadline after a missed renewal.
  Use provider time and the existing conservative read deadline.
- On ambiguous provider writes or a lost Cell acknowledgement, quarantine
  the old owner. Resume only from a provably live, acknowledged capture.
  A stale sequence cannot become authority by observing a later revision.
  Avoid extending an unrelated shared local reader when recovering a job.
- Exercise death before and after the conditional PUT and before and after
  the Cell update. Delay responses across the conservative deadline. Prove
  all workers stop consuming input on loss and that GC cannot collect a
  file while a valid reader is using it.

### A3. Drive recovery independently

[Maintenance](../../../crates/crab-server/src/iceberg/maintenance/mod.rs)
at the baseline waited ten seconds between batches and requests eight repositories
at a time. With 1,000 repositories all owned locally, 125 waits alone take
1,250 seconds. This exceeds the 900-second retry window before any query
or compaction work.

1. Add the earliest SQL deadline to the minimum in the shared Repository
   [alarm scheduler](../../../crates/crab-server/src/cells/repository/mod.rs).
   Preserve issue transfer and Actions deadlines. Recompute after every
   change to due work, including cancellation and empty queues.
2. Follow [Actions recovery](../../../crates/crab-server/src/cells/application/action_recovery.rs).
   Persist a bounded retry deadline before sending a wake to the host.
   Never await SQL, provider I/O or a command back to the same Cell inside
   its alarm. On a full channel leave a durable retry. Coalesce duplicate
   wakes by repository and verify the current owner on receipt.
3. Run a separate bounded SQL dispatcher. On startup and ownership transfer,
   reconcile overdue jobs from the durable index. Keep a low-rate repair
   pass over active queue shards. Retire query takeover from the maintenance
   loop after shadow comparisons show equivalent or earlier delivery.
4. Start with the existing 90-second lease and 30-second renewal cadence.
   Renew queued input protection independently. Use separate deadlines for
   admission, queueing, execution, attempt, deduplication and result expiry.
   Start with a five-minute background queue deadline and preserve the
   45-second foreground and 720-second background execution limits. Retain
   the request binding at least through terminal settlement and the
   original retry window. Keep the UUIDv7 freshness check for new jobs.
   Retries consume the original elapsed and byte budgets.
5. Start with three attempts total and bounded exponential backoff with
   jitter for transient failures. Reconcile ambiguous checkpoint and finish
   writes by identity before retrying. Stop on invalid SQL, lost input,
   revoked permission, corrupt data or exhausted budgets.

### A4. Publish the job API and cancellation contract

Paths below are relative to `/api/repos/{owner}/{name}`. Keep the existing
foreground Arrow response, `?explain=true`, background acknowledgement and
history reads. Extend the singular submission route to avoid two admission
implementations. Preserve foreground disconnect cancellation.

| Operation | Proposed contract |
| --- | --- |
| `POST /tables/query?background=true` | Return HTTP 202 with the stable `id` after durable acceptance. Identical retries return the same ID. A conflicting binding returns 409. |
| `GET /tables/queries/{id}` | Return state, revision, pinned inputs, queue reason, progress, deadlines, attempts, sanitized failure and result availability. Include a polling delay. |
| `DELETE /tables/queries/{id}` | Record cancellation idempotently. Return the current state if completion already won. |
| `GET /tables/queries/{id}/results?cursor=…` | Read one immutable page after current authorization. Return a bound next cursor and expiry. |
| `GET /tables/queries/{id}/export?format=arrow` | Stream the sealed result with bounded buffering. Stop on disconnect, permission loss or expiry. |

Use existing [access checks](../../../crates/crab-server/src/iceberg/query/access.rs),
repository mutation headers, owner routing and `no-store` responses. Keep
SQL mutations out of webhook delivery. Hide other actors' jobs. Return
410 for an expired result only to a caller entitled to see its receipt.
Keep result availability separate from the terminal job outcome.

```text
queued → planning → running → sealing → completed
   ↑          │         │         │
   └── retry_wait ←─────┴─────────┘
active → cancelling → cancelled
active → failed
```

All state changes compare the expected job revision and applicable attempt
generation. Cancellation fences publication immediately, stops new reads
and dispatch, signals peers and drains or kills children. Reap children
before returning scratch and worker permits. Release the input pin after
all readers drain or are fenced. Persist cleanup obligations across crashes.
A completed job stays completed if cancellation arrives later.

**Exit.** Lose the HTTP acknowledgement, kill the owner immediately after
202, during local planning, after one distributed task and after manifest
upload. Advance and delete the branch, compact the table and run a scoped
GC fixture. Require the original inputs, one terminal outcome, zero stale
publications and no leaked claims. On healthy replacement capacity target
p95 under 120 seconds from coordinator loss to resumed execution, including
a 1,000-repository test with compaction stalled.

## SQL-B Results and history

**Owners.** [Worker encoder](../../../crates/crab-server/src/sql_worker/mod.rs),
[result delivery](../../../crates/crab-server/src/iceberg/query/history.rs),
[storage keys](../../../crates/crab-storage/src/layout.rs),
[query client](../../../packages/ui/src/features/repository/table-query.ts)
and [workbench](../../../packages/ui/src/features/repository/table-workbench.tsx).

### B1. Stream and seal results

1. Add a versioned output stream to the worker protocol. Send a schema,
   bounded Arrow record batches, then a final frame with row and byte
   counts. Bound frame length, decoded size and buffered frames. The
   coordinator grants more output credit only after consuming a frame.
   Preserve the bounded foreground response until clients negotiate
   streaming. Keep comparison and dataset framing unchanged.
2. Reserve result bytes before writing. Start with a 1 GiB background
   ceiling and 16 MiB target chunks. Split batches at row boundaries and
   fail explicitly on an oversized value. Make chunks independently
   decodable, including schema and dictionary state. Preserve ordinals,
   duplicate labels, decimals, time zones, nulls and lineage.
3. Allocate a private per-attempt prefix outside table data, upload
   staging, Git paths and public S3 routes. Scope it to repository identity,
   placement, run and attempt. Persist upload intents in bounded batches
   before immutable writes. Require encryption at rest and verified object
   identities. Never give the browser a provider key.
4. Build an immutable manifest containing schema digest, input identities,
   order semantics, ordered chunk IDs, row offsets, encoded sizes, checksums
   and totals. Represent an empty success with a schema and zero rows.
   Reject gaps, duplicate sequence numbers, truncated streams and count
   mismatches. Publish only after the worker exits successfully.
5. Conditionally attach the manifest identity and expiry to the live job in
   the terminal Cell transaction. On a lost reply, read back the winning
   receipt. A losing attempt must never clean the winner's objects. Only
   completed, unexpired manifests are readable.

### B2. Decouple delivery from recent history

- Keep the current 24-item response as a recent view. Add actor-scoped
  history pagination ordered by submission time and run ID. Keep active
  jobs addressable. Start with 24-hour result retention and seven-day job
  metadata retention. Keep statement history opt-in at the API and honor
  the existing editor preference. Set explicit expiry for each record.
- Bind opaque cursors to the current actor, repository generations, run,
  result digest, position and expiry. Reauthorize every page, export and
  resumed transfer. Return identical rows for a repeated cursor. Preserve
  emitted order for a sealed result. Promise SQL ordering only when the
  statement defines it. Never rerun a query to obtain the next page.
- Start with 1,000 rows or 1 MiB per browser page, whichever comes first.
  Provide a bounded diagnostic and Arrow export for a row too large for
  the grid. Virtualize visible rows. Stream Arrow first, then CSV, JSON
  and Parquet with explicit conversion rules and bounded writer memory.
- On expiry or revocation deny new reads and stop active streams at the
  next authorization boundary. Fence cleanup against in-flight readers,
  inspect generation and identity, then delete known keys. Retry cleanup
  from the intent index. Reconcile staging leaks after worker loss. Keep
  result cleanup separate from Git history GC. Target cleanup within one
  hour of expiry on healthy storage. Alert and retain cleanup debt on
  provider failure. Restores must honor the original expiry.

**Exit.** Download a 1 GiB result after a restart and 1,000 unrelated
submissions. Verify checksums, ordering, zero-row output, repeated cursors
and export equality. Race cancel against sealing, revoke access between
pages, expire during download and interrupt cleanup. Require zero leaked
results, cross-account reads or table rescans.

## SQL-C Admission and isolation

**Owners.** [Coordinator tickets](../../../crates/crab-server/src/iceberg/query/admission.rs),
[bulk reads](../../../crates/crab-server/src/api/read_admission.rs),
[coordination pressure](../../../crates/crab-server/src/iceberg/pressure.rs)
and [local staging](../../../crates/crab-server/src/local_disk.rs).

### C1. Make capacity explicit

| Class | Initial scheduling rule | Overload response |
| --- | --- | --- |
| Git, Cell and retention control | Reserve CPU, connections, storage requests and renewal time before assigning SQL capacity | Stop new scan dispatch first |
| Interactive SQL and comparisons | Reserve one interactive slot on nodes with at least two slots. Keep short queue deadlines. | Return bounded retry guidance |
| Dashboards | Account per panel, cap fan-out and coalesce identical refreshes for the same authorized viewer and binding | Skip stale refreshes visibly |
| Background SQL | Share residual capacity by tenant and job cost. Age waiting jobs. | Keep accepted jobs queued within their deadline |
| Table maintenance | Cap concurrent reads, writes and scratch separately. Guarantee progress when safe. | Yield at a durable group boundary |

1. Measure each node's effective CPU, resident memory headroom, scratch,
   bulk read permits, provider concurrency and network throughput. Count
   decode buffers, delete masks, Arrow batches, shuffle and result buffers
   outside the DataFusion operator pool. Preserve hard local limits.
2. Estimate cost from pinned manifests, projected columns, delete work,
   plan shape and expected shuffle. Reserve a small planning budget first.
   Treat missing statistics conservatively. Reconcile actual usage per
   task, including retries. Pause dispatch or fail before exceeding a hard
   ceiling. Record estimates separately from measured charges.
3. Add a tenant capacity authority in the owning organization or account
   scope. Issue short-lived reservations keyed by job and generation. Use
   idempotent reserve, renew and release commands. Acquire tenant, repository
   and node reservations in that order. Release in reverse on failure.
   Reconcile expired holds without double charging after ambiguous replies.
4. Use weighted fair scheduling across tenants, then repositories and
   actors. Debit estimated work, correct for measured cost and cap debt.
   Bound queue entries and serialized bytes per scope. Keep the existing
   local limits as initial ceilings. Admit tasks in waves so a wide query
   cannot consume every slot. On a single-slot host yield between tasks.
5. Track lease latency separately from data latency. Shed new fan-out,
   then expensive admissions, before renewal safety margins disappear.
   Do not redirect an oversized distributed job to a single local worker.
   Distinguish quota exhaustion (429) from unavailable capacity (503).
   Supply a retry delay and preserve the accepted job ID.

**Exit.** Run 64 users across at least four organizations, including eight
heavy scans and one deliberately noisy tenant. Submit interactive queries
through multiple owners. Prove bounded queue growth, forward progress for
each eligible tenant, no quota overshoot or leaked reservations, and less
than 10% regression in Git push and fetch p95 against a Git-only baseline.

## SQL-D Independent compute workers

**Owners.** [Worker launch](../../../crates/crab-server/src/iceberg/query/mod.rs),
[scan protocol](../../../crates/crab-server/src/iceberg/scan_plan.rs),
[peer execution](../../../crates/crab-server/src/iceberg/scheduler/mod.rs)
and [dataset consumer](../../../crates/crab-server/src/api/datasets/sharded/sql.rs).

### D1. Define one execution protocol

1. Inventory every existing frame used by Iceberg, dataset SQL and row
   comparison. Specify version, maximum encoded and decoded sizes, request
   correlation, ordering, credits, end-of-stream and abort semantics. Add
   golden round trips for valid frames and rejection tests for partial,
   oversized, stale and out-of-order messages.
2. Negotiate protocol range, engine and planner versions, Arrow encoding,
   operator support and resource limits before assigning work. Include
   execution semantics in the fingerprint. A mismatch must fail before
   reading data. Run the protocol first over the existing child pipes.
3. Keep one query-scoped DataFusion session per child. Retain cleared
   environment, disabled external table functions, restricted working
   directory and bounded output. Add supervised process termination,
   explicit wait and scratch inventory on restart. Treat the operator
   pool as one component of the memory budget.

### D2. Deploy a dedicated pool

- Add a compute-only service role that registers node identity, generation,
  capability set, locality, free reservations and liveness over the
  authenticated internal transport. Keep the existing embedded deployment
  for small installations. Reserve repository mutations and result sealing
  for the authorized coordinator.
- Bind each assignment to actor scope, job, lease generation, task ID,
  plan and page digests, deadline and resource grant. The worker requests
  projected groups through a server-owned reader. Validate each requested
  split and storage generation before I/O. Keep storage credentials and
  arbitrary paths out of the execution process.
- Start with isolated Linux workers under CPU, memory, process and
  scratch limits. Measure actual resident memory and enforce a host-level
  ceiling. Qualify other platforms independently. Reserve disk before
  dispatch and reclaim it only after process exit and stream drain.
- Register, become ready, accept work, drain, then retire the generation.
  Missed heartbeats stop new assignments. Fence stale completions even if
  a partitioned worker rejoins. On scale-in allow bounded completion,
  checkpoint accepted work and reassign missing tasks. Scale out using
  sustained queue delay and eligible work, subject to tenant budgets and
  provider pressure.

**Exit.** Run the same query corpus embedded and on separate hosts. Rotate
one worker version at a time, exhaust scratch, kill a child, isolate a
worker and reconnect a stale generation. Require identical rows, bounded
termination and no leaked processes, files, credentials or reservations.
Repeat the dataset and comparison suites against the shared protocol.

## SQL-E Distributed execution

**Owners.** [Placement](../../../crates/crab-server/src/iceberg/scheduler/placement.rs),
[scan planning](../../../crates/crab-server/src/iceberg/dependencies/scan/mod.rs),
[shuffle](../../../crates/crab-server/src/iceberg/scheduler/shuffle.rs),
[partial aggregation](../../../crates/crab-server/src/sql_worker/partial.rs)
and [exchange](../../../crates/crab-server/src/sql_worker/exchange.rs).

### E1. Separate task count from worker count

1. Plan once from an immutable snapshot. Page manifest projections and
   split files at validated row-group boundaries. Include file generation,
   footer digest, physical row offset, projected field IDs, schema defaults,
   partition spec, delete bindings and sequence numbers in split identity.
   Retain possible deletion-vector targets until exclusion is proved.
2. Store a versioned stage graph and digest-addressed assignment pages.
   Validate pages against Cell receipts before storage I/O. Replace the
   fixed slot vector with bounded pages of pending, leased and completed
   tasks. Use a stable logical task ID plus a fresh execution attempt.
3. Start with hundreds of tasks across the existing 16-slot maximum.
   Schedule by projected bytes, decode cost and locality. Adjust future
   split sizes from observed throughput. Split only unclaimed work and
   atomically retire its old assignment. Verify exact coverage before
   closing a stage. Increase physical width only after measuring overhead.
4. Accept one verified output per task and stage generation. On an
   ambiguous peer reply inspect the receipt before replay. Reassign only
   missing tasks. Tie checkpoint reuse to the immutable plan and engine
   semantics. Fence stale writes and charge wasted work.

### E2. Bound exchange, skew and finalization

1. Extend scalar reduction first. Add partial and final aggregation, then
   grouped exchange, bounded broadcast joins, repartitioned joins, global
   top-N and external sort. Qualify each operator independently. A rejected
   distributed plan may run locally only when the full local budget fits.
2. Keep small checkpoints inline. Write large immutable blocks to private
   storage with per-block lengths, digests and bounded decompression.
   Seal a map stage before consuming it. Fetch only assigned ranges.
   Replace whole-stage buffering with credit-limited merge streams.
3. Measure key and bucket skew. Split oversized probe partitions and
   replicate a bounded build side only when exactly-once row ownership
   is provable. Otherwise spill or return an explicit capacity error.
   Publish join pruning ranges only after a complete build scan.
4. Merge ordered output using the requested null and sort semantics.
   Never concatenate partition-local limits as a global answer. Feed
   final batches into B. Keep shuffle receipts until downstream acceptance
   or fenced cancellation. Recover abandoned blocks through durable cleanup.

**Exit.** Compare 1, 4 and 16 workers over identical 100 GiB and 1 TiB
physical corpora. Include small files, hot keys, duplicates and deletes
across split boundaries. Kill a mapper, lose its acknowledgement, move
the coordinator during reduction and corrupt a staged block. Verify
coverage, exact results, bounded replay, no corrupt delivery and cleanup.
Report speedup, cost and the point where more workers cease to help.

## SQL-F SQL coverage and correctness

**Owners.** [Logical validation](../../../crates/crab-server/src/sql_worker/mod.rs),
[planner](../../../crates/crab-server/src/sql_worker/planner.rs),
[projection](../../../crates/crab-server/src/sql_worker/projection.rs),
[sum semantics](../../../crates/crab-server/src/sql_worker/sum.rs) and
[engine qualification](../../../crates/crab-server/tests/qualify_iceberg.py).

### F1. Establish a semantic baseline

Create a capability matrix keyed by engine build, Iceberg version, type,
operator and execution mode. Expose it through explain and editor help.
Validate nested plans, expressions, aliases and functions against the
bound inputs before starting scans. Keep the original filter in SQL even
when a worker supplies a pruning hint. Reject unsupported combinations
with a typed diagnostic. Never silently execute a rejected query against
physical files in the browser.

For each fixture, record the full Git commit, metadata hashes, snapshot
IDs, schema IDs and input object generations. Generate expected results
with the pinned Spark and Iceberg Java suite. Compare with Crab local,
distributed, retry and pruning-disabled execution. Use row multisets for
unordered results, ordered groups for tied keys and exact sequences when
the order is total. Preserve column order, logical types and nullability.
Document floating point tolerances per operation before comparing results.

### F2. Enable operators in independently reversible increments

| Order | Change | Required counterexamples |
| --- | --- | --- |
| 1 | Global and grouped AVG using mergeable widened sums and non-null counts | Unequal group sizes, null-only partitions, empty input, overflow and decimal rounding. Never average partition averages. |
| 2 | Arithmetic, casts, CASE, common string and temporal functions | Division by zero, decimal precision, null propagation, branch types, time zones and daylight transitions |
| 3 | Left, right, semi and anti joins | Duplicates, null keys, empty build side, unmatched rows, skew and delete masks. Disable filters that could remove preserved rows. |
| 4 | More than two inputs, CTEs and bounded subqueries | Reused aliases, correlation, scalar cardinality errors, repeated references and plan expansion limits |
| 5 | Windows, distinct aggregates and external ordering | Ties, explicit frames, cross-partition peer groups, global deduplication and spill |
| 6 | Nested projections and additional Iceberg types | Renames, field ID reuse errors, absent versus stored nulls, nested defaults, promotions and evolved partition specs |

For every increment, update validation, binding, lineage, explain, resource
estimation, physical planning and user-facing diagnostics together. Check
the separate dataset allowlist. Keep unsupported distributed forms disabled
until E can preserve their semantics.

**Exit.** Require zero unexplained differences. Include same-key reinserts
after equality deletes, position deletes at split boundaries, v3 vectors,
historical schema selection, a branch move between input lookups and file
replacement between two ranges. Fail the whole query on an unverifiable
input. Run a browser test from a branch query through PR merge, snapshot
restore and a tagged replay after compaction.

## SQL-G Diagnostics and operations

**Owners.** [Timing](../../../crates/crab-server/src/iceberg/query/timing.rs),
[worker boundary](../../../crates/crab-server/src/iceberg/query/mod.rs),
[metrics](../../../crates/crab-server/src/metrics/mod.rs),
[API contracts](../../../crates/crab-server/src/api/contracts.rs) and
[workbench behavior](../../../crates/crab-server/docs/browser.md#iceberg-sql-workbench).

### G1. Classify failures before introducing retries

At the baseline the child returned exit code 2 for errors and suppressed stderr.
Replace the generic error with a small versioned error frame carrying a
bounded code, phase and optional numeric limit. Classify signals and
missing frames in the parent. Keep raw engine messages, SQL literals,
object paths, credentials and row data out of logs and responses.

| Proposed code | Coordinator action | User guidance |
| --- | --- | --- |
| `UNSUPPORTED_SQL`, `UNSUPPORTED_TYPE` | Terminal | Identify the unsupported feature and supported alternatives |
| `MEMORY_LIMIT`, `SPILL_LIMIT`, `RESULT_LIMIT` | Terminal under the current budget | Show the relevant ceiling and measured use |
| `QUOTA_EXCEEDED`, `CAPACITY_BUSY` | Reject before acceptance or wait within a committed queue deadline | Show retry delay or queue reason |
| `WORKER_LOST`, `STORAGE_TIMEOUT` | Reconcile receipts, then retry eligible work within budget | Show stage, attempt and next retry |
| `LEASE_LOST` | Stop the displaced owner. Let the current owner reconcile. | Show recovery state |
| `INPUT_EXPIRED`, `INPUT_CHANGED`, `CORRUPT_INPUT` | Stop reads and discard unsealed output | Identify the failed validation without exposing storage details |
| `ACCESS_REVOKED`, `CANCELLED`, `DEADLINE_EXCEEDED` | Stop dispatch, fence delivery and drain resources | Show the terminal reason only to authorized viewers |

### G2. Make the service observable

1. Retain existing Server-Timing intervals. Add histograms for queue age,
   planning, first batch, execution, sealing, first page, recovery and
   cleanup. Record failed and timed-out attempts. Count admission decisions,
   lease renewals and ambiguity, fenced completions, replays, throttle
   responses, quota denials and retained bytes.
2. Track projected, fetched, decoded, shuffled, spilled and returned bytes
   separately. Measure peak process memory, reserved scratch, physical
   provider requests including retries, cache hits and task skew. Restrict
   metric labels to bounded dimensions such as class, stage and outcome.
   Use private traces for job and attempt IDs.
3. Persist scoped audit events for submission, authorization decisions,
   owner transfer, cancellation, completion, page reads, exports and
   expiry. Use the catalog audit contract.
   Keep operational history independent of compliance retention.
4. Generate typed workbench responses. Display status, queue reason,
   elapsed time, pinned revision, completed tasks, scan cost, retry count,
   result size and expiry. Keep progress monotonic for accepted tasks.
   Poll only visible active jobs with bounded backoff. Provide cancel,
   reopen, export and explicit rerun with a fresh request ID.
5. Alert on renewal failures, oldest runnable job, repeated fencing,
   stalled cleanup, growing spill, provider throttling and Git latency.
   Route control pressure to reduced fan-out, stop new claims on unhealthy
   nodes and preserve fenced recovery. Include procedures for draining a
   pool, reconciling an ambiguous finish and restoring a repository.

**Exit.** Inject every failure code, including a worker crash without an
error frame. Check API, browser, metrics, trace and audit agreement. Use
synthetic sensitive values to verify redaction. Prove an operator can find
the affected stage and retry decision without opening a user's statement.

## Cost and capacity budgets

Use the [existing qualification model](iceberg-scale-qualification.md#evidence-required-before-promotion).
Figures below are planning budgets before retries, replication, provider
version retention and backup. Record actual operations and bytes per job,
including failed attempts. Separate Cell durability traffic from data I/O.

| Action | Initial budget or measurement |
| --- | --- |
| Idle repository | No table LIST, GET or HEAD for SQL scheduling. Wake from a due index. Measure alarm and repair traffic separately. |
| Submission | One durable acceptance command plus retained capture and binding I/O. Count capture pages, claim PUTs, renewals and release per distinct view. No data files before dispatch. |
| Long job | For 720 seconds of uninterrupted execution, allow about 24 job renewal commands at 30-second intervals and 14 conditional claim PUTs at 50-second intervals per distinct retained view. Add Cell acknowledgements, queue time, handoff reads and provider clock operations separately. |
| Cold explain | One metadata GET, one list GET and one GET per selected manifest per input, excluding Git capture. One selected manifest costs three GETs. No data payload. |
| Broad scan | At 256 MiB per file, two header/footer reads and sixteen 16 MiB ranges per file give 7,200 data GETs for 100 GiB and 73,728 for 1 TiB. Measure delete and metadata reads separately. |
| External shuffle | For M external maps and N reducers, budget M PUTs, up to M verification GETs, M × N range GETs, M additional range GETs per split bucket and M DELETEs per stage before retries. Track bytes per hot bucket. |
| Full 1 GiB result | At 64 chunks plus one manifest, budget 65 PUTs, 65 GETs for a complete cold download and 65 logical DELETEs. Account for verification or partial chunks separately. |
| Result page | One manifest GET on a cold lookup plus the chunks intersecting the page. Zero provider LIST or HEAD for a known immutable result. Measure extra bytes fetched for small pages. |
| Retention | At 1,000 full-size results per day and 24-hour retention, allow 1,000 GiB live plus incomplete attempts, cleanup lag and replication. Refuse new reservations before exceeding tenant capacity. |

Add request-count tests at the storage observer and protocol boundaries.
Compare one worker with 16 on identical inputs. Planning cost must scale
with selected metadata and task pages. Investigate repeated manifest reads
or whole-file downloads before raising limits. Record typical point queries,
a small dashboard, a broad scan and a failed retry separately.

## Qualification and release gates

### Test ladder

| Level | Extend existing evidence | Required proof |
| --- | --- | --- |
| Unit and state machine | [Ledger tests](../../../crates/crab-server/src/cells/repository/iceberg_query.rs), [worker tests](../../../crates/crab-server/src/sql_worker/tests.rs), [placement tests](../../../crates/crab-server/src/iceberg/scheduler/tests.rs) | Randomized claim, renew, retry, cancel and finish ordering with controlled time. Test malformed frames and resource accounting. |
| Integrated server | [Query fixtures](../../../crates/crab-server/src/iceberg/tests/preview/query.rs) and [physical scans](../../../crates/crab-server/src/iceberg/tests/preview/scale.rs) | Exercise the real child, authenticated routes, retained reads, object-backed results, stale leases and cleanup. |
| Multiple processes | [Peer fixtures](../../../crates/crab-server/src/server/peer_e2e_tests/iceberg.rs) and [RustFS recovery drills](../../../crates/crab-server/tests/qualify_iceberg_recovery.py) | Kill owners and workers at durable boundaries. Restore a consistent backup to isolated storage and fence the old deployment. |
| Browser | [Tables workbench](../../../packages/ui/src/features/repository/table-workbench.tsx) | Submit, close the tab, reconnect, page, cancel and export. Revoke access mid-transfer. Verify no physical table payload reaches the browser through server SQL. |
| Release deployment | [Physical corpus generator](../../../crates/crab-server/tests/iceberg_physical.py) and [architecture workflow](../../../.github/workflows/architecture.yml) | Use release binaries, production TLS, separate machines and real S3. Test versioned and unversioned storage independently. |

For a local development check, run from the repository root after the
[server build prerequisites](../../../crates/crab-server/README.md). The
integration fixtures launch the built server executable. These commands
exercise the existing suites. Run ignored provider tests separately in an
isolated environment with their documented prerequisites.

```sh
npm ci --prefix packages/ui
npm run build --prefix packages/ui
cargo build -p crab-server --locked --bins
cargo test -p crab-server --locked --bin crab-server sql_worker::
cargo test -p crab-server --locked --lib cells::repository::iceberg_query
RUST_MIN_STACK=8388608 cargo test -p crab-server --locked --lib iceberg::tests::preview::query
```

### Proposed acceptance targets

Run cold and warm trials, then a 24-hour mix of SQL, Git pushes and fetches,
ingestion, compaction and result expiry. Include 64 active users, eight
heavy scans, physically distinct 100 GiB and 1 TiB inputs, small files,
skew, deletes and a slow provider. Compare with Git alone and with SQL
without maintenance on the same deployment.

| Measure | Initial release target |
| --- | --- |
| Background acknowledgement | p95 below 2 seconds including admission and durable capture |
| Interactive partition-pruned lookup | p95 below 5 seconds from submission to first usable page, including queueing |
| Coordinator failure | p95 below 120 seconds to resume with healthy spare capacity |
| Correctness and isolation | Zero unexplained row or schema differences, stale publications, unauthorized reads or duplicate terminal results |
| Git service impact | Push and fetch p95 each regress less than 10% |
| Resource recovery | Zero stranded workers, permits or pins after drain. All expired artifacts reconciled within the declared cleanup window. |

Record commit, lockfile, engine and Cellar versions, topology, quotas, region,
provider, fixture seed, physical bytes, request counts, p50/p95/p99, retries,
errors, timeouts, queue age by tenant and cost per successful query. Publish
the denominator, rejection rate and longest wait alongside latency. A run
that drops users, loses healthy leases or starves an eligible tenant fails
even if completed requests meet the latency target.

### Rollout and rollback

1. **Observe.** Land G classification and baseline counters first. Replay
   the current workload, including interrupted local jobs, large results
   and failed lease renewals. Establish a Git-only control.
2. **Prepare readers.** Deploy version-aware readers and command handlers
   before new writers. Negotiate worker capabilities. Keep existing retry
   bindings, active jobs and saved results readable. Never fabricate an
   executable request from a digest. Test old and new processes together.
3. **Canary local jobs.** Enable A for selected repositories. Compare alarm
   delivery with maintenance discovery without claiming twice. Add B under
   small byte quotas. Reconcile result sizes and cleanup before expanding.
4. **Enforce capacity.** Run C accounting in observation mode, compare
   predicted and actual usage, then enforce reservations. Enable D for one
   workload class. Drain and replace nodes before widening E. Promote F
   operators individually against the reference matrix.
5. **Stop safely.** On integrity, authorization or fencing failures, stop
   affected admissions and delivery immediately. Freeze cleanup where
   ownership is uncertain. Drain or fence in-flight work. Preserve readers
   and the reconciler for every written record version. Roll back binaries
   only after incompatible jobs and artifacts have drained or migrated.
6. **Recover.** Restore Cell state, retained captures and result manifests
   together. Revalidate generation, access, object identities and expiry.
   Mark unavailable results explicitly. Run tagged reads, settlement and
   cleanup checks before reopening. Keep managed billing disabled until
   usage reconciliation
   covers compute, retries, retained output and abandoned bytes.

## First implementation sequence

| Review | Deliverable | Demonstration |
| --- | --- | --- |
| 1 | G error envelope, phase counters and reproducible fault hooks | Distinguish a rejected statement, worker exit and storage timeout without exposing SQL |
| 2 | A versioned job ledger, request binding and durable capture handoff | Lose the acceptance response, move the branch and retry with one stable ID |
| 3 | A shared alarm integration and local restart | Kill the owner before plan registration. Resume without waiting for the maintenance scan. |
| 4 | A status and cancellation routes plus workbench controls | Race cancel with completion, then verify the winning state and released resources |
| 5 | B bounded Arrow frames, immutable manifest and delivery | Reopen a paged result after its recent-history entry rotates out |
| 6 | B expiry, cleanup and retention history | Reclaim interrupted uploads and expired results without affecting live downloads |
| 7 | C reservations and fair dispatch | Saturate one tenant while other tenants and Git continue making progress |
| 8 | D protocol negotiation and compute-only worker deployment | Drain an old generation and reject its late completion |
| 9 | E paged assignment and bounded shuffle | Replay one failed split on a different worker and verify the final checksum |
| 10 | F operator qualification, starting with AVG | Compare uneven, empty and null-only groups across Spark and both Crab execution modes |
| 11 | G release report and recovery runbook | Repeat the mixed workload and restore drill on the proposed release topology |

At each review add a failing fault case first, implement the owning change,
run the smallest integrated proof and attach request counts. Keep the
single-server release in preview until its full gates pass. Record dedicated
worker and distributed qualification separately.
