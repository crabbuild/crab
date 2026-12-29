# Crab Server managed Lance serving

Start from `d3499ee8755` on main, after the [first implementation plan](lancedb-enterprise-plan.md).
The first pilot is a private team publishing versions, changing rows from a
Namespace client and serving a reviewed ranking. Keep Git imports immutable,
the existing account S3 client independent and prepared search explicit.
SQL warehouses, real-time embedding and full SDK compatibility need separate
qualification. A merged PR alone proves none of the performance targets below.

## Merge order and gates

| PR | Requires | Owning surface under crates/crab-server | Observable gate |
| --- | --- | --- | --- |
| 1 | main | examples/ci, retrieval policy, search and releases | Serve only the evaluated ranking parameters |
| 2 | main | Repository Cell and managed routes | No lifetime request ceiling or whole-history rewrite |
| 3 | 2 | Managed publication and recovery worker | Resolve uncertain receipts without client retries |
| 4 | 2 | Repository Cell, membership and managed reads | One stable identity and revocable grants per table |
| 5 | 3, 4 | Lance Namespace and isolated reader | Mutate, replay and read private versions from the official client |
| 6 | 1, 4 | Search builder, routes and worker | Bounded partition reads at fixed probe budget |
| 7 | 3, 6 | Dataset jobs, storage and retention | Maintain hot tables without rebuilding unchanged data |
| 8 | 6 | Peer execution, admission and cache | Meet vector latency under load and node loss |
| 9 | 6, 8 | Text and scalar indexes, query API and CI | Measured filtered and hybrid relevance |
| 10 | 1, 5, 7, 9 | Releases, checks and operator UI | Atomically roll out or restore an evaluated bundle |

Implement 1–5 serially for review. Then split 7 and 8 after 6. Run 9 after
8 and finish with 10. Each section separates merge checks from larger pilot
qualification. Keep a rollback reader for any already-written data or drain
writers and restore a consistent backup before downgrading.

## 1. Bind ranking parameters to evidence

- Extend the trusted prepared-search comparison with an optional fixed IVF
  probe count. Check uniqueness over the whole split, then score the actual
  served ranking on both sides. Bind the policy digest, k and probe choice to
  the immutable manifest. Keep native Git promotion separate.
- Check both JSON retrieval and Namespace QueryTable before loading partitions.
  Accept exhaustive equivalents only for exact evidence. Reject untested
  filters, offsets, k or probe counts and stale or revoked releases.
- Reproduce the four remaining vectors after deleting 5. At k=1 exact returns
  4 and one probe can return 7. Require a conflict on the unevaluated request
  before and after rollback. Check positive fixed-probe evidence and malformed
  reports. Refresh CI runner pins before promotion.
- Zero extra serving object requests. Fixed-probe CI adds one bounded search
  per query per side to the exhaustive key check.

## 2. Index managed publication records

- Move the bounded legacy document atomically into request, table, branch/parent
  claim, receipt and ordered history keys. Keep the original actor, digest and
  object path. Charge reserved bytes once and credit only completed reclaim.
  Resolve private ancestry by table and commit, with a separate depth bound.
- Page history without exposing parts to ordinary readers. Check request 33,
  exact replay, conflicting reuse, stable page boundaries, contention, migration
  and quota exhaustion. No attachment limit tied to retained history.
- Pilot with 100,000 operations across tables. Measure Cell bytes and latency
  at start and end. Point lookup and mutation must stay independent of history.
  Budget zero new data-store calls, one Cell page per history page and one
  parent lookup per overlay level. Retain receipts for replay.

## 3. Reconcile uncertain publications

- Index frozen intents transactionally before ref publication. Remove work only
  with proof. Separate same-placement retry from paginated placement repair.
  Keep parent-before-child order. A bad copy must not starve unrelated work.
- Inject interruption after the ref update, restart the worker, then confirm
  the original OID and one Git publication without manual recovery. Test a
  missing part, stale scope, grant reset and idle behavior. Never guess a
  commit, release ambiguous bytes or publish a second Git update.
- Pilot 32 competing writers with owner loss at each boundary. Require zero
  lost or duplicate acknowledged commits and single-node recovery under 60 s
  with healthy storage. Track queue age, retries and proof failures. Bound
  idle polling to metadata. Budget one verification per intent plus at most
  32 part GETs (128 MiB) on a move, zero part GETs while idle.

## 4. Unify table identity and policy

- Bind table UUID to repository and logical name. Keep source attachment
  receipts and grants separate from the mutable Namespace head. Store
  administrator-issued select, insert, update and delete rights by identity,
  fenced by ownership epoch and placement. Require current repository access.
- Verify grant, replacement, revocation, stale placement, wrong table and
  non-admin denial. Recheck reads before delivery and write authority at
  commit. Never grant account S3 access through a table grant. Emit structured
  authorization and policy change events without row data.
- Point lookups only, zero new object requests. Pilot revocation during a
  delayed response, membership removal and ownership transfer.

## 5. Implement bounded Namespace writes

- Mount a private managed catalog separately from commit-pinned Git discovery.
  Use standard create, insert (append), update and delete calls, restricted
  typed expressions and Arrow IPC. Require a request UUID and expected version.
  Store immutable Lance data with a transactional head and replay receipt.
  Keep a previous version readable. Reject unsupported modes before mutation.
- Exercise the installed Python Namespace client against Crab Server. Check
  row content and affected counts, replay, stale and conflicting writes,
  per-operation denial, deletion, empty results and historical reads.
  No visibility of a partially written version. Preserve Git/S3 permissions.
- Start with one bounded file per version. Budget one prior GET and one new
  write per edit, no LIST and no new object on replay. Track retained bytes
  and cap them until PR 7. Scale to multiple segments only after PR 6.

## 6. Route immutable vector segments

- Replace a flat centroid directory with versioned coarse routes and immutable
  segment descriptors. Bind metric, dimension, model, ordinal range, checksums
  and tombstones to a signed-off root. Publish a root only after validation.
- Compare exact ground truth with routed results at 100K, 1M and 10M rows.
  Require recall@10 at least 0.95 and deterministic tie ordering. Test corrupt
  directories, deleted hits and empty partitions. Fall back to exact only
  when explicitly requested. Keep old roots pinned for rollback.
- For a cold query budget one root GET, at most one routing page per selected
  branch and one payload GET per probed leaf. Assert unrelated leaves stay
  unread as partition count grows. Record bytes and range retries.

## 7. Maintain indexes and retain reachable data

- Schedule delta builds from committed versions. Coalesce retries by source
  and spec. Merge sorted segments under a fenced lease, then compare-and-swap
  the root. Trace reachability from live heads, releases, active readers,
  pending publications and retained versions before reclamation.
- Interrupt every phase. A resumed job must converge to one root. Verify
  append, update and deletion against a clean rebuild, concurrent rollback,
  grace-period protection and a dry-run inventory matching actual deletes.
- Charge GETs only for changed inputs and selected compaction runs. Write
  one object per new segment and one root. Batch DELETE after grace. Record
  bytes rewritten per new byte and index freshness at p50/p99.

## 8. Execute across peers with an NVMe cache

- Route leaf tasks by immutable digest to authorized peers. Bound fan-out,
  memory, cancellation and deadlines. Merge stable global top-k. Verify
  checksums on cache fill and evict by tenant quota. Reject partial rankings.
- Compare one and multiple peers, cold and warm reads, cache corruption,
  slow peers, node loss and tenant isolation. Require identical exact results,
  zero storage reads for warm leaf hits and at most one retry per failed task.
- Run 24 hours at 100 QPS with warm vector p99 at most 100 ms and throttling
  below 0.1%. Record cache hit rate, network bytes, storage calls and cost
  per million successful searches including retries.

## 9. Add filtered, text and hybrid retrieval

- Publish BM25 postings and scalar bitmaps alongside vector segments. Apply
  authorization, deletes and filters before top-k. Fuse deterministic ranks
  and optionally rerank a bounded candidate set with a pinned model.
- Compare scalar predicates to brute force. Evaluate rare terms, ties,
  empty matches and 10%, 1% and 0.1% selectivity. Require recall@10 at least
  0.95, per-slice nDCG drop at most 0.02 and warm hybrid p99 at most 250 ms.
  Fail closed on missing indexes or reranker drift.
- Read only postings for requested terms and selected bitmap pages. Cap
  reranker input and record extra GETs, bytes, latency and cost per query.

## 10. Roll out multi-table releases

- Sign off one immutable manifest covering table versions, index roots,
  model revisions, serving profiles and evaluation evidence. Resolve one
  generation per request. Stage deterministic cohorts and atomically advance
  or restore the pointer using expected generation and an idempotency key.
- Reject missing evidence, stale roots and revoked access. Race two promoters,
  stop a canary on quality or latency regression and roll back during
  compaction. Require zero mixed-generation reads and no rebuild on rollback.
- One manifest lookup per cold generation and no data copies at promotion.
  Expose cohort, actor, decision, freshness and rollback timing in audit and UI.

## Evidence before claiming parity

Run the [Crab Server checks](../../../crates/crab-server/docs/checks.md)
on a disposable private repository. Record exact revisions, clients, topology
and failure points. For performance comparisons use identical 768-dimensional
data, 1 and 32 clients, at least 1,000 queries per slice and matching quality
on both systems. Include cold and warm runs, GET/HEAD/LIST/PUT/DELETE counts,
range bytes, retained bytes, CPU, RAM, NVMe and idle cost. Report unrun
experiments separately. A small functional fixture cannot establish parity.
