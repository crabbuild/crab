# crab-server

Root `AGENTS.md` and `crates/AGENTS.md` apply. Read
`crates/crab-server/README.md` for crate usage. Paths below are repository-root-relative.

## Purpose and ownership

Owns the repository HTTP application, native Git endpoints, authentication, and embedded React assets. It composes remote-git/read/write/storage APIs; shared Git and storage mechanics remain in their owner crates.

`api/checks/sarif.rs` normalizes scanner uploads into the exact-commit check
owner. Finding output and replay use existing check records. Required checks
evaluate the resulting conclusion through the existing provider policy.
`cells/repository/checks/scans.rs` owns code-scanning evidence and the latest
report index by author, category, and commit. Evidence and its pointer commit
with the immutable check. Comparisons are read-only and bind two exact SHAs.
`api/checks/sarif/history.rs` binds scan discovery to a verified first-parent
branch window and joins report counts through the Repository Cell.

## Read first

Read `crates/crab-server/CELLAR.md` for native Cellar storage, lifecycle,
and migration limitations.

1. `crates/crab-server/src/main.rs` — thin binary entry; `src/cli/mod.rs` owns command parsing and dispatch, with ECS discovery and CLI tests beside it.
   `src/cli/setup.rs` owns the private single-container configuration and stable
   peer identity; `deploy/entrypoint.sh` supervises its server/proxy lifecycle.
2. `crates/crab-server/src/server/mod.rs` — `serve`: process composition and ordered shutdown; `src/server/http/mod.rs` composes routes and `src/repository/mod.rs` owns pinned reads and maintenance.
   When `s3_gateway` is configured, `serve` hosts `crab_s3_gateway::serve_until`
   in its lifecycle. The gateway keeps its own listeners, catalog, credentials,
   limits, and drain; never route S3 traffic through the server's boundary or
   add gateway policy here. Its repositories are not catalog repositories.
   With `[s3]`, `serve` also runs `src/s3/`, the S3 protocol adapter for
   catalog repositories: bucket = owner, key = `<repository>/<ref>/<path>` in
   the gateway's grammar (`crab_s3_gateway::{namespace, protocol}`). It
   admits through `app::membership` and writes only through
   `receive::publish_objects`; keep S3 policy out of it. Content over the
   gateway's Git blob limit uploads to the repository's LFS store before its
   pointer publishes, and content replacing a Crab file is prepared as Xet
   artifacts that `receive::publish_objects` attaches to the capsule;
   multipart state lives under
   `.crab/http-server/v1/s3-uploads` in the storage root. An organization
   turns S3 off with `s3_access` in its repository policy, which admission
   reads as `app::Membership::s3_access`.
3. `crates/crab-server/src/app.rs` — `admit / repository`: request repository/principal boundary and error mapping.
4. `crates/crab-server/src/auth/mod.rs` — `Authentication`: identity and configuration; `auth/principal/` owns account-bound credentials and credential ceilings; `auth/state/` owns durable sessions, `auth/http/mod.rs` owns login/session endpoints, and `auth/connections/provider/` bounds provider requests.
   `auth/personal_tokens/` owns account-bound personal access tokens for
   GitHub clients: issue, list, and revoke from a browser session only, and
   verification against the account revision pinned at issuance. Tokens
   carry no OIDC group evidence; without `repo` scope they hold no member
   grant. The boundary accepts them only in the `Authorization` header of
   GitHub API requests and as the Basic password on Git transport.
   `auth/s3_keys/` owns account-bound S3 access keys with the same lifecycle;
   their secrets derive from the state key and a per-key salt, and only the S3
   listener resolves them. `auth/account_credentials.rs` owns the record,
   account UUID index, issuance, and revocation both families share. Session and
   PAT/S3 records now retain that UUID; Git credentials pin their parent account.
   UUID-global operator holds and qualified original-client provisioning each
   have fresh revision checks; qualified credentials pin both and retire old issuance.
   `auth/deploy_tokens/` owns administrator issue and revoke plus Git-only
   authentication of read-only repository credentials. The repository Cell
   stores versioned digests and expiry. Authentication verifies each transport
   request before binding the principal to that repository UUID.
   `auth/automation.rs` binds Git-only credentials to an Organization Cell,
   repository UUID, and current ownership epoch. Its independent grant stays
   out of human membership and ruleset bypass. The Organization Cell owns
   issuance, token ceilings, revocation, and audit.
   `auth/accounts.rs` owns durable UUID suspension and independent provisioning
   revisions, exposed through private `server/management/accounts.rs` and the
   `accounts` CLI. `accounts/preparation.rs` alone copies retained opaque v1
   state through exact existing Directory origins and certifies the complete
   inventory. Public admission stays closed for unmapped or conflicting state.
   `auth/scim/` owns the bearer-only user directory and its durable pending
   change. Reconciliation advances original-client provisioning evidence while
   preserving independent UUID-global operator holds and the original roster
   namespace; scoped connection provisioning remains a later cutover.
   `auth/scim/groups/` owns the durable group roster and link intent.
   `cells/organization/teams/sync.rs` versions and projects membership into the
   ordinary roster, checking the current owner on link changes and fencing
   delayed refreshes by link generation and group revision.
   `cells/tenant/` owns the new private customer authority: explicit bootstrap,
   current administrators, account eligibility/incarnations and transactional
   audit. `server/management/tenants/mod.rs` and `cli/tenants.rs` expose private
   administration. Tenant checks precede native receipt replay.
   `cells/organization/tenant.rs` owns the immutable customer binding and
   Organization audit; private binding checks Tenant administration first.
   Tenant availability and active-account eligibility cap shared repository,
   organization, discovery and lifecycle admission. Required tenant SSO,
   machine approvals and complete worker trust enforcement remain later gates;
   see the identity plan and progress ledger before making support claims.
   `auth/connections/` owns configured OIDC/GitHub clients, bounded provider
   transport and tested runtime snapshots. Directory reserves immutable
   platform/tenant ownership of each connection UUID. Platform test/activate/
   disable and revision-bound login use native runtime authority; Tenant drafts
   remain private configuration until tenant policy is implemented.
   `auth/http/connection_routes.rs` exposes paginated platform login choices;
   connection-specific callbacks validate the saved revision and opaque state
   before exchange. Sessions and derived credentials retain qualified bindings,
   source and runtime evidence; authority outages propagate rather than becoming
   anonymous access. No configured-single-client runtime fallback remains.
   `cells/directory/identities/` owns immutable qualified account bindings,
   current incarnations and audit. `auth/identity_links/` composes the one durable
   flow for public linking: fresh authentication through an existing same-account
   OIDC binding, then target identity possession. GitHub-only accounts require
   audited private operator recovery. Email, display names and GitHub OAuth never
   substitute for signed OIDC authentication time. Uncertain commits preserve the
   exact native input and transport identity; current own-account result reads
   recover facts without adopting a newer session or authority revision.
   `identities/preparation/mod.rs` owns bounded retained-source preparation and
   its new-origin fence. `auth/accounts/original_source/` binds the original
   client and every retained authority namespace to its physical storage target.
   Serving never enrolls an identity from an ordinary read or retargets that
   certificate. Original-only SCIM/group authority remains separate from future
   tenant/connection-scoped provisioning.
   `auth/backchannel_logout/` owns verified source-qualified logout and action
   proof retirement. The prepared original source retains the shipped v1 replay
   reservation; independent connections have qualified replay keys. Completed
   logout reservations survive session-format changes and cannot retire fresh
   sessions or proof on duplicate delivery. No fallback lookup joins namespaces.
   `catalog/identity/mod.rs` owns retained subject/owner inventory. Private catalog
   preflight reads current Directory origins and checks archived account UUIDs;
   it never creates accounts or grants. Include transfers and deleted/retained
   state when replacing the catalog's identity authority.
5. `crates/crab-server/src/git/receive/mod.rs` — `receive / publish_objects`: bounded native receive and publication orchestration.

Trace one path: `crates/crab-server/src/main.rs` → `src/cli/mod.rs` → `serve` in
`crates/crab-server/src/server/mod.rs` → router/handler composition.
Receive continues through `crates/crab-server/src/git/receive/mod.rs` to the
shared publication owner `crates/crab-write/src/journal.rs`.

The Cell repository facade in `src/cells/repository/mod.rs` exposes typed
operations. `models.rs` owns common records/inputs; `issues/` owns issue and
comment operations, `reads.rs` owns snapshot presentation reads and `lifecycle/`
owns canonical close reasons/times and explicit bounded preparation.
`api/issues/templates/` owns the default-branch template chooser, bounded Git
file reads and signed defaults for issue submission. Inheritance uses a
readable `.github` repository in the same namespace and binds the proof to
that source. The ordinary native issue creation transaction owns the receipt.
`issues/pins/` owns the independently versioned, three-slot
repository pin collection and permanent submissions; `api/issues/pins/` enriches
its bounded current issue summaries and composes current Write capability. Tests stay
with that owner. Private preparation is `cells prepare-issue-state`. Feature commands and their persistence helpers live under
`checks/`, `labels/`, `statuses/`, `settings/`, `releases/`, and `pulls/`. Pull
readiness belongs to `pulls/readiness/`, reviewer invitations and fulfillment
belong to `pulls/review_requests/`, bounded reviewer summaries to
`pulls/reviewers/`. `pulls/rollups/` owns bounded current-head check/review summaries;
`api/pulls/rollups/` captures selected source refs once for both list kinds and
checks source versions before composition. Outstanding request counts live in
the transactional discussion projection. `pulls/reviews/` owns submitted review commands; `reviews/dismissals/` owns
canonical dismissal SQL, effective detail reads, and permanent recovery. Public
review presentation uses these native records directly in `api/pulls/reviews/`.
`cells/repository/pulls/head.rs` commits and records a PR head switch.
`api/pulls/branch_update/replacement.rs` recovers that switch from the Git
publication receipt and holds both comparison tips and the new ref through
the Cell mutation.
`cells/repository/pulls/auto_merge.rs` owns durable PR auto-merge requests.
Jobs pin account UUIDs; provider authors remain attribution. Automatic branch
cleanup pins an account or explicit local authority. `app::membership` checks
registered non-interactive accounts again at publication.
`cells/repository/worker_accounts/mod.rs` owns bounded legacy-job preparation only.
Its pure KV operations stay available before typed queue-index backfill. Preserve
all active/stopped/prepared/pending payloads and Git receipts; never add a serving
fallback or choose a worker account from recorded claims during execution.
`git/receive/push_attribution.rs` records the exact planned Git transaction
and committed predecessor under the ref and policy leases. Attribution checks
durable upstream Write access, including for private fork pushes. The active
request follows a continuous chain from its saved ref version. Final merge
publication revalidates that version while holding the comparison leases.
`cells/repository/collaboration/links/closure.rs` captures opt-in issue closures
under the Git publication policy lease and applies them at native merge
completion. `links/keywords.rs` interprets closing references in Markdown prose.
`links/commits.rs` reserves issue closures discovered by the exact default-ref
visibility walk and applies them once the publication receipt proves the ref
edit. `repository/commit_closures.rs` reconciles live and interrupted writes.
The discussion index projects pending references by base ref and completed
references from the publication snapshot used for receipt recovery.
`api/pulls/auto_merge/worker.rs` sweeps waiting requests and uses the standard
merge admission and publication under the per-PR merge lease. FIFO queue
entries share this worker. The Cell assigns order per target branch, admits
tests within the configured build window, and guards merge reservation for
the first entry. `auto_merge/queue.rs` reconciles candidate checks and retries.
A merge-when-ready request waits outside the queue index. The worker rechecks
its exact head and current eligibility under the ref and ruleset leases.
The Cell allocates its position and transitions the active request together.
The discussion index captures queue membership in the same admission or
removal transaction. Format 18 preparation backfills from active jobs.
An administrator's priority change advances the branch queue's order
revision in the same Cell transaction as the move. Candidate sources, CI
admission, and begin-merge compare that revision so a stale worker cannot
publish or remove an entry for a superseded order. A pending publication
prevents reordering until it settles.
Classic branch protection and active branch rulesets can require queues.
Classic transitions share the branch ref lease with publication. Ruleset
settings and final branch publication share a repository or organization
policy lease after any ref leases. Default-branch changes hold the same lease
because they affect ruleset matching.
`api/pulls/candidate.rs` prepares and describes the exact commit used for
prospective CI. The build prefix must connect current candidate refs to the
live base. Settings revisions bind queue entries to their effective method,
including after removal of an exact branch override.
Linear candidates carry source comparison metadata on their tip. Git receive
owns the reserved ref and leases the target, prospective parent, and PR head.
`api/integrations/` binds signed workflow reports to the current candidate.
`collaboration/mentions.rs` queues mentions, review requests, and assignments
in the native transaction that writes the source activity. `server/mentions.rs` expands current eligible
recipients and delivers to the Directory inbox before acknowledging the event.
`api/notifications/` rechecks access before exposing source links or titles.
`cells/directory/notifications/email/` owns verified address binding,
versioned opt-in, and the transactional email queue. Its consent owner pins native
connection/binding facts and independent lifecycle revisions; private preparation
alone converts retained original consent without changing source bytes.
`server/email/mod.rs` rechecks
current delivery authority and sends generic inbox links with durable
provider idempotency keys. `server/email/transfers.rs` discovers committed
personal transfer offers from the catalog. Directory receipts fence replay,
and the sender checks the exact pending offer again before delivery.
`cells/directory/organizations.rs` stores account-to-organization candidates
before bootstrap or invitation commits. Live Organization Cell reads own
disclosure and email eligibility. Discovery starts with fresh organization
state. `cells/organization/repository_policy.rs` owns repository creation and
baseline access policy. Git publication and policy writes share the existing
organization ruleset lease.
`cells/organization/properties.rs` owns required defaults and repository
overrides. `api/organizations/properties.rs` rechecks the repository grant and
projects only effective values for public-only readers.
Property validation requires explicit values for eligible fields on new
organization destinations and property saves. The stored default still applies
to repositories without an override.
`cells/organization/repositories.rs` binds initial property values to the
creation ticket. Browser creation holds the organization policy lease through
catalog reservation and value initialization. Publication follows.
Organization Git imports bind the submitter and property values to the saved
job. `git_import/authority.rs` applies current creation visibility policy to
the acting member and initializes values under the policy lease before Git
receive evaluates property-targeted rulesets. Owners can recover a job for
another member without replacing the original creator grant.
`api/repository_transfer/` prepares selected destination property values in
the receiving Organization Cell. The catalog's ownership CAS selects the
prepared key. A failed transfer attempt cannot change live values.
`api/organizations/collaborators.rs` groups direct catalog grants for owners
and checks them against current Organization Cell membership. It rechecks both
snapshots before returning a page. Repository access edits still use the
revision-guarded repository membership route.
`api/organizations/collaborators/removal.rs` signs the reviewed selection
against both revisions. `catalog/outside_removal.rs` commits revocations across
live and deleted repositories and their audit receipt in one CAS. Membership
changes, invitation decisions, and ref publication share the organization
policy lease with this write.
`catalog/membership_changes.rs` commits departure grant edits and their recovery
record together. `api/organizations/membership_changes.rs` finalizes the exact
member incarnation under the organization policy lease. Owners remove or convert
members. A member may remove only themselves (`Departure::is_self_removal`) and
read only their own member record. Rejoining consumes the
archived grants after exact invitation consent. Compare repository ownership
epochs and preserve newer direct grants. Team commands and provider projection
share the lease so conversion captures current team roles.
Personal private forks keep their account address and inherit the source
organization's authority. Fork publication verifies source access under the
organization lease and captures the current base grant in the catalog commit.
Foreign organization forks use the destination catalog owner and source UUID
independently. Admission checks both authorities and final ref publication
holds both organizations' policy leases in UUID order. This keeps upstream
deletion and detachment serialized with fork writes.
Organization members can fork when the destination allows private repository
creation. `repository/access.rs` grants the creator Write through current
destination membership and upstream read access. Membership departure
clears the grant, and organization fork job status requires upstream read.
Public forks use their destination's own grants and rulesets. Source
visibility changes and deletion atomically move ready forks to a separate
public network and release pending reservations.
Later policy edits leave that grant intact while current membership and team
grants still apply. `app::require_related_read` checks the upstream grant
separately before fork actions read or publish upstream data. Member removal
moves their personal forks into catalog tombstones. Reinstatement checks source
ownership and restores the same UUID.
`cells/organization/invitations.rs` owns the reinstatement window and binds a
restore offer to the exact removal version. Only recipient acceptance may
reactivate eligible manual team edges. Removing or converting a member also
cancels their pending invitations in that membership transaction. Identity
provider sync owns managed rosters and clears dormant edges before unlinking a
team.
`cells/repository/integrations.rs` owns GitHub Actions connections, delivery
receipts, bounded accepted-delivery history, and workflow attempt ordering. It
reads active providers and their exact-commit results from one snapshot for merge
admission. `api/integrations/`
owns signed GitHub deliveries, operator-bound workflow dispatch, and scoped Git
checkout. The operator App webhook authenticates before resolving an exact
installation/repository/workflow binding. The Repository Cell keeps standalone
and App results separate so a signing authority change requires a new result. Dispatch reservations and run binding live in
`cells/repository/integrations/dispatches.rs`.
`cells/repository/webhooks.rs` owns destination-bound subscriptions, leased
deliveries, and bounded completed history. `webhooks/events.rs` owns typed
event operations, `webhooks/catalog.rs` supplies the UI and validation catalog,
and `webhooks/producers.rs` adapts committed native mutations. Operation filters
are enforced at the final queue boundary, including sync expansion.
`server/webhooks.rs` rechecks each
approved destination before signing and sending. Public Git ref writes from HTTP Git and the browser
reserve before publication and recover through the immutable plan receipt.
Branch/tag `create` and `delete` events share that reservation and verify each
ref against the committed plan. `api/integrations/outbound_tests/refs.rs` covers
independent subscriptions, multi-ref Git pushes and automatic browser delivery.
`webhooks/sync.rs` expands committed branch updates into signed PR deliveries
using bounded open-pull pages. A private fork reserves this work in its upstream
Cell. Page advancement and delivery records commit together. PR, issue,
top-level comment, and review mutations queue events in their own Cell
transaction. Private pending reviews queue only on publication.
Private `cells prepare-review-state` installs the empty feature relation on
existing repositories, without rewriting reviews or receipts. `reviews/pending.rs`
owns private drafts and atomic review publication through the existing review
and thread writers. Review threads belong to `pulls/review_threads/`.
`api/pulls/review_threads/suggestions.rs` builds a single expected-head Git
commit from versioned review suggestions. The actor and exact batch bind the
Capsule plan. Retry reads its durable branch receipt before checking live tips.
`recent_pushes.rs` keeps bounded actor-scoped native push intents.
`git/receive/recent_pushes.rs` records candidates before Git publication.
`api/pulls/recent_pushes.rs` checks committed receipts and live ref transactions
before offering comparison links. Intent recording is advisory for Git receive.
`pulls/branch.rs` owns open-comparison lookup by repository-qualified head and
base. PR creation checks it inside the Cell transaction and records duplicate
rejections through the existing submission ledger.
`pulls/viewed.rs` owns actor-scoped review progress,
bound to stable comparison file identities. Browse projection reads and
writes belong to `projection/`. `dispatch.rs` alone decodes operation IDs. `search/` owns the shared issue/PR
query grammar; `search/results/` owns tagged issue/PR results and the mixed
list operation; `search/counts/` owns exact integer comment/reaction/interaction
comparisons and ranges over the transactional index; `search/navigation/` owns query edits and state destinations;
`search/index/` owns transactional projections, full counts,
sorting/query-bound cursors, and explicit bounded preparation; `search/completion/` owns repository-scoped
suggestions and browser UTF-16 replacement ranges. `search/milestones/` owns
milestone projection/catalog reads, grammar-preserving facet destinations and
the native choice read. `search/people/` owns qualified identity digests, public name validation and
shared resolved bindings. `search/authors/` owns global author-facet destinations
and personal-view selection. `search/contributions/` owns per-contribution qualified
identities, text/FTS maintenance, canonical deletion triggers and bounded five-source rebuilding;
`search/text/` owns field scopes, text predicates and relevance SQL;
`search/reviews/` owns reviewer predicates, transactional
review/request projections and bounded rebuild source cursors. Team predicates
project pending PR requests under the same index generation and use current,
viewer-scoped organization bindings from `api/discussion_search/review_teams.rs`.
Its `status/`
owner binds source epochs and effective branch rules for repository-wide review
status predicates and grammar-preserving menu choices; tests stay beside it.
`search/assignees/` owns stable-ID predicates, resolved binding validation,
historical snapshot choices and personal selection; `api/discussion_search/assignees/`
resolves handles/current accounts and composes authorized filter choices.
`search/labels/` owns bounded active-label choices and
include/exclude/no-label transitions; it reuses the canonical label decoder.
`search/navigation/` shares global-conjunction extraction, bounded destinations
and choice records between facets and state controls. Canonical milestone
commands update that projection in their transaction; assignment changes dirty
the discussion projection. The HTTP
choice endpoint stays with other search reads in `api/discussion_search/`.

`pulls/lifecycle/` owns canonical close/merge-completion times and a consistent
pull-detail read. `collaboration/lifecycle/` shares bounded explicit preparation
with issue lifecycle metadata; each owner recovers only matching transition events.
Private `cells prepare-pull-state` prepares existing native repositories.

Collaboration documents live in `cells/repository/collaboration/`. `creation/`
owns initial metadata validation, stable selection digest terms, terminal metadata
rejections and canonical initial milestone assignment. Both create writers commit
labels/assignee snapshots at version one; `api/discussion_creation/` resolves the
current roster and triage capability. Its tests stay with those owners. `state/`
owns atomic close/reopen with optional comments; `bulk/` owns bounded mixed-kind
selection and atomic metadata/state edits. `submissions/` owns their shared
applied/rejected decision storage with issue pins. Its `preparation/` alone reads
historical successful documents in bounded frames. Existing issue/pull state
preparation commands also prepare these ledgers; ordinary mutations require their
prepared format. Nested SDK scopes discard domain work before a terminal
rejection commits. State format-2 records remain unchanged by this extraction.
`api/discussion_bulk/` binds repository UUIDs, resolves current roster eligibility
and owns the bulk HTTP contract. It holds the organization policy lease when
applying issue types; the repository command checks the captured type assignment
versions and reuses the canonical issue-type projection.
`collaboration/locks.rs` owns versioned issue and PR conversation locks, their
deadlines and activity. `search/index/locks.rs` projects the persisted records
for indexed filtering. Ready format-14 indexes copy the lock records through
bounded format-15 preparation frames. Posting, edit, review batch, state-with-comment and reaction commands
read the parent lock before mutating. Published submission receipts remain
recoverable. `api/discussion_lock/` resolves current role authority for locks.
`collaboration/minimization.rs` owns per-contribution visibility and activity.
The API checks the same discussion moderation roles, and contribution responses
read visibility in the batched reaction summary query. A hidden review stays part
of the merge decision and a hidden thread stays part of conversation resolution.
`collaboration/edit_history.rs` records prior text and attributed tombstones.
The native body and inline suggestion writers own history capture. The HTTP
owner enriches editors and checks current membership before returning text.
Retained text is available only through the addressed revision's authorization.
`auth/oidc/` owns verified signed group claims and their bounds; group-backed
sessions have a fifteen-minute ceiling. `auth/principal/` resolves individual/group
role union against current repository ACLs and intersects Git token scope.
Mention autocomplete probes durable sessions for qualified profile candidates
and applies the same group grant rule against the latest repository ACL.
`catalog/` owns atomic complete ACL edits and the audit outbox; `api/members/`
and `packages/ui/src/features/settings/groups.tsx` compose access administration. SSO groups do
not grant native Organization or team authority. Tests stay with these owners.
`api/organizations/repository_access.rs` composes an owner-only member
grant inspection from a catalog revision and the Organization Cell's current
team memberships. Its native read shares the same team-epoch predicate as
repository authorization. The public view omits provider identity and claims.
`api/organizations/audit/` pages and exports owner-only audit history from
immutable Organization events and catalog membership events. `catalog/audit.rs`
records event-time scope and chain links in the catalog CAS outbox. Never
infer a historical organization from a repository's current placement.
`api/catalog.rs` composes personal and organization repository creation using
the durable catalog reservation and shared Git and Cell initializer.
`cells/organization/repositories.rs` records owner-authorized submissions.
The catalog's explicit organization UUID owns the repository relationship.
A personal namespace is the account's Directory username, or its derived
`user-<id>` namespace. The catalog's `personal_owner` or `fork_owner` binding
owns it, and validation keeps one account per owner address. Never infer
ownership from the address alone.
`api/repository_transfer/` checks the current source and destination authorities.
Its account admission shares the fresh Directory credential check with repository
grants and discovery. UUID-addressed visibility and deletion/restoration reuse it;
lease-protected publication repeats it without enrolling a replacement account.
Its incoming view reads pending offers from the current catalog and applies
recipient and organization-owner checks independently of source access.
`catalog/transfer.rs` commits consent, the complete address and grant change,
and the membership audit together. `catalog/rename.rs` owns historical addresses.
`repository/access.rs` resolves current owner grants, and `app::membership`
applies them alongside repository members and groups across browser and Git.
`git_import/jobs/` owns durable import status under account, local or organization
authority, saved destination UUIDs and worker heartbeats. The job binds visibility
and fork branch selection to the import intent. `jobs/preparation/` alone reads
retained v1 jobs; its private inventory checks source/receipt/target coverage.
`inventory/certificate/` persists CAS checkpoints for two complete ordered
coverage passes. It binds source bytes, frame and saved destination without
enrolling accounts. Original writers must stay drained. `server/identity_preparation/`
composes catalog and import readiness for HTTP, S3, health and application startup;
catalog installation cannot override pending import certification. Its per-process
lock serializes import probes and certification. `server/identity_source.rs` owns
the shared original-client fingerprint used by preparation and runtime admission.
Other identity authorities still need their complete-source cutover proof.
`git_import/workflow.rs`
publishes the selected visibility at catalog readiness after snapshot verification.
`api/fork_sync.rs` and `git/receive/fork_sync.rs` copy a missing upstream
branch or fast-forward an existing one under the upstream ref lease. Copy
receipts bind the requested tip and expected absence to a submission UUID.
`api/write.rs` owns the shared proven-rejection response marker.
`api/discussion_state/` owns current membership and state HTTP composition.
`server/http/boundary.rs` binds browser mutation headers to the stable repository
UUID before domain effects; the public catalog exposes that UUID. The admitted
principal retains its repository constraint across route/grant refreshes, including
local trust and case-insensitive membership resolution.
Plain and combined comments share their canonical issue/PR writers. Its `target.rs`
owns shared discussion addresses, `activity/` owns append-only events and subject
indexes, and `reactions/` owns actor membership/counts. Activity append calls stay
inside domain commands so their SQL/KV changes and events commit together.
`conversation/` owns the chronological contribution/event reference index,
bounded before/after/focus reads, and explicit restartable preparation under the
shared discussion-index lifecycle. `api/conversation/` enriches these native
windows with public authors, reactions and selected-head review freshness.
`links/` owns versioned issue/PR relationships and both subject indexes; its
single activity event is indexed into both timelines.
`dependencies.rs` owns the versioned issue graph, its active direction indexes,
and bounded cycle checking. It shares one dependency event between both issues
and computes blocked status for issue and Project reads in the source snapshot.
`duplicates.rs` owns typed duplicate marks and event-bound undo; the canonical
issue and PR comment writers call it before their native receipts commit.
`collaboration/mentions.rs` records Markdown mentions with the source body.
`collaboration/mention_settings.rs` owns versioned aliases. `server/mentions.rs`
delivers the durable outbox to `cells/directory/notifications.rs`.
`collaboration/watches.rs` owns private repository and discussion preferences
and their active watcher indexes. `collaboration/watches/discussions.rs`
reads current follows by paging the canonical discussion keys.
`collaboration/watches/chronology.rs` owns the private origin-time index.
`api/notifications/discussions/timed.rs` merges authorized Repository pages.
`collaboration/watches/publications.rs`
owns release watch activation and the publication outbox. Release completion
queues the notice in its publication transaction. `api/releases/notes.rs`
composes canonical completed pull merges with a pinned Git ancestry range
for the editable release preview. Its `notes/configuration.rs` reads categories
and exclusions from that target commit and resolves current label and author
identities. Activity writes enroll participants under
their qualified identity before scheduling delivery. Watch outbox events carry
the activity number and advance by bounded pages after Directory delivery.
The mention outbox pins enrollment sources to committed activity and gates
later watch pages until the inbox delivery and follow commit. The Directory
groups inbox entries by typed discussion. Issue transfer receipts capture
mentions from the source description. Destination publication enqueues them
in the same transaction that installs the issue. Transfer inbox entries
carry their source repository and require current grants to both repositories
for delivery, viewing, and triage. An opted-in email uses the same notice ID.
The sender rechecks both grants and the destination issue before sending an
authenticated inbox link. `api/issues/transferred.rs` follows committed issue
moves to the published location and rechecks every traversed repository grant
before disclosure. `notifications/triage.rs` binds all
selected rows to observed activity in one transaction. `notifications/filing.rs`
retains saved and completed conversations with private activity-order indexes.
`notifications/filters.rs` owns account-private, revisioned inbox filters.
Applying a filter uses the ordinary inbox query and its current repository
grants. The filter stores repository and organization IDs without labels.
Author filters bind the viewer or public actor ID to a qualified identity.
The Repository Cell matches the original discussion or release author.
`notifications/retention.rs` sweeps expired completions and fences replay.
`collaboration/watches/inbox.rs` commits inbox dismissal with the Repository
watch preference. `api/notifications/` checks repository access and mute state before listing
entries or changing their state.

The native runtime lives in `src/cells/runtime.rs`; `src/cells/client.rs` owns
the authority-checked `CellClient` and target-bound read receipts.
`src/cells/application.rs` owns shared `Transaction`, replay dispatch and the
output gate. `src/cells/address.rs` identifies Repository, Directory and Organization targets;
commands and reads declare their native class. Repository initialization lives
in `src/cells/repository/schema.rs`, using the canonical `src/cells/schema.sql`.
`cells/repository/assignments/` owns stable actor references and name snapshots;
its `migration/` alone reads retired subject bytes and performs bounded explicit
conversion. `api/members/roster.rs` binds current member UUIDs to qualified private
accounts and public candidate profiles for assignments and reviewer selection.
`api/pulls/reviewers/` composes current-head status and public participant pages;
`repository::ref_oid` uses the selected-ref data plane without opening packs.
`api/assignees/resolution.rs` owns assignment selection limits and historical
assignee presentation. Both refresh grants after Directory reads. Private
assignment inventory/migration live in `server/management/assignments.rs` and
`cli/assignments.rs`. `src/cells/directory/` owns qualified private account identities and optional
public profiles. `accounts/` owns stable UUID registration; `profiles/` owns
chosen names/handles and immutable submissions. `migration/` alone reads retained
formats 1 and 2, with bounded, restartable format-3 conversion and historical-input
tests. Finish the tagged in-progress format-2 preparation with its original binary.
Private status/migration/registration are in `server/management/directory/mod.rs` and
the `cells` CLI. Registration does not grant permissions.
`cells/directory/lookup/` owns bounded qualified account-ID reads and public
profile reads by qualified key or actor UUID. `cells/directory/search/` owns bounded indexed handle resolution
and completion. Handle completion returns bounded public matches plus an exact
truncation flag. `api/discussion_search/people/` resolves the shared author/reviewer/commenter name union
before native reads and composes public choices with final membership checks.
`api/discussion_search/authors/` and `reviews/` own their filter endpoints. `api/profiles/attribution/` deduplicates discussion authors into one
Directory read for lists, details and conversation responses; handlers recheck
durable membership afterward. `api/issues/view.rs` owns issue/comment JSON
presentation. Issue content edit admission separates author or Moderate
authority from Triage state changes. The native transaction attributes edits
to the current editor while preserving the original author.
`cells/directory/issue_views.rs` owns account-private issue searches keyed by
account and repository UUID, with collection versions retained after deletion.
`api/issues/views/` derives both scopes from authentication/current repository
access; read membership permits saving a private view.
`cells/directory/saved_replies.rs` owns account-private versioned snippets.
It and native avatar/review-availability operations use account UUIDs, require
registered accounts and retain their UUID-addressed data. HTTP handlers derive
that UUID from the current credential; preference writes never register identities.
Profile creation/editing also require registered UUIDs; local profile submission
alone performs explicit operator enrollment. Retained origins select historical
submission digests and catalog namespace ownership; linking cannot add/change an
existing UUID's origin. Do not reconstruct account ownership from login claims.
Catalog grants and worker ownership still need their separate UUID cutover.
`cells/repository/collaboration/attachments.rs` owns draft reservations,
claims in the discussion transaction, and sealed cleanup records.
`api/discussion_attachments/` owns current grants, bounded transfers,
and expiry collection. It shares staging and hashing with release assets
through `api/asset_transfer.rs`.
`api/discussion_search/composer.rs` resolves cross-repository references
against the target grant and opens UUID-bound typed links.
`cells/organization/` owns native organization metadata, membership tombstones,
versioned invitation decisions, indexed roster pages and transactional audit.
`cells/organization/teams/` owns team hierarchy, current-incarnation direct
memberships, visibility/creation policy, bounded explicit preparation and permanent
applied/cancelled submissions. `api/organizations/teams/` owns its browser contract
and revision-checked profile enrichment. `api/notifications/team_requests.rs` pages
Directory candidates and rechecks review authority in each Organization Cell.
Schema 3 requires fresh Organization Cell UUIDs. Ordinary serving never installs
feature DDL.
`api/organizations/` owns account-to-actor resolution, late permission checks after
Directory enrichment and browser routes. Its `POST /api/organizations` lets a
registered signed-in account found an organization as first owner, recording the
Directory candidate before Bootstrap. Operator bootstrap for an exact qualified
account belongs to `server/management/organizations.rs` and
`cells bootstrap-organization`.
Membership checks run inside the shared native transaction before receipt replay;
repository grants stay catalog-owned. Public sessions and Git tokens cannot
bootstrap authority.
`catalog/` binds repository and organization UUIDs and audits grant replacements.
`api/catalog.rs` reserves browser-created organization repositories under the
organization policy lease. `catalog/mod.rs` applies the reserved visibility at
the same catalog write that makes the repository ready.
`auth/principal/` caps effective roles by credential scope.
`app.rs` composes current native team and catalog grants for every request.
`api/members/team_access.rs` authorizes team grant management for current
organization owners. The native team membership and grant-name read stays in
`teams/`. The owner editor lives in `packages/ui/src/features/settings/team-access.tsx`.
`src/api/profiles/` exposes session-authenticated profile reads/edits without
exposing authentication claims. `src/server/management/directory/mod.rs` owns explicit
private initialization; serving never creates its schema implicitly. HTTP authorization and
Cell error mapping stay in `src/app.rs`. No previous-runtime readers or serving-time
catalog/session migration paths are supported. Private catalog preparation alone
reads retained schema 3; ordinary serving refuses it.
`packages/ui/src/lib/api.ts` owns the shared fetch/error/timing policy and its
private transport loader. Current-account views inject `privateRequest` into
`useRequest`; the account-keyed application Fragment resets local state but
cannot partition a globally shared pending transport. Keep public profile and
author-completion sharing separate from private account reads.

`github/` owns the GitHub-compatible REST (`/api/v3`) and GraphQL
(`/api/graphql`) surfaces that GitHub clients such as `gh` use. `native.rs`
dispatches each operation in process to the native routes through the shared
boundary with a `Delegated` principal, so repository admission, grants,
archive checks, and Cell transactions keep their native owners; never add
repository policy here. `graphql/` is the bounded parser, validator, and
executor; `schema.graphql` is the served GitHub subset, and a field missing
from it fails with GitHub's own validation message, which gh uses for
feature detection. `objects/` resolves GitHub types from native JSON, and
REST endpoints in `rest.rs` run internal GraphQL documents against those same
resolvers. `ids.rs` owns opaque node IDs, which embed repository UUIDs.
`COMPATIBLE_VERSION` is the GitHub Enterprise release reported to clients;
changing it changes which gh features run. Git also answers at GitHub's
`/{owner}/{name}.git/` layout (`git::transport_tail`), which gh builds clone
URLs from.

## Module layout

- Use `<component>/mod.rs` for every component with child modules; keep its
  implementation, submodules, and tests in that directory. Avoid custom `#[path]`
  mounts and sibling `<component>.rs` entry points.
- `api/` owns browser HTTP feature handlers and route assembly; pull merge-tree
  mechanics live in `api/pulls/merge/`, comments in `api/pulls/comments.rs`,
  replies in `api/pulls/review_threads/replies.rs`, and thread persistence in
  `api/pulls/review_threads/`. `git/` owns native Git, object,
  receive, and LFS endpoints and their route assembly. `auth/` assembles login
  and session routes. `server/http/mod.rs` applies the common security boundary
  after merging these routers. Shared request policy remains in `app.rs`.
- `catalog/rename.rs` owns the versioned name and redirect transaction.
  `api/repository_name/` binds the administrative action to the durable
  repository UUID. Renames and name-changing transfers check the current
  name's active rules under the source policy lease before catalog publication.
  `server/repository_route.rs` rechecks current authority
  before serving historical addresses from the shared catalog.
- `api/repository_metadata/` authorizes description and topic edits under
  the catalog CAS. The original description stays bound to creation replay.
  Maintain can edit repository metadata and ordinary PR merge options. Queue
  and automatic head deletion settings stay with the administrator boundary in
  `api/pulls/merge_methods.rs`. `api/pulls/head_branch/` shares the publication
  boundary for manual and automatic deletion. The merge transaction promotes
  cleanup to pending work after Git publication. The worker rechecks the source
  setting generation and visible ref transaction under Git publication leases.
  `head_branch/stacked/` reuses the base change transaction for stacked pulls.
  Stock Git and the branch list resolve a base only from same-repository merges
  of the branch and exact commit being deleted. The branch list uses the
  existing pull request deletion action with its confirmed impact. Git pushes
  lease the combined ref set and commit all dependent comparisons together.
- `api/catalog_browse/` filters, sorts and pages catalog matches. Reuse `api/catalog.rs`
  for current direct, group, organization, and fork grants, topic metadata, and
  the catalog's committed metadata update time. Browse reads lifecycle settings
  only for the result page and rechecks access before
  returning results and continuations.
- `api/code_search/` searches authorized Git snapshots under bulk read
  admission. Repository searches bind the UUID, commit, and query filters.
  `api/code_search/qualifiers.rs` owns the bounded Boolean grammar, term
  predicates, and regex compilation. `code_search/evaluate.rs` evaluates the
  same query at repository, path, index, and verified Git boundaries. Keep
  unknown evidence under negation and apply trigram pruning only to byte runs
  required by every match after parsing flags and Unicode case folding.
  The indexed reader bounds path rows for Boolean and regex queries.
  Workspace search reuses the catalog's current grants and the same bounded
  Git scans. Its cursor also binds the actor and readable repository scope.
  `repository/code_index/` publishes the bounded, checksummed default-tree
  artifact through the background lifecycle. It stores paths and separate text
  and definition filters. Search verifies candidates against the pinned Git tree
  and reparses definition locations using `code_index/symbols.rs`. Reuse filters
  by blob and parsing language. Change the artifact version if parser upgrades
  change which definitions the filters can rule out.
  Missing or stale derived data leaves the authorized Git scan available.
- `api/contracts.rs` exports the public identity/access/organization/team wire
  types to `packages/ui/src/lib/contracts.ts` during tests. Update the actual
  Serde owner, regenerate with `npm run contracts:generate` in `packages/ui`,
  and verify with `contracts:check`; never hand-edit generated declarations.
- `repository/` owns pinned reads, catalog materialization, maintenance, and
  browse projections. Its `settings.rs` supplies policy to both browser and
  native Git paths. `catalog/` owns durable catalog persistence and membership.
- `peer/` owns private transport with TLS in `peer/tls/`; `server/` composes these
  owners and manages ordered startup/shutdown.
- Keep unit tests with their module. Put larger suites in `<component>/tests/`;
  share only reusable setup through `src/tests/`, gated by `cfg(test)`.

## Common changes

| Task | Start here | Also inspect |
| --- | --- | --- |
| HTTP receive | `crates/crab-server/src/git/receive/mod.rs` | `crates/crab-write/src/journal.rs` |
| Content reads | `crates/crab-server/src/api/contents.rs` | `crates/crab-remote-git/src/snapshot/mod.rs` |
| Auth or routing | `crates/crab-server/src/server/http/mod.rs` | `crates/crab-server/src/server/http/boundary.rs`, `src/auth/mod.rs` |
| Read readiness | `crates/crab-server/src/repository/mod.rs` | `src/server/background.rs`, `src/repository/maintenance.rs`, `crates/crab-write/src/generation.rs` |
| Management and capacity | `crates/crab-server/src/server/management/mod.rs` | `src/server/capacity.rs`, `src/metrics/mod.rs` |
| Git imports and private organization forks | `crates/crab-server/src/git_import/mod.rs` | `src/git_import/source.rs` (validation), `src/git_import/native.rs` (diskless protocol-v2 import), `src/git_import/lfs.rs` (source LFS copy), `src/git_import/git.rs` (fork process isolation), `src/git/receive/fork_lfs.rs` (fork LFS copy), `crates/crab-remote/src/prepare/capsule.rs` (shared Xet verification), `src/catalog/mod.rs` (fork lineage and access) |
| Read-only pull mirrors | `crates/crab-server/src/git_import/mirror.rs` | `src/git_import/native.rs` (diskless sync publication), `crates/crab-remote/src/prepare.rs` (`plan_verified`), `src/git/receive/publish.rs` (read-only refusal), `src/catalog/mod.rs` (mirror upstream) |
| Fork branch synchronization | `crates/crab-server/src/api/fork_sync.rs` | `src/git/receive/fork_sync.rs` (upstream pack and branch lease), `src/git/receive/publish.rs` (policy and receipts) |
| Create a branch from an issue | `crates/crab-server/src/api/links/branches.rs` | `src/repository/development_branches.rs` (publication authorization and reconciliation), `src/cells/repository/collaboration/links/branches/creation.rs` (reservation and link), `src/api/links/branches/tests.rs` (Git and browser proof) |
| Open a pull request from a linked branch | `crates/crab-server/src/cells/repository/collaboration/links/branches/promotion.rs` | `src/cells/repository/pulls/operations.rs` (atomic promotion), `src/git/receive/publish.rs` (receipt recovery before merge closure) |
| Link an issue and a pull request across repositories | `crates/crab-server/src/api/links/cross_repository.rs` | `src/cells/organization/development.rs` (relationship and indexes), `src/cells/repository/issues/transfer/publication.rs` (stable issue origin) |
| Resolve qualified closing references | `crates/crab-server/src/repository/development_references.rs` | `src/cells/repository/collaboration/links/keywords/` (projection and publication), `src/cells/organization/development/descriptions.rs` (reverse index) |
| Fork pull request merges | `crates/crab-server/src/api/pulls/merge/mod.rs` | `src/git/receive/fork_merge.rs` (exact fork dependencies), `src/git/receive/publish.rs` (upstream policy and both ref leases) |
| Commit review suggestions | `crates/crab-server/src/api/pulls/review_threads/suggestions.rs` | `src/git/receive/publish.rs` (target lease and fresh review checks), `packages/ui/src/features/pull-requests/reviews/suggestion.tsx` (destination and commit dialog) |
| Browse APIs | `crates/crab-server/src/api/mod.rs` | `src/api/query.rs` (Git queries), `src/api/representation.rs` (encoding/ranges) |
| GitHub API and gh compatibility | `crates/crab-server/src/github/mod.rs` | `src/github/schema.graphql` (served schema), `src/github/objects/` (resolvers), `src/github/rest.rs` (REST shapes), `src/auth/personal_tokens/mod.rs` (credentials), `src/github/tests/` (gh documents and the real-CLI test) |

## Invariants

- Keep transport identity/session checks and repository authorization before storage or Git effects; inspect auth and app boundary together.
- The `provider-cdn` composition feature is operator-owned and bound to an
  exact native catalog placement. Attach it to verified browse and upload-pack
  readers. Catalog records, Cellar, receive, and maintenance use origin layouts.
  Source: `crates/crab-server/src/app.rs`.
- Git receive validation, publication outcome, and protocol acknowledgement are distinct steps; trace validate/publish and fault tests before changing error mapping.
  Source: `crates/crab-server/src/git/receive/mod.rs`.
- Repository operations and maintenance share long-lived runtime ownership; preserve explicit shutdown/draining when changing listener lifecycle.
  Source: `crates/crab-server/src/server/mod.rs`.

## Features and platform

`provider-cdn` adds operator-owned physical-object CDN bindings and the bounded
LFS read cache. `provider-cdn-qualification` enables the unqualified provider
transport paths for dedicated validation builds. Default release HTTPS routes
still require matching rows in `crates/crab-storage/src/cdn/qualified-scopes.txt`.
Logical-file browser delivery is separate: `[downloads]` configures its viewer,
and the supplied browser deployment profile currently targets CloudFront.

Both library and auto-discovered main binary exist. `crates/crab-server/build.rs` requires packages/ui/dist/index.html and rejects symlink assets. Build the frontend before any Cargo check/test/build for this crate; Node requirements are in its README.

The embedded UI's `packages/ui/src/app/session.ts` accepts one verified session
snapshot with an opaque read generation. Changed account/session scope aborts
shared pending reads before publishing that snapshot; `AppContent` owns the
reset read state. Project and Team command recovery owners remain outside that
read lifetime. Keep exact pending intent and journals account-bound across
session changes; do not cancel uncertain writes with discarded reads.

## Verification

Tests live under their owner: `api/tests/`, `auth/tests/`,
`api/<feature>/tests.rs` (larger suites such as membership use `tests/mod.rs`), `auth/<feature>/tests.rs`, `catalog/tests.rs`,
`cells/repository/<feature>/tests.rs`, `cells/directory/tests.rs`,
`cells/directory/profiles/tests.rs`, `git/receive/tests/`, `git/lfs/tests.rs`,
`cells/directory/lookup/tests.rs`, `cells/directory/search/tests.rs`, `cells/organization/tests/`,
`api/organizations/tests/`,
`cells/repository/search/authors/tests.rs`, `api/discussion_search/authors/tests.rs`,
`api/profiles/attribution/tests.rs`,
`api/pulls/tests/`, and `repository/tests/`. `server/peer_e2e_tests.rs`
exercises process composition and native peer handoff.
Shared setup lives in test-only `src/tests/`; feature suites never import
fixtures from another suite. HTTP fixtures and their deterministic identity
provider belong in `src/tests/http/`. Git commands/history belong in `src/tests/git.rs`,
server/Cell lifecycle fixtures in `src/tests/server.rs`, peer identities
in `src/tests/tls.rs`, and archive-race recovery checks in
`src/tests/archive.rs`.

Run from repository root; root `AGENTS.md` owns build directories and caching.

```sh
npm ci --prefix packages/ui
npm run build --prefix packages/ui
cargo test -p crab-server --locked --lib auth::http::tests
cargo test -p crab-server --locked --lib git::receive::tests
```

These are focused checks, not full runtime qualification. Use affected-consumer
checks and dedicated CI for broader behavior; existing interface/behavior slices
are in `crab/scripts/check-crate-interface-builds.py` and
`crab/scripts/check-crate-behavior.py`.

## Related documentation

- `crates/crab-server/README.md` — quick start and reading routes.
- `crates/crab-server/REFERENCE.md` — detailed contracts and qualification history.
- `crates/crab-server/Cargo.toml` — dependency and feature authority.

Read `crates/crab-server/build.rs` and `packages/ui/package.json` for embedding changes. Dedicated image/service proof: `.github/workflows/http-server-container.yml`; native fetch proof: `.github/workflows/git-protocol-v2-partial-clone.yml`. Browser UI changes require their own frontend checks. The explicitly ignored
`api::organizations::tests::browser` qualification requires `agent-browser` and
built embedded UI assets; it drives two real OIDC sessions through invitation,
consent and removal against isolated native Cells.
`api::members::tests::team_access_browser` uses the same browser fixture to
verify repository access before a grant, after saving it, and after revocation.
`api::tests::large_downloads::browser_downloads_large_lfs_and_xet_without_cdn`
is an explicitly ignored, local RustFS origin qualification. It drives directory
downloads over 2 GiB for both formats and verifies saved hashes and range resume;
`tests/qualify_browser_downloads.py` owns isolated storage setup and cleanup.
Its external scratch and evidence command are in `README.md`.
The sibling `browser_downloads_large_lfs_and_xet_through_cloudfront` case uses
real S3 and the deployed edge; `tests/qualify_cloudfront_downloads.py` owns its
AWS resources, HTTPS relay, deployment evidence and cleanup. Local policy tests
do not replace a successful native CloudFront run.

`tests/qualify_cellar_kubernetes.py` runs the Helm chart, container SIGKILL,
large-file transfer and complete-root restore on an explicitly selected
three-node Kind cluster. Local setup and proof limits live in `deploy/operations.md`.

Update this guide when entry points, ownership, invariants, features, or test
routes change. Keep detailed API preconditions in rustdoc rather than copying
them into a second specification.

`cells/repository/projects/` owns repository project definitions, typed fields,
saved views, item membership and draft conversion. Its `hierarchy.rs` owns
versioned issue parents, cycle/depth checks and canonical child progress;
`preparation.rs` alone installs the new feature for existing repositories.
`api/projects/` owns its repository-authorized HTTP routes and read enrichment
boundary. Native and HTTP tests stay with those owners. Private preparation
reuses `server/management/lifecycle.rs` and `cli/lifecycle.rs` through
`cells prepare-projects`. The browser owner is `packages/ui/src/features/projects/`;
its account/repository-bound command provider stays above route loading.
`cells/repository/projects/grouping.rs` owns advisory board column limits for
both Project scopes. Changes use the Project revision, submission receipt, and
history. Reordering uses the same boundary and requires an exact permutation
of the saved view UUIDs.

`cells/organization/projects/` owns organization project definitions, planning
properties, UUID-bound repository links/items, creator membership incarnations
and permanent submissions. `api/organizations/projects/` composes independent
source grants with bounded current work enrichment. `projects/access.rs` owns
Project base roles, membership-incarnation grants, and effective team access.
`api/organizations/projects/authority.rs` qualifies outside Project
collaborators against current direct organization repository grants. The
Organization Cell owns their per-Project role and prevents it from surviving a
new membership incarnation. Guest writes and qualification changes share the
organization policy lease used by repository access updates and transfers.
`projects/policy.rs` owns the organization default and binds confirmation to
the exact set of inheriting Projects.
Team Project listings and linking use the same Project policy and call the
team owner for visibility and current maintainer authority.
Repository Project discovery uses the existing link relation and rechecks
current repository access and ownership. Linking from a repository shares the
organization policy lease with ownership and repository grant changes.
The Project's default issue repository shares that lease. Its link and the
ownership-bound choice commit in the same native transaction.
Draft conversion reserves its item revision against edits and removal.
Only the destination issue receipt can replace its source and advance the
item revision in the Organization Cell.
Project access cannot authorize a linked repository. Both project scopes share
canonical source metadata in `cells/repository/projects/reads.rs`; never copy
source titles/states into organization records or treat project access as a
repository grant. Private preparation is `cells prepare-organization-projects`.
`api/organizations/projects/work.rs` resolves moved issues at their published
location and keeps their stored project address for planning edits.
The browser workspace lives under `packages/ui/src/features/projects/workspace/`;
its shared submission controller retains the original organization/account/body.

`cells/planning/` owns format-2 per-item revision tombstones, bounded preparation
and append-only project changes for both native project owners. Domain commands
append history within their transaction; ordinary reads require prepared format.
`api/projects/history.rs` and `api/organizations/projects/history.rs` enrich only
public actors and currently accessible sources. Browser history and saved-item
comparison live beside the shared project command controller; its per-account,
per-tab journal checkpoints immutable submissions before HTTP effects.
`draft-storage.ts` owns versioned draft envelopes and exact acknowledgement
cleanup; `drafts.tsx` restores captured form revisions and exposes scoped recovery.
Never rebuild a pending command from current form values or rebase a restored
draft silently onto the latest item/project revision.

`cells/repository/projection/` owns snapshot-partitioned Git browse data.
Its explicit `preparation.rs` rebuilds only derived tables; existing repositories
require `cells prepare-projection-state`. Preparation clears bounded full-key
batches before dropping empty old tables; populated-table DROP is unbounded.
Collection seals retired epochs and
deletes bounded child/node ranges before deleting their checkpoint. Never revive
a collecting epoch or replace this with a full attribution-graph traversal.
Unchanged-source reconciliation remains read-only while pending cleanup resumes.
