# How Crab Server models repositories in Cellar

A repository has three pieces of state. The **Crab catalog** maps a public name
to a stable repository UUID, storage prefix, and access policy. **Crab's Git data
plane** stores the repository's refs, objects, and large-file content. A
**Repository Cell** owns the collaboration database for that UUID. An issue is
a numbered record inside that database. Cellar routes, activates, and recovers
the Cell. Its SQLite database is the transaction boundary. [Catalog record](../src/catalog/mod.rs),
[Git publication](../DESIGN.md), [Cell classes](../src/cells/runtime.rs)

## Repository identity, access, and storage

![Crab resolves a public route in the catalog, uses the repository prefix for Git data, and routes the stable repository UUID to Cellar for application state.](../../../diagram/crab-server/cellar-repository-architecture.svg)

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
   [Repository materialization](../src/repository/catalog.rs), [Typed address](../src/cells/address.rs),
   [Repository schema bootstrap](../src/cells/repository/schema.rs)
3. **Route and persist the Cell.** Each `crab-server` process starts one native
   node from the published `cellar-main = 0.1.2` SDK. Cellar routes a request to
   the active owner, which may be on another server reached through private
   mTLS. It manages ownership leases, activation, recovery, and the local
   SQLite/LTX state. The durable Cellar namespace sits below
   `storage.url/.crab/cellar/`. The catalog uses that same Cellar namespace. [Runtime composition](../src/cells/runtime.rs),
   [Native runtime contract](../CELLAR.md#runtime-and-persistence), [Pinned Cellar release](https://github.com/crabbuild/cellar/releases/tag/v0.1.2)

Crab explicitly prepares a pending repository's Cell before catalog readiness.
Serving nodes prepare new repositories through the active Cellar runtime.
Offline CLI commands start an object-durable maintenance node and wait for
its lease to expire after shutdown. Before installing a
catalog revision or opening public traffic at startup, the server verifies the
ready Repository Cells. An absent collaboration schema on a ready repository is
an error. Existing schema changes use explicit preparation. [Initializer](../src/cells/initializer.rs),
[Server readiness](../src/server/mod.rs), [Preparation](../CELLAR.md#preparation)

### Concurrent catalog updates

Catalog rows are grouped by stable repository or organization UUID. A catalog
mutation stages changed shard pages at their Cellar owners, then compares the
expected revision and commits the manifest in one Cell transaction. Readers
observe the prior complete snapshot until the new manifest commits. This keeps
namespace and prefix claims, grants, and pending audit state consistent when
a mutation touches multiple shards.
[Catalog snapshots](../src/catalog/cellar.rs),
[Manifest commit](../src/cells/catalog/snapshot.rs)

- **Repository publication.** Crab reloads the document, reapplies the target
  repository's readiness change, and tries again with a fresh manifest revision.
  It allows up to eight attempts and returns a conflict if it exhausts them.
  [Publication loop](../src/catalog/mod.rs)
- **Description, topic, and attribute edits.** The handler authorizes the
  request against a captured catalog revision. If another request advances the
  manifest, the handler reloads the catalog and checks access again before
  retrying with the original field version. An outdated field version or an
  exhausted retry budget returns `409 Conflict`.
  [Metadata mutation](../src/catalog/description.rs), [HTTP handler](../src/api/repository_metadata/mod.rs),
  [HTTP error mapping](../src/app.rs)

### Scaling the catalog

**Current format.** One storage root has a catalog capped at 8 MiB and
10,000 records, including deleted repositories and retired imports. Unchanged
shards reuse data already committed to Cellar. A reader checks the current
manifest before reusing its cached snapshot. A cold reader reconstructs and
validates the snapshot from the referenced pages. A warm reader reuses shards
whose committed page lists are unchanged. The server materializes and verifies
ready repositories at startup. Later installs retain unchanged repository
runtimes and verify newly admitted placements.
Each shard read or stage command carries up to 16 pages. Staging commits the
whole batch in one Cell transaction before the manifest can reference it.
Once a repository UUID is known, grant checks use the catalog header, the UUID's
shard, and the upstream shard for a fork from the same committed manifest.
Manifest publication serializes catalog commits across the storage root.
[Catalog snapshots](../src/catalog/cellar.rs), [Catalog installation](../src/server/mod.rs),
[Performance and qualification](catalog-performance.md)

**Snapshot retention.** After a manifest commit, a Cellar alarm sweeps each
shard in bounded batches. It compares the shard's staged page revisions with
the current manifest and retains both referenced pages and pages an eligible
writer can still commit. A cold reader retries against the fresh manifest if
its captured revision lost a page. Membership audit pages are retained before
their audit index becomes visible. Each shard discards page staging below its
sweep revision so delayed writes cannot recreate reclaimed pages. The sweep
collects obsolete pages with staging revisions and preserves pages written
before tracking was added. Cellar's LTX compaction and retention govern when
historical copies of deleted rows leave object storage.
[Sweep rules](../src/cells/catalog/snapshot.rs), [Alarm](../src/cells/application/catalog_recovery.rs)

**Thousands of repositories.** If deployments can have independent namespaces,
use separate configured storage roots. Each root gets its own catalog and
identity state. For one shared namespace, qualify representative record sizes,
concurrent catalog writes, repository listing, and startup and refresh latency.
Those measurements show whether the byte ceiling, write conflicts, or full
repository initialization is the first constraint. [Storage root boundary](development.md#configure-one-storage-root)

**One namespace with millions of repositories.** A proposed design is an
indexed catalog with stable UUID records, point lookups by normalized
`owner/name`, and explicit storage-prefix reservations. Use indexes and
cursor-based pages for listing, and materialize and verify each repository
before serving it. Preserve name uniqueness, rename redirects, deleted and
retired reservations, current grant checks, and the audit record that commits
with an access change. Replace the global authorization revision with versions
for the repository and the access dependencies the operation actually checked.
[Validation and access rules](../src/catalog/mod.rs), [Rename transaction](../src/catalog/rename.rs),
[Current listing path](../src/api/catalog_browse/mod.rs)

- **With a transactional metadata store.** Commit repository records, route
  claims, prefix reservations, and access audit outbox entries together. Use
  unique indexes to enforce name and prefix claims. Git payloads and Repository
  Cells keep their own storage and stable UUIDs. PostgreSQL is one example of a
  store with these primitives. [Transactions](https://www.postgresql.org/docs/current/tutorial-transactions.html),
  [Unique constraints](https://www.postgresql.org/docs/current/ddl-constraints.html#DDL-CONSTRAINTS-UNIQUE-CONSTRAINTS)
- **With object storage alone.** Partition the catalog into Cells that own
  disjoint route and repository keys. A rename across Cells uses a durable
  name reservation and a single commit decision. [Proposed Cellar catalog](#proposed-cellar-backed-catalog)

Fresh storage starts with an empty Cellar manifest. Server startup and the
CLI use Cellar for catalog reads and writes.

### Proposed Cellar-backed catalog

Separate public name claims from repository metadata into two sets of Cellar
Cells. Use `cells.durability = "object"` so catalog writes must reach object
storage before Cellar acknowledges them. Cellar hosts each partition's SQLite
state on its current owner and restores it from LTX on takeover. Each partition
has its own transaction boundary. [Durability mode](../src/config/mod.rs),
[Native persistence and output gate](../CELLAR.md#runtime-and-persistence)

**Implementation status.** The serving catalog uses UUID shards and a
committed manifest. The independent name and metadata operations below
exercise a design for removing the manifest from point mutations. Those
operations include generation-checked route reservations, record revisions,
and durable name intents. Native ingress resolves those names only after
checking the metadata owner's matching commit.
[Serving catalog](../src/catalog/cellar.rs),
[Native route and metadata operations](../src/cells/catalog/mod.rs),
[Route recovery](../src/cells/application/catalog_recovery.rs)

| Partition | How Crab finds it | What it owns |
| --- | --- | --- |
| Route | Hash the full normalized `owner/name` | Unique name claim, repository UUID, aliases, and generation-bound reservations |
| Repository metadata | Hash the stable repository UUID | Canonical name and version, placement, readiness, grants, and operation decisions |
| Storage prefix | Hash the first normalized prefix component within the configured root | Exact prefix claims and ancestor or descendant conflicts, with generations bound to the metadata decision |

![A lookup maps a name to its UUID and reads the repository metadata partition. Cross-partition rename reserves the new name and commits the canonical name and decision. A replacement owner restores the metadata partition and either resumes or aborts an uncommitted rename, or finalizes the routes for a committed rename.](../../../diagram/crab-server/catalog-cellar-partitions.svg)

**Lookup.** Read the route partition for the normalized name, then the metadata
partition for the UUID. Check current readiness and access before serving or
redirecting. An alias follows the UUID to its latest canonical name. Git storage
and the Repository Cell keep their existing addresses. Name claims must still
respect namespace ownership and retained reservations. [Current name and namespace validation](../src/catalog/mod.rs),
[Current UUID-based redirects](../src/catalog/rename.rs), [Current redirect access checks](../src/server/repository_route.rs)

**Rename across partitions.** For `team/alpha` → `team/beta`, the metadata
partition serializes renames of that UUID. It records an intent with the
operation ID, expected name version, and exact source and destination names.
The destination route partition reserves `team/beta` for that operation and
returns a durable reservation. Any prior alias stays available until commit.
The metadata partition revalidates the reservation, name version, and authority
under the relevant policy fence. One transaction updates the canonical name,
advances its version, and records the commit decision and recovery work. Each
route update happens in its own Cell transaction. [Current rename authorization and policy lease](../src/api/repository_name/mod.rs),
[Existing cross-Cell recovery pattern](../src/cells/application/issue_transfer_recovery.rs)

Creation or a placement change must claim its prefix before the metadata
decision. The prefix partition serializes `team`, `team/app`, and
`team/app/release` together even when they belong to different repositories.
The same operation and generation must govern release, including after a
crash. A rename that retains placement can keep the existing claim. Operations
that atomically revoke grants across multiple repositories still require a
durable decision that covers every affected grant. [Current catalog validation](../src/catalog/mod.rs),
[Cross-repository grant revocation](../src/catalog/outside_removal.rs)

**Lookup during finalization.** The durable metadata commit decides which name
is canonical. A pending destination resolves to the renamed repository only
when its exact operation and reservation match the committed decision. Before
commit it keeps its prior mapping, or returns not found if the slot was empty.
After commit, the old route already points to the same UUID, so the metadata
read tells Crab to redirect. If Crab cannot establish the decision, it returns
temporarily unavailable for that pending lookup.

| Recovered state after the owner dies | Lookup behavior | Replacement owner's work |
| --- | --- | --- |
| No durable rename commit | `team/alpha` stays canonical. `team/beta` keeps its previous mapping. | Resume the same intent after rechecking authority, or durably abort it and fence the operation before releasing the reservation. |
| Durable rename commit | `team/beta` resolves through the commit decision. `team/alpha` redirects after access checks. | Replay unfinished route updates. A retry with the same operation ID can recover the committed outcome. |

After lease expiry and restore, a Cell alarm resumes the durable work. Each
finalize or release checks the operation ID and reservation generation, so a
delayed message cannot change a reused name. If a route owner dies, Cellar
restores that route partition and the metadata owner can replay its pending
command. A timeout leaves the outcome uncertain. The recovered decision
determines which path applies. [Native Cell failover during a write](#when-the-owner-dies-during-an-issue-write)

**Scale the request paths as well as the writes.** Hashing the full name lets
busy namespaces spread across route partitions. For illustration, one million
live repositories across 4,096 metadata partitions average about 244 per
partition before tombstones and other records. Choose partition sizes based on
serialized bytes, traffic skew, and cold restore latency. Activate on demand,
use paged indexes for listing and search, and recheck current access before
returning results. Point lookups contact a bounded number of partitions as the
deployment grows. [Current startup verification](../src/server/mod.rs), [Current listing path](../src/api/catalog_browse/mod.rs)

Start with a same-owner rename across two route partitions. Qualify process loss
after reservation, after durable commit, and during finalization. Cross-owner
transfers also need consent, namespace claims, and the corresponding grant and
ownership epoch changes at commit. [Current ownership transfer](../src/catalog/transfer.rs)

#### End-to-end read and write path

![Any of ten Crab nodes can receive a request. In the example, Node 2 reads the route and metadata partitions and Cellar forwards the repository request to Node 7, the Repository Cell owner. Node 7 checks access, executes the operation, and returns the response through Node 2. The lower panels show pull request and organization project workflows.](../../../diagram/crab-server/catalog-cellar-request-path.svg)

**Proposed fleet routing.** Every Crab node can accept public requests. Cellar's
lease for `Repository(UUID)` selects the Crab node that executes that
repository's reads and writes. Catalog route and metadata partitions have their
own Cellar owners. The catalog stores the repository's identity, placement, and
grants. Cellar resolves live node ownership from the repository UUID.

1. **Accept and resolve.** The ingress node authenticates the client and
   checks the public protocol boundary. For a named route it reads the route
   partition by normalized `owner/name`, then the metadata partition by UUID.
   The resolved request carries the stable UUID and the relevant name and
   ownership versions. Browser mutations retain their expected repository UUID.
   [HTTP admission](../src/server/http/boundary.rs), [Repository Cell address](../src/cells/address.rs)
2. **Dispatch to the current owner.** Cellar routes the UUID-addressed request
   to the leased `Repository` owner. The ingress node takes the local path
   when it owns the Cell or forwards over private mTLS to the owner node. The
   private dispatch binds the authenticated principal and operation to the
   target UUID. The owner checks that binding, its live Cell authority, and
   current credential and access policy before executing. A forwarded request
   enters the owner handler directly, so it cannot loop through public
   routing. [Grant composition](../src/app.rs), [Pinned Cellar dispatch](https://github.com/crabbuild/cellar/blob/db71523cbd22ad5c71d09dce97029b07d90abcef/crates/cellar/runtime/cells/dispatch.rs)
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
stream and let the client restart or use its protocol's resume path. A closed
peer stream leaves any mutation outcome uncertain. Qualify the owner fence at
the Git publication boundary as well as the Cell dispatch boundary. The
publication path must prevent a displaced owner from committing a new ref
update across takeover. Keep Git's ref leases and publication proofs in force.
[Cell failover](#when-the-owner-dies-during-an-issue-write),
[Git publication leases](../src/git/receive/publish.rs), [Pinned streamed dispatch behavior](https://github.com/crabbuild/cellar/blob/db71523cbd22ad5c71d09dce97029b07d90abcef/crates/cellar/node/mod.rs#L1550-L1570)

**Serving path.** Crab resolves the name against a materialized Cellar catalog
snapshot. A native query confirms the active Repository Cell owner and epoch.
Named browser and API routes, UUID-addressed discussion attachment downloads,
smart Git and LFS, and S3 object requests dispatch locally on that owner or relay
over private mTLS. The receiving node rechecks the UUID, owner proof, original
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

**Git publication and recovery.** A smart Git push, browser or API-generated
ref update, or mirror ref sync stages an immutable capsule under the existing ref
leases. The publisher creates recovery pins in both GC domains, then asks the
Repository Cell to authorize that exact capsule under its captured owner epoch.
The decision binds the repository UUID, placement, and ref bases. Symbolic HEAD
retargeting uses the same decision with the expected HEAD, destination branch,
and destination OID. After Cellar acknowledges the decision, the provider can
materialize the stored result. An uncertain provider reply keeps the prepared
heads available for recovery.

The active owner scans recovery pins. The next admitted writer also recovers
pending work before proceeding. Recovery keeps the plan and ref leases while
it checks existing commitment and repairs the transaction or receipt. The
Repository Cell records materialization before the publisher releases the
pins. A delayed provider CAS can apply an already-decided transaction or lose
to its recovery. Displaced epochs cannot decide a new transaction. GC waits
while an unresolved decision can still depend on staged bytes.

Direct bucket writers can still change visibility outside the Repository Cell
decision. Deployment qualification must enforce the managed writer boundary,
and exercise the provider's conditional writes and recovery pin listing.
[Coordinated publication](../../crab-write/src/capsule_protocol.rs),
[Ref leases and GC fences](../../crab-remote/src/publication.rs)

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
current public presentation through Directory. An issue's type assignment lives
in its Repository Cell and refers to a definition owned by the Organization Cell.
The API resolves those definitions for presentation. [Issue models](../src/cells/repository/models.rs),
[Assignment storage](../src/cells/repository/assignments/mod.rs), [Issue-type assignment](../src/cells/repository/issues/issue_type.rs),
[Organization issue types](../src/cells/organization/issue_types.rs), [Issue rendering](../src/api/issues/mod.rs)

## Inside a Repository Cell

![The issue and pull records, their child data, typed documents, planning, receipts, and search indexes share a Repository Cell transaction.](../../../diagram/crab-server/cellar-issue-model.svg)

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
  [Collaboration storage](../src/cells/repository/collaboration/mod.rs), [Transaction wrapper](../src/cells/application.rs)
- **PRs, checks, and releases.** PR rows keep base/head ref names and Git object
  IDs, and the Cell owns their reviews and threads. Checks and statuses attach
  to commit object IDs. Release and attachment records track metadata and
  publication state in Cellar. Asset bytes live in repository object storage.
  A merge publishes Git through Crab's Git path. [Core schema](../src/cells/schema.sql),
  [PR merge orchestration](../src/api/pulls/merge/mod.rs), [Release assets](../src/api/releases/mod.rs),
  [Discussion attachments](../src/api/discussion_attachments/mod.rs)
- **Ref policy.** The Repository Cell stores branch protection settings and
  repository rulesets. The server evaluates them with inherited Organization
  rulesets and uses catalog-configured classic protection when the Cell has no
  stored classic settings. Git publication applies the resulting policy.
  [Ref policy composition](../src/repository/settings.rs)
- **Derived reads.** Issue and PR lists use the discussion index, including
  SQLite FTS5. Successful domain changes flush dirty discussion entries in the
  same transaction. Git browsing uses a separate projection of a verified Git
  snapshot. Git publishing can finish before that projection is ready, and
  affected browse reads return `202` with retry guidance. [Search dispatcher](../src/cells/repository/dispatch.rs),
  [Search schema](../src/cells/repository/search/index/schema.sql), [Git browse projection](browser.md#browse-indexing)

## Follow an issue write and read

![Issue creation sends a typed command to the Repository Cell owner, waits for durability, then reads the committed detail and enriches the HTTP response.](../../../diagram/crab-server/cellar-create-issue.svg)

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
   write while the outer transaction records its outcome. [Application dispatch](../src/cells/application.rs),
   [Issue writer](../src/cells/repository/issues/mod.rs), [Index flush](../src/cells/repository/dispatch.rs)
3. The Cellar output gate checks ownership and waits for the required durability
   proof before releasing the reply. In `object` mode the proof is bucket
   publication. In `fleet` mode eligible follower fsyncs can satisfy the gate,
   with bucket proof also available. Application revisions are Crab read
   watermarks. Cellar durability positions are internal storage proofs.
   [Durability modes](../src/config/mod.rs),
   [Pinned SDK fleet contract](https://github.com/crabbuild/cellar/blob/db71523cbd22ad5c71d09dce97029b07d90abcef/crates/cellar/node/embedded.rs#L254-L267),
   [Pinned SDK output gate](https://github.com/crabbuild/cellar/blob/db71523cbd22ad5c71d09dce97029b07d90abcef/crates/cellar/actor/mod.rs#L1596-L1609)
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
[Transport replay](../src/cells/application.rs), [Issue submission handling](../src/cells/repository/issues/mod.rs)

### When the owner dies during an issue write

![An issue create loses its reply when Node A dies. A surviving node recovers the old owner's log if needed, claims a new epoch, and restores the Cell. It returns the existing issue if the submission survived, or creates one if the transaction is absent.](../../../diagram/crab-server/cellar-issue-write-failover.svg)

1. **The outcome becomes uncertain.** Node A owns the Repository Cell. It can
   die before the transaction reaches recoverable storage, or after the issue,
   submission reservation, and native receipt are recoverable but the reply is
   lost. Cellar holds the reply behind its output gate. A timeout or disconnect
   leaves the caller with an uncertain outcome. [Cell transaction](../src/cells/application.rs),
   [Pinned SDK output gate](https://github.com/crabbuild/cellar/blob/db71523cbd22ad5c71d09dce97029b07d90abcef/crates/cellar/actor/mod.rs#L1596-L1609)
2. **A surviving node takes over.** When routing observes A's expired node
   lease, Cellar first recovers A's fleet log if needed. A surviving node wins
   ownership through a conditional write against the observed ownership record
   and advances the writer epoch. Lease expiry ends A's authority. The winner
   restores the same Cell from the recovered LTX chain before serving the
   command. Recovery can outlast a request deadline, leaving an early retry
   pending.
   [Pinned lease fencing](https://github.com/crabbuild/cellar/blob/db71523cbd22ad5c71d09dce97029b07d90abcef/crates/cellar-logic/lib.rs#L3276-L3301),
   [Pinned takeover decision](https://github.com/crabbuild/cellar/blob/db71523cbd22ad5c71d09dce97029b07d90abcef/crates/cellar-logic/lib.rs#L4826-L4935),
   [Pinned LTX activation](https://github.com/crabbuild/cellar/blob/db71523cbd22ad5c71d09dce97029b07d90abcef/crates/cellar/durability/replication/backend.rs#L2476-L2494)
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

![Two Repository Cells transfer an issue through capture, private staging, source retirement, destination publication, and replayable acknowledgement.](../../../diagram/crab-server/cellar-issue-transfer.svg)

For example, `Repository A / issue #42` can become `Repository B / issue #17`.
The source move record binds the two addresses. The original link resolves the
published destination through Crab's current access checks. The staged copy is
private until publication, so a gap can exist between source retirement and
destination visibility. [Transfer lifecycle](../CELLAR.md#cross-repository-issue-transfer),
[Redirect handling](../src/api/issues/transferred.rs)

## Verification references

- [Native Cell tests](../src/cells/native_tests.rs) exercise lost replies,
  identical and conflicting replays, and recovery after restart.
- [HTTP issue tests](../src/api/issues/tests.rs) exercise CRUD, concurrent
  submission, access control, and coherence across detail, search, and activity.
- [Transfer reaction test](../src/api/issues/move_issue/reactions_tests.rs)
  checks paged reactions and per-viewer memberships across a move.
- [Runtime verification and release gates](../CELLAR.md#verification) tracks
  qualification for the embedded version. [Node lifecycle](../../../diagram/crab-server/cellar-lifecycle.svg)
  shows startup, drain, Preserve, and Handoff.
