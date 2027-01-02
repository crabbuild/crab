# How Crab Server models repositories in Cellar

| Question | Owner |
| --- | --- |
| Which repository does this URL name? | [Catalog](../src/catalog/mod.rs) maps it to a stable UUID, storage prefix and access policy. |
| Which commit or file is visible? | [Git data plane](../DESIGN.md) stores refs, objects and large files. |
| Where does issue #7 live? | [Repository Cell](../src/cells/runtime.rs) for that UUID, in its SQLite database. |

Cellar routes, activates and recovers the Cell. The SQLite database
defines the transaction boundary.

## Repository identity, access, and storage

![Crab resolves a public route in the catalog, uses the repository prefix for Git data, and routes the stable repository UUID to Cellar for application state.](../../diagram/crab-server/cellar-repository-architecture.svg)

1. **Resolve the route.** Axum admits the request and Crab resolves
   `{owner}/{name}` to a catalog record. The catalog holds the repository UUID,
   placement, visibility, repository member/group grants, and organization/team
   grant bindings. Crab composes those bindings with current Organization Cell
   membership and team state. Browser mutations carry `X-Crab-Repository-Id` so
   a name reused by another repository cannot receive a prior intent.
   [HTTP boundary](../src/server/http/boundary.rs), [Access composition](../src/app.rs)
2. **Use the correct address.** The Git reader and publisher use the configured
   repository prefix and verified Git state. A collaboration handler sends a
   typed request to `Address::Repository(uuid)` through the embedded Cellar
   ingress. The Cell stores the UUID in `repository_identity` and verifies it
   against the request address. Renaming a route preserves the Cell address.
   [Repository materialization](../src/repository/catalog.rs), [Typed address](../crates/cell-protocol/src/lib.rs),
   [Repository schema bootstrap](../src/cells/repository/schema.rs)
3. **Route and persist the Cell.** Each `crab-server` process starts one native
   node from the `cellule` SDK. Cellar routes a request to
   the active owner, which may be on another server reached through private
   mTLS. It manages ownership leases, activation, recovery, and the local
   SQLite/LTX state. The durable Cellar namespace sits below
   `storage.url/.crab/cellar/`. The catalog uses that same Cellar namespace. [Runtime composition](../src/cells/runtime.rs),
   [Native runtime contract](../CELLAR.md#runtime-and-persistence), [Pinned Cellar revision](../CELLAR.md#dependency-pins)

Crab explicitly prepares a pending repository's Cell before catalog readiness.
Serving nodes prepare new repositories through the active Cellar runtime.
Offline CLI commands start a maintenance node in bucket mode and wait
for its lease to expire after shutdown.

Before installing a
catalog revision or opening public traffic at startup, the server verifies the
ready Repository Cells. An absent collaboration schema on a ready repository is
an error. Existing schema changes use explicit preparation. [Initializer](../src/cells/initializer.rs),
[Server readiness](../src/server/mod.rs), [Preparation](../CELLAR.md#preparation)

### Cellar-backed catalog

Fresh storage starts with empty catalog partitions. The server and CLI use
the same Cellar authority. In bucket durability mode, Cellar acknowledges
each prepared value and commit decision after its LTX state reaches storage.
[Native persistence and output gate](../CELLAR.md#runtime-and-persistence)

| Partition | Address | Owns |
| --- | --- | --- |
| Repository rows | Hash the stable UUID | Canonical address, placement, readiness, grants, and lifecycle state |
| Names | Hash the normalized `owner/name` | Canonical name claims and aliases bound to repository UUIDs |
| Storage prefixes | Hash the first normalized prefix component | Prefix claims, including reservations retained by deletion and import retirement |
| Decisions | Hash the transaction UUID | The terminal outcome of changes that span partitions |
| Audit | Hash the audit entry ID | Sealed audit records and retained pages |

A description, topic, or attribute edit uses the repository partition's
generation and the grant dependencies captured during authorization. A
single-partition edit commits in that Cell. An edit on a fork also fences the
upstream row used for its grant.

The handler retries with fresh authorization
when a dependency changes and keeps the caller's field version. Unrelated
partition commits can proceed concurrently.
[Metadata edit](../src/catalog/description.rs),
[HTTP handler](../src/api/repository_metadata.rs)

![Two description edits commit in separate UUID partitions. Each partition checks its own generation.](../../diagram/crab-server/catalog-concurrent-writes.svg)

### Atomic rename, prefix ownership, and grants

![A rename prepares its name claims and UUID row, then becomes visible at the Decision Cell. Participant alarms resolve prepared changes after owner loss.](../../diagram/crab-server/catalog-cellar-partitions.svg)

A rename stages the canonical row and the affected name claims. The old
address becomes an alias for the same UUID. Claiming an address already used
as an alias removes that alias in the same decision.

A create reserves both
the canonical name and its storage prefix before Git initialization. Prefixes
with the same first component share an owner, so a parent prefix cannot race a
child prefix reservation.

For a transaction spanning Cells, Crab prepares the participants at the
generations it read. A busy or changed participant rejects the prepare. Only
durable acknowledgement from every participant allows the operation's
Decision Cell to commit.

Readers use the previous values while the outcome is
pending or aborted. Once the decision commits, readers use the prepared values
as committed even while the participants are still installing them.

A participant's alarm resolves a committed transaction after caller or
owner loss. An unfinished transaction expires at its Decision Cell, which
serializes expiry against commit. The alarm then releases that exact
preparation. An alias and a canonical row cut over at the same durable
decision.

An empty repository reservation prepares the catalog header, the new UUID
row, the name and prefix claims, and any row losing an alias. All changes to
namespace ownership or repository count require the header. While holding it,
the reservation rechecks the generations of the remaining UUID partitions.

This catches a concurrent insert even if it left the header unchanged and
its row is still awaiting settlement. A mismatch aborts the reservation.
Concurrent metadata edits preserve namespace ownership and count. A rename
competing for the same name must acquire the same claim.

The reservation commits any initial grants and the audit outbox together.
Once the event is durable, acknowledgement updates the header and affected
organization audit heads. Publishing the initialized empty repository checks
its reserved UUID row.

Forks, imports and changes such as revoking a grant
across repositories prepare every populated row partition, every changed
row and the header. Empty, unchanged rows need only a generation recheck
while the header is held. Inserting the first record requires that header.
[Catalog validation](../src/catalog/mod.rs),
[Transaction protocol](../src/cells/catalog/transaction.rs),
[Alarm recovery](../src/cells/application/catalog_recovery.rs)

### Catalog reads and retention

A name lookup resolves a UUID through the name partition. Request admission
checks the address, readiness, and current grants on the UUID row. A fork
read checks the upstream partition and revalidates both generations.

Catalog listing and startup collect the row generations twice when assembling a new
view. Equal generations across both collects establish a consistent snapshot.
A warm reader can reuse a previously verified view when its generations
match. Startup verifies ready Repository Cells, and refresh reuses unchanged
repository runtimes.

Each participant carries up to 16 final changed pages of 16 KiB each in
the save or prepare command. That transaction checks the generation,
validates page content, pins the bytes and records the digests together.
Earlier full batches and immutable audit pages use separate staging commands.
Replays compare the commit and digests. A prepared record stores no second
copy of the page bodies.

The participant alarm keeps committed
and in-flight pages, then clears obsolete pages in batches after the
generation advances. A reader that loses an old page recaptures the current
view. Audit pages live in separate partitions and are retained before the
audit entry is published. Cellar's [LTX compaction](../CELLAR.md#replication-and-paged-replicas)
controls retention of historical copies in object storage.
[Pinned history cleanup rules](https://github.com/crabbuild/cellar/blob/95b8b82e7283dbf3a7becde918b23ac7f24891fb/crates/cellule-logic/history.rs#L13-L28),
[Serving catalog](../src/catalog/cellar.rs),
[Page lifecycle](../src/cells/catalog/snapshot.rs),
[Performance and qualification](catalog-performance.md)

#### End-to-end read and write path

![Any of ten Crab nodes can receive a request. The catalog resolves the name and UUID. Node 2 forwards the request to Node 7, the Repository Cell owner, over private mTLS. Node 7 checks access, executes the operation, and returns the response through Node 2. The lower panels show pull request and organization project workflows.](../../diagram/crab-server/catalog-cellar-request-path.svg)

Every Crab node can accept public requests. Cellar's
lease for `Repository(UUID)` selects the Crab node that executes that
repository's reads and writes. Catalog route and metadata partitions have their
own Cellar owners. The catalog stores the repository's identity, placement, and
grants. Cellar resolves live node ownership from the repository UUID.

1. **Accept and resolve.** The ingress node authenticates the client and
   checks the public protocol boundary. It uses the materialized catalog view
   for warm routes. Name and alias resolution reads the name partition by
   normalized `owner/name` and checks repository metadata by UUID.
   The resolved request carries the stable UUID and the relevant name and
   ownership versions. Browser mutations retain their expected repository UUID.
   [HTTP admission](../src/server/http/boundary.rs), [Repository Cell address](../crates/cell-protocol/src/lib.rs)
2. **Dispatch to the current owner.** Cellar routes the UUID-addressed request
   to the leased `Repository` owner. The ingress node takes the local path
   when it owns the Cell or forwards over private mTLS to the owner node. An
   owner that answered within the last 250 ms gets a small request at once. The
   ingress node asks an older one for a new proof first, and falls back to
   Cellar's routing. The private dispatch binds the authenticated principal and
   operation to the target UUID. The owner checks that binding, its live Cell
   authority, and current credential and access policy before executing. A peer
   that is no longer the owner refuses the request before it starts, and the
   ingress node sends it to the next owner. The ingress node answers the first
   request of a Git fetch itself, because that answer names only what the server
   can do. For ten minutes after it admitted a client to a repository, later Git
   requests with the same credential go to that owner before the ingress node
   checks anything else. The owner checks them in full. If it refuses one, the
   ingress node checks the request itself before it answers.
   Private dispatch re-enters the same
   admission boundary and accepts a forwarded request only on the owner. The
   commit of a push checks the owner's epoch, so an owner that answered within
   250 ms skips the check before it. If it refuses the push, it first proves
   that it is still the owner. Lists of refs and fetches use a proof that the
   owner got within the last 100 ms, and [the next owner](../DESIGN.md#read-from-the-live-view)
   shows no newer refs in that time. [Grant composition](../src/app.rs), [Pinned Cellar dispatch](https://github.com/crabbuild/cellar/blob/95b8b82e7283dbf3a7becde918b23ac7f24891fb/crates/cellule/runtime/cells/dispatch.rs)
3. **Execute and relay.** The repository owner runs the scoped Crab handlers
   for collaboration, browser reads, Git, LFS, and the repository-specific
   S3 API. It uses the Repository Cell for collaboration transactions and the
   repository's storage prefix for Git operations. It returns the protocol
   result or body stream through the ingress node, which keeps the client's
   connection. Catalog-wide and organization operations keep their own entry
   points and route any linked repository work by UUID. [Git and LFS routes](../src/git/mod.rs),
   [Repository S3 adapter](../src/s3/mod.rs), [Private peer transport](../src/peer/mod.rs)

**Takeover and retries.** Cellar fences a node when its lease expires. Once
the replacement has restored the Cell, a fresh dispatch can reach the new
owner at the next epoch. Use bounded, receipt-backed replay for eligible
mutations with uncertain replies. Fail a disconnected upload or download
stream and let the client restart or use its protocol's resume path.

A closed peer stream leaves any mutation outcome uncertain. Qualify the owner fence at
the Git publication boundary as well as the Cell dispatch boundary. The
publication path must prevent a displaced owner from committing a new ref
update across takeover. Keep Git's ref leases and publication proofs in force.
[Cell failover](#when-the-owner-dies-during-an-issue-write),
[Git publication leases](../src/git/receive/publish.rs), [Pinned streamed upload retry rule](https://github.com/crabbuild/cellar/blob/95b8b82e7283dbf3a7becde918b23ac7f24891fb/crates/cellule/node/mod.rs#L1695-L1703)

**Serving path.** Crab resolves the name against a materialized Cellar catalog
snapshot. A native query confirms the active Repository Cell owner and epoch.
Named browser and API routes, UUID-addressed discussion attachment downloads,
smart Git and LFS, and S3 object requests dispatch locally on that owner or relay
over private mTLS.

The receiving node rechecks the UUID, owner proof, original
credential, and current access. Bodies stream outside the Cell command envelope.
Git ref transactions record their decision in the Repository Cell before provider
visibility. LFS checks the admitted owner after staging and before finalization.

Ref leases, conditional writes, and receipts govern materialization and recovery.
Mirror API requests use their repository UUID for owner dispatch. A scheduled
mirror sync runs on the owner and uses the same admitted epoch for streamed ref
updates and symbolic HEAD.
[Public owner dispatch](../src/server/http/owner.rs),
[S3 object routing](../src/s3/mod.rs),
[Git publication leases](../src/git/receive/publish.rs)

**Git publication and recovery.** Most smart Git pushes commit in the Repository
Cell first. The worker must install their Git refs and objects at the
provider before the owner returns success to Git. See
[Log branch and tag pushes in the Cell](../DESIGN.md#log-branch-and-tag-pushes-in-the-cell).

Other pushes, browser or API-generated ref updates and mirror ref syncs write the
provider themselves. They stage an immutable capsule under the existing ref
leases. Through the GC writer fences those leases already hold, the publisher
creates recovery pins in both GC domains. It then asks the Repository Cell to
authorize that exact capsule under its captured owner epoch.

The decision binds the repository UUID, placement, and ref bases. Symbolic HEAD
retargeting uses the same decision with the expected HEAD, destination branch,
and destination OID. After Cellar acknowledges the decision, the provider can
materialize the stored result. An uncertain provider reply keeps the prepared
heads available for recovery.

The active owner scans recovery pins. The next admitted writer also recovers
pending work before proceeding. Recovery keeps the plan and ref leases while
it checks existing commitment and repairs the transaction or receipt.

The Repository Cell records materialization before the publisher releases the
pins. A delayed provider CAS can apply an already-decided transaction or lose
to its recovery. Displaced epochs cannot decide a new transaction. GC waits
while an unresolved decision can still depend on staged bytes.

Direct bucket writers can still change visibility outside the Repository Cell
decision. Deployment qualification must enforce the managed writer boundary,
and exercise the provider's conditional writes and recovery pin listing.
[Coordinated publication](../../crates/crab-write/src/capsule_protocol/mod.rs),
[Ref leases and GC fences](../../crates/crab-remote/src/publication.rs)

The lower panels show where pull requests and organization projects cross
between repository, Git, and organization state.

- **Pull requests.** PR detail and review state come from the base Repository
  Cell. Comparisons use Git snapshots, including a fork's head when applicable.
  Creation captures Git ref tips before writing the PR record. A merge reserves
  in the base Cell, publishes the Git ref update, then completes in that Cell.
  [PR detail and creation](../src/api/pulls/mod.rs), [Merge orchestration](../src/api/pulls/merge/mod.rs)
- **Organization projects.** The organization route starts with its UUID.
  Project reads load planning rows in the Organization Cell, then fetch linked
  issues or PRs by repository UUID with current access checks and redaction.
  For linked repositories, the proposed catalog can query metadata directly by
  UUID. Creating a linked issue reserves in the Organization Cell, publishes in
  the Repository Cell, then resolves the project item back in Organization.
  [Project item reads](../src/api/organizations/projects/mod.rs), [Linked issue creation](../src/api/organizations/projects/issue_creation.rs)

## Which Cell owns each entity

| Native class | Address | Authority and stored state |
| --- | --- | --- |
| `Repository` (`REPOSITORIES`) | Catalog repository UUID | Issues, comments, labels, milestones, assignments, dependencies, pull requests, reviews, checks, statuses, release metadata, native settings, repository projects, and derived indexes. [Core schema](../src/cells/schema.sql), [Repository modules](../src/cells/repository/mod.rs) |
| `Organization` (`ORGANIZATIONS`) | Organization UUID | Organization settings, members, invitations, teams, policy, issue-type definitions, and shared projects. Organization content and authority commands check current membership in the native transaction. [Organization application](../src/cells/organization/mod.rs), [Authority contract](../CELLAR.md#organization-authority) |
| `Directory` (`DIRECTORY`) | Singleton named `directory` | Private `(issuer, subject)` → stable actor UUID mapping, optional public profile on that UUID, per-account inbox and saved views, and security audit. Repository grants come from the catalog and applicable organization authority. [Directory application](../src/cells/directory/mod.rs), [Accounts](../src/cells/directory/accounts/schema.sql), [Profiles](../src/cells/directory/profiles/schema.sql), [Directory contract](../CELLAR.md#directory) |

For example, an issue keeps an author identity and name snapshot in its row, and
stores assignees by stable actor reference with display snapshots. Crab resolves
current public presentation through Directory.

An issue's type assignment lives
in its Repository Cell and refers to a definition owned by the Organization Cell.
The API resolves those definitions for presentation. [Issue models](../src/cells/repository/models.rs),
[Assignment storage](../src/cells/repository/assignments/mod.rs), [Issue-type assignment](../src/cells/repository/issues/issue_type/mod.rs),
[Organization issue types](../src/cells/organization/issue_types.rs), [Issue rendering](../src/api/issues/mod.rs)

## Inside a Repository Cell

![The issue and pull records, their child data, typed documents, planning, receipts, and search indexes share a Repository Cell transaction.](../../diagram/crab-server/cellar-issue-model.svg)

- **Local identity.** Issues and pulls have independent repository-local
  sequences. Issue `#42` and PR `#42` can coexist. Crab uses `(kind, number)` for
  discussion features and adds the repository UUID when a reference leaves the
  Cell. An issue comment has a composite key `(issue_number, number)` with a
  foreign key back to the issue. Sub-issue edges also reference issue rows in
  this Cell. [Core schema](../src/cells/schema.sql), [Discussion subject](../src/cells/repository/collaboration/mod.rs),
  [Project schema](../src/cells/repository/projects/schema.sql)
- **Canonical records.** SQL stores issue content, state, version, timestamps,
  and encoded label/assignee selections. Label definitions have their own rows.
  Lifecycle data adds close reason and time. Typed KV documents store features
  such as milestones, reactions, and issue-dependency edges. The SDK's SQL and
  KV APIs share the same transaction, so a write can update both together.
  [Core schema](../src/cells/schema.sql), [Issue lifecycle](../src/cells/repository/issues/lifecycle/schema.sql),
  [Collaboration storage](../src/cells/repository/collaboration/mod.rs), [Transaction wrapper](../src/cells/application/mod.rs)
- **PRs, checks, and releases.** PR rows keep base/head ref names and Git object
  IDs, and the Cell owns their reviews and threads. Checks and statuses attach
  to commit object IDs. Release and attachment records track metadata and
  publication state in Cellar. Asset bytes live in repository object storage.
  A merge publishes Git through Crab's Git path. [Core schema](../src/cells/schema.sql),
  [PR merge orchestration](../src/api/pulls/merge/mod.rs), [Release assets](../src/api/releases/mod.rs),
  [Discussion attachments](../src/api/discussion_attachments.rs)
- **Ref policy.** The Repository Cell stores branch protection settings and
  repository rulesets. The server evaluates them with inherited Organization
  rulesets and uses catalog-configured classic protection when the Cell has no
  stored classic settings. Git publication applies the resulting policy.
  [Ref policy composition](../src/repository/settings.rs)
- **Derived reads.** Issue and PR lists use the discussion index, including
  SQLite FTS5. Successful domain changes flush dirty discussion entries in the
  same transaction. Filters on the current tip of a pull request join that index
  with a copy of the refs of a verified Git snapshot. Git publishing can finish
  before that copy is ready, and such a filter then returns `503` until it is.
  Browsing reads Git history from object storage. [Search dispatcher](../src/cells/repository/dispatch.rs),
  [Search schema](../src/cells/repository/search/index/schema.sql), [Git browse projection](browse-projection.md)

## Follow an issue write and read

![Issue creation sends a typed command to the Repository Cell owner, waits for durability, then reads the committed detail and enriches the HTTP response.](../../diagram/crab-server/cellar-create-issue.svg)

1. The `POST /api/repos/{owner}/{name}/issues` handler resolves the author and
   validates text and optional metadata. It sends `CreateIssue` to the
   repository UUID with a native mutation identity and the browser's
   `request_id` as a separate issue submission ID. [HTTP handlers](../src/api/issues/mod.rs),
   [Typed client](../src/cells/client.rs)
2. The owner validates the class and target. In one native transaction, Crab
   checks the submission identity and metadata, allocates an issue number, and
   writes the version-one issue, lifecycle, activity, and applicable side
   effects. It refreshes the search projection and stores the native transport
   receipt in that transaction. A domain rejection can roll back the nested
   write while the outer transaction records its outcome. [Application dispatch](../src/cells/application/mod.rs),
   [Issue writer](../src/cells/repository/issues/mod.rs), [Index flush](../src/cells/repository/dispatch.rs)
3. The Cellar output gate checks ownership and waits for the required durability
   proof before releasing the reply. In `bucket` mode the proof is bucket
   publication. In `fleet` mode eligible follower fsyncs can satisfy the gate,
   with bucket proof also available. Application revisions are Crab read
   watermarks. Cellar durability positions are internal storage proofs.
   [Durability modes](../src/config.rs),
   [Pinned SDK fleet contract](https://github.com/crabbuild/cellar/blob/95b8b82e7283dbf3a7becde918b23ac7f24891fb/crates/cellule/node/embedded.rs#L261-L272),
   [Pinned SDK output gate](https://github.com/crabbuild/cellar/blob/95b8b82e7283dbf3a7becde918b23ac7f24891fb/crates/cellule/actor/mod.rs#L1650-L1691)
4. The handler queries `GetIssueDetail` with the returned target/revision
   receipt as its minimum read. The Cell returns the canonical row, lifecycle,
   labels, blocked state, and issue-type assignment from one snapshot. The
   handler enriches presentation before returning `201`. An ordinary issue
   detail GET uses the same owner-routed read without that minimum. A list GET
   queries `ListDiscussions` instead. [Detail read](../src/cells/repository/issues/reads.rs),
   [HTTP rendering](../src/api/issues/mod.rs)

**Two retry identities.** The native transport receipt stores the original
reply and payload digest. The typed client can retry an unavailable mutation
once with the identical envelope within the original deadline. An HTTP caller
may lose its reply after the Cell mutation commits, including during enrichment.

The caller repeats the same public `request_id` and original payload. If current
access and repository state allow the request, the issue submission reservation
resolves the original number and reads its current record or reports that it
moved. A conflicting payload fails. [Typed client](../src/cells/client.rs),
[Transport replay](../src/cells/application/mod.rs), [Issue submission handling](../src/cells/repository/issues/mod.rs)

### When the owner dies during an issue write

![An issue create loses its reply when Node A dies. A surviving node recovers the old owner's log if needed, claims a new epoch, and restores the Cell. It returns the existing issue if the submission survived, or creates one if the transaction is absent.](../../diagram/crab-server/cellar-issue-write-failover.svg)

1. **The outcome becomes uncertain.** Node A owns the Repository Cell. It can
   die before the transaction reaches recoverable storage, or after the issue,
   submission reservation, and native receipt are recoverable but the reply is
   lost. Cellar holds the reply behind its output gate. A timeout or disconnect
   leaves the caller with an uncertain outcome. [Cell transaction](../src/cells/application/mod.rs),
   [Pinned SDK output gate](https://github.com/crabbuild/cellar/blob/95b8b82e7283dbf3a7becde918b23ac7f24891fb/crates/cellule/actor/mod.rs#L1650-L1691)
2. **A surviving node takes over.** When routing observes A's expired node
   lease, Cellar first recovers A's fleet log if needed. A surviving node wins
   ownership through a conditional write against the observed ownership record
   and advances the writer epoch. Lease expiry ends A's authority. The winner
   restores the same Cell from the recovered LTX chain before serving the
   command. Recovery can outlast a request deadline, leaving an early retry
   pending.
   [Pinned lease fencing](https://github.com/crabbuild/cellar/blob/95b8b82e7283dbf3a7becde918b23ac7f24891fb/crates/cellule-logic/lib.rs#L3547-L3571),
   [Pinned takeover decision](https://github.com/crabbuild/cellar/blob/95b8b82e7283dbf3a7becde918b23ac7f24891fb/crates/cellule-logic/lib.rs#L5314-L5369),
   [Pinned LTX activation](https://github.com/crabbuild/cellar/blob/95b8b82e7283dbf3a7becde918b23ac7f24891fb/crates/cellule/durability/replication/backend.rs#L2697-L2736)
3. **The retry uses the original submission.** The diagram follows a browser
   retry using the same repository UUID, public `request_id`, and payload. The
   HTTP handler issues a new native mutation identity. If the submission row
   survived alongside its issue, the retry resolves the original number. If the
   transaction is absent, the retry can allocate one issue and store its
   reservation atomically. A conflicting payload under the same ID is rejected.
   If the original HTTP handler is still running, its typed client can make one
   retry on unavailability using the identical native envelope within the
   original deadline. That path uses the native receipt to replay the original
   result. [HTTP issue handler](../src/api/issues/mod.rs), [Issue reservation and allocation](../src/cells/repository/issues/mod.rs),
   [Typed retry](../src/cells/client.rs), [Lost-reply test](../src/cells/native_tests.rs)

## Follow work across Cells

Cellar's transaction is scoped to one Cell. Crab coordinates work that spans
authorities with stable references, durable decisions, and replayable commands.

| Workflow | How the boundary works |
| --- | --- |
| Repository project and sub-issues | The Repository Cell owns both the project and its source work. Local issue creation and project placement can commit together. [Repository project storage](../src/cells/repository/projects/schema.sql), [Project contract](../CELLAR.md#repository-projects-and-sub-issues) |
| Organization project | The Organization Cell owns planning fields and stores a linked item's `(repository UUID, kind, number)`. The server fetches the live work from the Repository Cell and rechecks both scopes. Unreadable work is redacted. Creating an issue from a shared project uses a prepared, recoverable cross-Cell protocol. [Organization project schema](../src/cells/organization/projects/schema.sql), [Recovery](../src/cells/application/project_issue_recovery.rs), [Project contract](../CELLAR.md#shared-organization-projects) |
| Notifications | The originating Repository Cell records a durable outbox entry with the discussion change. The server applies current grants, delivers to the account's Directory inbox, then acknowledges the source event. Delivery deduplicates retries. [Delivery worker](../src/server/mentions.rs), [Outbox and inbox contract](../CELLAR.md#notification-outbox-and-inbox) |
| Issue transfer | A destination Repository Cell stages a versioned capture privately. It reserves a destination number after staging completes. The source commits retirement and a durable move record, then the destination publishes under its own number. A source alarm resumes interrupted publication and acknowledges the exact destination result after durability proof. [HTTP coordinator](../src/api/issues/move_issue.rs), [Native publication](../src/cells/repository/issues/transfer/publication.rs), [Alarm recovery](../src/cells/application/issue_transfer_recovery.rs) |

![Two Repository Cells transfer an issue through capture, private staging, source retirement, destination publication, and replayable acknowledgement.](../../diagram/crab-server/cellar-issue-transfer.svg)

For example, `Repository A / issue #42` can become `Repository B / issue #17`.
The source move record binds the two addresses. The original link resolves the
published destination through Crab's current access checks. The staged copy is
private until publication, so a gap can exist between source retirement and
destination visibility. [Transfer lifecycle](../CELLAR.md#cross-repository-issue-transfer),
[Redirect handling](../src/api/issues/transferred.rs)

## Verification references

- [Native Cell tests](../src/cells/native_tests.rs) exercise lost replies,
  identical and conflicting replays, and recovery after restart.
- [HTTP issue tests](../src/api/issues/tests/mod.rs) exercise CRUD, concurrent
  submission, access control, and coherence across detail, search, and activity.
- [Transfer reaction test](../src/api/issues/move_issue_reactions_tests.rs)
  checks paged reactions and per-viewer memberships across a move.
- [Runtime verification and release gates](../CELLAR.md#verification) tracks
  qualification for the embedded version. [Node lifecycle](../../diagram/crab-server/cellar-lifecycle.svg)
  shows startup, drain, Preserve, and Handoff.
