# Native Cellar runtime

`crab-server` embeds the published [`cellar-main = 0.1.2`](https://github.com/crabbuild/cellar/releases/tag/v0.1.2)
SDK, imported as `cellar`. Product HTTP authorization, Git publication,
repository policy, and the catalog remain Crab responsibilities. The workspace
matches Cellar's exact `rusqlite = 0.40.2` dependency, disables its default
features, and retains bundled SQLite, statement caching and checked unsigned
integer conversions. Cache inspection propagates progress-handler setup errors.

The linked libsqlite3-sys 0.38.2 bundles SQLite 3.53.2, which includes the upstream
[WAL-reset fix](https://www.sqlite.org/wal.html#walreset) for concurrent
write/checkpoint connections. This removes the old SQLite dependency blocker;
provider, fault, resource and cross-platform qualification gates remain. The
upgrade uses published crates without dependency patches or vendored changes.
Cellar 0.1.2 serializes reload capture with checkpoint work so reload retains
only the database position already uploaded to object storage.
Update and drain all peers together; mixed Cellar runtime versions and rollback
against state written by 0.1.2 are not qualified.

## Account security event persistence

Private Directory preparation installs the independent security-audit module;
ordinary reads/appends never install schema. Permanent event IDs and canonical
body digests deduplicate append independently of expiring transport receipts.
Sequence allocation and event/receipt persistence share the native transaction.
The envelope identifies account, identity-session, session, personal-token or
S3-key, Flow, SCIM User or repository deploy-token authority; delta revisions belong to that source, independently of
recording order. Exports bind filters and a captured recorded-sequence bound.
AccountV3, MarkerV2 and per-credential primary CASes retain bounded deltas until
exact event-ID/digest/nonzero-sequence acknowledgement is conditionally cleared.
SCIM Snapshot format2 similarly owns one pending desired-deletion delta per User;
its metadata-only ACK leaves provisioning/resource counters and work unchanged.
Every undeleted User reserves the future deletion bytes/version, including inactive
Users. Explicit stopped-writer `provisioning prepare` converts format1 preserving
all captured consent/work/evidence with empty audit slots; no serving fallback or
historical event is synthesized. Same-UUID recreation waits for exact prior ACK.
Reserved negative capacity lets account/session/credential fences commit without
a live Directory. PAT/S3 primaries own lifecycle; their generation-bound50-entry
indexes own only reservations/discovery, and terminal primaries remain permanent.

After stopping old writers and backing up the whole root plus external keys,
run `cells prepare-security-audit`, `accounts prepare-security-audit`, then
`accounts prepare-credentials` for durable PAT/S3 features. Bounded preparation
alone decodes legacy records, preserves authority and creates no historical
events. Credential preparation pins the persistent state key and stops on
ambiguous unindexed material or valid inventory overflow. Serving has no legacy
fallback. These owners cover account operator/managed changes, session/Git
issuance and fences, verified provider logout and PAT/S3 issue/revoke. Fresh
PAT/S3 provider/process/restore qualification remains open; this is not an
enterprise or disaster-recovery readiness claim.

Repository deploy-token ledger format2 owns its issue/revoke outbox in the same
native transaction. Its64 outbox-plus-grant slots, source-revision headroom and
128KiB serialized reservation protect every retained grant's future revoke.
Native event-ID/digest acknowledgement changes delivery only. Explicit private
`cells prepare-deploy-audit --repository UUID` preserves old ledger authority
without historical events; ordinary reads/mutations require the prepared format.
The server's shared audit coordinator reserves one of16 source visits for native
repository delivery, includes catalog-deleted/personal-fork tombstones, and runs
with authentication disabled. Physical Cell purge and fleet sweep latency remain
unqualified; restore-window expiry alone does not authorize source deletion.

## Native domain liveness

Private `/healthz` uses captured Cellar `HostServices::is_closed`, shared with the
native metrics owner. It performs no storage/readiness probes. Admission closure
can be temporary and does not establish domain failure. An unexpected closed
domain or generic error cancellation is unhealthy; accepted Preserve/Handoff
requests remain live only while the actual domain stays open. Signal-registration
errors propagate instead of claiming a graceful stop.

`healthcheck --liveness` and the chart's exec liveness probe observe this state.
Startup/readiness and termination grace remain unchanged. Public SDK-domain tests
can demonstrate health failure while entered blocking work delays join; this does
not establish exact-candidate held-work, partition/fencing, or a120s recovery bound.
Cellar driver cleanup before domain closure and process runtime drop with entered
blocking work remain outside that domain-only observation.

## Execution and persistence

Production startup opens separate native storage transports for ordinary work
and node heartbeats. Cloning a `Bucket` shares its HTTP pool; it does not isolate
lease renewals from ownership and replica traffic. Both clients bind to the same
provider, region and root, with a distinct heartbeat application tag. This does
not extend the lease TTL or relax fencing when storage is unavailable.

SARIF fingerprint evidence, its latest-report pointer, and its commit index
are written with the check submission in the Repository Cell. Check output
encoding stays compatible and needs no preparation. Upgrade serving peers
together before publishing scans with comparison evidence.

The private single-container profile uses `cells.durability = "object"`, requiring
bucket proof before native mutation acknowledgement. It generates and preserves
its peer CA/key in the named data volume and prepares Directory through the
explicit private command before admitting browser traffic. Its persisted
`storage.region` is shared by repository storage and Cellar, including fresh
`docker exec` administration processes. The managed profiles retain their
explicit identity, preparation and durability configuration.

The compiled application binds `REPOSITORIES` to one native `Repository` Cell
per catalog UUID, `DIRECTORY` to a shared native `Directory` Cell, and
`ORGANIZATIONS` to independent native `Organization` Cells. Directory stores
private qualified account keys and chosen public actor profiles. Organization
stores explicit membership, invitation and team authority. Repository grants
remain in the catalog. Team grants resolve against current Organization membership.
`cells/client.rs` sends bounded typed requests through native ingress and checks
the operation's class and read receipt's target before routing. Its private
admission interface keeps the SDK execution graph outside handler thread-safety
proofs. Runtime metrics use a sampled callback at the same composition boundary;
request cancellation, native drain, and metric values retain SDK ownership.
`cells/application.rs` shares transaction, replay and output handling; each
native class owns its schema and operation dispatch. The bounded envelope
is buffered before owner dispatch so Cellar can safely retry stale routes; it is
not forwarded as a non-replayable upload stream. Successful HTTP output
uses the SDK output gate, including its ownership and durability checks.

Repository assignment format 2 and discussion index format 18 require the explicit
preparation described below. Issue lifecycle metadata also requires explicit
`cells prepare-issue-state` on existing repositories. Pull lifecycle metadata
requires `cells prepare-pull-state`. Other canonical records
retain their formats.
Transport requests and replies use bounded JSON. Mutation receipts store
the payload digest and outcome in the same transaction as application writes.
Rejections roll application writes back in a nested SDK transaction while keeping
their receipt. Identical retries recover the original decision; conflicting
payloads fail. Receipts expire after the request expiry plus a 24-hour retention
window, with bounded pruning on subsequent mutations.

The typed client retries one unavailable mutation response with the identical
serialized request and receipt identity, within the original 30-second deadline.
This recovers an ambiguous peer disconnect during handoff without duplicating
application writes. A second failure remains pending; admission closure and
terminal request errors do not trigger replay. Reads retain Cellar's native
routing policy.

Ordinary typed calls retain a 30-second client budget. Repository recovery
verification uses the SDK's five-minute worker budget: replica restore is a
sequence of individually bounded storage operations whose total scales with its
history. The stateless worker waits for that namespace fetch, so it retains the
SDK default rather than imposing the ordinary request budget on cold recovery.
Operation/lease budgets remain SDK-enforced. Durability proof uses the same
30-second budget as ordinary typed calls: a restored database's first mutation
can capture a complete image, so the SDK's shorter ten-second default could
retire a healthy Cell while Crab was still awaiting its reply. A client timeout
still leaves a mutation unconfirmed; only the native proof permits an applied
acknowledgement.

Cellar handoff has a 90-second total budget within the server's 110-second
shutdown deadline. Its 25-second no-progress limit remains unchanged. The SDK's
40-second total default cut a progressing ten-repository drain while its last
large snapshot was still being published.

A successful process exit requires completed ingress, application, Cell, log,
and local-durability phases with no pending work or elapsed deadline. Repository
initialization uses the same proof before publishing readiness or deleting its
temporary local evidence. A clean-reload certificate remains optional: a complete
stop without it uses normal recovery, and explicit handoff never prepares one.

Paged replicas use foreground faulting with background prefetch disabled through
the SDK's supported `hydrate_bytes_per_second = 0` policy. A native shutdown
capture proved `Hydrator::step` dereferenced a null `sqlite3_vfs_find` result after
the registration was removed. Stored-state preparation cannot repair that live
lifetime race. Foreground VFS reads retain their own reader/hydration references;
paged handoff keeps the complete L0 chain and epoch GC pins that chain while the
fill is disabled. The 0.1.2 hydrator still looks up the VFS inside its page loop.
Re-enable background hydration only after an SDK lifetime fix is released and
the ten-repository process qualification passes with it.

Replication uses 32 MiB multipart parts. The pinned LTX client uploads parts
serially; its default 5 MiB parts made a roughly 190 MB restored snapshot require
37 separate part requests. Larger parts bound that request overhead without
changing the durability acknowledgement rule or introducing an environment knob.

Git browse projection format 2 stores commit summaries, attribution nodes and
edges under their immutable source epoch. Collection keeps the current source,
the two most recently verified snapshots, and active builds. It seals a retired
epoch before draining at most 256 rows per native command, children before nodes.
The epoch remains a durable cleanup checkpoint until empty. Returning to a source
whose earlier epoch is collecting creates a new epoch; partially reclaimed data
cannot become ready again. Collection does not traverse the complete attribution
graph, and reconciliation of an unchanged, fully collected source is read-only.

Update all peers, then explicitly prepare each existing repository:

```sh
crab-server --config server.toml cells prepare-projection-state --owner OWNER --name NAME
```

Private `GET /internal/repositories/{owner}/{name}/projection-state` exposes
outdated/migrating/ready preparation. POST advances the matching version, one
batch of at most 256 full primary keys per transaction. A table is dropped only
after its final batch leaves it empty; populated-table DROP would perform an
unbounded implicit DELETE. Table progress and the independent frame revision
survive process loss. This explicit rebuild discards the previous Git
browse projection and lets ordinary background ingestion repopulate it from
authenticated object storage. Git objects/refs, projects, issues, submissions and
history are not migrated or removed. Ordinary requests never install this schema.
Preparation may resume after process loss; it does not qualify a mixed-version
fleet. Until preparation/rebuilding completes, derived browse consumers may
report preparation/indexing required. Per-Cell management diagnostics include
both project and projection preparation state.

Startup verification, private management, runtime supervision and shutdown
signals share the server lifecycle loop. Public serving and background
projection/integrity work start only after all repository Cells are verified;
readiness remains closed during verification. An interrupted verification call
is dropped before draining ingress. Structured `cell_verification` logs identify
the repository UUID, progress, elapsed time, revision and failure. Private
`/internal/repositories/{owner}/{name}/cell` also reports project preparation state
and returns a targeted diagnostic when verification fails.

Native target addresses distinguish Repository and Organization UUIDs from Directory. This
changes the private peer application envelope: upgrade the fleet together;
mixed-version operation is not supported or qualified. The compiled script name
and existing Repository class/namespace are unchanged because Cellar uses these
names in durable identities. Update and drain all application peers together for the changed repository DTOs;
old private RPC envelopes are not supported after cutover. Public submission
reservations continue to read the current canonical records. Native transport
receipts retain their original bytes and normal expiry; they are not rewritten
or interpreted through a compatibility decoder.

Directory format 2 separates `accounts` from optional `profiles`. Canonical
bootstrap DDL lives in `cells/directory/identity.sql`, `schema.sql`,
`accounts/schema.sql` and `profiles/schema.sql`. Run
`cells initialize-directory` through the running server's private mTLS listener
before exposing profiles or author-enriched issue/PR responses. Repeating initialization
verifies the current schema; reads and writes never install tables. Format 1
requires `cells migrate-directory`: bounded native transactions preserve actor
UUIDs, profile versions/data, enrollment reservations and receipts. Progress is
durable across restart, and invalid source records roll back the whole current
batch, including schema preparation. Only the explicit migration reads retired
tables; other operations fail closed until format 2 is ready. Private native
423 signals preparation required and becomes public 503 `schema_upgrade_required`.
The typed `DirectoryState` is shared with the CLI; `cells directory-status` reports
outdated/migrating/ready state. Peers must update together. Missing
preparation returns a visible 503 `directory_unavailable` from profile APIs and
author-enriched discussion responses. Global readiness still verifies repositories; it does
not certify Directory readiness. This directory
adds no organization, team, project or repository grant authority.

Current repository grants still belong to the catalog. HTTP admission resolves
those grants before repository access, checks the configured issuer and stable
repository UUID, and never derives authority from the routing snapshot. Git
publication and LFS upload refresh catalog grants at their late authorization
checkpoints while reusing the admitted credential. Fresh requests check the active
Git child and identity marker; acknowledged local Git revocation invalidates
retained principals. This does not guarantee atomic cross-replica fencing,
cancellation of already-admitted work, or completion of an uncertain/cancelled
revocation. Static session format 2, identity marker format 2 and Git-token format 3
require coordinated writer shutdown and explicit source preparation; serving does
not read retired formats. Follow [account security audit preparation](README.md#account-security-audit-preparation).
Catalog repository grants retain their existing authority boundary.

`cells register-accounts --identities-file` creates stable IDs for explicit
qualified private accounts without requiring or inventing a public profile.
Enrollment reuses those IDs. Account registration grants no repository or other
permissions. This is an identity foundation for assignment/participant/owner
models; existing assignments convert through the explicit repository preparation
described below. It is not a native grant cutover.

## Organization authority

Organization schema 3 lives in `cells/organization/schema.sql`. Run the private
mTLS bootstrap to initialize a fresh Directory and organization:

```sh
crab-server --config server.toml cells bootstrap-organization \
  --organization 01900000-0000-7000-8000-000000000001 \
  --input-file organization.json
```

The JSON supplies `owner: {issuer, subject}`, `name` and optional `description`.
Use a new organization UUID and the owner's exact provider-qualified account.
Metadata is validated before account registration or schema creation. Bootstrap
registers that stable account without enrolling a public profile. Retry with
the same inputs and UUID after interruption. An outdated Directory requires an
explicit `cells migrate-directory` before bootstrap can register accounts.
Different bootstrap intent conflicts. Once the Directory is initialized,
signed-in accounts with a public profile can also create organizations from the
browser. That path runs the same Bootstrap with the caller as first owner and
never initializes the Directory.
Neither a catalog owner string nor a public handle creates authority. Upgrade
all peers before bootstrapping this new class; existing Repository/Directory
schemas and identities do not change, and no rebuild is required.
Schema 3 requires a fresh Organization Cell UUID. Team rows store their optional
parent directly. Development Organization Cells from earlier schemas are
unavailable through schema 3 peers.

The returned `/-/organizations/{uuid}` page has People, Teams, Invitations and profile
settings. Public APIs accept account sessions or local operator identity, never
repository Git tokens. HTTP resolves the qualified account to its stable UUID;
native content reads and authority writes check current membership in their own
transaction before receipt replay. Team commands separately permit recovery of
actor-bound terminal decisions after revocation; they return only an
already-known target UUID or rejection code. Privileged content and
grants cannot pass that exception.
A trusted catalog worker can settle a prepared membership edit from its exact
durable receipt after the edit has revoked the original owner's authority.
The normal member command still checks current owner authority before replay.
Member and invitation pages seek indexed UUIDs with limits 1–50 and
organization/revision-bound cursors. Public profile enrichment is bounded and
followed by a current organization permission check.

Owners edit/remove active memberships; the final owner cannot be removed or
demoted. Removed memberships retain their versions. Public membership enrollment
currently requires accepting a versioned invitation. The authenticated recipient
alone can accept/decline; cancellation or offer edits invalidate old decisions.
Pending offers expire at seven days. Edits preserve the original sender and
deadline. An explicit retry after expiry or cancellation records the owner
sending the new offer. Removing or converting a member cancels their pending
offers and advances their versions in the membership transaction. A role change
while the sender remains a member leaves their pending offers active.
Acceptance commits its offer state, membership version and audit event atomically.
An exact acceptance reply can be recovered while the recipient remains a member.
Reads do not mutate expired offers. Closed offers cannot regrant access after
removal or disclose current organization metadata to a former member. Their
recipient can still inspect the historical invitation status. Immutable activity entries share the command's SQL/KV transaction;
no-ops and rejected operations append nothing.

The catalog persists direct grant revocation and its membership departure
record in one CAS. A restore invitation acceptance records a consent request
before the native write. Recovery checks the exact accepted invitation before
restoring archived direct grants and consuming the record. A canceled or
edited offer clears the pending request while keeping the archived grants
eligible for another invitation.
Complete any in-flight collaborator conversions before deploying the new
catalog journal format.

Invitations target registered accounts. Before bootstrap or an invitation can
commit, the Directory records a candidate edge from the account to the
organization. Discovery and delivery recheck live membership or an unexpired
offer in the Organization Cell. Candidate edges grant no access. This feature
starts with fresh organization state, including organizations with no
repositories. The email worker reconciles committed pending offers and binds
delivery to the exact version and the verified recipient's opt-in.
Organization deletion and cross-authority repository/project fencing remain
separate work.

### Organization teams

`cells/organization/teams/` owns team metadata, visibility, direct member/maintainer
edges, hierarchy, organization membership incarnations and permanent submission
outcomes. Fresh private organization bootstrap installs this feature atomically.
An unprepared Cell on the current organization schema can be explicitly prepared
through mTLS:

```sh
crab-server --config server.toml cells prepare-organization-teams \
  --organization ORGANIZATION_UUID --actor CURRENT_OWNER_ACTOR_UUID
```

Preparation installs the feature relations and indexes membership incarnations
in frames of eight. Progress is versioned, restartable and transactionally rolled
back on failure. Existing membership versions, organization metadata and old
receipts are preserved. Serving never installs upgrade DDL. Fresh organization
member changes and invitation acceptance fail closed until team preparation completes.
Membership-source preparation below additionally gates all new membership,
invitation and team effects; organization/member metadata reads remain available.

All current organization members see visible (`closed`) teams. Secret teams are
visible only to their current direct members and organization owners. Owners and
current team maintainers edit metadata and direct memberships or delete a leaf
team. Only organization owners can delete a subtree. Members may create teams
by default; owners can restrict creation
to owners. Creation makes its actor a maintainer. Leaving/rejoining the organization
advances a membership incarnation; old team edges cannot become grants again.
Role changes retain the same incarnation. Team deletion preserves tombstones and
submissions; name reuse creates a new UUID without inherited membership.

Public `/api/organizations/{id}/teams` reads searchable, bounded native pages.
`/{team}` reads a team, `/{team}/members` its current roster,
`/{team}/candidates` the paginated current organization roster for managers, and
`/{team}/members/{actor}` a manager's versioned membership read. `/policy` is
owner-only. Cursors bind organization, revision, query/collection and team;
team-list cursors contain a UUID rather than a potentially private team name.
Directory enrichment rechecks current team access and the same native revision
before exposing associations. Candidate pages currently have pagination, without
username autocomplete.

POST `/teams/commands` accepts `{request_id, command}` with tagged commands for
team metadata, membership, hierarchy, review routing, and policy. POST `/teams/cancel`
accepts the identical body. The native transaction serializes execution and
cancellation against one permanent actor/digest ledger. Cancellation recovers an
applied write or durably fences an unapplied one; a late original cannot execute.
Terminal domain rejections are permanent too: freeing a name or enrolling a
candidate cannot make a delayed rejected request execute. Their guards run before
any domain write; the terminal decision commits without changing team data or
audit. Only matching minimal terminal decisions recover after revocation. A current or
historical organization member may fence their own fresh submission; outsiders
cannot allocate cancellation records. Changed payloads/accounts conflict.

Browser submission ownership stays above route and organization loading, bound
to the original account, organization, UUID and payload. Unproven denials and lost
responses retain that intent; only a validated acknowledgement or canonical
rejection releases it. Reload/closing warns while an intent is uncertain. A
conflicted settings draft survives refresh until saved metadata is reviewed.
The UI uses shadcn components and existing Geist/Vercel tokens.

Repository administrators and organization owners can bind explicit aliases
for closed teams. The private Organization mention read checks sender access,
team visibility, and current membership epochs.

Repository team grants are catalog-owned alongside the organization binding.
The native owner read checks live team UUIDs and current organization membership
epochs. This lets HTTP replicas query one authority for current membership even
when the team's owner is on another node. The read performs no schema changes.
Visible parent teams extend repository grants to current descendant members.
Direct team membership governs administration and approval of proposed moves.
Team-backed review requests use the current grants and membership epochs.
Atomic ordering between team removals and repository publication remains
separate work.

### Membership source preparation

The development source owner is `cells/organization/membership/`. It records manual
membership at the current incarnation, managed group generations, and explicit
human removal holds. Projection decisions cover at most 50 actors from bounded
source and raw-roster pages; a provider roster contains at most 1,000 accounts.
Permanent receipts bind the captured input and entire frozen decision. Managed
retirement removes organization membership only after its last effective source
ends; manual members and owners survive. Explicit human removal holds block
automatic re-enrollment, including through a new group generation. Eligible
re-enrollment creates a fresh incarnation without restoring archived grants,
forks or old team edges.

Fresh bootstrap prepares sources. Existing schema-3 organizations keep their UUID
and require explicit preparation after team preparation. Stop old writers and
coordinate all peers; native preparation alone does not prepare the issuer's old
SCIM pending intents or authorize a managed-enrollment rollout.

```sh
crab-server --config server.toml cells organization-membership-status \
  --organization ORGANIZATION_UUID --actor CURRENT_OWNER_ACTOR_UUID
crab-server --config server.toml cells prepare-organization-membership \
  --organization ORGANIZATION_UUID --actor CURRENT_OWNER_ACTOR_UUID
```

The private mTLS `GET /internal/organizations/{id}/membership?actor=OWNER_UUID`
returns `{native, admitted}`. `native.state` is `missing`, `building` or `ready`.
The corresponding POST takes `{actor, step:{action:"begin"}}` or
`{actor, step:{action:"step", version}}`. The CLI resumes versioned frames of eight.
Backfill preserves active manual incarnations, inactive human removal versions,
and old sync-only bindings, including terminal history for deleted bound teams.
Serving never installs these relations implicitly.

`server/organization_membership/` holds the organization policy lease through
readiness, exact pending recovery and new work. Preparation alone may backfill
beside an existing frozen human departure/rejoin. Its last frame keeps that lease
through native Ready, canonical human recovery and catalog Finish. `admitted:true`
requires both native Ready and no pending journal; Ready alone is not success.

`catalog/membership_changes/` atomically checkpoints each managed decision with
only its actual active-to-inactive direct-grant and personal-fork edits. Native
Finalize is the membership authority commit; prepared, unacknowledged work can
retain old read access. After Finalize, current membership/epoch checks deny
membership-derived access even if Finish stalls. Exact completed replay returns native progress without
editing newer grants or producing another audit. Provisioning access events and
fork tombstones retain a typed source, never a fabricated human or operator.

The canonical issuer state is `auth/scim/issuer/`: one strict snapshot contains
users, groups, immutable captured work, negative demands and fair scheduler
cursors. Group desired ETags remain distinct from applied projection revisions.
Account deactivation fences credentials before slow target reconciliation; user
completion waits for every captured target's native/catalog terminal proof.
The worker uses stored evidence without provider reads, but process startup still
awaits OIDC discovery. Offline-IdP restart availability remains an operations gap.

Stop old peers before `crab-server --config server.toml provisioning prepare`.
The private mTLS `/internal/provisioning` path alone decodes old issuer documents,
retains immutable original-byte references, and advances bounded preparation.
Unprovable old consent remains manual review; explicit exact-digest sealing records
no execution. Serving never fills missing original owner stamps from current state.

Member-role, Team and invitation-acceptance edits use the same catalog journal
before native authority changes and Finish afterward. Permanent native request
receipts (or the exact versioned invitation) recover lost responses; a transport
receipt's expiry is not recovery authority. Deciding an expired pending invitation
closes its stored version as cancelled and records one system expiry event before
Finish; a clock rollback cannot reopen the original acceptance. Captured catalog versions prevent an
older source Prepare from committing across these authority edits.

The 72 affected native/HTTP checks and isolated RustFS Auth/Catalog/issuer
component check passed. Production-process, Kubernetes and IdP-outage
qualification remain open; startup still depends on OIDC discovery.

## Browser file command persistence

`cells/repository/file_commands/` retains compact permanent reservations in the
existing native KV owner. Operations487–489 provide explicit readiness/preparation,
reserve/read and one-way intended-ref freezing; discussion-index preparation is
independent. Canonical input digests bind qualified actors and catalog-relative
placement, with first sanitized Git author/time. Metadata stays below128KiB;
content bytes never enter Cell envelopes. No application Applied flag exists:
`v2/plans` intent/terminal records and committed transaction markers remain the
only publication proof, retained through the existing repository-GC boundary.
An attempted plan with absent/unreadable commitment stays uncertain, not rejected.
New Cells initialize ready; existing Cells require stopped-writer private
`cells prepare-file-commands`, full-root/external backups and coordinated UI refresh.
Source tests are authored; runtime/GC/browser qualification remains open.

## Repository collaboration

Discussion writes store newly added mentions, review requests, and assignments
in a durable Repository outbox alongside the source activity. Assignments use
stable Directory actor IDs from the committed change. The server drains each
bounded page after commit, applies current repository grants, and pages current
closed-team members for team mentions.
Deduplicated delivery writes to private, bounded Directory inboxes before
acknowledging the Repository event. Separate bounded retention protects
explicit grants from being displaced by pending SSO group notices. The
Directory retains 100 conversations per collection. It folds existing event
rows per repository and typed subject, selecting the latest contribution and
strongest reason before applying pagination. A replay of the current activity
preserves read state across both collections. Single and bulk triage share one
Directory mutation. It compares every selected activity and rolls back the
whole batch on a stale row. Bulk retries use an account-scoped native receipt
with the exact submission payload. Saved and Done
records use per-account documents keyed by conversation plus activity-order
indexes for each view. The indexes, recent read flags, and triage document
update in the same native transaction. Completed rows stay out of the recent inbox. The
Done view covers 90 days. A bounded Directory sweep removes expired completion
indexes. Unsaved completions and their recent copies are replaced by a compact
activity cutoff that suppresses delayed delivery in either access channel.
Saved rows retain their filing state beyond recent retention. A newer
delivery reopens it while preserving any bookmark. The inbox walks private
archive pages and emits cursors from visible rows after account, grant, and mute
checks. These native document records require no SQL preparation. Drain and
upgrade peers together for the notification query and mutation contract.

When email is enabled, Directory creates the email job in the inbox
delivery transaction. Changes to the same activity or its access channel do
not create more jobs. Each job retains the account's opt-in version. A
changed sign-in address, opt-out, or revocation suppresses pending delivery.
The worker claims a durable 60-second lease and checks current account and
repository authority before sending. An interrupted worker can retry using
the same provider idempotency key for the recipient and activity. Claims,
retry times, and terminal receipts are native documents. They expire within
23 hours of the activity, inside Resend's
[24-hour idempotency window](https://resend.com/docs/dashboard/emails/idempotency-keys).

Repository watch preferences are private native documents keyed by a digest
of the actor's issuer and subject. A sparse index tracks actors watching
issues or pull requests. Each
category has its own activation activity number so a new watch skips activity
already committed and a category that stays enabled keeps its place.
The watched-repositories view reads those same documents in bounded windows
of the authorized catalog and refreshes access before returning results.
Its continuation names a repository in the rechecked window. Owner-wide
unwatch reuses the same versioned setter per selected Repository Cell. Each
repository reports its own outcome and a retry preserves later watch settings.
Release watching uses a separate sparse index and a publication sequence.
Finalizing Git-backed release publication records that sequence and enqueues
the notification in the same Repository transaction. The worker checks the
current published generation, skips the publisher, and uses the same paged
Directory delivery and access rules as discussion watches. A withdrawn,
deleted, or superseded publication ends its pending delivery. Inbox reads
resolve live published titles and bind the release number in the link.
Watch delivery scans at most 32 index keys per event per sweep and commits
the exclusive cursor after Directory accepts the page. Replayed
acknowledgements cannot move the cursor backwards. Delivery checks current
roster and mute state. Inbox reads check current account, repository grant,
and mute state before revealing existing notices. Issue and pull request
overrides use typed subject addresses. The subscriptions view walks canonical
issue and pull request keys and probes the account's current thread preference
in the same Repository transaction. Each native read examines at most 32
discussions. New follows store the activation reason and time alongside the
preference and update a private chronological index in the same transaction.
Automatic follows use the committed activity time. Changes between active
follow modes preserve the origin, and ending a follow removes its index row.
Existing follows keep their unknown origin and require no index preparation.
Bulk unsubscribe
groups changes by Repository Cell, runs each captured version through the
canonical setter, and leaves earlier inbox activity in place. The watcher
read merges bounded pages
from the repository and subject indexes, applies the private override to the
committed event, and emits each eligible actor once. The discussion sidebar
updates future activity delivery. Inbox unsubscribe verifies the observed
Directory activity and commits the preference and dismissal together in the
Repository Cell. The inbox and its unread badge evaluate both from that owner.
Saved and Done retain their own filing state. The Directory carries the most
recent mention or review request separately from the strongest display reason
so late ordinary delivery cannot reopen a dismissal. Replaying a dismissal
preserves later follows. A participating actor follows
the discussion in the same transaction that appends the activity. This
increments the private preference version and uses the exact activity
sequence as the cutoff. The outbox resolves qualified watchers to Directory
accounts after checking repository access. Direct activity uses the same
repository mute rules.

A new mention or assignment stores an enrollment source with the committed
activity and indexes the pending source under its typed discussion. Workers
deliver the direct notice and apply the follow before acknowledging the
source. Later watch pages wait for earlier sources on their own discussion.
A reserved share of the outbox page lets the source advance even if watch
delivery is waiting. Enrollment uses the existing Directory event identity
for delivery and the source activity number for preference ordering. A newer
manual choice wins and replay keeps the existing Directory read state.

Discussion author enrichment uses the bounded native `LookupActors` read (Directory
operation 6). It resolves qualified private keys into public UUID/handle/name
summaries in one snapshot, with no repository record or schema change. Directory
identity validation counts Unicode scalar values, matching SQLite length bounds
and valid stored repository identities. Handlers recheck durable membership after
the separate Directory read; profiles never act as grants. Counts/cursors keep
their repository snapshot. Prepare Directory before enabling this DTO contract
and update peers together; unsupported operations have no fallback reader.

Reviewer selection also uses Directory account UUIDs. The HTTP member roster
binds them back to current qualified repository members and emits only public
candidates. Native request records remain qualified and retain their existing
keys, versions and replay semantics. HTTP and native mutations now both require
triage/write authority; authorship alone is insufficient. Deploy serving peers
and the bundled UI together. These public DTO and permission changes need no
schema, assignment or discussion-index rebuild. Read access still permits review
submission. Public profile attribution does not grant management authority.
Review HTTP writes now require the inspected `commit_oid`; fresh writes verify
the live head, while retries use the existing native immutable submission
ledger. This adds no native field or schema change. Deploy the API and bundled
UI together; old HTTP payloads have no fallback decoder.

Team requests store stable team UUIDs and latest state in a bounded document per
PR. The reviewer snapshot includes this document at the same version as the
individual requests. The HTTP authority resolves current catalog grants and the
Organization roster. The repository mutation atomically records the request,
activity and qualified inbox deliveries. Both review submission paths pass
current team memberships into the transaction. Submission replay precedes
fulfillment so it cannot clear a later request. Team visibility gates names in
the public response. Deploy peers and the UI together for these operations and
activity kinds. No additional SQL schema preparation is required.

The branch protection codec retains existing settings and provider-only records.
Enabling required code owner reviews writes a new versioned record containing
the code-owner flag per rule. Upgrade serving peers before enabling the flag.
The merge service resolves the exact base policy and compares the pinned refs
again at publication. Team ownership reads check the live team's visibility
and approval membership epochs in one Organization Cell snapshot. The new rule
requires no SQL preparation.

Enabling **Allow deletions** on an exact branch protection rule writes record
format 108. Upgrade serving peers before enabling it. Earlier records keep
deletion blocked for protected branches. The settings mutation leases affected
refs when effective deletion permission changes. No SQL preparation is required.

Fresh ready PR creation and transitions out of draft share the base-comparison
owner resolver. The application passes qualified accounts and stable team UUIDs
to the native command. Requests, activity and deduplicated inbox deliveries
commit with creation or the readiness change. Derived ownership stays outside
the creation intent digest. Replay returns the committed PR before writing
requests. The existing user request record and the team request history retain
manual cancellation across later readiness changes. No preparation is needed.

The Author list menu composes Directory handle completion with native query
navigation. Directory read 8 returns a bounded `items`/`truncated` result, using
21 indexed matches to distinguish exactly 20 from an incomplete result. Update
native peers together for this output change; there is no old-array reader.
Public menu records contain only actor summaries and query destinations. Catalog
grants are rechecked after the Directory read. No canonical schema or derived
index change is required.

`cells/schema.sql` owns canonical repository domain tables;
`cells/repository/search/index/schema.sql` owns the derived discussion index. Initialization
creates it directly, including replay receipts; no historical DDL upgrade chain
or lazy table creation runs during serving. Explicit repository
initialization creates both schemas for an empty cell. Existing native cells
prepare the derived index through the private management command described below. Serving a
catalog-ready repository without that schema fails rather than recreating an
empty collaboration database. The initializer requires object durability, drains
its native node, and waits for its temporary node lease to expire before marking
the catalog ready.

Cellar objects live below `storage.url/.crab/cellar/`. Crab's Azure URL shape is
`az://ACCOUNT/CONTAINER/PREFIX`; the adapter passes the account separately to
Cellar. S3 endpoint precedence follows `crab-storage`. Cellar 0.1.2 requires
path-style S3 for explicit endpoints and virtual-hosted S3 otherwise; contradictory
addressing settings fail configuration. Azure authentication remains subject to
Cellar 0.1.2's supported credential families and public-cloud restrictions.

Label choices read the existing canonical SQL catalog and validate its records;
they do not introduce a second label store or a new index format. Native query
destinations share the parser and global-conjunction rules with milestone and
state navigation. Definitions, assignments, counts and cursors continue to use
the existing native transaction and revision contracts. Prepared format-2
repositories need no additional rebuild for the label menu.

## Cross-repository issue transfer

An issue transfer spans two Repository Cells. The source capture reads the
open issue, active label names, milestone title and due date, issue type,
conversation lock, and bounded pages of original comments and activity. The
capture binds the source UUID, issue number, issue version, repository
revision, and issue type version. A change to the captured discussion stops
the old continuation. The lock retains its stored deadline so a clock change
alone does not change the captured bytes.

The destination stages frames in private SQL, with the progress document
updated in the same Cell transaction. The transfer UUID binds the source and
qualified initiator. Progress carries an ordered digest of the staged frames
bound to their destination. An identical retry returns the latest progress.
Conflicting bytes and out-of-order frames cannot advance the transfer. Staging
allocates no issue number and contributes no rows to the destination's issue
lists, discussion index, or inbox.

The destination reserves a number after all frames are staged, and the
reservation leaves issue lists unchanged. The source rechecks the capture
version and commits its move record with removal of the issue and its search
projections. It arms a durable recovery alarm in the same transaction. The
alarm re-arms before contacting the destination and acknowledges the move only
after the destination's publication crosses the Cell output gate. The
destination publishes the reserved number from that decision and replays the
same result after a lost reply. Issue text, author, dates,
comment numbers, moderation, and the conversation lock are restored in the
target Cell. Labels match by name, and a milestone matches by title and due
date. Historical events with source-local references remain in their source
frames to avoid resolving their numbers in the destination repository.

Reaction frames page through the issue and comment ledgers in key order. They
retain opaque actor membership keys, derive destination counts, and compare
those counts with the source snapshot. Publication keeps a viewer's ability to
remove an existing reaction after the issue moves.

Activity frames include retained issue and comment edits within the frame
byte budget. The destination remaps revisions to the imported activity
numbers and preserves redactions and gaps in edit history. Only retained
text contributes attachment manifests. Publication removes edit text from
staging and keeps the original frame digest for exact replay.

Issue bodies and comments carry manifests for linked published attachments in
the source repository. The receiver reserves the transfer-specific attachment
IDs before the worker writes their bytes. A staged frame advances only with a
trusted storage receipt matching the size-checked copies' SHA-256 digests.
Destination records stay private until publication rewrites Markdown link
destinations and commits them with the issue. Shared attachments reuse the same
destination ID.
Code examples, link titles, and external links retain their original text.

Development branch links store the target repository UUID and full ref in the
issue's Repository Cell. The issue header captures the bounded link list and
its version. Publication installs both with the destination issue, and source
retirement removes the old record. Changing links advances the repository
revision, so an issue transfer cannot retire a stale snapshot of those links.
HTTP readers check current repository grants before returning target identity
or ref data. Existing transfer headers and issues require no new preparation.

Creating a development branch reserves one link slot and a payload-bound
request in the issue's Repository Cell before starting the Git ref update.
The destination uses an absent-ref precondition, the exact starting commit,
and a Git plan ID derived from the source repository and request UUID.
The publication gate rechecks both grants and the reserved request.
The issue may move once that request settles. A proven Git receipt finishes
the link in the same Cell mutation that records the result. An existing branch
at the same commit is insufficient evidence. Recovery checks bounded due
requests. It releases unattempted expired requests under the Git plan lease
and retains attempted requests while the outcome is ambiguous.
Update serving peers and UI together before enabling issue branch creation.

The issue Cell indexes development links by head repository UUID and full ref.
The pull-creation transaction uses that index to replace eligible branches
with normal linked-issue records when the pull request lives in the same Cell.
Earlier links are indexed in bounded, resumable batches before acquiring
the comparison leases. A pending branch creation can remember the first pull
request that opens from it. Its exact Git receipt must be proven before the
branch can promote. Merge publication checks those receipts before capturing
the default-branch closure set, so an unacknowledged branch creation can
still close its issue on time.

For cross-repository promotion, the Organization Cell indexes issue origins
by the exact head repository and ref. Branch writes register candidates before
they become eligible. A bounded background pass indexes earlier links. Pull
creation captures readable candidates under the comparison and organization
leases. The PR write stores those issue origins and observed branch versions
in its own transaction. Delivery saves the link in both directions, then
removes the captured branch from the issue. A newer issue branch revision or
an explicit unlink takes precedence. The background worker and merge
publication retry pending promotions.

Explicit cross-repository issue and pull request links live in the shared
Organization Cell. One transaction updates the versioned relationship and
both bounded indexes. Removing a relationship retains its version so a stale
request cannot recreate it. The issue points to its stable origin from the
transfer header. The reverse view follows committed issue moves and checks
current repository grants before exposing the destination. The owning
organization's policy lease serializes edits with issue retirement and
repository ownership changes.

Default-branch publication captures qualified commit references and eligible
cross-repository PR links with the publishing account's current issue Write
grants. The commit-closure outbox records stable issue origins and observed
state versions under the exact Git plan. Commit-driven closures also record
the source repository and commit. Delivery follows committed issue moves and
uses a native version check before closing the issue. A late retry therefore
preserves a newer close or reopen. Recovery verifies the same Git receipt and
reacquires the owning organization's policy lease before applying the saved
closure. Activity readers need an independent grant on the source repository
to receive the commit link.

Qualified description references enqueue their reverse-index update in the
pull write transaction. The Organization Cell replaces the previous targets
under the pull version and the Repository Cell acknowledges only that
observed version. Maintenance backfills older descriptions in bounded
batches and retries interrupted updates. An issue-side read treats the
reverse index as candidates and verifies each source pull against its live
description and default branch or its exact published reference set.

Repository ownership acceptance and the operator's initial organization
assignment check for incoming issue reservations under the existing policy
lease. Publication clears the reservation in the same transaction that
installs the issue. This keeps a reserved issue from crossing an ownership
change while recovery is pending.

The destination gives staged work a rolling idle deadline. When a prepared
transfer expires, it asks the source to record a cancellation for that exact
reservation. A source that already committed instead reports its publication
decision and retains its recovery obligation. A cancelled transfer releases
the ownership fence, keeps a compact replay decision, and prunes one private
frame at a time. The attachment sweeper removes only destination objects sealed
by that cancellation, after the active-copy grace period.

The issue detail route follows durable move decisions to the current issue.
Each Repository Cell reads the live issue and its move decision in one snapshot.
The route rechecks the original and every traversed repository grant before
disclosing the final published location. The browser retains the comment anchor
from the original URL.

The browser HTTP workflow checks both repository grants and the shared owner.
It reserves and verifies attachment copies before preparing. Preparation
previews publication and its search projections in a rolled-back transaction.
Approval and retirement run under the policy leases used for repository
ownership changes. The source refuses captures with repository-local
relationships that require a different publication format. Organization
Project placements follow the durable source address across moves.

## Reviewer search preparation

Discussion index format 6 adds qualified reviewer projections. Each PR/identity
row records whether a review was submitted and whether a direct request remains
pending. The canonical review/request commands update that row in their native
transaction, after permanent submission replay checks. A commented review counts
as review participation and fulfills a pending request. Cancelling a request
preserves submitted participation, and retrying an old review cannot fulfill a
newer request. Reviewer rows reference canonical PRs rather than disposable index
documents, so ordinary text/label projection refreshes retain relationships.

Explicit rebuild adds bounded reviewer clearing, SQL review-history paging, and
KV request-source paging. SQL paging [seeks by the composite primary key](https://www.sqlite.org/rowvalue.html#scrolling_window_queries).
A separate typed source cursor persists the composite
review key or exclusive KV bound. Both phases process at most eight source records
per transaction; unrelated pull metadata also advances the request cursor. Reads
remain unavailable until all sources complete. Domain records, versions, request
history, receipts and public submission mappings are unchanged. Older indexes
require `cells rebuild-search`. Fresh repositories initialize the current index format.

Native list output adds `review_requested_from_me`. Author, reviewer and commenter
names now share one ordered `people` binding collection, one Directory snapshot,
digest encoding and validation. Public HTTP cannot supply bindings.
Update peers together; there is no old list-shape reader or source-scan fallback.
Review-status predicates are described below.

## Duplicate discussion marks

A new top-level comment can install a typed duplicate mark with its
contribution and activity in one Repository transaction. The mark binds
the original event number. Undo retains its tombstone, and submitting a
recorded comment again replays its receipt before looking at its text or
current Write authority. Both issue and PR writers share the same parser
and bounded chain check. Update serving peers together before recording
the new activity variants. Existing discussions need no preparation.

## Issue dependencies

The Repository Cell records the issue pair, version tombstone, and both active
direction indexes under `collaboration/v1/issue-dependencies/`. Validation and
both indexes commit with one activity event indexed into both conversations.
Each mutation walks a bounded set of existing edges before adding a blocker.
List reads join current issue state and titles. Issue and Project reads derive
blocked state from the active blocker prefix and current issue rows in the same
snapshot. A close or reopen requires no updates to dependent issues or project
items. Existing repositories need no dependency preparation. Update serving
peers together before enabling the new reads and writes.

## Discussion edit history

Edit history records the previous body with the native edit event. Inline
thread edits also capture the previous suggestion. This write, the canonical
edit, and its receipt share the Repository Cell transaction. Metadata and text
live in separate bounded documents, so listing headers does not read the
text and control-heavy Markdown fits the document budget. The original
captured version and the last 99 intermediate versions are retained.

Revision removal deletes its text keys while keeping an attributed tombstone.
The next retained revision supplies the after panel only when its predecessor
matches the selected edit. Removed and pruned versions therefore remain
unavailable through adjacent comparisons. This change requires no schema
preparation or backfill. Upgrade serving peers together before processing
edits so every writer records history.

## Conversation lock search preparation

Discussion index format 15 adds a sparse projection of the canonical issue and
PR lock records. Update serving peers together and run the existing
`cells rebuild-search --owner OWNER --name REPO` command. Ready format-14
indexes install the new table and copy lock records in bounded issue and pull
frames, retaining their other projections and revision. Repositories on
earlier formats use the full existing rebuild before the lock frames. A new
generation invalidates old cursors and interrupted preparation resumes against
the recorded phase and position.

Lock writes publish their state, index row, and activity in one Repository
Cell transaction. Posting and search evaluate expiry from the Cell clock. There
is no background expiry write. Lock-filtered cursors expire at the earliest
future lock deadline and bind the repository archive state.

### Issue type search preparation

Discussion index format 16 adds a sparse index of issue type assignments.
Update serving peers together and run
`cells rebuild-search --owner OWNER --name REPO` on existing repositories.
For ready format-15 indexes, this copies only existing assignments in bounded
batches and retains the text and other metadata indexes. Older indexes follow
their existing preparation paths. The server serves indexed traffic after
preparation reaches the ready state. A new generation invalidates old cursors.

Assignment writes update the filter index and the search revision in the same
Repository Cell transaction. Filtered requests bind enabled type IDs from the
organization, the definition version, and the repository's ownership epoch.

### Commit check summary preparation

Discussion index format 17 adds one summary per commit with CI reports. Update
serving peers together and run `cells rebuild-search --owner OWNER --name REPO`
on existing repositories. A ready format-16 repository keeps its discussion
rows and backfills summaries in bounded commit batches. CI reports can still
commit while the backfill runs. Fresh reports and their summary commit together,
including reports whose commit sorts before the backfill cursor.
The summary revision advances when totals change and binds check-status search
continuations to their CI results.

### Merge queue search preparation

Discussion index format 18 adds search membership for active merge queue
entries. Update serving peers together and run `cells rebuild-search --owner
OWNER --name REPO` on existing repositories. A ready format-17 repository keeps
its existing projections and backfills live queue admissions in bounded
batches. Queue membership and the discussion search revision change in the
same Repository Cell transaction as entry or removal. The new index generation
invalidates continuations issued before preparation.

## Team review search preparation

Discussion index format 14 adds pending team request rows to each PR search
document. Rebuild with `cells rebuild-search` on existing repositories before
serving the new format. The existing bounded PR phase reads current request
records and reconstructs membership-independent rows. Request creation,
cancellation, and fulfillment refresh the projection within the same native
transaction. The HTTP layer resolves visible teams and active membership
before filtering. Those bindings participate in the cursor digest and are
checked again before the response returns.

## Reviewer status preparation

Discussion index format 9 adds a latest-review number and optional canonical
request key to each qualified reviewer row. Fresh review creation and request
changes update these references in their native transaction, after replay
checks. The latest decisive review remains in the canonical decision table;
comments do not overwrite it. Private read 252 returns bounded participant pages,
including uninvited commenters, with point joins to their canonical sources.
The retired request-only read 251 is removed. Deploy matching native peers and UI.

Run `cells rebuild-search` on existing repositories. The existing reviewer clear
phase removes eight rows per frame, then replaces the empty derived table with
the new constrained shape. This avoids the full-table constraint validation of
ALTER ADD COLUMN. Review and request phases rebuild eight source records at a
time, preserving canonical records, source IDs, versions, and receipts. Reads
and new writes fail closed until preparation completes. Interrupted frames use
the existing generation/version cursor. No serving-time rebuild or old reader
is supplied.

## Conversation preparation

Discussion index format 11 adds a per-PR outstanding-review-request counter.
Reviewer projection insert/update/delete triggers maintain it in the source
transaction. Lists combine its indexed point read with bounded canonical review
decisions and current-head status/check catalogs; they never scan the participant
history. Existing Cells require explicit `cells rebuild-search`. Bounded clearing
removes each pull's aggregate before its reviewer rows and replays canonical
sources; PR records and original reviews/requests remain unchanged. Native tests
cover format-10 preparation, repeated rebuild and request fulfillment/cancellation.
The API captures selected refs once, verifies PR versions in the native summary
read and reports a missing head explicitly. Merged PRs retain their recorded
source head after deletion. These counts do not establish merge eligibility.

Discussion index format 10 adds an ordered reference index over canonical issue
comments, PR comments, submitted reviews, and compact activity. Contributions
are one editable card; their immutable activity snapshots and the opening event
do not duplicate cards or the root description. Inline thread/reply events remain
compact links. Relationship events retain the same identity in both subjects.
New contributions and lifecycle events project in their native transaction.
Canonical bodies and timestamps remain unchanged; order uses creation time,
source kind and number, including historical clock rollback.

Run `cells rebuild-search` on existing repositories before indexed traffic.
The `conversation` phase clears and scans at most eight references per frame,
with durable source/composite-key cursors. It includes historical SQL comments
that predate activity collection. Restart resumes preparation; missing/building
indexes fail closed. No implicit schema installation or alternate reader runs
while serving. Canonical records, versions, public submissions and receipts need
no conversion. Drain and upgrade peers together for the new native read and
public activity actor DTO; cursors bind subject and index generation. A rebuild
invalidates earlier conversation cursors.

## Commenter search preparation

Discussion index format 7 adds one qualified-identity projection per conversation
comment, submitted review, inline thread or reply. Empty-body approvals count as
submitted participation; opening a discussion or requesting a review alone does
not. Canonical commands project only after submission replay, in their native
transaction. Source keys distinguish equal child numbers across issues, PRs,
threads and contribution types. Canonical deletion triggers remove only that
source, including thread/reply and discussion cascades. Projection rows survive
ordinary discussion document replacement.

Run `cells rebuild-search` before indexed traffic on existing repositories.
Clearing and source scanning each process at most eight records per transaction.
A persisted source/composite-key cursor resumes across all five canonical tables;
the final phase completes only after every source. No canonical records,
versions, assignment formats or public submission records change. Upgrade and
drain all peers together for the unified private people-binding input; there is
no old-input decoder or serving-time scan. `commenter:username` and `commenter:@me`
use current qualified identities and public username completion. Mentions,
`involves` still needs its mention relationship model.

## Discussion text search preparation

Discussion index format 8 adds indexed text for conversation comments, submitted
reviews, inline threads and replies. Text rows reference their contribution
identity through a composite foreign key, so canonical source deletion cascades
through both projections. INSERT/UPDATE/DELETE triggers enqueue text IDs; native
flush deletes old FTS tokens and inserts the current body in the same domain
transaction. No virtual-table writes run from untrusted SQLite triggers. Fresh
writes process one contribution, rebuilding processes eight, and dirty-ID fanout
is capped at 128 per normal mutation. Overflow rolls the whole mutation back.

Default text searches cover title, body and comments. Recorded author names are
no longer indexed as free text; use `author:` for identity search. The `in:`
qualifier selects title, body, comments, or comma-separated combinations. Repeated
selectors in one conjunction combine; an explicitly scoped inner group overrides
its enclosing text fields. Field scopes survive facet and state navigation.
Negate text terms to exclude words; negated field directives are rejected.

Run `cells rebuild-search` before serving existing indexes. Header clearing uses
its existing eight-document frames; a separate preparation frame recreates the
empty header/FTS tables without the retired author-name column. Contribution
clearing and rebuilding use the same bounded source cursor as format 7 and flush
FTS in each frame. All canonical data and public submissions retain their formats.
Both FTS indexes pass integrity checks before readiness. Upgrade and drain peers
together; indexed traffic remains unavailable until preparation finishes.

## Assignee search preparation

Discussion index format 5 adds `name` and folded `name_key` to its assignment
projection. Explicit rebuild begins with constant-default column additions;
[SQLite stores those defaults without rewriting existing rows](https://sqlite.org/lang_altertable.html#alter_table_add_column). Existing bounded
clear/reprojection phases fill snapshots before indexed serving resumes. A
format-4 index is rejected until preparation, with no serving fallback or
canonical record conversion. Interrupted rebuilds resume through the same CLI.

Native list inputs add ordered public-name/account-ID bindings; list output adds
`assigned_to_me`. Repository read 263 returns up to 20 unique historical actor
snapshots plus truncation. Private peer applications must deploy together.
HTTP resolves public handles and the current qualified account through Directory
reads 7/12, then native SQL applies IDs. Literal `actor/UUID` and wildcard terms
need no Directory binding. Counts/cursors include resolved IDs; names grant no
authority. Menu presentation merges current members and optional public profiles,
then rechecks durable repository membership. Canonical assignment format 2 and
Directory format 2 are unchanged.

## Assignment preparation

Repository assignment format 2 stores stable Directory account IDs with explicit
display-name snapshots. Public responses expose `id`, `name`, and an optional
public `profile`; HTTP edits accept `assignee_ids`. Candidate resolution registers
missing qualified accounts without inventing profiles or granting access.
Historical assignees retain their snapshots after membership removal, and chosen
public profiles supply current names and stable profile links. Empty selections
need no Directory read. Nonempty selections and assignment choices require the
explicitly prepared Directory.

Before exposing an existing repository after upgrade, run:

```sh
crab-server --config server.toml cells assignment-inventory --owner OWNER --name REPO
crab-server --config server.toml cells migrate-assignments --owner OWNER --name REPO --mappings-file assignments.jsonl
crab-server --config server.toml cells rebuild-search --owner OWNER --name REPO
```

Inventory streams bounded pages from the private mTLS listener. For each nonempty
source assignment record, the operator supplies one JSON Lines mapping, ordered
by issue number then pull number. Bare stored subjects do not prove a historical
issuer; do not derive it from a current provider, name, repository owner or author.
Each line has this shape, with an explicit mapping for every original subject:

```json
{"target":{"kind":"issue","number":1},"version":3,"mappings":[{"subject":"old-subject","identity":{"issuer":"https://identity.example","subject":"account-subject"},"name":"Recorded name"}]}
```

Empty records need no mapping; omit `--mappings-file` if all are empty. Mapping
lines are bounded to 1 MiB and consumed incrementally. After interruption, rerun
the same command/file: the CLI skips already converted records and resumes at the
native cursor. A stale frame/record version is a recorded conflict, so retrying its native
request preserves the decision even after migration completes. Missing/extra
mappings, duplicate actors or invalid identities fail the current frame. Correct the file and resume; committed
previous frames remain. Qualified account registration is idempotent and grants
nothing. A failed repository frame can leave unused private account IDs because
Directory and Repository transactions are independent.

Eight discussions per native transaction bound conversion. Progress and canonical
SQL commit together. Normal repository operations fail closed while format 1 is
present; private inventory/migration and startup control reads remain available.
The first frame renames the assignment column and converts its values in place;
old application writes fail, and peers must still drain and update together.
As documented by [SQLite](https://www.sqlite.org/lang_altertable.html), renames
only edit schema text; conversion never drops a column or rewrites
whole discussion tables. The empty canonical count encoding also preserves the
existing SQL default. Completion preserves record versions/content/submissions
and requires an explicit search rebuild. Format 4 renames its actor
lookup column and clears/repopulates entries through its existing bounded phases. Serving never decodes the retired subject format or rebuilds the
index implicitly. Readiness requires both assignment preparation and search
preparation. No dependency versions or storage grants change in this upgrade.

## Fleet lifecycle

Cellar owns routing, leases, activation, replication, recovery, and eviction.
Its signed peer HTTP and upgrade streams cross Crab's private mTLS listener via
streaming loopback adapters. The outgoing SOCKS connection handshake completes
only after peer TLS succeeds, preserving Cellar's distinction between safe
connect retries and ambiguous execution failures. Raw native peer listeners
bind only to loopback.
A logical node's identity follows its advertised peer address, so hosts can share
a fleet TLS certificate without sharing a node identity.

Normal termination uses Cellar `Preserve`, for restart at the same address.
The private `POST /internal/cells/v1/scale-down` endpoint requests `Handoff`,
which releases ownership and waits for a successor. Its HTTP 202 acknowledges the
drain request; it does not prove completion. Keep a successor running during
scale-down. The last node must use normal termination instead.

Public work drains before the native node; private transport stays available
until native shutdown finishes. Incomplete drains produce an error. Native event
metrics and process resource samples are exported alongside Crab HTTP metrics.
Native owned/resident/restoring Cell counts, ownership confirmation, memory
pressure, shedding and native drain state are exported from the SDK's live load.
These management metrics do not issue Cell queries, so they remain inspectable
while a repository is restoring or its request path is unavailable.
CPU-bound capsule and leaf-run encoding use blocking workers so large Git
publications leave the async executor available for lease renewal.

Resident Cells are bounded by resource-derived admission and the SDK memory
pressure policy, using the effective host or cgroup memory limit. The SDK sheds
at its ordinary 80% and hard 95% memory watermarks. There is no idle eviction
timer: repeatedly releasing an otherwise affordable repository would force cold
replica restoration and snapshot publication on its next use.

The executable installs jemalloc as its Rust allocator, matching the SDK's
allocator statistics and reclamation controls. Its existing Linux dependency
feature enables background purging. Embedders own the same process-level
allocator choice; configuring pressure limits alone does not install it.

## Operator changes

Existing GC-fence schema 1/2 requires the explicit
[`crab migrate gc-fence`](https://crab.build/docs/cli/reference/crab-migrate)
upgrade before serving. Quiesce all writers and sweepers, inspect each repository
and shared metadata domain, then apply the migration with `--apply --quiesced`.
Recorded holders or quarantine must be resolved with the previous binary first;
never delete the fence to bypass migration. Upgrade all clients before reopening
traffic. This is separate from native Cell schema preparation.

Private initialization and preparation frames share the bounded application
admission pool. Background Git indexing uses separate maintenance slots, so a
long rebuild cannot prevent preparation of another Cell. Application saturation
or shutdown rejects the operator frame before dispatch; status reads remain
available for diagnosis.

Supported `cells` commands are `capacity --json [--live]`, `metrics`,
`status --owner OWNER --name NAME`, `runtime`, `initialize-directory`, and
`rebuild-search --owner OWNER --name NAME`. Repository create/adopt and
storage probing remain available. Reads use the authoritative Cell owner. `local_disk_limit_bytes` bounds the
Crab staging envelope; Cellar 0.1.2 has no injected shared disk budget. Place its
cache on a filesystem with an appropriate quota. Physical free-space checks
still guard staging admission. Staging reserves 20% of available disk
(at least 1 GiB) for filesystem and native cache headroom and requires space for
one initial Git receive reservation. Transfer reservations enforce the remaining
capacity; small disks do not imply support for arbitrarily large imports.

`cells rebuild-search` contacts the running server's private mTLS management
listener. It explicitly installs/rebuilds the derived discussion schema from
existing native records; it never recreates domain data. Eight records per
command bound the work. Persisted generation, phase, cursor and version allow
restart/resume and prevent duplicate steps from advancing twice. Indexed lists
and fresh mutations return unavailable until preparation finishes; identical
recorded command replays and detail reads remain available. Readiness stays
unavailable until every repository's index is ready. Run preparation before
admitting public traffic after upgrading an existing native deployment.

Discussion index format 2 added a bounded milestone catalog and one assignment
projection per discussion. Titles/states and assignments update inside the same
native transaction as their canonical milestone commands and replay receipt.
Renames invalidate query cursors without rewriting every assigned discussion.
Existing older indexes report `outdated` with their generation and format;
indexed reads and fresh mutations return unavailable. Run the same
`cells rebuild-search` command to begin a new generation. Preparation clears
old projections, rebuilds milestone titles in batches of eight from their
canonical KV catalog, then rebuilds issues and PRs with their assignments.
Interrupted steps resume their persisted phase/cursor/version. Serving never
installs these tables or falls back to old projections. Unknown formats fail.
Repository domain records and stored command replies retain their formats.

Discussion index format 3 adds one 32-byte qualified-author digest per
indexed discussion and an indexed lookup. Canonical issuer/subject pairs are
encoded as a JSON tuple before hashing; their codec belongs to this index
format. The canonical discussion row and projection commit together. Rebuild
format-1/2 indexes explicitly with the same bounded management command;
canonical data and replay receipts stay unchanged. Author handles resolve in
Directory reads 7/8, with private bindings carried in native list inputs and
included in cursor fingerprints. There is no distributed snapshot across the
Directory and repository Cell; each query uses the identities it resolved and
rechecks the durable repository grant after awaited reads. Update fleet peers
together for the changed native list input/output and Directory operations.

`failure_zone` maps to the native Cellar region. Management uses the native
runtime directly; there are no release bootstrap/prepare/activate, pinned
backup, node-session, or configurable read-replica commands.

The server supports native Cellar storage only. It has no previous-runtime
reader, importer, layout detector, or session migration path. Create/adopt
initializes an empty collaboration Cell. A catalog-ready repository must have
its native schema; missing state fails startup. Export/import of data from a
different runtime requires a separately verified migration.

Only catalog schema version 3 and canonical relative audit references are
accepted. There is no read-and-upgrade catalog path.

Identity sessions require their matching identity-index marker and explicit
stored fields. Unindexed sessions are rejected and must sign in again.
Revocation visits only the identity index; it never scans old session records.

## Verification

The 0.1.2 upgrade passes five native mutation/receipt/restart tests, two
private-mTLS routing/handoff tests and 13 CLI tests on macOS. The server binary
builds and `cells runtime` reports 0.1.2. The embedded UI build and Rustfmt also
pass. Native provider/process, Kubernetes, fault, resource and cross-platform
qualification remain CI release gates for the upgraded runtime.

The 0.1.1 upgrade passed focused macOS verification on 2026-11-07: five native
receipt/restart tests, two mTLS routing/handoff tests, 104 cache hint/private-VFS/
catalog tests, and 22 architecture regression tests. Server all-target checking,
the embedded UI build, architecture gates and Rustfmt passed. The isolated
RustFS process smoke passed repository creation, HTTP mutation/replay, Git push,
search rebuild and restart recovery, retaining 117 native durable objects.
Both `cells runtime` and private Cell status reported 0.1.1. The fixture now
waits for authenticated S3 readiness because RustFS health can precede IAM
initialization. CLI, desktop sidecar and cache-server checks passed with default
features disabled; strict all-target Clippy passed for the server and cache
with dependency linting excluded. Including dependency linting fails on two
unchanged `needless_borrow` sites in metadata's `catalog_capture.rs`, also present
on current `crab-v2`. Broader provider, fault, resource and cross-platform release
qualification remains required; earlier evidence below describes its own slices.

Focused native tests cover stored-record formats, restart recovery,
conflicting retries, and archive/write ordering. mTLS tests cover connection-error
classification, owner handoff, and replay through a third node with a stale route.
Three-node fleet handoff and mutation replay also passed against real RustFS. HTTP collaboration fixtures now use
actual Cellar nodes. Persisted-record fixtures protect stored bytes. Catalog tests
verify that an uninitialized ready Cell cannot replace the current catalog and
that membership revocation remains effective after installation.

The process smoke test creates a private RustFS instance and synthetic repository,
performs an HTTP issue mutation and replay, pushes Git, restarts the actual server,
then verifies profiles, issues, replay, Git refs, management status, and native objects:

```sh
python3 crates/crab-server/tests/qualify_cellar_process.py \
  --binary "$CARGO_TARGET_DIR/debug/crab-server" \
  --artifacts "$CARGO_TARGET_DIR/cellar-process-proof"
```

Add `--recovery` to exercise SIGKILL followed by a full-root restore to a new
RustFS bucket. This mode enables versioning before the fixture's first write.
With all writers stopped, it records the latest live version of each key and
uses that version ID for object contents and tags. It compares SHA-256, sizes,
headers and tags before starting a new server with an empty Cell cache. The
receipt requires exact Git refs, a stock Git clone with `git fsck --strict`,
application records including organization audit history, and a published
release whose asset bytes download unchanged.
Use `--large-file-bytes N` to qualify Git LFS recovery in the same run.

`tests/qualify_project_process.py` exercises clean restart, SIGKILL, native handoff
and full-root backup/restore against an existing ten-repository preview. Stop only its Crab process first; keep its
object store and UI development server running, and supply the preview's AWS
environment. Use a disposable qualification project rather than user work:

```sh
python3 crates/crab-server/tests/qualify_project_process.py \
  --binary "$CARGO_TARGET_DIR/release/crab-server" \
  --config PREVIEW/server.toml --repositories PREVIEW/repositories.json \
  --pid-file PREVIEW/crab-server.pid --organization ORGANIZATION_UUID \
  --project QUALIFICATION_PROJECT_UUID --artifacts ARTIFACT_DIRECTORY
```

The browser alternates between losing a committed reply (restart/handoff) and
losing the request before it reaches the server (crash/restore). It retains the original request through
process replacement, then reloads and replays it. Its tab and public origin stay
unchanged during handoff and restore. The harness compares all ten repositories'
references and all repository/organization projects' fields, items and complete history,
and requires one item and one attributed history entry for each recovered
submission. It leaves the preview running and retains private failure evidence.
It warms the organization before submission; cold first-use availability remains
separate. Handoff starts another native server with an independent local cache,
then scales down the original owner through private mTLS. Handoff acquires
ownership before demand-driven restore finishes. After each transition, the
harness waits up to six minutes for all ten private Cell checks
to report prepared project and projection state, retaining each diagnostic
attempt. Recovery timing includes that wait; ordinary HTTP budgets stay unchanged.
Backup stops every writer, copies the complete configured root to a new local
fixture bucket,
compares every object's SHA-256, size and application metadata, verifies both
inventories remained stable, and starts restoration with another empty cache.
Only its own restore bucket and generated successor cache are cleanup targets.
Allow space for the complete root plus restore cache. `--phases` selects a subset
for diagnosis; a subset pass does not qualify the omitted phases. A loopback S3
fixture and Python `boto3` are required for the full-root phase. Install `boto3`
in the interpreter used for qualification. Full-root transfer uses bounded
GET/PUT streams with 32 MiB multipart parts and verifies every copied object's
bytes and metadata; it does not require server-side `CopyObject` support.

Directory/profile native tests cover explicit preparation, authority/receipt
isolation, concurrent handle claims, qualified identity separation, stable IDs,
versions, replay and restart. The full isolated server suite passed 325 tests
(five existing cases ignored), including Directory remote reads and receipt
replay after mTLS handoff in object and fleet durability modes. A real RustFS
browser run enrolled and renamed an actor, visited its stable public URL and
verified unchanged profile data after process restart and repository-index
rebuild. HTTP tests cover session/CSRF, private-claim exclusion and Git-token
rejection. All 72 UI browser tests and 107 unit tests passed; UI/server builds,
all-target Clippy and architecture checks passed.

Local process runs passed against RustFS. The script retains its JSON receipt
and logs, and removes its own RustFS container on exit. The latest build and
all-target server Clippy check passed. The full architecture checker and its
13 regression tests pass after rebasing onto the current `crab-v2` dependency
policy.

Discussion index format 2 passed the full isolated server suite (329 passed,
five existing ignored). Real RustFS browser selection, milestone queries and
choices survived process restart and interrupted rebuild. Two persistent local
format-1 indexes reported `outdated` and were explicitly rebuilt to format 2;
canonical repository records, milestones and assignments compared unchanged.
The final mobile dropdown margin passed focused keyboard/accessibility/layout
checks after the 75-test full browser run. This proves index preparation and the
implemented list filter; it does not complete organization/project authority.

The label-choice slice passed 333 isolated server tests (five existing ignored),
107 UI unit tests and all 80 browser tests. The embedded UI exercised native
multi-label, exclusion and no-label queries against real RustFS; exact records,
choice destinations and counts survived process restart. The qualification
script retains label-choice and filter restart receipts. Both persistent
preview repositories compared unchanged after the server-only update. Label
choices reuse canonical SQL records and format-2 indexes, requiring no rebuild.
UI/server builds, all-target Clippy, formatting and architecture checks passed.

The list-attribution slice passed 336 isolated server tests (five existing
ignored), including the new Directory lookup after native mTLS owner handoff
in object and fleet durability modes. It also passed 107 UI unit tests, 86
browser tests, final focused maximum-handle/mobile-containment checks, builds,
all-target Clippy, formatting and architecture checks. These reads add no
repository/index format or stored-reply migration; the new private Directory
operation and list DTO require matching application versions and explicit
Directory preparation.
The embedded UI followed real RustFS-backed mixed-list author links to a stable
public profile, including a maximum-length handle in dark/mobile layout.
Attribution survived process restart and index rebuild; the process script
retains the new attribution-restart receipt alongside existing Git/merge proof.
The persistent preview's two repositories compared unchanged after its update,
and its operator profile remains unenrolled.

These checks do not qualify mixed-version upgrades, protected cloud fault
matrices, or production scale. Release publication remains disabled by a direct workflow gate until those
native contracts are implemented and verified. The obsolete qualification
framework, fleet fixtures, and runtime-specific deployment recipes are removed.

## Issue lifecycle preparation

`cells/repository/issues/lifecycle/` owns one canonical SQL row per issue for
nullable close reason and time. Fresh Repository initialization creates it. For
each existing repository, run:

```sh
"$SERVER" --config /secure/server.toml cells prepare-issue-state --owner OWNER --name REPO
```

Private mTLS GET/POST `issue-state` status/preparation operations use versioned
frames of eight issue/activity steps. Preparation preserves the exact issue
record and immutable events, recovers close time only from matching historical
activity, and leaves missing reasons unknown. SQL rows and the persisted issue/
activity cursor commit together; replay and restart resume the same frame.
Mixed-version serving is unsupported. Prepare before reopening traffic. Missing/
partial metadata returns public 503 `schema_upgrade_required`; serving never
installs DDL or guesses a missing row. PR-only queries without reason predicates
remain independent. No discussion-index format change or rebuild is needed.

State/reason changes, timestamps, milestone progress, typed activity, search
revision and command receipts share the native SDK transaction/output gate.
Existing issue command input digests with no reason and original record/outcome
bytes are retained for durable receipt replay; HTTP renders a causal detail read
after the commit. Existing generic closure events remain immutable history and
continue to represent current PR closure. New issue closures carry their reason.
Duplicate relationships remain unfinished. Combined comment/state actions are
implemented by the native collaboration state operation below.

## Permanent discussion decisions

`cells/repository/collaboration/submissions/` owns one native journal path for
combined state actions, bulk edits and issue pin replacement. Each feature keeps
its own digest, key namespace and domain policy. Stored decisions retain only the
digest and minimal applied/rejected result; state actions retain canonical comment
references. Identity conflicts never replace the original decision. A nested SDK
scope rolls domain effects back before its rejected decision commits alongside
the transport receipt. Recovery precedes mutable role/version/archive/eligibility
checks, subject to current HTTP repository membership.

Existing repositories explicitly run `cells prepare-issue-state` and
`cells prepare-pull-state`. In addition to lifecycle metadata, these commands
convert historical successful state, bulk and pin submissions to decision format 2
in bounded, restartable eight-record frames. Digests, keys and canonical result references
stay identical; no discussion-index rebuild is required. Ordinary mutations for
an unprepared kind return unavailable until preparation completes; ordinary reads
remain available. Historical decoding exists only in `submissions/preparation/`.
Corrupt input aborts the current frame, including its progress. Rejections
predating each feature's decision ledger were never permanently recorded and
cannot be reconstructed.
Drain requests and update private peers and bundled UI together, reload existing
browser sessions, then prepare before resuming affected actions. Older transport
receipts retain their original bytes and 24-hour expiry; they are not rewritten.

Issue preparation covers issue state, bulk and pin ledgers; pull preparation
covers pull state and the shared bulk ledger. Fresh repositories initialize all
four kinds ready. Existing state format-2 records need no rewrite. The private
mTLS GET/POST route is
`/internal/repositories/{owner}/{name}/discussion-submissions/{kind}`, with `kind`
`issue`, `pull`, `bulk` or `pins`. POST uses `{version}` and the existing versioned
preparation status. The previous private `state-submissions` route is removed;
update private peers and CLI clients together.

## Atomic discussion state actions

`cells/repository/collaboration/state/` composes canonical comment writers and
issue/PR state commands in one native transaction. A nested SDK transaction rolls
back tentative comments, counters, search, activity and progress on rejection.
The enclosing scope commits the terminal applied/rejected decision and transport
receipt together. `collaboration/v1/state-submissions/{subject}/{uuid}` retains
the original digest and either the canonical comment number or minimal rejection
reason. Both decisions recover before later archive/version/role/merge checks;
a rejected intent cannot become executable after circumstances change. Current
HTTP repository membership still gates access.

Standalone comment inputs and digests stay unchanged. HTTP marks immutable-payload
validation and confirmed native domain rejection with
`X-Crab-Write-Outcome: rejected`. Context errors and submission-identity conflicts
remain uncertain, including errors before a retry reaches native execution; an
earlier attempt may have committed. Retry the unchanged original intent after
resolving availability/access. After a confirmed rejection, a deliberate new
browser action gets a fresh UUID even with unchanged content. Public output
exposes existing comment DTOs, with final membership checks after enrichment.

Other mutation owners and their UI submission controllers remain in the audit;
this shared journal establishes the contract for these three feature families.

## Bounded bulk discussion edits

`cells/repository/collaboration/bulk/` composes existing issue/PR edit and milestone
assignment commands inside one native transaction. HTTP preparation and edits bind
the stable repository UUID; reused owner/name routes cannot retarget a selection.
Selection reads bind record and independent milestone assignment versions. Up to 100 explicit subjects share one
success/rejection; no unbounded query mutation or cross-Cell transaction is implied.
Labels are merged against one active catalog snapshot so retired source IDs cannot
block a later delta. Plain per-item writers and their receipt formats are unchanged.

Permanent `collaboration/v1/bulk-submissions/{uuid}` documents bind the exact targets,
versions, action and qualified actor. They store a terminal count/rejection and
digest, rather than another copy of discussion records. Recovery precedes fresh role/archive/version checks;
current HTTP read access still gates every response. Current-roster assignee/name
snapshots are excluded from intent identity, and fresh additions require a complete
eligible match. The proven-rejection marker is shared in `api/write.rs`; context,
repository-identity and submission-identity errors preserve the original intent.
Bulk HTTP admission defers archive policy to this native owner so committed
submissions remain recoverable after archive. Existing repositories explicitly
prepare the bulk ledger through either issue/pull state preparation. No index
rebuild, SQL DDL, dependency change or automatic authority cutover is involved.

### Prepare pull lifecycle metadata

Before reopening traffic on an existing repository, run:

```sh
"$SERVER" --config /secure/server.toml cells prepare-pull-state --owner OWNER --name REPO
```

Private mTLS GET/POST `pull-state` exposes the same independently versioned
status/frame contract as `issue-state`. The shared lifecycle preparation owner
advances at most eight subject/activity steps per transaction. Fresh repositories
initialize both metadata relations. Serving never installs missing schemas;
pull detail/list reads and state/merge writers fail with 503
`schema_upgrade_required` until preparation finishes.

`repository_pull_lifecycle` stores nullable close and merge-completion times.
Canonical pull records, original command payloads/outcomes and immutable events
retain their formats. Preparation uses the latest direct state transition only
when it agrees with canonical state. Missing or conflicting history stays null;
reservation/last-edit times cannot prove completion. SQL rows and the preparation
cursor commit together, and native receipts replay the original outcome.

Close/reopen and merge completion update lifecycle metadata in the same native
transaction as the canonical pull, milestone progress and activity. Ordinary
edits and exact merge retries preserve it. No search-index format change or
rebuild is required. Update all peers and embedded UI together; mixed-version
serving is unsupported.

Fork pull requests store the immutable head repository UUID in a native
document alongside the upstream pull row. The document, row, submission
digest, and search projection commit in one Cell transaction. Existing pull
rows already imply a head in the upstream repository when the document is
absent. This addition requires no schema preparation or index rebuild.

### Prepare review dismissal storage

```sh
"$SERVER" --config /secure/server.toml cells prepare-review-state --owner OWNER --name REPO
```

Fresh repository initialization creates `repository_pull_review_dismissals` and
its format marker. Existing repositories use the private mTLS GET/POST
`review-state` route and version-zero preparation above; repeating it is a no-op.
It installs an empty canonical relation, not a derived index or historical reader.
Review details, conversation review entries and reviewer summaries fail with
503 `schema_upgrade_required` until preparation completes. Other canonical
review records, existing receipt bytes and the discussion index stay intact.
Deploy all serving peers and embedded UI together before reopening traffic.

Dismissal, exact-decision removal, review/PR version changes, immutable activity
and permanent recovery ledger share one native transaction and SDK output gate.
SQL stores the complete reason under the existing body limit. Detail/conversation
pages include it in their byte budget before admitting an entry, so large reasons
remain paged and complete. Current catalog grants still supply capabilities;
this does not implement native cross-Cell grant fencing or new team restrictions.

Before protections are saved, HTTP composition supplies the configured initial
branch classification. The command prefers stored rules from its own transaction;
an empty saved set overrides the initial policy. Review snapshot details preserve
the distinction between absent and empty rules and include the exact base ref for
public capability composition. Update serving peers together for this private
native input/read contract; no persisted schema or receipt rewrite is needed.


### Prepare review status search

Discussion index format 12 adds `discussion_index_pull_sources`, a derived
relation containing base/head refs and the completed merge's recorded source
head. Run the existing private `cells rebuild-search --owner OWNER --name REPO`
for each repository before reopening list traffic. Missing preparation returns
503 `discussion_index_unavailable`; request handlers never install its schema.
The bounded rebuild decodes completed merges through their native binary codec
and preserves canonical records and permanent submission ledgers. Native
transport receipts continue their existing bounded append/pruning lifecycle.

Required/approved filters validate a captured source token against the ready
immutable Git ref epoch. Counts and page rows share one native read. Filtered
rollups reuse that epoch and reject source-version changes; cursors also bind
source identity and effective branch rules. HTTP schedules existing bounded
reconciliation and returns `review_index_pending` when refs are not ready.
No-review and changes-requested predicates use canonical active decisions and
need no ref projection. New commits invalidate approval freshness but do not
resolve another reviewer's requested changes; list summaries and protected merge
checks share this rule.

Deploy serving peers and embedded UI together: private search inputs carry
optional captured source context and private rollup inputs carry a source token.
There is no old-input decoder, canonical review migration, new environment
option, dependency override or implicit preparation.

### Prepare pull request closing references

Discussion index format 13 adds a derived reverse index for closing references
in pull request descriptions. Use `cells rebuild-search --owner OWNER --name REPO`
on each existing repository before opening traffic. The bounded Pulls phase
indexes existing descriptions and any completed merge snapshots. Canonical
description, manual link, lifecycle and receipt records retain their formats.
Historical merges do not generate closure events during the rebuild.

## Initial discussion metadata

Issue and PR create requests accept optional `metadata` containing `label_ids`,
`assignee_ids` and `milestone`. The HTTP owner normalizes IDs and resolves current
triage/roster authority; the native creation owner validates active targets before
number allocation. Creation, initial label/assignee snapshots, milestone assignment,
progress, activity, search projections and successful submission reservations share
one transaction. New discussions retain version one.

Selection IDs add tagged digest terms; an empty selection adds none. Existing
successful text-only reservations keep their identity and return current records,
without reapplying the original metadata. Actor/assignee display names and current
permission snapshots do not change that identity. Metadata rejections have a
permanent digest-bound KV decision; the same request cannot execute after later
permission/target changes. Only that authoritative outcome receives the proven
rejection header. Other failures retain uncertain client intent.

PR creation comparison reads now return only original base/head tips, including
those captured by a metadata rejection. Recovery cannot rebind an unknown request
to moved/deleted branches. Upgrade all peers together for the changed private
create inputs and read-16 output; mixed private DTOs are unsupported. No DDL,
search-index format change, explicit preparation or serving compatibility reader
was added. The existing native grant-cutover and pinned-runtime limitations remain.


## SSO group access

Repository grants remain catalog-owned. The access list now includes exact OIDC
`groups` grants in the same record as individual members; the existing CAS and
immutable audit outbox cover both. Empty groups add no terms to existing membership
digests. Directory, Organization and Repository Cell schemas are unchanged, and
there is no group-to-organization membership synchronization or grant cutover.

Verified ID-token groups are bounded and stored only in private durable sessions,
not public identities or discussion records. Session/Git revocation retains its
existing marker/parent ordering. Current ACL reads combine individual and group
roles, preserve admitted repository UUID constraints, and cap token permissions.
Missing, overage and distributed claims provide no group authority. Sessions with
groups expire within fifteen minutes or the earlier ID-token expiry.

Upgrade all serving peers before adding group grants or starting group-backed
sessions: older strict catalog/session readers reject their new fields. Deploy
the administration UI and API together: a complete access-list replacement
now requires explicit `groups`, and returns effective `can_admin` plus the group
capability. This prevents old clients from clearing grants they cannot display.
Existing sessions without verified groups remain individual-only until a fresh
SSO login. No Rust dependency/lockfile change or new auth environment/config option
was introduced. See README's SSO setup and explicit revocation/authority limits.


Verification (2026-10-23): 496 native library tests and all 13 CLI tests passed;
six existing opt-in qualifications remain ignored. UI checks passed all 107 unit
tests and 174 browser scenarios, including mobile dark access editing, accessibility,
reload and group-administrator presentation. Strict all-target Clippy, architecture
gates, Rustfmt, Prettier, frontend/embedded builds and diff checks passed. The
existing macOS debug linker emitted its large-unwind-section warning.

Real RustFS/OIDC run `ec83c210-b8b2-489e-bdd4-7507c69a210a` verified the advertised
groups scope, UI access editing, a group-only user creating a native issue,
non-exposure of private claims, existing Git/LFS credential downgrade, removal
hiding repository reads, and ACL/session persistence after process restart.
The final binary is
`2185152337d98ff547c7401aa0c2ebf0c0a68e6f07bf1bca79dd273788031bc9`.
Provider-specific cloud tenants were not available; Keycloak/Okta/Entra setup is
based on their documented OIDC claim contracts and this real protocol fixture.

The existing local preview was stopped when qualification began. Before starting
the new binary, all 39 canonical tables per Repository Cell were read and hashed;
after startup those hashes matched, all 20 public resources were available, and
the access editor was visible. No grants, profiles or organizations were created
in the preserved preview. Source growth is about 348 production lines for verified
group claims, shared role resolution, atomic access-list edits and the group editor;
there is one canonical grant owner and no additional authorization store.

## Shared organization projects

`cells/organization/projects/` owns cross-repository planning inside the native
Organization Cell. The organization Projects workspace is
`/-/organizations/{uuid}/projects`. Fresh private organization bootstrap installs
`projects/schema.sql`. Update peers and prepare an existing organization through
the private mTLS listener before serving the new feature:

```sh
crab-server --config server.toml cells prepare-organization-projects \
  --organization ORGANIZATION_UUID --actor CURRENT_OWNER_ACTOR_UUID
```

Organizations that predate team authority must first prepare organization teams.
Project preparation installs new relations/indexes and seeds item revisions in
restartable frames of 64 existing items. It
is transactional and idempotent, preserves organization metadata/memberships and
other receipts, and never runs from a public read or write. Unprepared reads and
commands fail closed with `schema_upgrade_required`. Deploy the new peer operation
and audit-event contract together with the embedded UI; no mixed-version reader
or fallback exists.

Active organization members can read and create projects. Owners and the creator
in their current membership incarnation manage a project. Leaving/rejoining does
not revive creator authority. Project leads are planning metadata, not grants.
Archival retains all data and rejects item/link/planning writes until reopened.
Repository projects retain their existing ownership and atomic local issue
creation/conversion; no implicit migration or ownership inference occurs.

Public `/api/organizations/{id}/projects` reads bounded project pages. `/{project}`
returns metadata and accessible repository links; `/{project}/items` returns
planning rows/counts with status, priority and repository filters and
version-checked paging.
Both project item routes accept an optional `priority` from `0` (No priority)
through `4` (Low). The filter uses the stored planning priority before counts
and pagination. Saved views can include a default priority. Filtering uses the
existing item records and needs no schema preparation beyond project setup.
Linked repository metadata includes `can_create_issue` for current Write grants
in the organization. The command revalidates this grant before publishing.
`/{project}/candidates?repository=UUID&q=QUERY` searches authorized linked source
work. POST `/commands` and `/cancel` use the same `{request_id,command}` body.
Commands are `create`, `edit`, `planning`, `repository`, `item`, `create_issue`
and `remove`.
Project definitions, properties and links carry the captured project version.
Item commands carry their own row revision, with zero for a new item. An item's
linked source identity is fixed. A repository with retained project items cannot
be unlinked.

Repository links and work references use stable UUIDs, with source kind/number
stored only in that project. They never copy titles, source state, assignees or
private identities. Source metadata is read in bounded repository snapshots,
then enriched through the existing assignee boundary. Current repository grants
are checked after enrichment, and organization access/version is checked again
before returning rows. Inaccessible sources expose only a redacted project row,
without source UUID/name/number, title or body. Project counts describe planning
membership, including redacted rows; they make no source-access or merge claims.
There is no distributed transaction or grant inheritance between Cells.

When a stored issue has moved, the project row reads and displays its current
published work through the issue redirect chain. It rechecks the original and
intermediate grants as well as the final repository grant. The row's planning
item and `source_repository` retain the stored address so edits use the same
item ID, revision, and history. New placements still require a live source.
The repository filter and its counts use the published location. The filter
picker includes readable destinations even when they are outside the Project's
linked repository list. Filtered pages batch location reads by Repository Cell
and recheck their revisions and grants before returning counts or a cursor.

When a manager adds an issue, admission resolves the Project's saved placements
and any still-pending issue publications through their durable receipts. The
Organization Cell checks the observed Project version before recording the
result. A stale comparison can retry the same request. Adding an equivalent
address returns the existing placement outcome without exposing restricted
source addresses or replacing the item's fields.

For `create_issue`, the Organization Cell reserves a new item or a saved draft
under the actor and payload digest. Conversion includes `draft_version` and
reserves that revision against edits and removal. A committed issue replaces
the draft in place and advances its revision. A rejected or cancelled
publication leaves the saved draft in place. The reservation pins the linked
repository and ownership epoch. The Repository Cell commits the issue, optional issue
type, and a separate publication receipt in one transaction. Replaying or
cancelling the browser request first recovers that receipt. A committed
issue can be linked after source access changes, while a fresh publication
requires live Project management and repository Write access. Project
archival, source unlinking, and changes that invalidate reserved planning
fields wait for the interrupted submission to settle. A project can have
four pending issue submissions. After five minutes, a durable Organization
Cell alarm recovers an existing source receipt or fences an unstarted issue
submission. It holds the reserved request digest and repository UUID without
retaining draft text or browser credentials. The alarm retries an unreachable
source and processes other due submissions between attempts.

Permanent actor/payload-bound decisions serialize execution, rejection and
cancellation. Identical retries recover the original minimal result even after
source or organization access changes; an old organization member may cancel
only their own submission. A changed payload conflicts. Source-access proof is
not part of the submission digest and never substitutes for native organization
authorization. Failed domain changes roll back before a terminal decision commits.

An organization holds at most 200 projects; a project links 20 repositories and
holds 5,000 items. Lists seek 30 UUIDs and item pages seek 50, with exact planning
counts. Definitions reuse validated repository project fields/workflows. Shared
saved views support layouts, planning-status and priority filters; source title/state
predicates, custom templates and draft-to-source conversion remain local to
repository projects. Workflow automation and personal/cross-organization project
discovery are separate features.

The model follows [GitHub's project ownership and linked-work structure](https://docs.github.com/en/issues/planning-and-tracking-with-projects/learning-about-projects/about-projects)
and [Linear's project overview and planning properties](https://linear.app/docs/projects).
Native/HTTP tests live with both project owners. Browser interaction, recovery,
theme and accessibility tests live in `tests/browser/project-workspaces.e2e.ts`
and `tests/browser/projects.e2e.ts` under `packages/ui/`.

## Repository projects and sub-issues

`cells/repository/projects/` owns repository-scoped project definitions, typed
issue/PR memberships, draft items, planning fields, saved views, and issue parent
edges. All records live in the existing native Repository Cell. Fresh repository
initialization installs `projects/schema.sql`. Existing repositories require an
explicit private preparation after all serving peers have been updated:

```sh
crab-server --config server.toml cells prepare-projects --owner OWNER --name NAME
```

Preparation installs project/parent relations and indexes when absent, and seeds
item revision format 2 in restartable frames of 64 existing items. It does not
rewrite issues, PRs, assignments, discussion indexes, or their receipts. Ordinary
reads and commands return `schema_upgrade_required` until prepared. There is no
serving-time DDL or historical-reader fallback.

Repository Read permits project reads. Write permits project/item/parent commands;
repository archival rejects fresh changes. Projects inherit the repository ACL,
including individual/SSO group grants; they do not create organization or team
authority. Project archival retains memberships, permits settings/reopening, and
rejects item changes. Public handlers recheck current catalog membership after
native reads. Mutation headers retain the shared stable-repository binding.

`projects/commands` and `projects/cancel` accept the same `{request_id, command}`.
The native transaction commits domain changes, discussion activity, and a
permanent issuer/subject/payload-bound decision together. A rejection rolls back
domain work before its decision is recorded. Cancellation either recovers that
decision or fences an unapplied command. Immutable JSON/body-limit rejections use the existing proven-rejection response
marker; authority/transport failures remain unproven. An uncertain browser submission retains
its account, repository UUID, payload, and UUID in per-tab session storage before
sending, warns before unload, and permits only retry/cancellation until resolved.
Reload restores that exact intent after matching its account; storage failure
prevents a new submission. Tab closure ends this browser checkpoint. Unsubmitted
item/creation/settings/planning-property drafts save their complete editable
fields and original revisions in separate account/authority/project/item-bound
records. Workspace controls resume, export or explicitly discard these drafts.
Rejected and cancelled submissions retain them; applied decisions clear only the
exact captured draft, including after reload. A storage failure leaves current
text available and blocks a new submission until checkpointing succeeds.
Conflicting settings
and item drafts retain the version on which editing started.

Built-in templates seed workflows, typed fields, and table/board/roadmap views.
Repository templates copy definitions, without copying issue/PR memberships.
Definitions allow 12 workflow statuses, 12 views and 20 text/number/date/select
fields, bounded to 64 KiB. Items allow 24 KiB including their draft body/field
values. Existing field types remain stable while items exist; select options may
expand. Removing an occupied workflow status is rejected. Each repository has at
most 200 projects, each project 1,000 items, and each discussion 20 memberships.
Project collections seek 20 UUIDs per page; item pages seek 50 and bind subsequent
pages to the repository revision. Counts and rows share a native snapshot. Board
counts cover the complete filtered project even when rows are paginated.

Project items reference canonical issues/PRs by kind and number. Native reads
compose their current title/state, issue parent and direct-child progress, and a
bounded linked-work summary in the same transaction. Title search for adding work
uses the existing discussion index; `#number` uses indexed point reads. Planning
status is independent of issue state and PR merge readiness. Draft-to-issue
conversion, project attachment, and optional parent assignment commit atomically;
failed attachment leaves neither an orphan issue nor a lost draft.

Sub-issues have one versioned parent, at most 100 direct children and 16 levels.
Reparenting checks ancestors and a bounded subtree before changing either edge.
Removing a parent keeps its version tombstone, preventing delayed edits from
replacing a newer relationship. Parent activity appears in both issue timelines.
Creating a sub-issue from its parent is one native transaction. Child progress
reads canonical issue states and updates immediately when children close/reopen.
Triage can manage these relationships in the repository. Project mutations
require Write access.

The parent retains its explicit sibling priorities in a bounded native document.
Reads join the live parent edges with issue titles and states in one query.
Reparenting removes the old priority and appends to the new parent's saved
order in the same transaction. The hierarchy route accepts `limit=1…100` and
includes an opaque `order_token` when a limit is supplied. The existing
`after` cursor continues from the named child in the current order. Reordering
binds the exact sibling list and the two direct children to a permanent command
receipt. A stale order is rejected and replay returns the saved decision.
Existing hierarchy records use issue-number order until the parent is customized.
This change needs coordinated peers and UI, with no new schema preparation.

This is repository project management. Organization projects have the independent
authority described above; project-specific ACLs, workflow automation and
analytics are outside this slice.

## Project item revisions and history

`cells/planning/` owns shared item revision tombstones and append-only history;
each project owner performs authorization and domain validation. Fresh Cells
initialize format 2. Existing Cells require the private preparation above;
ordinary serving never installs its DDL or reads an older format. The private
organization status command is `cells organization-projects-status
--organization UUID --actor OWNER_UUID`. Status reports outdated, migrating
with copied count/revision, or ready. Update all peers and the UI together.

Item create uses revision zero. Edit, removal and draft conversion use the item
row's revision. The native transaction advances both that item revision
and the project collection revision. Two different items can change independently;
same-item stale edits return permanent `item_conflict` decisions containing only
the project/item UUID and current item revision. Tombstones prevent a delayed
create or edit resurrecting a removed item. Definitions, links and planning
properties retain project-version comparison; collection paging remains checked.
Stored submission receipts retain their original payload/decision and are not
rewritten by preparation.

Successful project changes append actor, target, time, collection revision and
previous/new planning values in the same domain transaction. Field paths use
JSON Pointer escaping; each custom value has its own path. Rejections, cancellation
and identical replay do not append changes. Preparation seeds revision one for
existing items without fabricating past actors or history.

Bulk field edits use the same item mutation inside one savepoint. One
conflict rolls back every item change, revision and history entry. The
outer Project submission transaction records the terminal result for exact
replay. Organization Projects resolve the selected placement IDs to their
stored sources and check current repository access before the write. The
browser records an inverse edit in the submission journal and uses the next
item revisions for Undo.

Both project APIs expose `/{project}/history`: newest-first by default,
`before=REVISION` for older UI entries, or `after=REVISION` for ascending worker
consumption, with ten entries and an exclusive next cursor. Both directions
cannot be requested together. Immutable entries remain stable during concurrent
appends. Reads still require current project authority, final membership checks,
and independent source grants. Public actors contain account IDs, recorded names
and public profiles, never qualified authentication claims. History shows the
public account ID when an organization actor has no public name. Organization history redacts
inaccessible source IDs and subjects; planning fields remain project-owned.
The browser History tab and same-item comparison reuse the shared shadcn controls.
