# Server-side SQL for Crab Tables

**Crab v2 preview, 18 December 2026.** Foreground and background queries
can use up to 16 replicas for scalar reductions, ordered limits, background sorts and hash exchanges.
See [scale qualification](iceberg-scale-qualification.md) for production gates.
Dedicated worker pools and
general distributed planning remain proposals. The
[Tables workbench](../../../crates/crab-server/docs/browser.md#iceberg-sql-workbench)
uses the same endpoint for both modes. A separate local preview runs DuckDB in the browser.

![A revision pins table metadata. The snapshot selects manifests and data files for the query.](../../../diagram/crab-server/iceberg-read.svg)

Follow [one query](#one-query-from-http-to-results), then compare the
[scan contract](#scan-and-execution-contract) with
[reader qualification](#reader-qualification).

## Native worker preview

Deploy one `crab-server` executable. The server starts a copy of itself as
an isolated worker for each SQL execution. The parent waits up to five seconds
for the child’s versioned greeting before sending SQL or schemas.
No extra build feature or worker service is required.
Use a dedicated qualification deployment with authentication and S3 enabled.
Server SQL requires a browser session, current table read access and S3 access.

Repository admins have compute by role. They can grant it to direct members in
**Tables → SQL compute access**. Public visibility alone and unauthenticated
local mode cannot authorize compute. Grants persist across membership removal,
become inactive and resume if the same subject rejoins. Revoke the grant to
remove it permanently.

Admins read the policy with GET `/api/repos/{owner}/{name}/tables/compute`.
PUT the returned `revision`, member `subject` and boolean `grant` to the same
route with the repository mutation headers. Reload on a revision conflict.
The Repository Cell scopes grants to issuer, repository, ownership epoch and
placement generation. Admission, peer reads and delivery recheck access.

From the repository root, build the embedded UI and debug worker. The
focused Unix checks below use the CI stack size and run one test at a
time. Two recovery cases wait for the real 90-second coordinator lease.
The replica tests use `openssl` to create Ed25519 peer certificates. Check that
`openssl version` reports OpenSSL 3. On macOS with Homebrew, run
`export PATH="$(brew --prefix openssl@3)/bin:$PATH"` if LibreSSL is first.

```sh
export RUST_MIN_STACK=8388608
npm run build --prefix packages/ui
cargo build -p crab-server --locked --bins
cargo test -p crab-server --locked --bin crab-server sql_worker::
cargo test -p crab-server --locked --lib -j 1 -- --test-threads=1 --include-ignored \
  cells::repository::iceberg_query::tests iceberg::query::jobs::tests \
  iceberg::query::admission::tests iceberg::scheduler::tests \
  sql_phase_duration_includes_failed_attempts \
  fleet_quota_blocks_another_coordinator_and_releases_both_scopes \
  fleet_weight_follows_the_account_across_coordinators_and_refunds_a_fence \
  distributed_background_groups_stream_multiple_reducer_chunks_without_a_rescan \
  distributed_background_join_and_partial_groups_preserve_duplicates_and_empty_buckets \
  weighted_queue_promotes_the_higher_share_first_then_drains_both_accounts \
  streamed_sql_pages_match_a_multi_object_export_and_delete_without_rescanning \
  durable_sql_queue_runs_the_pinned_commit_after_capacity_returns \
  arrow_pages_repeat_without_rescanning_and_match_the_sealed_export \
  repository_alarm_recovers_sql_after_restart_without_maintenance \
  issue_transfer_alarm_publishes_the_reserved_number_after_restart \
  sql_alarm_reopens_the_accepted_commit_after_coordinator_loss \
  background_retries_keep_one_private_result_and_recheck_access \
  finished_results_are_private_pinned_and_deleted_with_their_blocks \
  sql_alarm_refuses_a_reader_with_an_unacknowledged_provider_revision \
  replacement_coordinator_publishes_once_to_the_original_background_run \
  rejected_average_exposes_only_the_reason_and_the_next_query_reads_live_rows \
  two_replicas_reduce_once_after_losing_a_completed_task \
  three_replicas_exchange_rows_and_resume_a_stopped_coordinator
```

The [restart test](../../../crates/crab-server/src/cells/native_tests.rs)
expects the restored Cell to deliver the original request without a
maintenance poll. The [HTTP test](../../../crates/crab-server/src/iceberg/tests/preview/query.rs)
stops the coordinator just after acceptance and drops the table. An
identical retry must return the original ID. The recovered Arrow result
must contain the original average and commit.
The three-replica case stops a coordinator after one checkpoint and runs
maintenance on the Repository owner. The client retry must reuse all three
checkpoints and return the original row count.

The full preview suite also starts a browser and includes scans over
16 GiB and 32 GiB. Use a qualification host with `agent-browser`,
headless Chromium and capacity for ten local Cell hosts.

```sh
cargo test -p crab-server --locked --lib iceberg::tests::preview::query -- --include-ignored
```

Send the [request body below](#proposed-http-contract) with a fresh UUIDv7
to **POST** `/api/repos/{owner}/{name}/tables/query` (singular). Use the
same session, origin, CSRF and repository UUID headers as a table change.
Pass optional snapshot IDs as decimal strings to preserve all 64 bits.

The synchronous response is an Arrow IPC stream with `Cache-Control: no-store`.
`X-Crab-Commit` gives the full Git commit. `X-Crab-Table-Inputs` contains
a JSON array with each alias, table UUID, schema ID and snapshot ID as a
string or null. Read the Arrow schema before decoding numeric results.

### Preview a query

POST the same body to `tables/query?explain=true` with foreground compute
access. Omit `recover` and `background`. The server returns no-store JSON
with the Git commit, a preorder list of `[depth, operator]` pairs and the
bound inputs. The worker creates the physical plan without opening a stream.
Runtime filters, distributed stages and retries can change execution.
Cancelling the request releases the worker and read pin. Planning never
creates a query receipt or saves SQL.

Each input reports projected fields, filter hints, selected and total
manifests, and whole data file counts, bytes and physical rows after
manifest and partition pruning. Bytes and rows are decimal strings.
The estimate excludes delete processing, column and row group pruning,
storage request charges and compute. A successful preview cannot guarantee
that a query will fit the execution budgets.

Beyond the normal Git pin and access checks, budget one cold GET per
metadata object, manifest list and selected manifest. One input with one
manifest costs three GETs, or 1,002 with 1,000 selected manifests, before
provider retries. Immutable cache hits replace a GET with a HEAD. A changed
version costs both. The data-only manifest budget is 128 MiB per input.
No data or delete file reads, LISTs, object writes or idle polling are
needed for the estimate. Editing the price runs entirely in the browser.

### Server row comparison

`POST /api/repos/{owner}/{name}/tables/compare` takes a UUIDv7 `request_id`,
namespace components, a table name, `from` and `to` versions, and an ordered
array of key field IDs in `keys`. Each version specifies a full Git commit
and an optional decimal snapshot string. One query lease covers both
read pins. The server checks the Iceberg table UUID before scanning.

The [worker](../../../crates/crab-server/src/sql_worker/compare.rs) sorts
each live input by key, then merges in order. Duplicate or null keys fail
the comparison. Matched rows compare shared field IDs. Added or removed
columns appear in the schema diff. The worker returns complete changes
or a limit error. There is no sampling or distributed join.

Budget two full projected scans, including manifest and delete planning.
The per-side limit is 16,384 logical reads and 1 GiB in the foreground or 4 GiB in the background. Sorting uses
the existing worker memory and spill budgets. A replica holds at most four
active comparisons or cached results. Each result allows 250,000 changes,
16 MiB of encoded data, 64 KiB per row and two 32-bit offsets per change.

Use GET with `id` for progress or add a zero-based `page` and optional
`filter` (`Added`, `Removed` or `Modified`) for 25 changes. For foreground
jobs the browser polls while the POST is running. Status, pages and DELETE
recheck compute and repository access. They perform no additional table object
reads or writes. DELETE cancels the request or releases its result. Foreground
results and in-memory indexes expire after five minutes or a restart.

Set `background: true` in the comparison POST body to retain the result.
The server returns HTTP 202 with the private run ID after admission.
Poll the comparison URL with `id=<request_id>&run=<run_id>`. Use the same
pair for pagination. A completed run returns counts. The UI retries a lost
status read twice with the same IDs. An interrupted run needs explicit
resubmission with a new UUID and the original inputs. DELETE cancels on
the executing replica or closes a cached index. Remove the private history
entry to discard a saved result.
A cold reopen reads retained blocks once to rebuild the index. Cached pages
still require a current receipt. An expired grant or deleted run denies access.

Add `download=true` for all changes as newline-delimited JSON. Each line is
`[kind, key_values, [[field_id, before, after], ...]]`. Kinds 0, 1 and 2
mean added, removed and modified. Keys follow the submitted field order.
The UI checks the media type, final newline and total change count before
saving. No export request reruns a scan.

### Background requests and retention

Append `?background=true` to the SQL query POST. HTTP 202 returns `{"id":"…"}`
once the Repository Cell commits a run ID and Git binding together.
Accepted work continues after the HTTP client leaves.

With `recover=true`, the [submission handler](../../../crates/crab-server/src/iceberg/query/queued.rs)
persists the statement, exact Git capture and queue entry before reserving
execution capacity. The [queue](../../../crates/crab-server/src/cells/repository/iceberg_queue.rs)
holds eight waiting jobs per repository and two per account in that
repository. Each saved request is limited to 64 KiB. Full queues return
HTTP 429. An identical retry can recover its ID even when the queue is full.

The server tries dispatch immediately. The Repository alarm retries the
oldest waiter per account every ten seconds. A waiter holds no worker,
bulk read permit or fleet execution reservation. Admission checks those
limits before moving the job into the four active slots. The queue deadline
is the earlier of two minutes and request expiry. This leaves time to renew
the five-minute Git capture. An expired waiter becomes `interrupted`.
A delayed alarm cannot start an expired waiter. Requests without saved SQL
and comparisons keep their original admission path.

### Background scheduling

A repository admin can set a direct member's weight from 1 through 8 under
**SQL compute access** or send an integer `weight` on a grant PUT to
`/api/repos/{owner}/{name}/tables/compute`. The default is 1. Revocation
removes the weight. The server snapshots the weight and input count with
each recoverable submission. It rechecks access at execution.

The [Directory Cell](../../../crates/crab-server/src/cells/directory/sql_quota.rs)
ranks live offers from all hosts. A repository alarm submits one waiting
head per account. A host with background capacity registers an offer,
allows 80 ms for overlapping offers and waits up to two seconds for its
local slot. An offer expires after three seconds and holds no execution
quota. Promotion removes the offer, compares all eligible heads and
atomically reserves the winning account and organization limits.
A refused job keeps its durable queue position for the next alarm.

Organizations compete on coordinator time. Within an organization the
Directory divides account time by weight. Personal workloads use the
account score directly. With equal job costs and sustained contention,
weight 3 targets three times the share of weight 1 within one organization.
After 60 seconds the oldest waiting job takes priority. Per-account FIFO,
local interactive capacity and hard fleet limits still apply.

The Directory initially charges one second per input. On release it
reconciles the charge with elapsed reservation time, bounded between
100 ms and 60 seconds. A failed promotion into the Repository refunds the
estimate. An ambiguous or missing release reaches the cost cap after
60 seconds. Hard quota leases expire independently. The Directory stores
up to 64 offers, 128 unsettled charges and 256 recent scores in one bounded
document. Service scores survive host changes and expire after two idle
minutes. This ranks competing recoverable jobs only. It does not preempt
running work or meter CPU and bytes consumed by each peer.

If the admission response is lost, the browser looks up the request UUID
in private history up to three times. These metadata reads omit statements
and do not read table objects or submit more work. They apply to both
background SQL and row comparisons.

Use the same
UUIDv7 and body to retry a lost acknowledgement. A changed statement, actor,
mode or repository generation conflicts. A retry can return an ID whose
result has already rotated out. Start a new request for a fresh execution.

- GET `/api/repos/{owner}/{name}/tables/queries` lists the caller's runs,
  newest first, inside a 24-entry window per account and repository.
  Active attempts and up to six favorites survive rollover. The response includes statement digests, timestamps,
  execution status and successful input profiles. SQL text stays out of
  the default response. Distributed checkpoints can contain the original request.
- GET `/api/repos/{owner}/{name}/tables/queries/{id}` returns one background
  receipt without SQL or Arrow bytes. While the state is `queued` or `running`, wait
  at least two seconds between checks, as indicated by `Retry-After`.
- DELETE the same job URL to cancel. Supply the browser session, origin,
  CSRF token and repository UUID as for submission. The Cell records
  cancellation and revokes the active lease together. A late completion
  cannot overwrite that decision. If completion won, DELETE returns the
  completed receipt and preserves its result. Repeat DELETE after a lost
  response. Requests for another actor's job return 404 to authorized
  users. Both routes require current repository and compute access.
- POST with `recover=true` to retain the original SQL, including literals,
  and input bindings alongside the receipt. This option participates in
  retry identity. The SQL editor enables it by default. Previews, profiles,
  dashboard refreshes and comparisons do not request statement storage.
  GET history with `statements=true` to include each retained `statement`
  for the current actor, ownership epoch and repository placement. Use
  the receipt's bound commit and a fresh request ID when reopening.
  A digest alone cannot recover old SQL.
- GET the same URL with `?result=<id>` for one completed background Arrow
  stream with the original commit and input headers. Both reads recheck
  compute and repository access. An inaccessible or deleted result returns
  404 to an otherwise authorized reader. Removing compute blocks both reads.
- For background SQL, use PUT on the history
  URL with `?result=<id>&favorite=true` or `false` to change a favorite.
  DELETE with `?result=<id>` removes one finished run and its stored data.
  Foreground output stays ephemeral. Rollover removes the oldest inactive
  non-favorite entry from recent history. Keep the returned run ID to
  fetch its SQL status, pages or export after rollover. Archived SQL runs
  still support explicit deletion. Favorite changes require a recent entry.
- Completed background SQL and comparison bytes expire 24 hours after
  completion, even for favorites. The retained receipt then reports
  `result_expired`. The owner gets HTTP 410 with reason `RESULT_EXPIRED`
  for a page or export. Other accounts still see 404. Explicit deletion
  ends access earlier. Comparisons also expire on history rollover.
- Ordinary receipts and opted-in statements expire seven days after completion
  or interruption. A favorite keeps its receipt and saved statement until
  deletion or removal from favorites. Removing a favorite after seven days
  expires it immediately. History cannot serve as a compliance log.
- For a page, use `?result=<id>&page=first`. Decode each response as a
  complete Arrow IPC stream. Copy `X-Crab-Next-Page` into the next
  request's `page` parameter until the header is absent. A cursor is
  bound to the caller, repository generations, immutable run ID and page position.
  Every page rechecks access and retention. Retries return the same rows in
  emitted order. Use SQL ORDER BY with a unique key for deterministic order
  across executions. Verify the decoded response length against
  `X-Crab-Result-Bytes`. The workbench previews one page at a time.
  **Load all rows** opens exports up to 4 MiB. For larger exports choose
  **Download Arrow** to save the full stream outside the grid. A failed
  transfer must be retried from the start. Discard incomplete files.
- With both `background=true` and `recover=true`, a replacement owner can
  reclaim a lost local attempt after lease expiry. It checks the original
  actor’s grant and repository generations and reopens the bound commit
  within the remaining execution and retry windows. Admission publishes
  a separate GC claim from the exact Git view and validates both GC barriers.
  The Repository Cell persists its private owner and acknowledged revision
  before HTTP 202. A 30-second heartbeat and each takeover conditionally
  renew the provider claim before extending the background lease. A lost,
  expired or superseded revision stops recovery before reopening input. Without saved SQL a
  lost local attempt is interrupted.
  Once registered, a distributed plan replaces this restart path. The new
  owner publishes to the original run ID. Shutdown can cancel running work.

Cancellation signals the local coordinator after the Cell commits. Peers
check authority at checkpoints and on the 30-second lease check. A
`cancelled` receipt fences publication while worker cleanup can still be
in progress. Status checks probe the archived receipt first, then recent history.
Neither job route reads table files or result bytes. Cancellation removes
inline shuffle chunks in the transaction and attempts one DELETE per
recorded external spill, at most 16 maps and 128 reducer chunks per winning plan. The staging sweeper
handles abandoned spills. The workbench refreshes history after cancellation
without starting a polling loop.

### Storage and coordination cost

A short foreground query uses two Repository mutations and two Directory
mutations. Recoverable background SQL adds admission and weight lookups, enqueue,
promotion and initial claim renewal. Waiting requires at most twelve scheduled
retry turns per job under normal clock progression. Allow one Directory
offer and one promotion or withdrawal per turn with available capacity.
Immediate quota rejection costs one command. Settlement and quota release
share one Directory command. Empty queues do not poll. A running coordinator renews its Directory reservation every
30 seconds. A background heartbeat reads the reader revision and updates
the job lease. An opted-in background run adds a private Git capture
beside its process-local reader. Budget one descriptor PUT, one conditional
claim PUT and one page PUT per 64 captured runs, plus validation of both
GC barriers. A 64-run view needs three PUTs and a 640-run view needs
twelve, before retries or immutable-object verification. Each conditional
renewal adds one claim GET, a clock PUT and HEAD, and one claim PUT.
Terminal cleanup uses one GET and one conditional PUT. On an ambiguous
write the provider's 300-second TTL bounds the abandoned claim. GC reclaims
unreferenced capture objects separately.

One run-to-owner record supports lease recovery. The first
write splits any shared history into private pages without changing run IDs.
Statement recovery stores a separate document per opted-in run (up to
64 KiB each). Only explicit statement lists read these, at most 24 per call.

New background SQL results use [private objects](../../../crates/crab-server/src/iceberg/query/output.rs)
outside table files and Git. The [Repository Cell](../../../crates/crab-server/src/cells/repository/iceberg_outputs.rs)
charges at least 1 MiB per attempt. A 1 GiB repository budget includes
live results, incomplete uploads, encryption overhead and pending deletes.

For local background queries and eligible exchange reducers the [worker](../../../crates/crab-server/src/sql_worker/stream.rs)
sends up to 4,096 independently decodable Arrow frames. Each frame holds
up to 1,000 rows, targeting 1 MiB. A single row may use up to 4 MiB
including IPC framing. The child waits for credit after each frame.
The [coordinator](../../../crates/crab-server/src/iceberg/query/streaming.rs)
checks sequence, IPC message boundaries, schema, row and byte counts and
successful child exit. An empty result still carries its schema.

Small outputs within 10,000 rows and 4 MiB of frames keep the compact
export and page index. A large dictionary can leave the export unindexed.
Larger results pack encrypted pages into objects up to 16 MiB. Downloads
emit one schema, the ordered dictionary and record batches and one end
marker. The server rechecks access and retention for each chunk and
limits concurrent streamed exports to two per host. The compact manifest
records lengths in order, total rows, schema length and chunk digests.
The terminal lease transaction publishes the manifest with lengths and
digests. Retain the same authentication state key across replicas and restarts.
Key replacement makes previous encrypted results unreadable.

| Operation | Direct result storage budget before retries |
| --- | --- |
| Publish | Per object, one conditional PUT and up to one verification GET, up to 16 MiB each |
| Read a small export or indexed page | One range GET, stream length plus 40 bytes. Zero HEAD and LIST |
| Stream a large export | One range GET per chunk, including 40 bytes per page and repeated schema and end markers |
| Unindexed page | One range GET for the export, up to 4 MiB plus 40 bytes |
| Delete | One logical DELETE per object, retried after a minute if unconfirmed |

A 9,501-row integer result has ten pages. The native test checks one PUT,
twelve result GETs for an export, ten pages and one repeat, and zero source
data GETs or HEADs during reads. At 100 full 4 MiB exports with similarly
sized page indexes, allow about 800 MiB plus encoding overhead. At the
repository ceiling a writer cannot reserve more bytes until cleanup succeeds.

For 300,001 rows of eight 64-bit integers, budget two object PUTs,
two range GETs for the full export and one range GET per page. Deleting
the result costs two DELETEs. The native test checks page and export
equality after dropping the table and counts direct storage requests.

The shared alarm dispatches up to four object deletions per turn.
A multi-object charge advances one part per acknowledgement and releases
only after the last confirmed deletion. An unsealed
upload becomes eligible after 15 minutes. Expiry and explicit deletion remove
the manifest before provider deletion. Lost replies and unavailable providers
leave the charge and deletion retry in the Cell. A missing object confirms
removal. Bucket version retention can retain older versions separately.

Comparisons retain up to 16 MiB in the Cell. Up to 72 KiB fits one document,
otherwise staging uses eight 72 KiB blocks per command, at most 228 blocks.
Pre-upgrade SQL blocks and [page indexes](../../../crates/crab-server/src/cells/repository/iceberg_results.rs)
remain readable for their existing retention window.

The [history owner](../../../crates/crab-server/src/cells/repository/iceberg_history.rs)
indexes the next cleanup deadline per run in the Repository Cell. The shared
[alarm](../../../crates/crab-server/src/cells/repository/iceberg_wakes.rs)
reads the earliest deadline and handles up to two due runs per transaction,
including at most 456 block deletions. The index, owner pages, payload removal
and new deadline commit together. Clock checks deny expired reads even when
the alarm is delayed. There are no direct table GET, HEAD, LIST, PUT or DELETE
requests for cleanup. Cellar persistence and backup retention are separate.

Deploy the updated server and embedded workbench together. Pre-existing
receipts follow the same read deadlines. Their cleanup keys are installed
on the next write to that owner's history page. An untouched pre-upgrade
page can therefore retain inaccessible bytes until a write. Expiry is not
a guarantee of physical erasure from backups.

The worker traces output positions through the validated DataFusion plan
before sum widening. Arrow schema metadata `crab.lineage` lists direct
source pairs (alias, column) for each output and a separate set for filters,
joins, grouping and sorting. A literal or row count has no direct column.
Omit the graph if unresolved or larger than 32 KiB. Metadata counts against
the existing Arrow result limits.

Opening history makes one HTTP request and reads no table files. There is no idle polling, table LIST, HEAD or GET for
history or result reads. Object storage costs for Cell persistence depend
on the deployment and compaction schedule.

### Execution and admission

- For the SQL POST, the [public router](../../../crates/crab-server/src/server/http/owner.rs)
  groups requests to the same repository during a one-millisecond timer.
  Scheduling can add delay. The router closes the group before asking
  Cellar for the owner. Members share that result, including failure.
  Requests arriving during the lookup start a new group. Forwarded
  requests independently verify the owner and epoch. Each request still
  passes the usual identity, repository, archive and query checks.
  The [HTTP boundary](../../../crates/crab-server/src/server/http/boundary.rs)
  skips the outbound webhook wake for this route. SQL updates private
  retry and history state and never enqueues an event. Other POST routes and periodic
  webhook discovery keep their existing behavior.
- The [shared reader](../../../crates/crab-server/src/iceberg/snapshot.rs)
  captures a native GC claim for the view used for Git lookups. Overlapping
  readers on one replica can share that claim only for the same repository,
  ownership epoch, placement identity and Git state digest. The digest covers
  the root and visible ref transactions. Readers still independently resolve
  revisions and hold their own pins. The [capture writer](../../../crates/crab-metadata/src/capsule_protocol/read_capture.rs)
  writes the last inventory page and the small descriptor concurrently.
  Both must verify before the claim can be created. Earlier pages drain
  one at a time. Browser previews release their pins after capturing
  files and masks. SQL retains the view because the worker can request
  more groups. Losing the pin cancels the query and discards output.
  After successful local execution a replica can keep up to eight retention
  claims for three seconds each. The timer starts before fenced release.
  This can defer table GC during a gap between queries. A second completion
  cannot extend a running timer. Expiry and shutdown drop the extra owner
  independently of active readers. A subsequent reader still observes GC
  barriers, opens the current Git view and acquires a valid pin. Idle
  claims hold no query slot, Git reader, caller identity or table data.
  Distributed execution and peer scans do not start idle timers. Their
  claims drain when the last reader finishes.
- The [Repository Cell](../../../crates/crab-server/src/cells/repository/iceberg_query.rs)
  admits four distinct concurrent requests per repository. A request ID
  has at most one active attempt across the fleet. Admission checks
  one durable UUIDv7 pin and up to four live documents in one transaction.
  Consecutive accepted claims in one command reuse the live scan,
  updated in input order. A rejection or any other action invalidates it.
  The first pin write sweeps expired pins once in issuance order, up to
  four per input in the command (16 maximum). The range stops before
  the first live UUIDv7 millisecond so an empty sweep skips decoding
  live pins. The transaction still checks each stored expiry before deletion.
  Retained storage scales with admissions in the retry window. Idle
  repositories retain expired pins until new admissions. Checkpoints address the
  request ID directly and verify the active lease. Live and recoverable
  attempts cannot be displaced by unrelated requests. The server captures a candidate Git
  view first. One claim transaction records the actor, placement, ownership
  and request digest together with the commit before any table lookup.
  An isolated local query uses two ledger mutations including release.
  A command loads the bounded history page on the first accepted history
  change, applies accepted changes in order and writes the page once.
  The history, background results and lease changes commit atomically.
  Each replica collects overlapping claims and releases while a command
  is in flight for that repository. For a shared live or warm view, the
  first claim can wait up to 32 ms for other coordinators opening Git
  on this repository, or 40 ms if the node is full. The coordinator
  stops counting as an opener under the same lock that enqueues its
  claim, so two simultaneous arrivals cannot overtake each other between
  counting and enqueueing. The queue flushes
  when it reaches the count of those opens plus the submitting claim.
  Other repositories, slot waiters, peer scans and executing queries
  cannot increase the target. Scheduling can take longer.
  Fresh claims admitted together share one [release window](../../../crates/crab-server/src/iceberg/query/batch.rs).
  The first successful release flushes as soon as the queue reaches the
  number of fresh claims. For fast Cell writes it waits at most one eighth
  of the admission round trip. For slower writes, use twice the time
  above 30 ms when that gives a longer window. This lets mixed scans
  finish together when a second serialized write would be expensive.
  The cap is one admission round trip or 20 ms per fresh claim,
  whichever is shorter. Four claims can wait at most 80 ms.
  The deadline starts at submission. Joining an in-flight command
  consumes the window too, so a late sibling cannot restart the timer.
  Delays below 1 ms are skipped. Isolated requests, errors and recovery
  never start a release timer. Each caller waits for its own fenced outcome before
  receiving rows. Up to four requests share a mutation. Claims and
  local releases validate before writing. Distributed cleanup retains a
  separate savepoint because it can stage chunk deletes before a stale
  lease is rejected. Storage errors abort the whole command. Large checkpoints and
  recovery transitions still run individually. Distributed
  execution registers a plan, checkpoints every mapper in an exchange
  and persists the final outputs from peers. On a fresh buffered query, the
  coordinator sends its own terminal output directly to the merge worker.
  Streamed exchanges checkpoint every reducer before publication.
  An existing binding wins even when the branch moved or disappeared. The
  server closes a displaced view and reopens the bound commit under the
  same deadline. The
  retry window ends 15 minutes after UUIDv7 issuance. Clock skew into the
  future is limited to 30 seconds. A lost attempt expires after 90 seconds.
  A retry after binding reopens the original commit or fails if unavailable.
  An ordinary retry recomputes the result. Use ORDER BY with a unique key for stable
  ordering. Recovered tasks can be reused, but execution may repeat.
- The [server](../../../crates/crab-server/src/iceberg/query/mod.rs) accepts one
  or two lowercase aliases and 8 KiB of SQL. A shared semaphore limits
  coordinators, remote tasks and recovery attempts per server. It uses
  the smaller of CPU job credits and half the effective memory divided
  by 640 MiB, clamped to one through four slots. With enough credits,
  2 GiB admits one worker, 4 GiB admits three and 8 GiB admits four.
  On multi-slot hosts background execution and recovery share a quota of
  one fewer slot. A single-slot host shares its worker across classes.
  The immediate path admits up to eight coordinators per replica including waiters. The
  [Directory Cell](../../../crates/crab-server/src/cells/directory/sql_quota.rs)
  limits the fleet to two concurrent coordinators per account and three
  per organization across repositories. Reservations cover foreground,
  background, explain, comparison and recovery work. Peer tasks use local
  slots under their coordinator. A reservation expires after 90 seconds.
  A failed renewal stops work early. Quota rejection returns HTTP 429,
  `QUOTA_EXCEEDED` and `Retry-After`. Recoverable queued SQL waits for fleet
  quota within its queue deadline. Immediate contenders have 12 seconds total to wait for coordination pressure
  to clear and acquire a worker and a bulk read permit. Bulk read
  admission can wait up to two seconds within this window. Queue
  saturation, shutdown and timeouts can return HTTP 503. The replica limits do
  not enforce a fleet-wide CPU, scan or monetary budget.
  It shares bulk read admission and limits planning and execution to 45 seconds
  in the foreground and 720 seconds with `?background=true`. It rechecks current access before dispatch and delivery.
  Disconnect cancels foreground work. Shutdown cancels both modes. A stale lease cannot release
  a successor or deliver output. A retry with changed inputs returns 409.
- The [worker](../../../crates/crab-server/src/sql_worker/mod.rs)
  accepts one read-only SELECT with comparisons, IN, BETWEEN, null tests,
  inner joins, grouping, count, sum, min, max, integer column averages,
  ordering and limit. No table functions,
  external scans, writes or scalar subqueries. It applies delete masks
  before SQL. It binds flat columns by Parquet field ID, preserves stored
  nulls and supplies initial defaults for absent fields. Ungrouped integer
  [sums](../../../crates/crab-server/src/sql_worker/sum.rs) reduce
  typed Arrow buffers into 128-bit totals without a decimal array per batch.
  Non-distinct integer `AVG` tracks a 128-bit sum and a non-null count,
  returning Float64. For a single-table projection of counts, integer sums
  and integer averages, each partition checkpoints the exact sum and
  non-null count per average. The coordinator divides once after merging
  all partitions. Grouped exchanges send rows to the key owner. Empty
  and all-null inputs return null.
  Grouped and distinct sums keep
  DataFusion's widened decimal path. Decimal sums accept up to 28 input digits.
- Each input can span more than 16 MiB of data. Admission now charges
  [selected ranges](#range-planning) and rows. DataFusion receives a
  128 MiB operator pool and a private scratch directory with a 512 MiB
  spill reservation per native worker. Operators that support spill can
  use this directory. Other allocations can still fail. The
  distributed map stage uses [separate disk reservations](#recovery-and-cost). The Unix CPU limit is 15 seconds in the foreground and 600 seconds for background SQL.
  Linux also sets a 1 GiB address-space ceiling. Other systems need external memory isolation.
  Foreground results and scalar finalization retain the 10,000-row and
  4 MiB output limits. Local background SQL and distributed background
  group and join results use the page and repository budgets described under [storage cost](#storage-and-coordination-cost).
  Unsupported inputs include encrypted files, Avro, nested fields, lineage
  projections and omitted identity partition fields.

### Diagnosing slow SQL

Use the `crab_iceberg_sql_phase_seconds` histogram to compare admission,
planning, execution, publication and recovery. Dropped phase futures
count as errors, including timeouts during planning. Execution includes
coordinator planning and read-pin release. Recovery includes execution
and publication. These intervals overlap. Publication measures acceptance
of the final Cell update and shuffle reclamation, so recording a failed
query can still be a successful publication. A fenced update counts as an
error even when the RPC succeeded.
Worker exit codes map to fixed HTTP `error.reason` values for foreground
requests. Check `UNSUPPORTED_SQL`, `RESULT_LIMIT`, `RESOURCE_LIMIT`,
`SPILL_LIMIT` and `EXECUTION_FAILED`. A lost child returns HTTP 503.
The server discards worker stderr.


Successful foreground SQL responses include [Server-Timing](../../../crates/crab-server/src/iceberg/query/timing.rs)
durations in milliseconds. The [HTTP boundary](../../../crates/crab-server/src/server/http/boundary.rs)
measures the local owner's middleware around the query handler. The
coordinator tracks successive intervals from handler entry through the
final access check. Repeated intervals accumulate. Parallel reads
contribute elapsed wall time once. No statement text, paths or identities
are included.

Successful history and saved-result GETs report the same HTTP intervals.
Their handler reports `admit` for the history queue, `access` for the
initial grant check, `history` for the Repository Cell read including
any retry, and `authorize` for the final ownership and permission checks.

| Metric | Work included |
| --- | --- |
| `http_auth` | Principal authentication |
| `http_policy` | Ingress checks, mutation policy and repository membership |
| `http_owner` | Repository owner routing and local admission |
| `http_archive` | Archive check and principal handoff |
| `http_extract` | Route dispatch and request extraction including JSON |
| `http_response` | Audit, task handoff and response preparation after the last access check |
| `admit` | Repository and compute access, request validation, coordinator admission and slot wait |
| `view` | GC barriers, opening the Git view and resolving a revision, including a pinned retry |
| `retain` | Establishing or waiting for a GC claim and acquiring a pin |
| `claim_queue`, `release_queue` | Time after submission collecting siblings until the target or deadline, whichever comes first |
| `claim_dispatch`, `release_dispatch` | Remaining wait to start the command, including a prior in-flight batch and dispatcher scheduling |
| `claim_ingress`, `release_ingress` | Final local attempt from SDK ingress through owner dispatch, decoding and transaction setup |
| `claim_transaction`, `release_transaction` | Synchronous owner transaction, including replay lookup, domain work and receipt |
| `claim_gate`, `release_gate` | Prepared owner response until Cellar returns the gated answer to the namespace caller |
| `claim_transport`, `release_transport` | Remaining command time, including encoding, SDK return, decoding and earlier attempts |
| `claim_handoff`, `release_handoff` | Coordinator preparation before submission and resumption after the command returns |
| `bind` | Resolving source tables, metadata and schemas |
| `plan` | Worker launch and waiting for DataFusion plans after binding |
| `manifests` | Preparing input scans, including manifest pruning and delete preparation |
| `read` | Servicing local Parquet requests, including footer inspection and prefetch |
| `execute` | Scheduling, worker and pipe waits, and distributed dispatch, checkpoints and reduction |
| `finish` | Finishing the Git read, checking the pin and encoding input metrics |
| `authorize` | Coordinator access checks after binding, scan preparation and release |

Sum the seven `claim_*` intervals **per request** to recover Cell
admission time. Sum `release_*` the same way for fenced release.
Only a caller present during collection accrues queue time. A second
wave behind an earlier command counts that wait as dispatch. Every
sibling reports the shared command duration once. The four command
intervals add up to the former Cell round trip.

The [private timing marks](../../../crates/crab-server/src/cells/timing.rs)
are local to one process. A command answered by another process after
an ownership change reports its entire round trip in `*_transport`.
A retried command attributes only its final successful attempt to
ingress, transaction and gate.

The gate interval includes SDK scheduling
and delivery around the proof. It cannot isolate a single object PUT.
Cellar still runs its ordinary output gate. No additional synchronization
request or timing data enters the durable receipt.

The worker can start while the server binds tables. Peer work can overlap
local reads. Treat `execute` as elapsed time outside those local intervals.
It includes waits for peers and does not measure worker CPU or sum remote
I/O. The [Spark qualification](../../../crates/crab-server/tests/qualify_iceberg.py)
reports admission and release p95 and the mean phase times of the
requests at or above client p95.

`client` covers decoding and result checks after the HTTP client has
buffered the response. `outside` covers transport, body transfer, outer
dispatch and any additional forwarding hop. The forwarding replica
preserves the owner's timings without adding overlapping intervals.
Compare equivalent workloads and admission rates. Adding
per-phase percentiles would mix unrelated requests.

### Storage pressure

The [pressure monitor](../../../crates/crab-server/src/iceberg/pressure.rs)
times retained Git view capture and query ledger commands on each node.
If an operation is pending after a quarter of the six-second serving lease,
fresh plans stay local for one lease interval. After half a lease, the
node also declines peer work and defers recovery admission. Public SQL
requests with an account queue ticket wait through brief stalls without
holding a worker or Git read permit. Foreground execution can proceed
2.5 seconds after the last stall observation. A background submission waits
for distributed execution to reopen so it does not lose its scan allowance
to local fallback. The monitor refreshes these windows every quarter lease
while the operation is outstanding. No timer runs when the node is idle.

History and saved result requests use the 32-slot catalog admission
limit. They wait up to two seconds for a general read permit, held through
response delivery. A poll reads up to 24 receipts. A download reads a bounded
SQL export chunk at a time or up to 16 MiB for a comparison. Neither requires a scan worker or bulk
read permit, so scans can occupy every bulk slot while polling continues.
Compute grants and repository ownership are rechecked before delivery.

For a transient unavailable Cell response, read-only grant, task inspection
and history lookups can issue up to two more reads after delays of
250 ms and one second within a shared two-second retry window. These
requests add no direct object writes or idle polling. Access denials,
stale task ownership, closed Cellar ingress and missing runs are terminal.
Only the Cell client can retry mutations using their existing identity.
Check the server log for admission timeouts, peer acknowledgement
failures and execution deadlines.

Monitoring keeps the original future alive. Accepted tasks can checkpoint
and release, and recovery uses its original partition plan. These are load
signals, independent of Cellar's authority checks. After a lease fence use
[process supervision](../../../crates/crab-server/deploy/operations.md#recover-a-standalone-unix-server-after-lease-fencing)
and retry the same request ID and statement within the retry window.

### Range planning

On the local path the owner uses one isolated process for planning and execution.
Process startup overlaps table lookups after the Cell claim. Only after
authorization does the server send the SQL and pinned schemas.

The process reuses its DataFusion session and can reuse the validated logical plan
when the projected schemas are unchanged and no runtime key needs binding.
No worker state crosses requests.

The [worker planner](../../../crates/crab-server/src/sql_worker/planner.rs)
collects columns needed to resolve the original statement and filters
DataFusion places directly above a single use of each input. An equality
join can propagate a range on one key to both scans.

Each input binds names
to its own field IDs. A shared input used twice keeps both sets of columns
and skips predicate pushdown. A limit never authorizes earlier truncation.
DataFusion evaluates the complete original SQL over the selected rows.

The [server planner](../../../crates/crab-server/src/iceberg/dependencies/scan/mod.rs)
checks all manifest locations, specs and sequences before selecting reads.
It compares data and delete manifest summaries in historical partition
spec order. A surviving v3 delete manifest keeps every data manifest in
the same spec for vector target validation. Unpartitioned equality deletes
remain global.

Crab then filters identity partition tuples before opening
files and uses exact Parquet statistics for row groups.
[Inclusive tests](../../../crates/crab-server/src/iceberg/dependencies/scan/predicates.rs)
cover integers, strings, booleans, nulls, ranges and same-column equality
lists. Unknown bounds, unsupported transforms and mixed disjunctions retain
candidates. This assumes valid writer declarations. A query cannot detect
incorrect partition tuples or statistics in objects it skips.

Pinned table metadata, manifest lists with typed partition summaries and
selected manifests reuse the
[disposable SQLite index](../../../crates/crab-server/src/iceberg/manifest_cache.rs)
shared with publication, with scan-specific parsing keys. A fresh HEAD must
confirm the same transport, immutable version and size to avoid the GET.

Without a stable generation, Crab downloads the bytes and can reuse parsing by
content hash. Cache loss leaves scan limits, partition and sequence checks intact.

For an inner equijoin on one direct integer key per distinct binding, the
worker computes live minimum and maximum keys after deletes. Only exhaustion
publishes the range to the other cursor. A probe that has already started
cannot use it. Residual filters can make this range wider than required.
A shared alias, transformed key or LIMIT disables this optimization.

Crab reads the Parquet header, footer and selected column chunks under a
single observed generation or ETag per object. It reuses chunks already
in the footer window. Equality keys, position deletes and deletion vectors
use the same source tracking and read budget. The server resolves delete
masks up front, including any required equality-key reads.

DataFusion drives the [worker stream](../../../crates/crab-server/src/sql_worker/projection.rs)
through a bidirectional pipe. The worker identifies an input and a forward-only
cursor. Only the server selects objects, ranges and generations. On demand
it opens a file, inspects its footer and sends one projected group with
group-relative delete positions.

The [sparse reader](../../../crates/crab-server/src/sql_worker/ranges.rs)
reuses the parsed footer for later groups in that file. A count without data
columns still applies deletes. A limit can stop later reads after DataFusion
has applied deletes and filters. Sorting may still require the entire scan.

The server overlaps up to four column range reads in projection order.
A cursor schedules up to four groups from one file, capped at 2 MiB of
framed data or a single larger demand group within the transfer budget.
For demand groups above 2 MiB, all workers in one server process share
a FIFO budget of 32 MiB of framed reads in flight. The server reserves
each window before issuing ranges and releases it when the reads finish
or the request is dropped. This protects Cell writes on shared storage
without splitting ranges or reducing the number of replicas.

During assembly, fetched chunks and output frames can coexist. The window
limit excludes decoder buffers, the footer probe and storage client overhead.
LIMIT disables group read-ahead. Cancellation drops queued reads with the request.

A cursor decodes batches of up to 8,192 rows. Identical physical and logical
types reuse the Arrow array. Each side of a self-join gets its own cursor.
Scans sharing an input also share its read and transfer budgets. A second
cursor can reread the same groups. The worker buffers the final IPC result
so a late read or decode failure cannot deliver partial rows.

The server validates up to 100,000 manifest descriptors before pruning.
Each manifest or list must fit 4 MiB. For a selection containing only data
manifests, it opens up to two at a time, with 128 MiB total encoded metadata
including the list. It checks up to 100,000 entries and retains up to 16 MiB
of selected path strings including resolved storage keys. Duplicate file
and row allocation checks span all opened manifests, even for files later
pruned by partition. Memory also includes per-file descriptors, identity
hashes, row ranges and the manifest list. It still grows with file count.

With selected delete manifests the verifier needs cross-manifest state.
The 16 MiB encoded limit still applies. A separate 32 MiB estimate charges
for each retained manifest, entry, path, partition and delete target. This
estimate is an admission control, not a measurement of resident memory.
Delete planning admits 2,048 logical reads, 32 MiB and one million delete
records or vector positions per input. The scanner keeps masks compressed
and emits offsets only for selected groups. The browser limits are separate.

Planning reads count toward the task's 16,384 logical reads and 1 GiB per
input. Distributed single-input counts, integer sums, averages and eligible
ordered limits have 2 GiB per foreground task and 72 GiB per background task.
Distributed background sorts also allow 72 GiB of scan input per task.
Their sorted output must fit the smaller run budget below.
The worker pipe has an independent cumulative allowance of the same size.
Local execution, joins and exchange keep 1 GiB. Each encoded frame fits
32 MiB and each group's expanded projected columns fit 64 MiB. Completed
groups release their buffers before the next demand. The browser's separate
whole-snapshot preview still admits at most 64 manifests and 64 live entries.

A scan admits up to ten billion physical rows. Join cursors start with
100,000 rows each. For direct joins on distinct inputs with an eligible
key, if one input has fewer than 100,000 candidate rows the other may scan
up to ten billion divided by the smaller count (at least one for division).
This keeps the worst-case join product within the decimal SUM bound.
I/O, memory and time limits can stop a scan much earlier. A statement
exceeding a budget fails in full.

Each input in `X-Crab-Table-Inputs` includes a `scan` object. `manifests`
counts descriptors and `selected_manifests` counts manifests consulted.
`manifest_bytes` includes the list and downloaded manifests. A verified
`manifest_version_hits` entry skips the manifest body. `prefetched_groups`
counts extra groups scheduled beyond demand and `peak_window_bytes`
measures the largest scheduled payload.

`runtime_filter` indicates that
a completed join input supplied bounds before the first probe. `files` counts
live data files in those manifests before partition pruning. `groups` counts
row groups in files whose footers were inspected. `selected_files`,
`selected_groups` and `selected_rows` count physical work requested across
cursors before applying deletes and SQL filters.

`peak_group_bytes` is the
largest individual group payload sent over the pipe, including any footer
and delete offsets. It excludes the length prefix and decoder allocations.
`reads` and `read_bytes` measure data and delete object reads, including
footer probes. They exclude manifests, Git, retries inside the storage
client and result delivery.

### Native distributed execution

The [scheduler](../../../crates/crab-server/src/iceberg/scheduler/mod.rs)
uses one coordinator and up to 15 peers for eligible single-input counts,
integer sums and hash exchanges. All servers need the same server build,
catalog storage, account authority
and access to the same Repository Cells. The private mTLS request contains
a repository UUID, attempt, task ordinal, destination generation and an
optional assigned page of file paths, sizes and row counts. The peer obtains the statement and identity
from the Cell. It checks the current durable admin role or compute grant, account
suspension, S3 policy, placement and ownership. A session's transient group
claims cannot authorize background reads. Only an authorized caller at the
public endpoint can receive the final result.

The coordinator samples the first 32 Cellar leases on demand, with
a one-second deadline. Overlapping schedulers on the same server share
one in-flight observation. The last waiter drops it so the next wave
checks current leases and load. Peers are ordered by reported memory use.
The receiver checks its generation, readiness, memory headroom, worker
permit and bulk read admission.

The task budget reserves half of effective
memory for server work. Each slot reserves 512 MiB for the worker and decode buffers.
One quarter of the remaining per-slot allowance must cover the task
frame, capped at 32 MiB. A 1 GiB profile declines delegated tasks.
Foreground RPCs time out after ten seconds, or 35 seconds for assignment
pages describing more than 32 MiB of source files. The latter may need
multiple turns at the shared read budget. The request body still has ten
seconds to arrive. Background RPCs have 660 seconds.
A peer can use up to 600 CPU seconds within that window. The coordinator
has 720 seconds including planning, dispatch and final reduction. Each
background participant sets the pinned Git operation's wall time to the
same 720 seconds, including during recovery and when reopening a bound
commit. [Git completion](../../../crates/crab-remote-git/src/operation/mod.rs)
checks its deadline even if the final Git read happened before scanning.
The ordinary five-minute Git limit would discard completed partitions.
Object and byte limits do not change. Lease loss, an expired retry binding, access
revocation, disconnect on foreground work or shutdown can still stop
the job. A new owner cannot extend the original UUID's 15-minute window.
The request body timeout stays at ten seconds. Only the active background
coordinator can renew the 90-second attempt lease. Every 30 seconds it
rechecks access and renews through the Cell. Peers check access and inspect
the same live lease. Each check has a 20-second timeout. Expired owners
cannot renew or commit. Renewal stops at the 15-minute retry boundary.

Each replica opens its own retained Git reader and resolves the pinned
tables. A plan fingerprint covers SQL, aliases, hints, schemas, snapshot
IDs and ordered paths, sizes, row counts and delete positions. A peer reads
its share of the files directly through Crab's validated range reader.
For single-table whole-file scalar, ordered and grouped scans the coordinator
stores per-slot assignment digests in the Cell. Each peer checks its
pinned commit, logical plan, table UUID, schema and snapshot and verifies
the page before opening any data source. Paths must belong to the table.
The page includes compressed file-relative Roaring delete masks.
When validation read a data file, the assignment binds its resolved
storage target and strong validator or version even for an empty mask.
The peer checks that identity on its first read and subsequent reads.
A mismatch aborts that task. If the proof is unavailable, a page exceeds
1 MiB, or the query joins tables, peers independently verify the manifests
and complete physical plan. Local replays also recheck the plan.

For scalar and eligible ordered scans, the coordinator opens one file
when its estimated cost is at least twice the cost of all other files
combined. This includes the single-file case. Placement weighs its
selected row groups by projected bytes and rows alongside the other
whole files. A peer receives only its assigned physical group ordinals
with the pinned storage target, validator and file-relative delete mask.
The page digest covers that assignment. Without an assignment page,
peers independently check the footer, tail and plan fingerprint.

Each participating replica reads the shared footer. Files up to 64 KiB
cost one GET per participant, covering all data. Larger files need a
tail GET and a header GET, plus one more GET if the footer extends
past the tail. Each slot then fetches its selected ranges outside the
tail. Other files remain on one slot each. Physical file and group
totals count the shared input once.

The [placement planner](../../../crates/crab-server/src/iceberg/scheduler/placement.rs)
evaluates eligible widths up to the number of files or selected groups.
It estimates each file's cost as bytes plus eight bytes per physical row.
Within each input it assigns largest files first to the least loaded slot,
carrying load across join inputs. Prefer a slot with enough remaining
rows before comparing loads. File order breaks ties. A split file runs
first, followed by the remaining files in their original order.
On dispatch or takeover, a successful peer can take another pending
slot immediately. The private task endpoint returns HTTP 429 only when
capacity is unavailable before execution. The coordinator retires that
peer for this stage and queues the unstarted slot once for another peer.
Each peer runs at most one task at a time for this dispatch. Slot numbers
and the plan digest stay fixed.

Timeouts, transport errors and failures after execution starts can hide
a committed result. The coordinator checks the ledger at the stage
barrier before replaying missing work locally. A second capacity refusal
also goes to that check. Public SQL quota responses are unchanged.

Starting at one slot, a wider layout must
lower the busiest slot's estimated cost by at least one eighth to justify
extra coordination. A join with at least 32 times as many rows on one
side stays local when both sides fit their cursor limits. This avoids
shuffling the probe and lets eligible joins use a runtime filter.

When the whole input fits the row budget the planner avoids splits that
would exceed a slot's share. Otherwise the
planner still allows row-group pruning to establish whether the scan fits.
The dynamic load estimate selects peers only. A takeover uses the original
width and verified inputs to reproduce identical assignments.

Remote reducers bind the same Git
commit, table schemas, SQL, aliases and optimized plan. They verify the
logical fingerprint and consume committed Arrow buckets without reopening
manifests or reconstructing delete masks. Each partition gets its own bounded
read and transfer allowance. N tasks share the row limit. Per-group
memory limits are unchanged. A 16-way scalar scan admits up to 32 GiB
in the foreground or 1,152 GiB in the background before retries. A distributed partition
that exceeds its budget can cause a fresh local execution at the same pin.

- A single-table projection of ungrouped counts, integer sums and averages uses
  [checked scalar reduction](../../../crates/crab-server/src/sql_worker/partial.rs).
- A direct integer or string grouping key or a two-input, same-type
  integer or string inner equijoin can use
  [Arrow exchange](../../../crates/crab-server/src/sql_worker/exchange.rs).
  Mappers mix integer keys with the SplitMix64 finalizer before taking
  the remainder to distribute common strides. They use the first four bytes
  of the BLAKE3 digest of UTF-8 keys as a little-endian unsigned integer
  modulo the partition count for strings. Nulls use one bucket.
  For a single table grouped on one projected key with only non-distinct
  counts and integer sums, each mapper evaluates the filters and aggregates
  before partitioning. Reducers group the partial rows again and add the
  counts and widened sums. The plan fingerprint binds the key position.
  Other shapes exchange projected rows and each reducer reapplies the
  original SQL predicates on its bucket. A mapper cannot use bounds from an incomplete
  build side to prune a probe. A grouped join requires the same named join
  key as its grouping column. For global counts and integer sums over
  eligible joins, each reducer computes an aggregate on its assigned pairs
  and the final worker adds the partial results with overflow checks.
  Eligible joins may [share hot buckets](#sharing-a-hot-join-bucket).
  For other distributed results the final worker checks schemas, total rows
  and IPC bytes before concatenation. Result order is unspecified.
- A projection over one table with an optional filter can use
  [distributed top-N](../../../crates/crab-server/src/sql_worker/top_n.rs).
  Use a literal LIMIT from 1 through 1,000, zero offset and ORDER BY
  projected integer or string columns. Each partition returns at most N
  candidates. A row below its local cutoff already has at least N rows ahead
  of it. The final worker validates schemas and candidate counts and applies
  the same ordering and limit to those rows, including null placement.
  Use a unique last key to resolve ties. This still scans all matching input.
- Background ORDER BY with no limit or offset can distribute the same
  single-table projections and sort keys. See [external sorting](#distributed-external-sorting).
- Unbounded foreground sorts, hidden sort keys, unordered limits, positive
  offsets, HAVING, self-joins and other unsupported distributed shapes stay local.

#### Sharing a hot join bucket

In an inner join, a key appearing L times on the left and R times on
the right produces L × R pairs before further filtering. Hashing by key
alone sends all those pairs to one reducer. For plain projections and
eligible scalar and grouped aggregates, each mapper records the two row
counts per bucket in its private Cell receipt. No key samples leave the worker.

The [scheduler](../../../crates/crab-server/src/iceberg/scheduler/placement.rs)
uses the product of the totals as an upper bound on candidate pairs.
Different keys can share a bucket, so this estimate can overstate work.
Rank buckets by this estimate, breaking ties by slot. Pair the largest
with the smallest, then the next largest with the next smallest. Leave
an unpaired middle bucket alone. Each pair qualifies independently when
the larger bucket has at least 65,536 candidate pairs and splitting it
cuts the estimated peak by at least a quarter. Include the helper's own
work in the estimate and round the larger half up. The entire uncompressed
map stage must fit 32 MiB.

For example, two buckets with 90,000 candidate pairs each can use two
helpers with 16 pairs each. The estimated peak falls to 45,016. Each
helper keeps its own bucket and reads its partner's hot bucket too.
Both workers traverse the committed maps in slot order. One keeps even
row positions on the larger side and the other keeps odd positions.
Both retain the smaller side in full. Equal keys in the helper's own
bucket cannot match keys in the hot bucket. Every matching pair therefore
appears once, including duplicates. Recovery repeats the decision from
the same sealed counts.

A grouped join can split when the projection includes its one join key
exactly once and all aggregates are non-distinct counts or integer sums.
Reducers apply the original filters and join before aggregating. A final
worker regroups by the projected key and adds the partial counts and
widened sums. It reads buffered partials within the 1 MiB reply budget
or streams verified background runs from private files, reserving the
input size plus 512 MiB of spill capacity. Averages, distinct aggregates
and groups with hidden keys stay together on one reducer per key.

Each helper adds one Cell read and at most one range GET per external
mapper. No bucket is shared twice. Extra reads cover at most one copy of
the map payload before retries. Inline maps need no object requests.
Sharing adds no map PUT, HEAD, LIST or DELETE. Measure reducer output
chunks separately because the distribution of rows changes.

#### Distributed external sorting

Submit a background query such as `SELECT id FROM t ORDER BY id DESC`.
Use `recover=true` for durable admission and takeover. The scan workers
apply delete masks, filters and projections, then DataFusion sorts each
partition with the worker's 128 MiB execution pool and 512 MiB spill
allowance. A sorted partition is called a run. All slots, including the
coordinator's, checkpoint their runs under the current query lease.

Each run fits inline or in private 8 MiB chunks. The
[coordinator](../../../crates/crab-server/src/iceberg/query/streaming.rs)
reserves the total checkpoint bytes on local disk, validates each block,
checks matching IPC schemas and writes one Arrow stream per run. The
[final worker](../../../crates/crab-server/src/sql_worker/ordered.rs)
merges up to four streams at a time in the requested key order with
the same null placement. For five through sixteen runs, the coordinator
orders the inputs by checkpoint size. The worker merges just enough
small inputs to leave four final streams. For five runs it rewrites
only the smallest two. For eight it merges four, then two, and carries
the largest two straight to the final pass. The final pass returns pages
under the usual single-credit protocol. Intermediate files never enter
object storage.
The coordinator checks the total row count before publishing the result.
Tied rows have no guaranteed relative order. Add a unique final sort key
when consumers need a repeatable sequence.

| Resource | Per attempt before retries |
| --- | --- |
| Scan output for N slots | Up to floor(128 / N) chunks per run, including framing. Two slots allow 512 MiB each and sixteen allow 64 MiB each |
| Final staging | Reserve the total checkpoint size, up to 1 GiB. Above four slots add the selected inputs plus up to 4 MiB for IPC padding, capped at the total checkpoint size. Release both with the worker |
| External run storage | For K chunks, K PUTs, up to K verification GETs, K merge GETs and K DELETEs on release. No additional LIST or HEAD |
| Private result | Normal page, byte, expiry and tenant limits still apply |

During a multi-pass merge the worker requests credit on its first
intermediate write in each nonempty group. If the child exits unexpectedly
before it signals readiness for final output, the coordinator rechecks
access and starts one replacement under the same deadline. It retains
the original verified files and disk reservation. The failed child's
anonymous intermediates disappear on exit. This retry needs no shuffle
GETs or new result objects. A protocol violation, known worker error or
failure after the output boundary cannot take this retry.

A replacement coordinator can reconstruct the inputs from sealed runs
without rereading table files. An over-budget run or intermediate pass
fails the distributed attempt. Narrow
the projection or filter the input. A new attempt cannot publish a
partial export from a previous owner.

#### Recovery and cost

The [Repository Cell ledger](../../../crates/crab-server/src/cells/repository/iceberg_query.rs)
registers the actor, request, commit, partition count and fingerprint before
dispatch. Each durable slot accepts its
first completion under the active lease. Slot zero belongs to the coordinator.

On fresh execution, only its final scalar, top-N or buffered reducer output bypasses the
ledger and base64 encoding. A successful fenced release still precedes
delivery. Loss before release can cost one extra local task. Recovery
persists all missing outputs before sealing.

A reducer cannot commit until
every map slot is complete. The coordinator reads the committed slots even after a
lost response. Recovery reuses a complete stage from the first read.
It recomputes only missing partitions. A displaced worker
cannot replace a result or release the successor's claim.

The [Repository alarm](../../../crates/crab-server/src/cells/repository/iceberg_wakes.rs)
tracks up to four SQL deadlines in one Cell document. Opted-in local
attempts arm it on acceptance. Distributed attempts arm it on registration.
Renewal moves the deadline. Cancellation and release remove it. A sealed
foreground plan wakes at binding expiry for cleanup. The next alarm is
the earliest deadline across SQL, Actions and issue transfers.

On expiry the Cell commits a ten-second retry before sending one wake for
the due jobs in that repository. A full channel, busy host or lost message
leaves the retry armed. The S3-enabled server's
[dispatcher](../../../crates/crab-server/src/iceberg/query/mod.rs)
buffers up to 128 wakes, processes four batches concurrently and checks
local ownership before claiming work. Duplicate wakes for in-flight jobs
are ignored. Worker, background and read admission still apply.

A transient capacity or storage failure can yield the lease immediately,
retaining completed slots and fencing late writes. If the yield fails to
commit, a crash on the same owner still costs up to 90 seconds of lease time.
When the Repository Cell reports a higher owner epoch, the repair poll can
recover checkpointed distributed work and registered local jobs early.
The new attempt must atomically replace the lease before it can proceed.
The original deadline stays fixed. Attempts without a recorded epoch
or resumable state retain their normal lease. After takeover the server
reauthorizes the actor, reopens the original commit, verifies the plan
fingerprint and finishes missing slots. This requires an available commit
and sufficient worker capacity inside the 15-minute retry window.

The existing table maintenance poll also checks eight repositories every
ten seconds on eligible deployments. Keep this repair path during alarm
qualification. Both paths must win the same atomic lease before reading
data. A disconnected foreground request releases its work. After owner
loss a client can resubmit the same ID and body to collect a sealed result.

Idle SQL schedules no alarms. Each shared alarm calculation reads one
bounded SQL deadline document. A lease transition can rewrite or delete
that document within its existing Cell transaction. A due alarm can
rewrite it once per ten seconds while delivery is unavailable, up to
six retries per minute per persistently due repository. Scheduling alone
makes no table object requests. Execution can reread data for missing
tasks, and release can delete external shuffle objects.

Each mapper shares a 32 MiB local staging reservation across all buckets.
One bucket may use all space left by the other streams. The worker writes
one Arrow stream per alias to each bucket, including schema and framing in
the allowance. It applies LZ4 when smaller and prefixes the decoded length.
The server checks cumulative expansion before checkpointing the map.

The Cell stores blocks up to the smaller of 256 KiB and 1 MiB divided
by the partition count. Each receipt may inline 3 KiB of encoded data,
further limited to 24 KiB divided by the total number of slots across
both stages. Larger Cell payloads use 96 KiB base64 chunks.

If any block exceeds the per-part limit, the mapper concatenates all blocks in
one [private staging object](../../../crates/crab-server/src/iceberg/scheduler/shuffle.rs).
A verified conditional PUT precedes the atomic Cell receipt with a fresh
object ID and per-block lengths and digests. Only the first accepted
completion wins. The reducer reads its own range, verifies length and
BLAKE3 before forwarding it to the worker, then requires exact decompression.
A reducer expands one mapper at a time, checks the schema and writes
private IPC streams for DataFusion to read in batches. Each reducer reserves
32 MiB per mapper for those files, up to 512 MiB in addition to the operator
spill reservation. Outside the [join split](#sharing-a-hot-join-bucket),
each key still belongs to one reducer. CPU,
scratch capacity, output skew or the mapper allowance can stop the job.

For N partitions and M external mappers budget M PUTs, up to M readback
GETs, M × N range GETs and M DELETEs on fenced release. Add up to M × H range
GETs for H helpers sharing distinct hot join buckets. There are no
extra per-query HEADs or LISTs. Inline maps add none of these operations.
At 16 slots the external payload is bounded by 512 MiB plus 1,024 bytes
of headers per attempt before retries. A failed write acknowledgement,
lost release reply or interrupted cleanup can leave private objects under
`table-uploads/shuffle-v1`. The hourly [staging sweep](../../../crates/crab-server/src/s3/multipart.rs)
streams the entire repository staging prefix and removes entries older
than seven days with at most eight deletes in flight. Budget one LIST
per provider page and one DELETE per expired object before retries.
At 1,000 keys per page, 10,001 entries require 11 LISTs and no HEADs or
body GETs. A failed deletion leaves that key for a later pass. Deferred or sealed jobs retain their
objects for takeover until release or expiry.

For distributed background queries with disjoint result rows, the
[reducer](../../../crates/crab-server/src/sql_worker/exchange.rs) emits
independent Arrow pages with one outstanding credit. Each page adds two
32-bit fields for row count and length. A small reducer checkpoint fits
the Cell block limit. A larger reducer checkpoints up to eight immutable
8 MiB chunks in private staging. The Cell fences the ordered IDs, lengths
and digests under the same task lease as the maps. The coordinator
[merges](../../../crates/crab-server/src/iceberg/query/streaming.rs) one
verified chunk at a time, validates identical schemas across slots and
feeds the encrypted result writer in partition order. Each result chunk
is at most 16 MiB. An over-budget reducer fails the attempt. A takeover
reuses completed slots and writes a new attempt's result manifest.

For K external reducer chunks add K conditional PUTs, up to K verification
GETs, K range GETs and K DELETEs on release. No HEAD or LIST is needed.
At 16 partitions allow up to 1 GiB of temporary reducer data before retries,
in addition to mapper spill and the independent result budget. A failed
task can leave uncommitted chunks for the staging sweep. No global order
is implied. Ordered limits use a separate bounded merge and additive scalars
use their typed finalization step. Deploy the matching worker binary with
each server. Drain in-flight exchanges before a mixed-version rollback.

Buffered reducer outputs, top-N candidates and scalar outputs each fit the smaller of
256 KiB and 1 MiB divided by the number of slots. The total raw reply
budget stays at 1 MiB. The largest Cell-only exchange retains 16 MiB
of map blocks and 1 MiB of
results per query. Four simultaneous exchanges can use 68 MiB before
base64 encoding, about 90.7 MiB encoded, plus metadata,
durability overhead and transient serialization buffers. Normal release
removes the chunks. Recovery needs no files from the failed host.

The preview changes ledger keys, plan fingerprints, placement and
worker encoding. The current worker handshake is version 7. Before
switching versions, stop admission, drain active jobs and
allow all retry IDs to expire (15 minutes from issuance plus up to 30
seconds of clock skew). Let maintenance reclaim expired work, then deploy
the same `crab-server` version on every replica. Mixing versions could admit the same ID twice.

For an isolated fresh N-part scalar or top-N query the coordinator and peers use
N + 2 Cell mutations and N stage or task reads. A background sort also
checkpoints slot zero, adding one mutation before result publication. A shuffle uses 2N + 2
mutations and 2N reads (N − 1 peer scans, N − 1 peer reducers and
two stage reads).

For three partitions that saves one mutation per query,
from six to five for scalar queries and nine to eight for exchanges. These counts
exclude authorization, Git retention, retries and Cell replication.
Discovery costs up to one LIST and 32 lease GETs per observation,
with one observation per eligible query in the absence of overlap.
There is no additional idle polling loop.
Direct data reads replace forwarding Parquet bytes to peers. For cold
metadata, budget one manifest list and the selected manifest bodies per
planning replica. With direct file assignments a cold 1,025-manifest
scan on five replicas needs 1,026 manifest GETs instead of 5,130. Four
peer requests carry at most 4 MiB of assignment data combined. There are
no new object writes or listings for pages. A two-table exchange plans files N times, down from 2N − 1.
At four partitions and 16 MiB of selected manifests this totals up to
64 MiB per input before retries, down from 112 MiB. Warm version
checks can replace GETs with HEADs.

The input metrics report acknowledged remote scans in `remote_tasks`,
their groups in `remote_groups`, acknowledged peer reductions in
`remote_reducers`, partition payload bytes in `remote_bytes`,
raw shuffle IPC bytes in `exchange_bytes`, scan-stage checkpoint payload
bytes before base64 in `checkpoint_bytes`, missing acknowledgements in
`task_replays` and previously committed scan slots in `reused_tasks`.

Exchange and checkpoint bytes are shared between aliases. Count them once.
Scan counts describe the winning partitions. They do not measure retries
or all metadata work by reducers.

#### Fleet qualification

Build `crab-server` first. The full Unix preview tests above include
peer overload, lost completion replies, a constrained peer, a grouped
join and automatic recovery with the real lease duration. To run the
local three-host Spark comparison, use the same disposable settings as
the integrated check below.

Start `iceberg::tests::fleet_demo_server`
instead of `iceberg::tests::demo_server`, then select the `native-fleet`
phase. The fixture runs three Cellar hosts in one process, each with a
4 GiB admission profile and separate native worker children. A profile
sets admission limits. It does not impose an OS memory limit.

The mixed run compares p95 latency for a one-commit Git history page and
the Tables catalog before and during SQL. Each phase issues 20 reads of
each endpoint and checks the returned Git head.

These are 80 extra HTTP
requests per drill. Compare each measurement with the deployment's latency
budget before allowing more capacity. These probes exclude push latency
and do not simulate a provider outage.

A 15 December 2026 local debug run used the account limit of two
coordinators with four fresh requests per wave. Across 252 waves in
300.61 seconds, 504 admitted queries matched Spark (166 scalar, 165
grouped, 173 joined) and 504 received HTTP 503.

The 216,000-row check
exchanged 2,615,304 bytes and checkpointed 879,958 bytes. After shutdown
the fixture reported 4,407 retention objects, 4,518,644 bytes and no
active reader claims.

| Local read path | Idle p95 | Mixed SQL p95 | Increase |
| --- | ---: | ---: | ---: |
| Git history | 2.15 ms | 5.13 ms | 2.98 ms |
| Tables catalog | 2.54 ms | 4.63 ms | 2.09 ms |

An earlier attempt during competing Rust builds returned matching rows
but used zero remote tasks on a scan requiring two peers. The fleet check
failed that attempt. The repeat passed after those builds finished.
These runs share one Mac and memory-backed storage. They show contention
and provide no cross-host availability or isolation guarantee.

On a shared Mac, the debug build matched Spark 4.0.3 and Iceberg Java
1.11.0 on a 108,000-row grouped scan. Three mappers exchanged 1,310,856
bytes, exceeding their former combined 786,432-byte limit. Each reducer
consumed its own bucket.

The gate measures four concurrent submissions of **one request ID** in
each of ten waves per workload after warm-up. In this run, one attempt
succeeded and three returned HTTP 503 per wave. The sample sizes are
small and timings depend on other host activity.

| Workload | Admitted median (ms) | Admitted p95 (ms) |
| --- | ---: | ---: |
| Scalar aggregate | 174.04 | 440.53 |
| Grouped aggregate | 402.21 | 828.90 |
| Grouped join | 522.53 | 584.08 |

The mixed phase now uses four fresh request IDs per wave and requires
more than 128 admissions in five minutes. The first two runs below
cycled a pool of 96 IDs. A normal release retains only the pin binding,
so a retry executes the SQL again.

Each admitted query must match Spark at the
original commit, use two peer scans and, for exchanges, two peer
reductions. The gate checks progress in every wave and requires at least
two admissions in a wave.

| Local mixed run | Seconds | Waves | Admitted | Busy (503) | Successes/s |
| --- | ---: | ---: | ---: | ---: | ---: |
| Previous single slot | 300.40 | 850 | 850 | 2,550 | 2.83 |
| Three slots | 304.52 | 243 | 729 | 243 | 2.39 |
| Three slots, fresh IDs | 300.07 | 442 | 1,326 | 442 | 4.42 |

The fresh-ID run matched Spark on 441 scalar aggregates, 455 grouped
aggregates and 430 grouped joins. All retention claims were released.
The three hosts shared a process and used release worker children.

The first three-slot run admitted three requests per wave, with 245
scalar aggregates, 245 grouped aggregates and 239 grouped joins. The admission rate rose
from 25% to 75%. Throughput was lower. The two runs had different host
load and the driver waits for the slowest request in each wave. Use
identical hardware and an open-loop load test before claiming speedup.

#### Scheduling and checkpoint comparison

The same three-host gate ran with both schedulers on the shared Mac.
Each wave admitted three distinct IDs and returned one 503. The updated
scheduler matched Spark for 225 scalar aggregates, 236 grouped aggregates
and 232 grouped joins. Neither successful run needed a task replay.

| Scheduler | Seconds | Waves | Admitted | Successes/s | SQLite growth per admission |
| --- | ---: | ---: | ---: | ---: | ---: |
| Prior scheduler, repeat | 300.12 | 219 | 657 | 2.19 | 458 KiB |
| Request-keyed checkpoints | 300.14 | 231 | 693 | 2.31 | 348 KiB |

Growth divides the change in sampled development bucket SQLite file
sizes, including journals, by admitted requests during mixed load. It is
a proxy for storage overhead. It cannot isolate checkpoint bytes.

In the ten same-ID waves, median admitted latency changed from 465 to
432 ms for scalar queries, 722 to 858 ms for groups and 947 to 664 ms
for joins. One earlier baseline failed the no-replay check. Another
baseline during concurrent builds admitted only 189 requests. Host load
varied too much to attribute the throughput difference to scheduling alone.

#### Weighted placement and compressed exchange

The expanded three-host gate retains the 108,000-row case and adds
a 216,000-row grouped scan over six files. The larger case matched
Spark with two remote scans and two remote reductions. Its 2,615,304
bytes of Arrow IPC exceeded the previous nine-bucket aggregate limit
of 2,359,296 bytes.

LZ4 reduced the checkpoint payload to 879,958
bytes before base64, including block headers. This gain depends on
compressibility and key skew. The same gate matched Spark for an
integer join with global COUNT and SUM and a grouped UTF-8 join
with null keys after deletes.

With competing builds, the five-minute mixed phase matched Spark for
315 admitted requests (106 scalar, 97 grouped and 112 grouped joins)
in 105 waves. One submission per wave returned 503. The workload and
host activity differed from the earlier comparison. Run under controlled
load before drawing conclusions about throughput.

#### Memory investigation

In the first three-slot run, two-second samples of the server test
process showed about 266 MiB RSS
at the start of mixed load, a sampled peak of 288 MiB, 225 MiB at the
end and 225 MiB after 75 seconds idle. The earlier single-slot run grew
from 259 to 302 MiB.

The shared Mac was also compiling other programs.
RSS can fall under system pressure without freeing live allocations.
Worker children were sampled separately, with up to six visible at once
and a peak combined 214 MiB. No worker remained during the idle interval.

At shutdown the in-memory repository store held 10,089 retention objects
with 12,644,880 payload bytes and **zero live read roots**. Released
claims remain until repository GC. Deleting them at query completion
would bypass the retention protocol.

Separately, the development Cellar
bucket's SQLite files including its journal grew from about 17.5 to
361 MiB on disk during mixed load and stayed there through idle. File
size does not measure live heap or production storage cost. Repeat with
a persistent repository backend and measure allocations, checkpoint
traffic and reclamation through multiple GC windows before sizing nodes.

In the run with request-keyed checkpoints, sampled RSS of the three-host
test process started mixed load at 273 MiB, peaked at 322 MiB and fell to
195 MiB after idle.

At shutdown the store held 9,669 retention objects and
zero active roots. No worker remained. The SQLite files grew from about
20 to 256 MiB during the mixed phase. These samples include other Cell
activity, journals and allocation granularity.

#### Repeated coordinator failure

The separate `rustfs_iceberg_query_coordinator_loss` test uses the isolated
RustFS process fixture described in [the table gate](iceberg-tables.md).
Build `crab-server` and use the same disposable
bucket, server binary and PyIceberg interpreter as the release gate.

```sh
cargo test --locked -p crab-server --lib \
  server::peer_e2e_tests::iceberg::rustfs_iceberg_query_coordinator_loss \
  -- --ignored --exact --nocapture
```

The original loopback RustFS run passed both failures in 292.5 seconds.
The batched admission build repeated both in 355.32 seconds in isolation.
The [RustFS workflow](../../../.github/workflows/architecture.yml) now runs
the test alongside the release checks. A local rerun with two Crab Server
processes passed in 269.15 seconds including both fixed waits.
An earlier attempt alongside a storage benchmark timed out creating the
namespace, before fault injection. Failure recovery under simultaneous
storage saturation remains unqualified.

Before each of the first two failures, the gate submits a small query and a distributed
300,001-group background query, checks remote reduction and reads both
private Arrow exports. After takeover,
the survivor must return identical bytes and the original Git commit for
each run ID. This checks shared result storage and the shared state key.

A third failure blocks the second private result PUT after all reducer
checkpoints commit. The unsealed result must be unreadable. Kill the
coordinator, withhold retries for 115 seconds and check that the survivor
publishes the original run using both completed map slots. Decode the
export and verify every group exactly once.

A fourth failure interrupts a descending background sort at the same
publication boundary. The surviving process must reuse both sorted runs
and publish the original query ID at the pinned commit. The check reads
all 300,001 IDs directly in descending order so a concatenation of
individually sorted partitions cannot pass.

The test suspended the coordinator's Parquet GET, killed the process and
withheld client retries for 115 seconds. The second server recovered the
scalar count. After the original server restarted, the second server
still owned the repository. The test gated and killed that new owner
during a grouped scan.

The restarted server completed both stages.
Each first retry reused two scan partitions at the original commit and
returned either the count of six or all six groups. The two gates matter
because killing an HTTP forwarder disconnects the request while leaving
the actual coordinator alive.

The expanded four-failure test remains unqualified on the shared Mac.
Three debug runs against local RustFS hit the 90-second wait for a
background result before the first crash. In the instrumented run,
the small query completed and the larger query produced intermediate
shuffle objects. Its final export never became available within the
deadline. A separate two-host grouping check using local storage was
stopped after six minutes without a verdict. Repeat both on an idle
host and record time spent reading partitions, reducing and publishing
the export before assessing failover.

Run the fixture on an idle volume. Concurrent builds and storage tests
on the same disk caused node lease expiry during setup.

These checks cannot establish physical multi-host performance, container
memory isolation or production capacity. Repeat with separate machines
and the same storage root. Record the storage request counts, resident
memory of each server and its workers, admission failures and end-to-end
latencies including retries. Compare against one replica on identical
inputs. Repeat under a constrained memory limit and during worker and
coordinator termination.

### Reproducing the integrated check

Use the Python 3.12 packages, Java 17 and `CRAB_ICEBERG_JARS` from the
[engine qualification job](../../../.github/workflows/architecture.yml).
After building the server, start a fresh disposable server with the
[demo setup](../../../crates/crab-server/tests/demo_iceberg.py). In a second shell,
export the same `CRAB_ICEBERG_DEMO_DIR` and the demo's `server.env` settings.
Run the following from the repository root.

```sh
CRAB_ICEBERG_SERVER="$SERVER" CRAB_ICEBERG_S3="$S3" \
  python3 crates/crab-server/tests/qualify_iceberg.py native-query
```

The [native-query phase](../../../crates/crab-server/tests/qualify_iceberg.py)
seeds `dev` once. Spark reads each current and historical snapshot in the
[four delete fixtures](#deletes-and-pruning). All **108 checks** matched on
one in-memory server with Cellar 0.2.2.

For each of 18 reads, the worker
returned the expected IDs and counts for the full scan, `id > 1` and `id = 1`.
Joining `v3_changes` to `upgraded_deletes` returned two matches with a sum
of three. Multi-replica recovery and provider qualification remain separate
gates.

#### Large manifest and distributed read checks

After building the worker, run the Unix five-host test. It publishes one file
with ten row groups and another table with 1,025 one-row files in 1,025
manifests. It verifies the sum, four acknowledged remote tasks, exact
group coverage and logical read counts through the authenticated endpoint.
The second query checks that only the coordinator plans the manifests.

```sh
RUST_MIN_STACK=8388608 cargo test -p crab-server --locked --lib \
  iceberg::tests::preview::query::five_replicas -- --ignored
```

For a larger scan on one machine, run the ten-host test. It stages 270
distinct object keys with shared in-memory Parquet backing, then publishes
through the catalog and submits SQL through the authenticated HTTP route.
It requires over 16 GiB of logical reads, all 1,080 groups, nine remote
tasks, no replays and the exact count and sum. The fixture exercises column
transfer and decoding. It cannot measure network or cold object storage throughput.

```sh
RUST_MIN_STACK=8388608 cargo test -p crab-server --locked --lib \
  iceberg::tests::preview::query::scalar_checksum_beyond_sixteen_gib -- --ignored --nocapture
```

The two-host background test publishes 600 distinct keys with the same
shared backing. It submits a filtered count and sum, polls the private run
and downloads the retained Arrow result. Check the reported elapsed time,
2,400 selected groups, over 32 GiB of reads and one peer with zero replays.

```sh
RUST_MIN_STACK=8388608 cargo test -p crab-server --locked --lib \
  iceberg::tests::preview::query::scalar_checksum_beyond_thirty_two_gib_in_background -- --ignored --nocapture
```

For the byte and pruning checks start a fresh `iceberg::tests::fleet_demo_server`
with the demo settings above and run the following in the second shell.
The fixture writes over 1 GiB to the disposable store. It needs the Python
dependencies of the integrated check but runs without a Spark installation.

```sh
CRAB_ICEBERG_SERVER="$SERVER" CRAB_ICEBERG_S3="$S3" PYICEBERG_MAX_WORKERS=3 \
  python3 crates/crab-server/tests/qualify_iceberg.py native-scale
```

This phase tests a point lookup and sum across 1,025 identity partitions,
reuse of masks for 100,001 equality keys, an external shuffle of 88,500
unique strings and a hot key repeated 1,500 times on each side, an 84,000-row
hot key on the probe side, 9,600 integer groups with stride 12, a grouped exchange of
3,145,728 rows with less than 64 KiB of raw mapper IPC, pinned reads
during eight successive appends, a 100,001-row
probe against one dimension row and a distributed count and
sum of 18 batches of seeded 64-bit integers. DuckDB computes an independent
reference from the input batches. The gate requires more than 1 GiB of
measured data reads, two remote scans, no replays and 18 planned manifests.
The writer has a 60-second S3 timeout for multipart completion. Server
SQL retains its standard deadlines.

#### Streaming and pressure qualification

The `native-query` phase also checks one count and sum against Spark on
4,500,000 uncompressed IDs. The worker processed 18 groups with 36,072,500
data bytes read. The peak encoded window was 2,099,894 bytes. The gate
checks that cumulative reads cross 32 MiB while the window stays within
2 MiB or one demand group.

A separate release build used a local RustFS bucket on a 32 GiB Mac.
Spark wrote 3,200,000 rows in 16 files (859,853,861 bytes). A single
server request counted every row and summed IDs to 5,119,998,400,000.
The ID projection read 26,670,635 bytes across 416 groups.

A maximum over
the long string column in two partitions read 104,177,159 bytes with a
2,047,484-byte peak encoded window. The window excludes operator memory.
After a server restart, repeating the five workloads reused four table
metadata entries and eight manifest list or manifest entries without
new inserts. This unversioned bucket still required body downloads.

Grouping by the string column with an ordered one-row result succeeded on
1,000 rows before and after the full-cardinality query returned HTTP 400.
A separate 10,001-row result also failed without partial rows.

The generic worker error does not distinguish operator memory from other limits.
These runs exercise admission and recovery on one machine. They do not
establish a hard RSS bound or physical cluster scaling.

Two Crab processes on the same machine served four clients in 98 waves
with a new UUIDv7 per query. All 392 results matched the Spark-checked
range, partition, aggregate, grouping and dimension-join results in 302.35 s
(1.30 queries/s, median 1.76 s, p95 3.80 s). A separate burst admitted
four of eight.

Replaying the initial pin succeeded after the waves and
changed SQL returned 409. Across these probes and waves, the Repository
Cell recorded 891 single-operation commands, 43 pairs and 98 triples.
That is 1,032 durable commands for 1,271 ledger operations, an 18.8%
reduction relative to one command per operation.

This counts query
commands only, excluding Git retention and authorization. The sampled
coordinator and peer RSS peaked at 240 and 144 MiB respectively, excluding
workers. RustFS grew from a first-minute median of 450 MiB to 561 MiB
in the last minute. Longer isolated runs are needed to characterize it.

A follow-up paired latency run returned 503 on a partition scan. RustFS
reported 17 PUTs and one GET still in flight at five seconds. Cellar
reported ambiguous node lease renewals and fenced the coordinator with
`NodeLeaseMismatch`. [Crab Server exits on that outcome](../../../crates/crab-server/src/server/mod.rs).

The logs establish timing, not which operation caused the mismatch.
After a manual restart the original snapshot and full count and sum
were intact. A paired repeat passed all 50 timed requests. Median
latency ranged from 666 ms for the range query to 1,199 ms for grouping.

#### Slow storage and lease recovery on local RustFS

A loopback proxy delayed one retention descriptor PUT by 7.5 seconds on
the coordinator. An additional SQL request after 5.3 seconds received
HTTP 503 with `Retry-After: 1` in 9 ms. The original aggregate completed
locally with the expected result. The refused request succeeded on retry
and the next aggregate again used a peer.

A second probe interrupted the supervised server's storage traffic.
Cellar reported `NodeLeaseExpired`. The child exited 22.3 seconds after
the interruption began. The parent stayed alive and declined to restart
while the lease was unreadable. After storage returned, a replacement
answered HTTP requests in 16.13 seconds.

Within 18.09 seconds the client
had verified the same Git commit and Arrow rows on replay and HTTP 409
for a changed statement. The full 3.2-million-row count and sum still
matched Spark. The [process test](../../../crates/crab-server/src/server/peer_e2e_tests/iceberg.rs)
reproduces the fence and restart using an isolated bucket prefix.

The same proxy counted storage requests with and without claim sharing.
Each release binary ran 20 waves of four clients per trial after one warmup.
Each wave used fresh request IDs for a range, partition, aggregate and
grouping query. All 640 timed responses across the four pairs matched the
expected Git commit and Spark-checked rows.

Retention descriptor PUTs
fell from 160 to 40 in each trial. The last two pairs limited all PUTs
to 25 starts per second, including lease traffic, with the new binary
first in pair 3. The original binary ran first in the other pairs.

| Pair | Median ms, original → shared | p95 ms, original → shared | Total PUTs, original → shared |
| --- | ---: | ---: | ---: |
| 1 | 1,465 → 1,107 | 2,739 → 3,099 | unmeasured |
| 2 | 2,173 → 2,961 | 6,199 → 7,888 | unmeasured |
| 3, limited | 1,570 → 845 | 3,855 → 3,470 | 497 → 249 |
| 4, limited | 1,839 → 604 | 6,361 → 8,467 | 504 → 235 |

PUT counts include background work between samples. Concurrent builds
and memory pressure varied on the same host. Sharing reduced storage
traffic, but p95 increased in three pairs. Repeat on isolated hosts with
per-stage latency and memory measurements before setting a latency target.
Sustained pressure and repeated failover across physical hosts remain open.

#### Attributing SQL latency on local RustFS

Four paired trials used the same direct RustFS endpoint and one local
replica. Both release builds included the phase clock. The baseline used
the shared claim path at `96fe48426a9`. The changed build overlapped the
two final capture writes and briefly collected claims sharing a view.

Each trial restarted the server, discarded one warmup wave, then ran
20 waves of four concurrent requests with fresh IDs. Each wave queried
a 1,000-row range, a 200,000-row partition, an 800,000-row aggregate
and a 40,000-row grouping. All 640 responses matched the pinned Git
commit and expected Arrow rows. Durations include client decoding.

| Pair | Median ms, baseline → changed | p95 ms, baseline → changed |
| --- | ---: | ---: |
| 1, baseline first | 526 → 1,263 | 1,436 → 1,989 |
| 2, changed first | 1,808 → 1,452 | 2,665 → 2,218 |
| 3, changed first | 1,866 → 1,562 | 2,502 → 2,436 |
| 4, baseline first | 1,831 → 1,484 | 2,688 → 2,108 |
| Pooled | 1,689 → 1,465 | 2,581 → 2,198 |

The table below shows selected mean intervals in milliseconds across
the 16 slowest requests per build. Client time also includes the other
phases listed in [Diagnosing slow SQL](#diagnosing-slow-sql).

| Build | Client | Retain | Claim | Release | Read | Execute | Outside |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Baseline | 2,688 | 935 | 796 | 510 | 8 | 6 | 402 |
| Changed | 2,385 | 747 | 531 | 580 | 13 | 18 | 414 |

Durable Repository Cell receipts accounted for 320 claims and 320
releases per build. Claim commands fell from 151 to 80, one per wave.
Release commands fell from 164 to 160.

Retention and the two Cell
intervals still accounted for 78% of elapsed time in the changed tail.
Those intervals include storage waits. Average release time increased
by 70 ms. In these trials `Outside` still included middleware and client
decoding. The follow-up measurements separate those intervals.

Pooled p95 fell 14.8%, with one regression in four pairs. Host memory
pressure varied. Two additional runs of the build before claim sharing
had a pooled p95 of 2,982 ms across 160 requests. Separate proxy probes
also saw large swings.

With no injected delay, p95 was 1,931 ms on
the baseline and 2,701 ms on the changed build during concurrent work.
On the baseline, adding 5 ms per Parquet GET raised the mean read
interval from 23 to 74 ms. These probes help identify the affected
phase. They cannot establish a stable latency improvement under load.

#### Release batching and short retention reuse on local RustFS

Compared the release build at `933a327e433` with the same build profile
after adding release batching, warm local claims and HTTP timings.
One local Crab replica served four concurrent requests per wave.

Each workload discarded a warmup wave and used fresh UUIDv7 IDs. The binary
order was baseline, changed, changed, baseline with the workload order
reversed in alternate trials. A loopback proxy connected both builds
to the same RustFS instance.

- Mixed waves ran the range, partition, aggregate and grouping queries
  above. Each build ran 20 measured waves per trial.
- Scalar and grouped waves both read the same 200,000 rows from shard
  zero and returned one row. Each label repeats the SHA-256 hex digest
  of its decimal ID four times. The scalar query took the minimum label
  and count. The grouped query built 200,000 groups, ordered by descending
  count and ascending label, and returned the first group. Each build ran
  ten waves per trial. Sampling worker RSS every 60 ms plus process listing
  time provides a lower bound on peak usage. This exercises worker memory
  through query state. The host had no imposed memory limit.
- Delayed trials added 75 ms before forwarding each retention or Cellar
  log PUT. Other traffic ran without injected delay. Background RustFS
  latency and host load could still vary.

All 1,280 measured responses in the completed trials matched the expected
Arrow values and Git commit. One earlier mixed trial with delayed writes
returned HTTP 503 after a 24.7-second gap in recorded storage traffic.

Cellar reported `NodeLeaseExpired` against a ten-second serving lease.
The trace does not identify the cause. The fixture restarted the server
and repeated that entire workload with new IDs. The table excludes the
interrupted trial, including its 32 completed requests.

| Workload | Queries per build | Median ms, baseline → changed | p95 ms, baseline → changed |
| --- | ---: | ---: | ---: |
| Mixed | 160 | 1,317 → 1,016 | 2,013 → 2,358 |
| Mixed, delayed | 160 | 1,902 → 1,375 | 2,913 → 2,091 |
| Scalar | 80 | 1,312 → 1,170 | 2,674 → 1,899 |
| Scalar, delayed | 80 | 2,091 → 1,650 | 2,854 → 2,270 |
| Grouped | 80 | 1,398 → 1,193 | 2,266 → 1,794 |
| Grouped, delayed | 80 | 2,322 → 1,635 | 2,837 → 3,000 |
| Pooled | 640 | 1,772 → 1,340 | 2,797 → 2,386 |

The two builds issued 31,520 Parquet GETs each. Peak sampled aggregate
worker RSS on the changed build reached 171 MiB for scalar queries and
434 MiB for grouping. Both builds used the same 128 MiB DataFusion
memory pool per worker. That budget covers tracked allocations only.

Repository Cell receipts accounted for all 640 claims and 640 releases
per build. Release commands fell from 320 to 186. Claim commands grew
from 160 to 174. Average release time fell from 521 to 349 ms and
retention from 509 to 79 ms.

Average admission time in `claim` rose
from 276 to 536 ms. Completing retention earlier lets requests reach
admission at different times. Sampling alone cannot explain how much
of the increase came from contention.

Pooled p95 improved 14.7%, but the mean of the slowest 32 requests
barely changed (2,908 → 2,905 ms). On the changed build those requests
averaged 1,098 ms in release, 677 ms in admission and 689 ms across
HTTP middleware. Of the middleware time, 679 ms went to
[repository owner routing](../../../crates/crab-server/src/server/http/owner.rs),
including the [Cell owner lookup](../../../crates/crab-server/src/cells/client.rs).

The remaining client and transport time averaged 3 ms combined.
For mixed requests without delay, owner routing averaged 1,032 ms
in the slowest 5%. For grouping with delayed writes, release averaged
2,201 ms in the slowest 5%. These are small samples from one host.

Both regressions were retested in two more pairs, alternating which
binary ran first. These 480 additional requests are separate from the
matrix above. Mixed p95 fell from 2,234 to 1,924 ms and grouped p95 with
delayed writes fell from 3,132 to 3,057 ms.

Release commands fell from
120 to 77 and mean retention time from 492 to 80 ms. Claim time again
rose, from 323 to 562 ms. The command reduction held across trials.
The direction of p95 changes for individual workloads varied.

The first three-replica qualification caught a remaining idle claim
after distributed execution. With idle timers restricted to local
execution, the unchanged five-minute Spark gate matched 1,074 admitted
queries, returned 358 busy responses and found zero active retention
claims on shutdown.

#### Repository owner lookup and Cell admission on local RustFS

The next comparison used `ad5da534ffe` as its baseline. It repeated the
four-client protocol above in both binary orders. Each trial discarded
one warmup wave per workload. All 1,280 measured responses matched
the expected Arrow rows and pinned Git commit.

The proxy counted 31,520
Parquet GETs per build. Peak sampled aggregate worker RSS reached 171 MiB
for scalar queries and 432 MiB for grouping on the changed build.

| Workload | Requests per build | Baseline p95 (ms) | Changed p95 (ms) |
| --- | ---: | ---: | ---: |
| Mixed | 160 | 2,626 | 1,538 |
| Scalar | 80 | 2,469 | 1,754 |
| Grouped | 80 | 3,208 | 1,588 |
| Mixed, delayed | 160 | 4,690 | 2,239 |
| Scalar, delayed | 80 | 8,515 | 1,751 |
| Grouped, delayed | 80 | 4,127 | 2,221 |
| All delayed writes | 320 | 4,781 | 2,213 |
| All requests | 640 | 4,378 | 1,928 |

Per-phase p95 fell from 838 to 3.2 ms for owner routing, 1,688 to
823 ms for admission and 1,313 to 979 ms for fenced release. These
percentiles come from separate distributions.

The slowest 32 changed
requests still spent an average of 857 ms waiting for release and
763 ms in admission. Without injected delay mean release time was
essentially unchanged at 350 versus 351 ms.

Each build recorded 640 claims and 640 releases. The number of commands
carrying those outcomes fell from 182 to 168 for claims and from 225
to 198 for releases. Empty-array receipts fell from 349 to 15.

The [webhook worker](../../../crates/crab-server/src/server/webhooks.rs)
can still issue empty claims during periodic discovery. The proxy
observed 840 versus 430 Cellar log PUTs during the timed intervals.
Both counts include background activity.

Pooled p95 fell 56%. In the baseline-first pair it fell from 4,778 to
2,022 ms. This includes a delayed scalar wave with responses over 16 s.
In the changed-first pair p95 fell from 3,508 to 1,884 ms.

Host swap usage sampled at trial boundaries ranged from 5.3 to 11.3 GiB. Storage
and CPU contention varied, and Parquet read times also fell. The comparison
measures the combined change on one host. It cannot isolate the effect
of each optimization or establish a production latency target.

Two workloads regressed in the changed-first pair without injected
delay. Mixed p95 rose from 995 to 1,498 ms and grouped p95 from 1,651
to 1,884 ms. Two additional pairs repeated those workloads in both
orders. All 480 extra responses matched.

Across the repeats mixed p95
fell from 1,848 to 1,684 ms and grouped p95 from 2,542 to 1,423 ms.
Release commands rose from 69 to 81 and release p95 from 461 to 724 ms.
Faster owner lookup and admission do not guarantee cheaper release.
The next experiment measures release batch sizes on undelayed mixed traffic.

The separate two-replica RustFS test killed the coordinator during
scalar and grouped scans. Both retries reused two recovered tasks and
returned the expected rows at the original commit. The five-minute
three-replica Spark comparison matched all 867 admitted requests,
returned 289 busy responses and left zero active retention claims.

#### Undelayed mixed releases on local RustFS

Compared `fbc4298d57d` with `b5c97b3e14e`. Both include the same compute
checks, per-account limits and durable run history from `6075e8a8b1c`.
An earlier experiment with four clients on the previous base cut release
commands from 239 to 209 for 480 requests per build, but raised release
p95 from 59 to 72 ms.

Median admission was 29 ms. Fast and slow scans
finished about 25 ms apart. Waiting for two thirds of a cheap commit
often meant paying for both the wait and another commit. The revised
window keeps that wait short when writes are cheap.

Two clients on one account submitted 40 waves per trial after a warm-up
wave. Range and partition reads alternated with a scalar aggregate and
a grouped count. Each query used a fresh UUIDv7. Each release binary ran
alone against the same RustFS repository without a proxy or added delay.

The client checked Arrow rows, the Git commit, local execution and all
18 timing intervals. New Repository Cell command receipts counted the
durable writes carrying release outcomes. A command could carry one or
both releases. Wall time includes HTTP and decoding. Phase percentiles
are independent and use inclusive interpolation.

Each series used six paired trials, three in each order, with 480 timed
queries per build. The second and fourth series reversed the order of each pair in the
preceding series. Other builds ran on this Mac.

In the last two series,
a one-second sampler saw a Rust compiler or Clippy in 182 of 346 and
422 of 506 samples respectively through the last trial. The host was
shared and the runs did not impose a memory cap.

| Series | Release commands | Release p95 (ms) | End-to-end p95 (ms) |
| --- | ---: | ---: | ---: |
| A | 402 → 319 | 323.3 → 287.5 | 711.6 → 597.4 |
| A reversed | 391 → 355 | 583.9 → 711.6 | 1,255.9 → 1,993.1 |
| B | 405 → 312 | 623.6 → 430.4 | 1,187.2 → 1,059.5 |
| B reversed | 280 → 262 | 511.8 → 655.6 | 1,239.0 → 1,482.9 |
| All | 1,478 → 1,248 | 491.7 → 552.9 | 1,185.0 → 1,241.2 |

All 3,840 queries matched. Each build recorded 1,920 claims and 1,920
accepted releases. Two-release commands rose from 442 to 672, reducing
release commands by 15.6%. Claim commands went from 994 to 995.
Median release fell from 132.5 to 115.8 ms.

Release p95 fell in 13 of
24 pairs but rose 12.4% across all requests. End-to-end p95 rose 4.7%.
The two series with compiler sampling pooled to 580.5 versus 544.0 ms
for release p95. The first two pooled to 411.3 versus 554.2 ms.
No pairs were removed.

The tail regression remains open. On the slowest 5% of end-to-end
requests, mean admission grew from 548 to 743 ms while mean release
changed from 745 to 737 ms. Those samples include both queue time and
Cell time. Separate collection, dispatcher backlog and the actual Cell
round trip on a dedicated host before changing the timer again.

The separate three-replica gate matched Spark on all 630 admitted queries
in 315 waves and returned 630 busy responses. Retention drained at shutdown.
The two-replica coordinator-loss gate timed out once checking grouped
worker readiness and stopped once at account provisioning with HTTP 409.

An unchanged run with a fresh prefix recovered two tasks per retry and
matched the original commit for both scalar and grouped queries.

#### Build-free mixed SQL on local RustFS

The earlier 413 to 497 ms admission comparison included concurrent
builds. Each comparison below used a fresh control. Two clients on one
account repeated the [undelayed workload](#undelayed-mixed-releases-on-local-rustfs)
in 12 pairs of trials, six in each order. Each trial used one warm-up
wave and 40 timed waves. The client verified the Arrow rows, Git commit,
local execution and response timing.

Stage percentiles use per-request
totals. Native receipts counted the accepted claims and releases.
A process sampler checked for Cargo, Rust compilers, Clippy and other
build tools roughly every quarter second. Detecting a build disqualified
both halves of the pair. Interrupted pairs were repeated in full.
This does not control other host activity or storage latency.

The first comparison used `660eac942eb` and the instrumented server
`2d7b321f129` before rebasing. All 1,920 queries matched across 1,595
build checks. Admission p95 rose from 308 to 353 ms and release p95
from 372 to 400 ms.

Fourteen of 480 revised waves split the claim.
Nine hit the 12 ms deadline and five reported zero collection time.
An opener could stop counting as a sibling before taking the queue
lock, allowing another opener to dispatch alone.

The follow-up `b59b1cc2a7a` closes that gap and allows up to 32 ms
for a known sibling, or 40 ms on a full node. Against `660eac942eb`,
all 1,920 queries matched with 1,278 build checks. All 480 waves shared
one admission on the revised server, up from 477.

Release commands rose from 716 to 738. The control predates the package registry changes
on `0232b943c7f`. To isolate the enqueue change, the last comparison
used `b2c38150827` as its control on that same base.

| Comparison | Admission p95 (ms) | Release p95 (ms) | End-to-end p95 (ms) |
| --- | ---: | ---: | ---: |
| Original control → follow-up | 192.58 → 216.75 | 217.30 → 227.15 | 496.94 → 528.56 |
| Same base, before → after enqueue fix | 190.94 → 179.01 | 221.73 → 212.88 | 458.09 → 456.81 |

All 1,920 queries matched in the same-base comparison, with 1,238 build
checks. Every revised wave shared admission, up from 476 of 480. Release
commands rose from 722 to 746. Admission p95 fell in six of twelve pairs
and release p95 in five.

Omitting one pair at a time moved the admission
change between an 8.2% decrease and a 0.8% increase. The 6.2% pooled
admission improvement in this comparison does not establish a consistent
improvement over the original control. Across the three comparisons,
ten interrupted pairs were rescheduled.

The following means cover the slowest 5% of each stage separately on
the revised server in the same-base comparison. Each row uses the same
requests for all four components.

| Stage | Collection (ms) | Dispatch (ms) | Cell command (ms) | Handoff (ms) |
| --- | ---: | ---: | ---: | ---: |
| Admission | 0.09 | 0.01 | 210.82 | 0.04 |
| Release | 10.64 | 43.00 | 252.36 | 0.04 |

The Cell command dominated both tails. The next measurement should
separate ingress, transaction execution and Cellar's durability gate
inside that call. More collection time cannot remove those costs.

#### Cell command timing on local RustFS

Compared optimized builds of `5fc97ec4d31` and `636f7332c84` using the
[build-free protocol](#build-free-mixed-sql-on-local-rustfs). We repeated
the 12-pair series after the first series showed large swings. Each series
ran six pairs in each order. All 3,840 timed requests in 24 accepted pairs
matched the Arrow rows and pinned Git commit.

Each local response exposed
30 non-overlapping durations. The monitor recorded 2,065 samples across
accepted pairs. It also checked for frontend builds. Twelve interrupted
pairs were repeated. This was a shared Mac with build-free windows.
Storage latency and other host activity were uncontrolled.

| Series | Admission p95 (ms) | Release p95 (ms) | End-to-end p95 (ms) |
| --- | ---: | ---: | ---: |
| First 12 pairs | 242.56 → 237.19 | 261.53 → 276.09 | 565.63 → 633.66 |
| Second 12 pairs | 193.38 → 207.01 | 217.53 → 188.48 | 468.46 → 441.22 |
| All 24 pairs | 222.16 → 221.74 | 241.69 → 230.66 | 531.99 → 539.42 |

Release commands fell from 1,431 to 1,003 for 1,920 completions per build.
The number of paired releases rose from 489 to 917 of 960 waves. Admission
commands changed from 960 to 962. Median end-to-end time fell from 188.88
to 175.04 ms.

Release p95 fell in 14 pairs and by 4.6% overall. Leaving out
any one pair still showed a decrease between 1.6% and 14.0%. Admission
p95 fell in 12 pairs. Leaving out one pair moved its change from a 2.5%
decrease to a 4.0% increase. Admission remains effectively flat.

The slowest 96 requests per stage on the revised build averaged the
following durations. The final column includes coordinator handoff.

| Stage | Collection (ms) | Dispatch (ms) | Ingress (ms) | Transaction (ms) | Gate (ms) | Other (ms) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Admission | 0.35 | 0.01 | 0.35 | 3.17 | 340.81 | 0.10 |
| Release | 12.98 | 25.70 | 0.45 | 3.14 | 361.46 | 0.14 |

Mean dispatch time for the slowest releases fell from 42.80 to 25.70 ms.
The entire slowest 5% still averaged 403.86 ms, up from 359.47 ms. Slow
admissions averaged 344.80 ms, up from 325.29 ms. The durability gate
dominates both tails. The next measurement should separate local log
capture, object upload and proof notification inside Cellar.

#### Controlled durability delay

A separate loopback proxy counted RustFS requests during the timed waves.
We repeated this check after the initial proxy reported framing errors.
The repeat had no framing errors.

It included two pairs per condition,
one in each order, with 160 verified queries per build per condition.
The proxy added either zero or 100 ms to every LTX PUT. None of these
640 queries contributes to the direct results above.

| Revised build, median (ms) | No delay | +100 ms |
| --- | ---: | ---: |
| Admission ingress | 0.28 | 0.35 |
| Admission transaction | 0.57 | 0.71 |
| Admission gate | 50.91 | 155.65 |
| Release ingress | 0.40 | 0.40 |
| Release transaction | 0.50 | 0.49 |
| Release gate | 53.01 | 153.00 |

The induced wait appeared in the gate interval. Under delay, admission
p95 changed from 300.08 to 302.01 ms and release p95 from 285.94 to
318.47 ms. The two builds already cap collection at 40 ms for a pair
when claims are this expensive. Neither tail improved under delay.

| Observed S3 operations and body bytes | No delay, control → revised | +100 ms, control → revised |
| --- | ---: | ---: |
| GET excluding ranges and lists | 2,781 → 2,737 | 3,020 → 3,097 |
| Range GET | 2,852 → 2,852 | 2,852 → 2,852 |
| HEAD | 24 → 24 | 24 → 24 |
| LIST | 458 → 458 | 503 → 513 |
| PUT | 276 → 235 | 256 → 272 |
| DELETE | 0 → 0 | 0 → 0 |
| LTX PUTs within total PUTs | 210 → 168 | 172 → 173 |
| Request bytes | 5,385,963 → 4,825,075 | 5,231,122 → 5,142,812 |
| Response bytes | 139,334,572 → 139,327,444 | 139,480,091 → 139,505,442 |

Counts include background traffic and retries within each window.
Byte totals use reported content lengths and exclude headers. They do
not measure storage retained after compaction. The admission sweep
still reads at most 16 expired pins per command and adds no new
persistent keys or idle work.

#### Local recovery drill

Use a mounted scratch directory for `TMPDIR`. Install RustFS and the AWS
CLI and use the pinned boto3 and PyIceberg interpreter from the architecture
workflow. Build the server and UI above. Use the two **libtest executables**
printed by the following commands.

```sh
cargo test -p crab-server --locked --lib --no-run
cargo test -p crab-cli --locked --lib --no-run
"$CRAB_ICEBERG_PYTHON" -B crates/crab-server/tests/qualify_iceberg_recovery.py \
  "$SERVER_TEST" "$CLI_TEST" --repeats 2
```

The [runner](../../../crates/crab-server/tests/qualify_iceberg_recovery.py)
creates a loopback RustFS process with random credentials and a versioned
bucket. It runs isolated provider, repository GC and recovery tests and checks
the stopped prefix against a fresh copy. Copy cost scales with the entire
fixture.

Include one full source read, destination write and verification
read per object plus version listing, inventories and tags. Only run against
disposable fixtures. Add `--crash` for the longer two-process coordinator
kill test. Copy integrity does not prove that a restored service can reopen
the tables. The full release gate separately starts a fresh server.

Two local passes on 15 December 2026 ran all 11 checks each time with
RustFS 1.0.0-rc.1. The first verified 778 current objects (1,847,927 bytes)
and the second verified 758 (1,819,946 bytes). Each used a fresh prefix.

The checks include tag survival through compaction and repository GC,
concurrent keyed publication, private result delivery, stale writer
rejection, and resumption after real lease expiry. A separate process
drill killed both coordinators in succession and verified the scalar and
grouped results, then copied 857 objects (2,466,672 bytes). This local
evidence covers the tested fault points and object copies only.

#### Measured data and delete requests

The same local run used Spark 4.0.3 and Iceberg Java 1.11.0 to write a
42,599,328-byte Parquet file with 40,960 rows in 38 groups. It deleted one
row near the start and one in the requested range. The selective query
returned the same 499 live IDs as Spark and the unpruned ID scan.

| One input on dev | GETs including ranges | Bytes read | Selected groups |
| --- | ---: | ---: | ---: |
| Historical identity partition, one of 34 files | 1 | 655 | 1 |
| After dropping the partition field, two of 35 files | 2 | 1,310 | 2 |
| Count live rows in the large file | 4 | 86,534 | 38 |
| Count and sum IDs | 42 | 415,273 | 38 |
| First three live IDs and labels | 6 | 1,223,439 | 1 |
| IDs and labels for `40000 <= id AND id < 40500` | 6 | 1,221,366 | 1 |
| Count and sum 250,000 IDs in a second table | 3 | 2,065,916 | 1 |
| Join on ID with the range on the left, per input | 5 | 95,322 | 1 |

The first three rows included IDs 0, 1 and 3 after deleting ID 2. The
worker stopped after the first group. Capturing all labels would exceed
the previous 32 MiB cumulative transfer budget. For 1,000 of these limited queries budget
6,000 data and delete GETs and about 1.22 GB, plus 3,000 metadata GETs
and about 21 MB for the manifest lists and manifests.

The full ID scan
sent 38 group frames with a largest payload of 94,863 bytes. Read-ahead
covered 28 groups in ten windows. The largest window used 121,311 framed
bytes. The limited query prefetched zero extra groups.

The join bound the same large file to two independent aliases. It returned
499 matches, skipping 37 groups per side. Relative to two projected ID scans
without a filter, data and delete reads fell from 84 to 10 and bytes from
830,546 to 190,644.

For 1,000 such joins budget 10,000 data and delete GETs
plus 6,000 manifest and list GETs, about 233 MB combined before retries.
Using one shared alias for that self-join disabled range inference and
scanned all 38 groups twice, with 83 data and delete reads totaling 830,047
bytes. Both forms returned identical counts and sums.

A separate 500-key build input needed one 1,226-byte GET. With no SQL range
predicate the runtime bounds reduced the probe from 38 groups and 42 reads
to one group and five reads (95,322 bytes). The probe still applied the
deletion vector before joining. The final result matched Spark.

On a separate four-manifest table, `dept IS NULL` with a string equality
opened one manifest plus the list (about 13 KiB total) and read one small
data file. A disjoint range retained the all-null manifest with missing
bounds, then skipped all data reads. An IN list with a boolean and a null
test opened three manifests and read two files.

After a delete in department
1, department 3 opened two of five manifests and read one data file. Department
1 retained all five manifests to validate the vector target, then read one
data file and its vector. With a cold index, the disjoint query saved three
GETs and 24,593 manifest bytes per execution.

The data and delete stage issues no HEAD,
LIST, PUT or DELETE operations, persists no additional objects and does no
idle polling. A two-input query pays for each scan separately. Budget one GET per
manifest list and per selected manifest on a cold index. On a versioned
hit substitute one HEAD per list or manifest.

A stale version can cost both HEAD
and GET. For 1,000 queries with 1,024 selected manifests each, budget
1,025,000 cold manifest GETs or 1,025,000 HEADs on fully warm versioned
storage. The estimates exclude table metadata, Git resolution,
retention claims, Cell commands and result delivery. Price requests
and transfer at the deployment's provider and region rates.

#### Local latency comparison

Each run used one warm-up and three timed executions per engine
per workload, alternating engine order and checking the returned values
each time. Timed requests reuse the warm-up request ID and recompute
against its pinned Git commit. These are median milliseconds per run on a shared development
machine with concurrent builds.

Crab includes HTTP, process startup and
Arrow decoding on a debug build. Spark includes SQL planning and collection
in the existing local JVM. These timings are diagnostic. The gate enforces
results and read budgets, with no latency threshold.

| Workload | Crab run 1 | Spark run 1 | Crab run 2 | Spark run 2 |
| --- | ---: | ---: | ---: | ---: |
| Count and sum 250,000 IDs | 88.63 | 42.61 | 106.62 | 57.59 |
| Two-input selective join with deletes | 94.49 | 284.06 | 126.99 | 389.59 |

The aggregate still took longer through Crab HTTP. To measure the worker
separately, seven paired trials after warm-up alternated the worker from
`6b46e06c74e` with this build on identical uncompressed Parquet input.

For 250,000 Int64 values, median count and sum went from 55.25 ms to
31.71 ms. Min and max took 30.25 ms and 30.84 ms. This comparison includes
startup, IPC and Arrow decoding and excludes HTTP, Git, Cellar and storage.

## Decision

Crab Server owns the public query API, identity, Git resolution, table storage
and result delivery. Use the existing Repository Cell for durable query
identity, state and completion. Run Apache DataFusion in a bounded worker
managed by Crab Server.

Evaluate Iceberg Rust as the scan implementation
behind a read-only provider bound to Crab's chosen schema and snapshot.
Require the [reader tests](#reader-qualification) before allowing each format
combination. Keep the Spark job for trusted operator workloads.

**First acceptance test.** A join must return the same rows if a writer
moves the branch between table lookups. A retry on another replica must
use the original commit. Qualify this on one worker before distributing scans.

| Existing path | Preserve | Change for server queries |
| --- | --- | --- |
| [Table routes](../../../crates/crab-server/src/iceberg/browser.rs) and [catalog](../../../crates/crab-server/src/iceberg/mod.rs) | Repository lookup, current grants, S3 policy, Git pointer and managed-location validation | Resolve the requested revision once, then bind all aliases through the same reader. |
| [Row preview](../../../crates/crab-server/src/iceberg/preview.rs) and [browser projection](../../../packages/ui/src/features/repository/files/previews/data/iceberg.ts) | Explicit local preview, field IDs, initial defaults and historical schema rules | Return only the final query result. The preview transfers physical Parquet files and delete masks to DuckDB-WASM. |
| [Publication verification](../../../crates/crab-server/src/iceberg/dependencies/mod.rs) | Typed partitions, sequence inheritance, delete applicability, file identity | Plan the requested snapshot. Revalidating every retained snapshot and decoding every data page for every SELECT would defeat pruning. |
| [Operator SQL](../../../crates/crab-server/deploy/iceberg_jobs.py) | Spark reference results, large jobs and maintenance | User SQL runs under the caller's repository grant. The operator process can mutate data with its own identity. |
| [Data Studio jobs](../../../crates/crab-server/src/cells/repository/dataset_jobs.rs) and [maintenance](../../../crates/crab-server/src/cells/repository/iceberg_maintenance.rs) | Claim, lease, cancellation, receipt and reconciliation patterns | A query binds a principal and potentially several table UUIDs. It cannot share a dataset preparation key or a daily maintenance run. |

Today's preview needs the **entire** snapshot to fit 64 manifests, 64 live
file entries, 16 MiB of stored data and deletes, 32 MiB expanded Parquet,
128 columns and 100,000 physical rows. Increasing those limits transfers more
bytes, including deleted rows. Server SQL uses independent scan limits and
returns Arrow results.

## Reader qualification

The original reader experiment used main `e0471ee0487`. The local demo server used
`c327a7f7b67` with Cellar 0.2.2 and ephemeral storage. Its Iceberg source,
qualification script, Cell client, runtime and dependency lockfile matched
main. The SQL runner and Rust scanner ran as separate research processes.
The experiment did not exercise an integrated server SQL endpoint.

### A join can invent a row

Using PyIceberg 0.12.0, write two tables and move the same branch as follows.
Run the SQL against the indicated inputs. The intermediate commit matters.

| Git commit | Left IDs | Right IDs | Joined IDs |
| --- | --- | --- | --- |
| A | 0, 1 | 0 | 0 |
| B, overwrite left | 0 | 0 | 0 |
| C, append to right | 0 | 0, 1 | 0 |
| Left from A and right from C | 0, 1 | 0, 1 | **0, 1** |

```sql
SELECT count(*) AS n, sum(a.id) AS total
FROM a JOIN b ON a.id = b.id
WHERE b.id >= 0
```

The probe used the real repository browser endpoints. It fetched each
`tables/rows` response at a full commit, decoded the field by ID, removed the
file-local deleted positions and registered the Arrow batches in DataFusion
Python 54.1.0. Resolving the branch independently returned `(2, 1)`.

Using A for both inputs and using C for both returned `(1, 0)` each time.
This demonstrates a risk of composing separate reads. The native worker avoids this
race by binding both inputs through one retained view.

### A snapshot ID alone loses schema changes

Write `id BIGINT` values 41 and 42. Rename the column to `event_id` without
appending data. The captured Crab metadata still names the same snapshot.
An ordinary read exposed `event_id`. Explicit time travel to that snapshot
exposed `id`. Both returned 41 and 42.

With the same table metadata and file bytes, Iceberg Rust 0.11.0
`table.scan().select(["event_id"]).build()` failed with
`Column event_id not found`. Selecting `id` read both rows. The
[scan builder][scan] binds names against the snapshot schema.

The [static DataFusion provider][static] advertises the current schema for an
ordinary read, and its [physical scan][physical] passes projected names to the
builder. A static provider solves catalog refresh but still needs a projection
test at this boundary.

Use [Crab's schema selection](../../../crates/crab-server/src/iceberg/metadata/mod.rs)
for every binding. Resolve output names to field IDs, map them to the selected
scan schema, read the required IDs, then reconstruct the requested schema.
Apply promotions and initial defaults before evaluating SQL.

A missing field,
a stored null and a dropped name reused with a new ID are distinct. When a
predicate cannot be translated safely, evaluate it after projection. A rename
adapter that substitutes strings in SQL cannot handle these cases.

### Deletes and pruning

The [engine fixture](../../../crates/crab-server/tests/qualify_iceberg.py)
ran with Spark 4.0.3, Iceberg Java 1.11.0 and PyIceberg 0.12.0. For each
test table the probe copied metadata JSON, Avro manifests, data and
delete objects from the local Crab S3 listener into Iceberg Rust's
`FileIO::new_with_memory()`, keeping the original locations. The reference
rows came from applying Crab's authenticated preview masks to the same
Parquet files. Sorting the IDs preserved duplicates.

| Fixture | Retained snapshots | What the comparison exercises |
| --- | ---: | --- |
| `equality` | 2 | V2 equality delete |
| `upgraded_deletes` | 3 | V2 position delete, conversion to a v3 vector and time travel |
| `v3_changes` | 4 | Replacement vectors and MERGE with an updated row |
| `upgraded_equality` | 5 | Equality delete, a newer row with the same key, a vector and a sorted rewrite |

**90 of 90 comparisons matched.** The four current reads and 14 explicit
snapshot reads each used five projections. These were full IDs, a zero-column
row count, IDs greater than one, IDs equal to one, and a zero-column count
filtered to one.

Filtered and zero-column scans used two-row batches.
The mixed-delete snapshot and its rewrite both returned IDs 0, 1, 3.
The equality delete removed the earlier 1 and preserved the newer 1.

For `v3_partitions`, Rust `plan_files()` returned 34 tasks unfiltered and one
for `dept = 17` while projecting only `id`. The latter returned ID 17,
matching Spark. These are task counts. The test did not measure physical
network bytes.

For `v3_evolution`, the current Parquet scan returned IDs
1 and 2. Both earlier Avro snapshots failed in the Rust reader with a
Parquet footer error. Spark had read those Avro files. Preflight historical
files before choosing the reader.

### Native SQL on the same fixtures

A separate Rust binary registered `IcebergStaticTableProvider` per table
or explicit snapshot in one DataFusion session.
Of 22 native SQL queries, 17 returned the expected results. Five failed
across three cases. The two rename queries, one historical Avro query and
two lineage projections are detailed below.

The working dependency set
was `iceberg` and `iceberg-datafusion` 0.11.0, DataFusion 54.2.0, Arrow
58.4.2 and Parquet 58.4.2. Mixing a pinned 54.0.0 top-level crate with
54.2.0 physical-plan crates failed to compile at the recursive query
constructor. Resolve the DataFusion family together and test the lockfile.

| SQL case | Observed result |
| --- | --- |
| Join `v3_changes` with `upgraded_deletes` on ID and return count and sum | Current inputs gave `(2, 3)`. The second snapshot by sequence of each gave `(3, 5)`. |
| Count the newer 1 in the mixed equality and vector snapshot | One row. Joining the same snapshot to current changes returned `(0, original)` and `(3, updated)`. |
| Group `v3_sales` by department before and after the rewrite | Both gave department 0 with 8 rows and 58.00, and department 1 with 7 rows and 62.75. |
| Join sales to IDs 0–3, filter on a nested tag, multiply decimal amount by map weight and sum | Department 0 gave 5.00, matching the Spark fixture. DataFusion used index 1 for the first list element where Spark used 0. |
| Filter `upgraded_deletes` to IDs at least 1, order by ID and take one | 3. Deleted IDs 1 and 2 did not consume the limit. |
| Project the renamed column directly or with `SELECT *` ordered by the new name | Both failed. The old snapshot projected by the original name with an output alias and a filter on the new name returned 42. A count alone returned 2 and missed the projection problem. |
| Read current `v3_evolution` and its first snapshot | Current rows retained the historic default, decimal and nulls. The earlier Avro snapshot failed with a Parquet footer error. |
| Select `_row_id` or `_last_updated_sequence_number` on `v3_changes` | Both failed name resolution on the static provider. Verify stored values and inheritance against Java before exposing these fields. |

To repeat the comparison, run the demo server and use
`equality_fixture` and `spark_gate` from
[the qualification script](../../../crates/crab-server/tests/qualify_iceberg.py)
after seeding `qualification.events` with 0–3. Capture each table's
metadata location and all objects under that test table's UUID. Preserve
the full locations as keys when loading into memory.

Build a read-only
`iceberg::table::Table` per metadata file. Register
`try_new_from_table` for current reads and
`try_new_from_table_snapshot` for each snapshot in sequence order.
Compare sorted rows, then compare zero-column batch lengths with the same
filtered row counts. The server integration must repeat these tests against
the actual range reader with cancellation and GC enabled.

### Engine selection

The reason to start with DataFusion is the combination of a replaceable
table provider, typed Arrow batches and the measured Iceberg scan results.
DuckDB remains a useful comparison. Crab already runs it in the browser
and bundles a native library in the [desktop agent](../../../packages/desktop/agent/Cargo.toml).

The existing [DuckDB test](../../../crates/crab-server/tests/qualify_iceberg.py)
uses an external engine with a catalog attachment and S3 credentials. That
test leaves per-query storage routing and cancellation inside Crab unproven.
Reconsider the choice if the Rust provider cannot pass the projection and
delete tests without a second Iceberg implementation.

## Where Cellar fits

[Crab's host](../../../crates/crab-server/src/cells/runtime.rs) starts
`Node::start_external`, installs a deployment graph with Repository and
Organization Cells, and uses the owner-routed `CellClient`. The
[application boundary](../../../crates/crab-server/src/cells/application/mod.rs)
runs registered synchronous `Read` and `Mutation` operations in the Cell
storage transaction.

SQL and document updates can commit together. Crab
limits a request to 4 MiB, a result to 2 MiB and a document to 128 KiB.
The usual [client call](../../../crates/crab-server/src/cells/client.rs)
has a 30-second budget. These are constraints on control messages.

Cellar supports [adaptive routing][routing] for registered queries on
opt-in Raft Cell groups. Its default routing remains automatic. A consistency
requirement and the choice of replica are separate decisions.

Crab's current Cell client sends typed operations through ingress and exposes a revision
receipt. It does not use the Raft group query client. A Cell revision orders
Cell state. Only a Git commit identifies the repository snapshot.

| Owner | Durable responsibility | Keep outside |
| --- | --- | --- |
| Repository Cell | Submission key, resolved input identities, principal binding, cancellation, attempt lease, result digest, expiry and terminal status | SQL execution, data pages, manifests, per-batch progress, Arrow results |
| Organization Cell | Bounded query tickets, deadlines, release and reconciliation across replicas | Waiting on the Repository Cell inside a transaction |
| Crab Server | Admission, Git capture, scan authority, storage reads, worker supervision, audit and delivery | Long-lived Cell transactions |
| Query worker | Parse, plan, scan, filter, join, aggregate, sort and emit typed batches | Branch resolution, publication rights, catalog mutations |
| Private query storage | Immutable request and result artifacts, expiry, verified lengths and checksums | Git tree, managed table prefix, publicly addressable results |

Use the [dataset worker](../../../crates/crab-server/src/api/datasets/index/worker.rs)
as a model for doing I/O between short Cell calls. The existing
[organization ticket](../../../crates/crab-server/src/cells/organization/dataset_admission.rs)
is specific to dataset preparation and has one active slot. Query admission
needs its own accounting. Evaluate adaptive routing later only if measured
status reads warrant migrating a namespace. It cannot distribute a Parquet
join or a shuffle.

### Concrete Cell operations

Register typed mutations for submit, claim, renew, finish, cancel and
expiry. Add bounded status and due-work reads. Review both
[dispatch](../../../crates/crab-server/src/cells/repository/dispatch.rs) and
[schema readiness](../../../crates/crab-server/src/cells/repository/schema.rs)
when adding operations. Index active jobs by deadline so recovery work is
bounded independently of history. A wake-up accelerates discovery. The
durable due index must also recover work after a restart.

Use the mutation receipt as the minimum revision for a subsequent
`CellClient::query` of the same Cell. Keep the application submission key
across distinct HTTP requests.

The transport's single retry with an identical
mutation identity only covers an ambiguous call inside its original deadline.
A worker attempt ID fences late writes even when the Cell owner is unchanged.
Validate the repository's ownership and placement on every transition.

For organization tickets add expiry to the existing
[earliest-alarm calculation](../../../crates/crab-server/src/cells/organization/mod.rs).
Keep project and dataset recovery scheduled. Follow the
[dataset reconciler](../../../crates/crab-server/src/cells/application/dataset_recovery.rs)
when a ticket's holder disappears. A ticket reservation and a query claim
can succeed independently. Reconcile both halves before admitting a
replacement. Personal repositories still need node and principal limits.

## One query from HTTP to results

```mermaid
sequenceDiagram
    participant UI as Tables workbench
    participant API as Crab Server
    participant Cell as Repository Cell
    participant Store as Git and table storage
    participant SQL as Query worker
    UI->>API: Submit SQL, aliases and one revision
    API->>API: Check identity, repository, S3 policy and budget
    API->>Cell: Look up request ID and input digest
    API->>Store: Capture and retain one Git view on first submission
    API->>Cell: Install immutable bindings or return the prior winner
    API-->>UI: Query ID, Git commit and selected snapshots
    API->>Cell: Claim with an expiring attempt ID
    API->>SQL: Send statement and pinned descriptors
    loop Bounded reads
        SQL->>API: Request file handle and byte range
        API->>Store: Read scoped bytes and check generation
        API-->>SQL: Return validated bytes
    end
    SQL-->>API: Typed output batches and scan counters
    API->>Store: Verify private result artifact
    API->>Cell: Complete only the current live attempt
    UI->>API: Request page by query ID and cursor
    API->>API: Recheck grants and scope
    API-->>UI: Schema, rows, revision and metrics
```

### Proposed HTTP contract

Generate a new UUIDv7 for each submission. Replace the example ID.
Use the repository API alongside `/tables/rows`. Keep the Apache Iceberg
REST endpoint for catalog clients. A SQL job is a Crab operation. A future
[Iceberg REST scan plan][rest] can consume the same validated tasks after
qualifying its distinct negotiation, task encoding and paging contract.

```http
POST /api/repos/team/private/tables/queries
Content-Type: application/json
```

```json
{
  "request_id": "019a4aad-1d00-70a0-99b9-955beb9d40e7",
  "rev": "dev",
  "inputs": [
    {"alias": "a", "namespace": ["qualification"], "table": "v3_changes"},
    {"alias": "b", "namespace": ["qualification"], "table": "upgraded_deletes"}
  ],
  "sql": "SELECT count(*) AS n, sum(a.id) AS total FROM a JOIN b ON a.id = b.id"
}
```

The UI sends the full displayed commit for `rev`. A service client may name
a branch or tag using the existing browser grammar. Each input can specify a
decimal-string `snapshot` retained at that commit. Aliases let a self-join
compare two snapshots and avoid ambiguities for nested namespaces. Reject
duplicate aliases under the engine's identifier rules and unbound relations.

| Proposed operation | Response and invariant |
| --- | --- |
| `POST /tables/queries` | Return 202 with query ID, resolved commit, per-input snapshot and schema IDs. Return the existing query for the same request. A changed payload under the same key returns 409. |
| `GET /tables/queries/{id}` | Return state, revision, inputs, deadline, progress, typed failure or result summary. Include the expiry and a polling delay. |
| `GET /tables/queries/{id}/results?cursor=…` | Only a completed, unexpired result can be paged. Bind the opaque cursor to the query, immutable result digest and page. Reading the same cursor repeats the same page. |
| `DELETE /tables/queries/{id}` | Cancel queued or running work idempotently. A completion that already won stays terminal. A cancelled attempt cannot publish. |

Use typed columns with stable ordinals and row arrays, including for duplicate
output labels. Encode 64-bit integers, decimals, temporal values and snapshot
IDs as lossless strings with logical type metadata. Distinguish null from an
empty string.

A time zone or unsupported value must never be silently coerced.
Use JSON for bounded browser pages and Arrow IPC for the private result.
Keep this API separate from authorization to read the underlying objects.

Use stable codes for invalid SQL, unsupported format, missing snapshot, expired
result, budget exhaustion, lost retention, cancellation and worker failure.
Return 429 with retry guidance for admission pressure. Never report missing
files as empty tables or return partial aggregates as successes. Treat an
empty table with no snapshot as a typed zero-row relation. A user-specified
unavailable snapshot is an error.

### Pinning and recovery

1. Admit through `app::repository` and `iceberg::admit`. Scope requests by
   repository UUID, ownership epoch, placement generation and principal.
   Require an authenticated identity for the initial compute service. Current
   public repository visibility alone does not allocate compute. Recheck
   before dispatch, on renewal and before every result delivery.
2. Look up the request ID and digest **before** resolving a moving branch on
   replay. Hash the original statement, ordered inputs, requested revision
   and execution options. Separate that identity from the resolved plan
   digest. Two first submissions can race. Atomically install one binding
   record and return the winner to both. Release losing captures. Retain
   request tombstones through the retry window after result expiry.
3. On a new submission, capture one GC-protected view, open one Git reader
   and resolve every table through it. Record the commit, pointer digest,
   table UUID, metadata identity, snapshot ID, effective schema ID, relevant
   spec IDs and storage binding. Persist the immutable request privately
   before admitting the job so recovery can reconstruct its SQL. Keep only a
   reference and digest in the Cell. Close the Git operation with
   `Reader::finish` on success and failure.
4. Acquire a time-bounded organization ticket and local capacity, then claim
   the job. Validate the repository scope and query attempt on every mutation.
   Use Cell time for deadlines. Renew before expiry. Release tickets on all
   exit paths and reconcile a lost acknowledgement by ticket generation.
   No cross-Cell transaction is assumed.
5. Write each attempt to a distinct private result location. Seal page
   offsets, schema, row count, length and checksum, verify readability, then
   atomically publish the winning descriptor with the completion receipt.
   Accept only an unexpired, uncancelled lease with the matching attempt and
   scope. After a lost reply, read the receipt before scheduling more work.
   Execution may repeat. Only one result can become visible.
6. On owner loss, a successor may reclaim an expired job only after proving
   access to the **same inputs**. It must never re-resolve the branch. If
   that proof fails, surface a terminal input-expired error. Bound attempts
   and total wall time across handoffs. Expire request artifacts, losing
   outputs, pages and orphan attempts independently of Iceberg table GC.

### A Git commit is insufficient for long reads

A [catalog reader](../../../crates/crab-server/src/iceberg/mod.rs) pins Git
resolution. Its lifetime alone does not establish a durable GC claim for a
queued job. The existing [native retention path](../../../crates/crab-read/src/read_retention.rs)
observes repository and global GC barriers, captures a view, creates a claim
and checks the barriers again.

Factor that capture so the query receives
the same protected view it resolves. Opening a second current view after
claiming the first can select a different commit.

[Repository GC](../../../crates/crab-remote/src/repository_gc.rs) clears all
additional deletion candidates while any live reader claim exists. This
protects [table candidates](../../../crates/crab-cli/src/cmd/gc/iceberg.rs) conservatively.
Keep waiting time short, bound concurrent claims and observe deferred cleanup.
A query job document by itself is invisible to GC.

During failover establish
continuous retention or re-prove the exact reachable inputs under a fresh
claim. If neither is possible, fail the query. Stop workers when their read
pin is invalidated. Release only after the final source read drains. A
sealed result page needs its own lifetime and must not pin table GC.

## Scan and execution contract

### Bind the scan before optimizing

- Start with Parquet data from managed v2 and v3 tables. Inspect **every**
  selected task's format and delete encodings before dispatch. A converted
  table can still have historical Avro data. Encrypted files, unknown
  transforms that affect correctness, unsupported types and unsupported
  delete encodings require an explicit error. Keep SQL views disabled until
  dialect selection, dependency resolution and caller grants are specified.
- Assign one reader responsibility for delete application per scan. Start with
  [Iceberg Rust][iceberg] behind a Crab-owned provider. Differentially test
  against the existing [delete state](../../../crates/crab-server/src/iceberg/dependencies/deletes/mod.rs)
  and Spark. Do not pass already filtered batches to a second delete reader.
  Keep publication checks independent. A local [manifest index](../../../crates/crab-server/src/iceberg/manifest_cache.rs)
  hit does not prove current authorization, current file existence or a
  cached query result.
- Give the worker a read-only [FileIO backend][storage] that resolves only
  authorized handles through Crab. Validate the repository, table root,
  declared object and range. Include file generation and routed storage
  target in cache identity. Reuse the [range identity rules](../../../crates/crab-server/src/iceberg/dependencies/source.rs).
  Reject mixed generations. An absent or `null` version cannot justify
  cross-query reuse. Without a reliable way to bind ranges, perform a
  bounded verified whole-object read or reject that scan.
- Bind output, filter, join and equality-delete fields by ID. Preserve
  file-absolute row ordinals through row-group skipping. Equality deletes
  apply to older data sequences in scope. Position deletes and vectors can
  apply at equal sequence. Follow the [Iceberg scan rules][spec] for global
  and partition-scoped deletes. Respect vector precedence and reject
  contradictory evidence. Count live rows even when no columns are projected.
- Prune by each historical partition spec, then file metrics, then Parquet
  row groups. Missing, truncated or ambiguous bounds retain the candidate.
  Test nulls, NaNs and evolved transforms. Report approximate pushdown as
  `Inexact` and keep the residual filter in DataFusion. Never apply a limit
  before outstanding deletes or residuals. Compare with pruning disabled.
  Do not assume that the current manifest cache contains column bounds.

### Execution boundary

Use one query-scoped session with only the bound tables. Start with a single
read-only SELECT, projection, filters, inner joins, grouping, count, sum,
ordering and limit. Reject multiple statements, DDL, DML, session changes,
external scans and unregistered functions. Verify the resolved logical plan
and every relation, including nested plans. [DataFusion SQL options][options]
are one check. They do not establish which tables a caller may read.

Run the worker under separate CPU, memory and scratch limits so a blocked
decoder cannot occupy a Cell handler or starve Git publication. The server
retains object-store credentials. A bounded, cancellable channel carries
file reads and Arrow batches.

Use one shared execution budget per node,
query memory accounting, a hard worker limit, and a dedicated directory
reserved through [local staging](../../../crates/crab-server/src/local_disk.rs).
The [spill pool][spill] covers tracked operators. Also account for decoding,
delete indexes, buffered output and result storage. A query deadline covers
planning, I/O, execution and result sealing. Drain or terminate the worker
before releasing its resources.

Admit against organization, actor, repository and node capacity. Build on
[bulk read admission](../../../crates/crab-server/src/api/read_admission.rs)
with a smaller query allocation. Preserve capacity for Git, catalog commits
and S3. An output LIMIT alone cannot bound an aggregate or sort. Enforce
separate input bytes, file count, memory, spill, output and time budgets.
Use measured defaults before adding operator settings.

Start with one execution per worker process. On shutdown stop claiming
jobs, cancel active scans, drain in-flight reads, release pins and return
tickets. If a process cannot drain before the deadline, its attempt must
expire and any private unsealed output must remain unreadable. Validate this
through the server shutdown path and the two-replica recovery fixture.

The [0.11.0 integration][integration] depends on DataFusion 54 and Parquet
58.4. Crab Server currently pins Parquet 59.3.1 and uses object_store 0.14.2.
DataFusion 54.2.0 declares object_store 0.13.2. Keep these Rust types on
their own side of the worker boundary. Measure binary size, platform builds
and peak memory before packaging. Do not downgrade Crab's publication
decoder to make types align.

## Workbench and operations

[Run on server](../../../packages/ui/src/features/repository/table-workbench.tsx)
submits one query at a time per workbench. The browser checks the returned
commit, aliases and snapshots before displaying Arrow results and scan metrics.
Stopping aborts the synchronous request and discards its result.

Worker cleanup is subject to disconnect detection and execution deadlines. **Run in background** adds a
private receipt to [query history](#background-requests-and-retention).
Refresh on demand and open small retained results for charting and export.

### Proposed asynchronous workflow

Show queued, running, cancelling, cancelled, failed, completed and expired
states. Distinguish a successful empty result from a cancelled job. Include
the short commit, exact snapshot IDs, scanned bytes, file counts, elapsed
time and a link back to the pinned revision.

Only promise stable ordering
for an ordered query. Page the sealed result instead of re-executing SQL
with an offset. Generate browser types through the existing
[API contracts](../../../crates/crab-server/src/api/contracts.rs).

Use the existing Iceberg audit identity scope. Record submission, denial,
claim, retry, cancellation, completion and result reads with query ID,
policy decision, outcome and measurements. Avoid raw SQL, row data and
object paths in routine logs.

Separate queue time, plan time, execution,
bytes requested and returned, files considered and read, spill, cache hits,
lease losses, abandoned artifacts and GC deferral. Use bounded metric labels.
Repository read access remains the data boundary while direct S3 reads and
local previews expose whole files.

## Delivery order and exit criteria

| Order | Change | Required proof before proceeding |
| --- | --- | --- |
| 1. Reader contract | Factor snapshot and schema selection out of the browser implementation. Build one retained, multi-input binding at a single revision. Add the field-ID projection and a read-only storage adapter. | The A/B/C race returns only a valid result. Rename, reused names, promotions, nulls, initial defaults, empty tables and explicit time travel match Java. Detect a generation change between two ranges and reject a foreign table path. |
| 2. Executable scan | Qualify the pinned provider with a bounded local worker and no public SQL endpoint. Compare Arrow results with Spark and the Crab masks. | Reproduce the fixture matrix above. Compare filter-on with filter-off results, including duplicate keys, nulls, wrong partition, evolved specs, same-sequence inserts, vectors across row groups and zero-column counts. Verify actual storage reads as well as planned tasks. |
| 3. Durable service | Add typed Repository Cell commands, organization admission, worker lifecycle, immutable results and the repository API. | Lose the submit reply, kill a worker during a scan and after sealing output, move Cell ownership and race cancellation with finish. Two replicas must expose at most one result, preserve the pinned inputs and release all budgets. Run repository GC after deleting the source branch during an active scan. Revoke access between pages. |
| 4. Workbench | Add server execution and job history with pinned links, cancellation and visible errors. | From a real browser, run a delete-aware join on dev, merge its PR, query a tag and reproduce the old rows after compaction. Verify no physical files reach the browser on the server path. |
| 5. Scale out | Extend bounded partition exchange to larger shuffles, fair scheduling and the standard REST planning surface. | Bound task pages and bytes. Identify a task by plan digest, file generation, row-group range, row offset and delete bindings. Retry one lost task and accept its output once. Compare a merged result with the single-worker result. |

Defer cross-repository joins, stored view expansion, arbitrary functions,
writes, encrypted scans, remote shuffle and shared result caching. DataFusion's
[Iceberg scan][physical] advertises one output partition. The underlying reader
can process files concurrently. Distributed joins still need exchange,
partitioning, backpressure, attempt fencing and cleanup. Keep Spark for those
workloads until Crab can prove equivalent answers.

### Shared reader boundary

The browser and native worker share schema selection, managed location
checks and delete verification. The browser receives bounded whole files.
The native worker receives selected ranges from the same retained view.
Qualify additional transforms and types against full scans and Spark before
allowing them to exclude candidates.

[spec]: https://iceberg.apache.org/spec/#scan-planning
[rest]: https://github.com/apache/iceberg/blob/main/open-api/rest-catalog-open-api.yaml
[iceberg]: https://docs.rs/iceberg/0.11.0/iceberg/
[scan]: https://github.com/apache/iceberg-rust/blob/20eb0feddac8f40bb9e9108a0744b7f356d69480/crates/iceberg/src/scan/mod.rs#L269-L305
[static]: https://github.com/apache/iceberg-rust/blob/20eb0feddac8f40bb9e9108a0744b7f356d69480/crates/integrations/datafusion/src/table/mod.rs#L255-L320
[physical]: https://github.com/apache/iceberg-rust/blob/20eb0feddac8f40bb9e9108a0744b7f356d69480/crates/integrations/datafusion/src/physical_plan/scan.rs
[storage]: https://github.com/apache/iceberg-rust/blob/20eb0feddac8f40bb9e9108a0744b7f356d69480/crates/iceberg/src/io/storage/mod.rs
[integration]: https://docs.rs/iceberg-datafusion/0.11.0/iceberg_datafusion/
[options]: https://docs.rs/datafusion/54.2.0/datafusion/execution/context/struct.SQLOptions.html
[spill]: https://docs.rs/datafusion/54.2.0/datafusion/execution/memory_pool/struct.FairSpillPool.html
[routing]: https://github.com/crabbuild/cellar/blob/f8ce5f3e59754919ab6d3c44f81686c0f628fcc9/crates/cellar/durability/raft/cell_groups/README.md#adaptive-query-routing
