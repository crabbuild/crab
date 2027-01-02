# crab-server

Root `AGENTS.md` and `crates/AGENTS.md` apply. Read
`server/README.md` for crate usage.

Data Studio's Python example and its server test share the template under
`packages/ui/src/features/repository/datasets/`. Keep it in sync with the
dataset source API.

Path forms in this guide:

- Paths that start with `server/`, `crates/` or `packages/` are repository-root-relative.
- Paths that start with `src/` or `deploy/` are relative to `server/`.
- Other short paths, such as `api/` or `cells/`, are relative to
  `server/src/`. Rows in a table under a named directory are
  relative to that directory.

## Purpose

Owns the repository HTTP application, native Git endpoints, authentication,
and embedded React assets. It composes remote-git/read/write/storage APIs.
Shared Git and storage mechanics stay in their owner crates.

## Read first

Read `server/CELLAR.md` for native Cellar storage, lifecycle,
and migration limitations.

1. `server/src/main.rs`: thin binary entry. `src/cli/mod.rs` parses and dispatches commands.
2. `server/src/server/mod.rs`: `serve` composes the process and runs ordered shutdown.
3. `server/src/app.rs`: `admit / repository` owns the request repository/principal boundary and error mapping.
4. `server/src/auth/mod.rs`: `Authentication` owns identity and configuration.
5. `server/src/git/receive/mod.rs`: `receive / publish_objects` owns bounded native receive and publication orchestration.

Trace one path: `server/src/main.rs` → `src/cli/mod.rs` → `serve` in
`server/src/server/mod.rs` → router/handler composition.
Receive continues through `server/src/git/receive/mod.rs` to the
shared publication owner `crates/crab-write/src/journal.rs`.

![crab-server request path from binary to object storage](../diagram/crab-server/request-path.svg)

## Ownership map

One line per owner. Rules that span owners are in [Invariants](#invariants).

### Process and HTTP

| Owner path | Owns |
| --- | --- |
| `src/cli/mod.rs` | Command parsing and dispatch. ECS discovery and parser tests sit beside it. [Peer option tests](tests/peer.rs) run the binary with ECS discovery offline. |
| `src/cli/setup.rs` | Private single-container configuration and stable peer identity. |
| `deploy/entrypoint.sh` | Supervises the single-container server/proxy lifecycle. |
| `src/server/http/mod.rs` | Route composition. `server/http/mod.rs` applies the common security boundary after merging the `api/`, `git/`, and `auth/` routers. |
| `server/http/boundary.rs` | Binds browser mutation headers to the stable repository UUID. The public catalog exposes that UUID. |
| `server/http/owner.rs` | Proves which node owns a repository and forwards its requests there. Has the owner install accepted pushes when another node must read them. Every node answers `git-upload-pack` discovery itself after admission, because the answer names only what the server can do. Sends a Git request to the last known owner before this node checks it (`relay`), if this node admitted the same credential to that repository in the last ten minutes. |
| `src/repository/mod.rs` | Pinned reads and maintenance. |
| `repository/views.rs` | The last opened Git view of each repository, for its next request or push log session. |
| `repository/history.rs` | What each commit of a repository's long branch added, for later branches and tags at older commits. |
| `src/app.rs` | HTTP authorization and Cell error mapping. Composes current native team and catalog grants for every request. |
| `peer/` | Private peer transport. TLS lives in `peer/tls/`. |
| `server/` | Composes the owners above and manages ordered startup/shutdown. |
| `api/write.rs` | Shared proven-rejection response marker. |

### Authentication and credentials

| Owner path | Owns |
| --- | --- |
| `auth/principal/` | Credentials and UUID-bound current grants. Resolves the individual/group role union against current repository ACLs. Intersects Git token scope and caps effective roles by credential scope. |
| `auth/state.rs` | Durable sessions. |
| `auth/http/mod.rs` | Login/session endpoints. |
| `auth/transport.rs` | Bounds identity provider requests. |
| `auth/oidc/` | Verified signed group claims and their bounds. Group-backed sessions have a fifteen-minute ceiling. |
| `auth/personal_tokens/` | Account-bound personal access tokens for GitHub clients: issue, list, revoke, and verification. |
| `auth/s3_keys/` | Account-bound S3 access keys with the same lifecycle as personal tokens. |
| `auth/account_credentials/` | PAT/S3 per-credential authority, generation-bound discovery, exact non-secret request recovery, and explicit preparation. |
| `auth/accounts/audit.rs` | AccountV3 preparation, bounded source discovery, and exact event acknowledgement. |
| `auth/session_state/` | Identity markers, browser/Git child inventory, and generation-bound session and credential fences. |
| `auth/flows/` | Browser-bound sign-in claims, one-way admission, legacy retirement, and exact audit acknowledgement. |
| `server/security_audit/` | Shared bounded source delivery, including deleted Repository Cells when authentication is disabled. |
| `auth/deploy_tokens/` | Administrator issue and revoke, plus Git-only authentication of read-only repository credentials. |
| `auth/automation.rs` | Binds Git-only credentials to an Organization Cell, repository UUID, and current ownership epoch. |
| `auth/accounts/mod.rs` | Durable suspension revisions. Mutations go through private `server/management/accounts.rs` and the `accounts` CLI. |
| `auth/scim/` | Bearer-only provisioning endpoints, group-link consent, and actor-bound request recovery. |
| `auth/scim/issuer/` | Prepared issuer snapshot, desired state, captured work, fair continuation, and exact User deletion audit acknowledgement. |

### Git, receive, imports, and forks

| Owner path | Owns |
| --- | --- |
| `git/` | Native Git, object, receive, and LFS endpoints and their route assembly. Also answers at GitHub's `/{owner}/{name}.git/` layout (`git::transport_tail`), which gh builds clone URLs from. |
| `git/keepalive.rs` | Starts a slow push or fetch reply early and keeps its connection from going idle. |
| `git/clones.rs` | Packs that fetches with equal wants and haves share, and how long each one stays. |
| `git/replies.rs` | Fetch replies that carry a small pack in one piece, their memory, and the ones that a node keeps for later clients. |
| `git/go_import.rs` | Answers Go module discovery (`?go-get=1`) for repository paths from the router fallback, using the path alone. |
| `git/receive/push_log/` | Accepted pushes that object storage lacks. `mod.rs` owns the owner's session, live view and local ref locks. `worker.rs` installs accepted pushes at the origin, recovers them, ends a quiet log and decides how long its session stays open. |
| `git/receive/fence.rs` | Moves a repository between logged pushes and publications that write object storage directly. |
| `git/receive/push_attribution.rs` | Records the exact planned Git transaction and committed predecessor for PR auto-merge. |
| `git/receive/recent_pushes.rs` | Records recent-push candidates before Git publication. |
| `api/fork_sync.rs`, `git/receive/fork_sync.rs` | Copy a missing upstream branch or fast-forward an existing one. |
| `git_import/authority.rs` | Applies current creation visibility policy to the acting member of an organization Git import. |
| `git_import/github/` | Optional GitHub history after Git publication. The Repository Cell command in `cells/repository/github_import/` imports bounded batches and records source identities atomically. Historical reviews never authorize a merge. |
| `git_import/jobs/` | Actor-scoped durable import status and worker heartbeats. |
| `git_import/workflow.rs` | Publishes the selected visibility at catalog readiness, after snapshot verification. |
| `repository/commit_closures.rs` | Reconciles live and interrupted commit-closure writes. |
| `repository::ref_oid` | Selected-ref data plane lookup without opening packs. |

### Native Cell runtime

| Owner path | Owns |
| --- | --- |
| `src/cells/runtime.rs` | Native runtime. |
| `src/cells/client.rs` | Authority-checked `CellClient`, ownership and queueing. `crates/cell-client/` owns transport encoding, receipts and retry decisions. `src/cells/timing.rs` measures local SQL command phases outside durable receipts. |
| `src/cells/loaded.rs` | Keeps a Cell loaded on a server at its Cell limit: sandboxes, runs with active jobs, and repositories that this server publishes to. Tells when Cellar unloads the Cell of a repository. |
| `src/cells/network.rs`, `src/cells/network.cjs` | Carries connections of Actions jobs to the servers named in their approval, over a container exec. The host checks the name and opens every connection. |
| `src/cells/turns.rs` | Shares the sandboxes of a server between the Actions runs of all its repositories, in the order of their requests. |
| `src/cells/recent.rs` | Access answers that pushes and fetches of the same moment share, and the time that each may still rely on one. |
| `crates/cell-application/src/lib.rs` | Typed operation contracts and invocation. Registration binds the transaction and error types. |
| `src/cells/application/mod.rs` | Domain dispatch and the output gate. |
| `src/cells/application/receipts.rs` | Revision lookup, replay, pruning and terminal reply persistence. |
| `src/cells/application/transaction/` | Synchronous savepoints, bounded documents and SQL on the same native storage handle. |
| `server/crates/cell-records/` | Bounded encoding and decoding. Repository types own their stored representations. |
| `crates/cell-protocol/src/lib.rs` | Identifies native targets. Commands and reads declare their native class. |
| `src/cells/billing/` | Billing ledger, lifecycle audit, Stripe receipts, capacity and sealed usage. Keep repository baseline headers and custody changes in the same Cell. Run `tests/qualify_billing_capacity.py` for egress and upload performance. |
| `src/cells/repository/schema.rs` | Repository initialization, using the canonical `src/cells/schema.sql`. |
| `src/cells/repository/mod.rs` | Repository Cell facade that exposes typed operations. |
| `cells/approvals.rs` | The signed approvals in the directory of an operator, also while they change: which ones this server uses, which runs they cover, which workflows an event starts and what the jobs may reach and show. |
| `cells/enrollment.rs`, `cells/application/action_dispatch.rs`, `cells/sandbox.rs`, `cells/shell.cjs` | Signed release catalog and executor key, granted job dispatch, sandbox registration and step observations. |
| `cells/checkout.rs` | Builds the commit of a job as one Git pack on the host of its sandbox, with the history that its checkout asks for, and writes it there over a container exec. The commits of shared actions go the same way, once this server has checked that the job can read them. The executor signs a ticket that names the sandbox and the commits. |
| `server/crates/actions-plan` | Workflow YAML and locations, triggers, UTC schedules and static matrices. Admission, approval digests and run binding stay in `actions/plan/`. |
| `actions/plan/composite.rs`, `actions/plan/script.rs` | Composite and JavaScript actions: their definitions in the approved plan, the order of their steps and `post` programs in a job, and the inputs, status and outputs of each open action. |
| `actions/imports.rs` | Finds the actions that a plan takes from other repositories of this server, and decides whether its jobs or its reader can use them. |
| `actions/plan/cache.rs`, `cells/repository/actions/cache.rs`, `cells/application/artifact_transfer.rs` | Native cache inputs, job home isolation, attempt-local selection, repository quota, signed publication, restore holds and retirement-gated eviction. `cells/repository/actions/caches.rs` lists and removes published entries for writers. |
| `actions/plan/artifact.rs`, `cells/action_artifacts.rs`, `cells/application/artifact_transfer.rs`, `cells/application/artifact.cjs` | Artifact selection and workspace or temporary directory boundaries, attempt-scoped reservations and expiry, verified ZIP transfers. |
| `cells/agents/archive.rs` | Archive retirement uses `repository/catalog.rs` for cleanup-only access to live or deleted repository storage. |
| `cells/repository/agents.rs`, `cells/agents/mod.rs`, `cells/application/agent_recovery.rs` | Private Agent submissions, first-turn delivery, replay and expiry. Keep offline execution in the [AgentSession alarm](src/cells/agents/command.rs) and [guest](src/cells/agents/guest.py). [Check the committed Crab tree](CELLAR.md#check-the-committed-crab-tree) against the runner disk budget after checkout changes. Preserve Actions, SQL and transfer deadlines when scheduling. |
| `cells/repository/actions/`, `cells/actions.rs`, `cells/application/action_recovery.rs`, `cells/executor.rs`, `cells/enrollment.rs`, `cells/watchdog.rs`, `cells/action_logs.rs`, `cells/action_output.rs`, `server/management/action_sources.rs`, `server/management/action_pulls.rs` | Manual source reservations, signed push and PR opening, reopen and ref update reservations, policy-triggered refresh, signed queue candidate reservations and retirement, native required workflow selection in the final merge snapshot, catalog pin checks, workflow identities at Git publication, receipt-confirmed admission, the Repository start and job update queue, paginated run history and terminal receipts, signed release and executor approvals, executor reports, host lease enforcement, worker-loss guards, loaded Cells for running sandboxes, reasons for jobs that lose theirs, verified object-backed log pages and shared output cleanup, catalog-backed retirement, alarm-driven source expiry, per-attempt ActionRun receipts and deadline delivery. `cells/repository/actions/captures.rs` settles manual and scheduled requests whose Git publication was never confirmed. `cells/repository/actions/schedules.rs` arms the shared alarm from signed UTC cron lines and hands due events to the same Git capture as dispatch. `cells/repository/actions/skips.rs` keeps the reason for each event that starts no run. `cells/repository/actions/groups.rs` decides who holds each concurrency group and who waits for it. `cells/repository/actions/lines.rs` counts the events and runs that rely on each branch or private root and retires a root after the last of them. One event starts a run for each approved workflow, and all of them share its commit. Repository Actions, issue transfers, SQL and Agent share one alarm via `repository::schedule`. |
| `cells/repository/git_log/` | Durable push log. `mod.rs` owns sessions, appends and the time limit on a push's authority. `record.rs` owns the row of each push, and what stays of it once it is filed. `shipped.rs` reads and deletes what released versions left. |
| `cells/repository/deploy_tokens/` | Deploy-token ledger and atomic issue/revoke security outbox. |
| `cells/repository/file_commands/` | Compact UUID-bound file reservations and frozen author, time, and ref metadata. `api/contents/` hashes bytes and builds Git. `git/receive/` owns publication proof. |

### Repository Cell: issues

Under `cells/repository/` unless the path says otherwise.

| Owner path | Owns |
| --- | --- |
| `models.rs` | Common records and inputs. |
| `issues/` | Issue and comment operations. |
| `reads.rs` | Snapshot presentation reads. |
| `lifecycle/` | Canonical close reasons/times and explicit bounded preparation. |
| `issues/pins/` | Independently versioned, three-slot repository pin collection and permanent submissions. Tests stay with this owner. |
| `api/issues/pins/` | Enriches bounded current issue summaries and composes current Write capability. |
| `api/issues/templates/` | Default-branch template chooser, bounded Git file reads, and signed defaults for issue submission. |
| `api/issues/view.rs` | Issue/comment JSON presentation. |
| `api/issues/transferred.rs` | Follows committed issue moves to the published location. |
| `api/issues/views/` | Derives both saved-view scopes from authentication and current repository access. |
| `checks/`, `labels/`, `statuses/`, `settings/`, `releases/`, `pulls/` | Feature commands and their persistence helpers. Release operation IDs are dispatched by `cells/repository/releases/dispatch.rs` after central repository checks. |
| `cells/repository/assignments/` | Stable actor references and name snapshots. Its `migration/` alone reads retired subject bytes and runs bounded explicit conversion. |
| `api/assignees/resolution.rs` | Assignment selection limits and historical assignee presentation. |
| `server/management/assignments.rs`, `cli/assignments.rs` | Private assignment inventory and migration. |

### Repository Cell: pulls, reviews, and merge queue

Under `cells/repository/` unless the path says otherwise.

| Owner path | Owns |
| --- | --- |
| `pulls/readiness/` | Pull readiness. |
| `pulls/review_requests/` | Reviewer invitations and fulfillment. |
| `pulls/reviewers/` | Bounded reviewer summaries. |
| `api/pulls/reviewers/` | Current-head status and public participant pages. |
| `pulls/rollups/` | Bounded current-head check/review summaries. |
| `api/pulls/rollups/` | Captures selected source refs once for both list kinds. |
| `pulls/reviews/` | Submitted review commands. |
| `reviews/dismissals/` | Canonical dismissal SQL, effective detail reads, and permanent recovery. |
| `api/pulls/reviews/` | Public review presentation, read directly from the native records. |
| `reviews/pending.rs` | Private drafts and atomic review publication through the existing review and thread writers. |
| `pulls/review_threads/` | Review threads. |
| `api/pulls/review_threads/suggestions.rs` | Builds a single expected-head Git commit from versioned review suggestions. |
| `cells/repository/pulls/head.rs` | Commits and records a PR head switch. |
| `api/pulls/branch_update/replacement.rs` | Recovers a PR head switch from the Git publication receipt. |
| `cells/repository/pulls/auto_merge/mod.rs` | Durable PR auto-merge requests. |
| `api/pulls/auto_merge/worker.rs` | Sweeps waiting auto-merge requests and FIFO queue entries. |
| `auto_merge/queue.rs` | Reconciles candidate checks and retries. |
| `api/pulls/candidate.rs` | Prepares and describes the exact commit used for prospective CI. |
| `recent_pushes.rs` | Bounded actor-scoped native push intents. |
| `api/pulls/recent_pushes.rs` | Offers comparison links for recent pushes. |
| `pulls/branch.rs` | Open-comparison lookup by repository-qualified head and base. |
| `pulls/viewed.rs` | Actor-scoped review progress, bound to stable comparison file identities. |
| `pulls/lifecycle/` | Canonical close/merge-completion times and a consistent pull-detail read. |

### Repository Cell: collaboration

Collaboration documents live in `cells/repository/collaboration/`. Paths
below are under it unless they say otherwise.

| Owner path | Owns |
| --- | --- |
| `creation/` | Initial metadata validation, stable selection digest terms, terminal metadata rejections, and canonical initial milestone assignment. Tests stay with this owner. |
| `api/discussion_creation/` | Resolves the current roster and triage capability for creation. |
| `state/` | Atomic close/reopen with optional comments. |
| `api/discussion_state/` | Current membership and state HTTP composition. |
| `bulk/` | Bounded mixed-kind selection and atomic metadata/state edits. |
| `api/discussion_bulk/` | Binds repository UUIDs, resolves current roster eligibility, and owns the bulk HTTP contract. |
| `submissions/` | Shared applied/rejected decision storage, also used by issue pins. Its `preparation/` alone reads historical successful documents in bounded frames. |
| `collaboration/lifecycle/` | Bounded explicit preparation, shared with issue lifecycle metadata. |
| `target.rs` | Shared discussion addresses. |
| `activity/` | Append-only events and subject indexes. |
| `reactions/` | Actor membership and counts. |
| `conversation/` | Chronological contribution/event reference index, bounded before/after/focus reads, and explicit restartable preparation under the shared discussion-index lifecycle. |
| `api/conversation/` | Enriches native windows with public authors, reactions, and selected-head review freshness. |
| `links/` | Versioned issue/PR relationships and both subject indexes. |
| `cells/repository/collaboration/links/closure.rs` | Opt-in issue closures applied at native merge completion. |
| `links/keywords/mod.rs` | Interprets closing references in Markdown prose. |
| `links/commits.rs` | Issue closures discovered by the exact default-ref visibility walk. |
| `dependencies.rs` | Versioned issue graph, active direction indexes, and bounded cycle checking. |
| `duplicates.rs` | Typed duplicate marks and event-bound undo. |
| `collaboration/locks.rs` | Versioned issue and PR conversation locks, their deadlines, and activity. |
| `api/discussion_lock/` | Resolves current role authority for locks. |
| `collaboration/minimization.rs` | Per-contribution visibility and activity. |
| `collaboration/edit_history/mod.rs` | Prior text and attributed tombstones. |
| `collaboration/mentions.rs` | Records Markdown mentions with the source body. Queues mentions, review requests, and assignments. |
| `collaboration/mention_settings.rs` | Versioned mention aliases. |
| `collaboration/watches/mod.rs` | Private repository and discussion preferences and their active watcher indexes. |
| `collaboration/watches/discussions.rs` | Reads current follows by paging the canonical discussion keys. |
| `collaboration/watches/chronology.rs` | Private origin-time index. |
| `collaboration/watches/publications.rs` | Release watch activation and the publication outbox. |
| `collaboration/watches/inbox.rs` | Commits inbox dismissal with the Repository watch preference. |
| `cells/repository/collaboration/attachments.rs` | Draft attachment reservations, claims in the discussion transaction, and sealed cleanup records. |
| `api/discussion_attachments/` | Attachment grants, bounded transfers, and expiry collection. |
| `api/asset_transfer.rs` | Staging and hashing shared by discussion attachments and release assets. |
| `api/discussion_search/composer.rs` | Resolves cross-repository references against the target grant and opens UUID-bound typed links. |
| `api/releases/notes/mod.rs` | Composes canonical completed pull merges with a pinned Git ancestry range for the editable release preview. |
| `notes/configuration.rs` | Reads release note categories and exclusions from the target commit. Resolves current label and author identities. |

### Repository Cell: search

Under `cells/repository/` unless the path says otherwise.

| Owner path | Owns |
| --- | --- |
| `search/` | Issue/PR query grammar and Cell bindings. `server/crates/discussion-search` owns tokenization, quoting, count and text predicates, list parameters, cursor validation and issue ordering SQL. |
| `search/results/` | Tagged issue/PR results and the mixed list operation. |
| `server/crates/discussion-search/src/counts.rs` | Exact integer comment/reaction/interaction comparisons and ranges over the transactional index. |
| `search/navigation/` | Query edits and state destinations. Shares global-conjunction extraction, bounded destinations, and choice records between facets and state controls. |
| `search/index/` | Transactional projections, full counts, sorting/query-bound cursors, and explicit bounded preparation. |
| `search/index/locks.rs` | Projects persisted lock records for indexed filtering. |
| `search/completion/` | Repository-scoped suggestions and browser UTF-16 replacement ranges. |
| `search/milestones/` | Milestone projection/catalog reads, grammar-preserving facet destinations, and the native choice read. |
| `search/people/` | Qualified identity digests, public name validation, and shared resolved bindings. |
| `search/authors/` | Global author-facet destinations and personal-view selection. |
| `search/contributions/` | Per-contribution qualified identities, text/FTS maintenance, canonical deletion triggers, and bounded five-source rebuilding. |
| `server/crates/discussion-search/src/text.rs` | Field scopes, text predicates, and relevance SQL. |
| `search/reviews/` | Reviewer predicates, transactional review/request projections, and bounded rebuild source cursors. Its `status/` owner binds source epochs and effective branch rules for repository-wide review status predicates and grammar-preserving menu choices. Tests stay beside it. |
| `search/assignees/` | Stable-ID predicates, resolved binding validation, historical snapshot choices, and personal selection. |
| `search/labels/` | Bounded active-label choices and include/exclude/no-label transitions. Reuses the canonical label decoder. |
| `api/discussion_search/` | HTTP search reads, including the choice endpoint. |
| `api/discussion_search/review_teams.rs` | Current, viewer-scoped organization bindings for team predicates. |
| `api/discussion_search/assignees/` | Resolves handles/current accounts and composes authorized filter choices. |
| `api/discussion_search/people/` | Resolves the shared author/reviewer/commenter name union before native reads. |
| `api/discussion_search/authors/`, `reviews/` | Their filter endpoints. |
| `projection/` | Refs of captured Git sources, for filters on pull request heads. |
| `dispatch.rs` | The only decoder of operation IDs. |

### Repository Cell: projects, planning, and browse projection

`hierarchy.rs` and `preparation.rs` are under `cells/repository/projects/`.
`projects/access.rs` and `projects/policy.rs` are under `cells/organization/`.

| Owner path | Owns |
| --- | --- |
| `cells/repository/projects/` | Repository project definitions, typed fields, saved views, item membership, and draft conversion. Native and HTTP tests stay with this owner and `api/projects/`. |
| `hierarchy.rs` | Versioned issue parents, cycle/depth checks, and canonical child progress. |
| `preparation.rs` | Installs the project feature for existing repositories. Nothing else does. |
| `cells/repository/projects/grouping.rs` | Advisory board column limits for both Project scopes. |
| `cells/repository/projects/reads.rs` | Canonical source metadata shared by both project scopes. |
| `api/projects/` | Repository-authorized project HTTP routes and the read enrichment boundary. |
| `packages/ui/src/features/projects/` | Browser project owner. Its account/repository-bound command provider stays above route loading. |
| `packages/ui/src/features/projects/workspace/` | Browser workspace. Its shared submission controller retains the original organization/account/body. |
| `cells/organization/projects/` | Organization project definitions, planning properties, UUID-bound repository links/items, creator membership incarnations, and permanent submissions. |
| `api/organizations/projects/` | Composes independent source grants with bounded current work enrichment. |
| `projects/access.rs` | Project base roles, membership-incarnation grants, and effective team access. |
| `api/organizations/projects/authority.rs` | Qualifies outside Project collaborators against current direct organization repository grants. |
| `projects/policy.rs` | Organization default Project policy. Binds confirmation to the exact set of inheriting Projects. |
| `api/organizations/projects/work.rs` | Resolves moved issues at their published location. Keeps their stored project address for planning edits. |
| `cells/planning/` | Format-2 per-item revision tombstones, bounded preparation, and append-only project changes for both native project owners. |
| `api/projects/history.rs`, `api/organizations/projects/history.rs` | Enrich project history with public actors and currently accessible sources only. |
| `draft-storage.ts` | Versioned draft envelopes and exact acknowledgement cleanup. |
| `drafts.tsx` | Restores captured form revisions and exposes scoped recovery. |
| `cells/repository/projection/` | Refs of each captured Git source, as one epoch. Its explicit `preparation.rs` rebuilds only derived tables. `retired.rs` names the attribution tables that released versions left. |

Browser history and saved-item comparison live beside the shared project
command controller. Its per-account, per-tab journal checkpoints immutable
submissions before HTTP effects.

### Directory Cell and profiles

| Owner path | Owns |
| --- | --- |
| `src/cells/directory/` | Qualified private account identities and optional public profiles. |
| `accounts/` | Stable UUID registration. |
| `profiles/` | Chosen names/handles and immutable submissions. |
| `migration/` | The only reader of format 1. Bounded, restartable format-2 conversion with colocated historical-input tests. |
| `server/management/directory.rs` | Private status, migration, registration, and explicit initialization, with the `cells` CLI. Same file as `src/server/management/directory.rs`. |
| `cells/directory/lookup/` | Bounded qualified account-ID reads, and public profile reads by qualified key or actor UUID. |
| `cells/directory/search/` | Bounded indexed handle resolution and completion. Completion returns bounded public matches plus an exact truncation flag. |
| `cells/directory/issue_views.rs` | Account-private issue searches keyed by account and repository UUID. Collection versions are retained after deletion. |
| `cells/directory/saved_replies.rs` | Account-private versioned snippets. Its HTTP handlers derive the account from the browser session. |
| `cells/directory/organizations.rs` | Account-to-organization candidates, stored before bootstrap or invitation commits. |
| `cells/directory/security_audit/` | Explicitly prepared permanent event sink and filter/upper-sequence-bound export. `server/management/security_audit.rs` and `cli/security_audit.rs` expose private preparation, reconciliation, and export. |
| `cells/directory/notifications/mod.rs` | Directory inbox that receives the durable mention outbox. |
| `cells/directory/notifications/email.rs` | Verified address binding, versioned opt-in, and the transactional email queue. |
| `api/members/roster.rs` | Binds current member UUIDs to qualified private accounts and public candidate profiles for assignments and reviewer selection. |
| `api/profiles/attribution/` | Deduplicates discussion authors into one Directory read for lists, details, and conversation responses. |
| `src/api/profiles/` | Session-authenticated profile reads/edits. Does not expose authentication claims. |

### Organizations, catalog, and access

| Owner path | Owns |
| --- | --- |
| `cells/organization/` | Native organization metadata, membership tombstones, versioned invitation decisions, indexed roster pages, and transactional audit. |
| `cells/organization/teams/` | Team hierarchy, current-incarnation direct memberships, visibility/creation policy, bounded explicit preparation, and permanent applied/cancelled submissions. Native team membership and grant-name reads stay in `teams/`. |
| `cells/organization/teams/sync.rs` | Typed group projection input and native applied status. |
| `cells/organization/membership/` | Prepared manual and managed membership sources, human holds, and permanent projection receipts. |
| `server/organization_membership/` | Serializes readiness, pending recovery, and human and managed membership edits through the same catalog journal. |
| `api/organizations/teams/` | Team browser contract and revision-checked profile enrichment. |
| `api/members/team_access.rs` | Authorizes team grant management for current organization owners. |
| `packages/ui/src/features/settings/team-access.tsx` | Owner editor for team access. |
| `cells/organization/repository_policy.rs` | Repository creation and baseline access policy. |
| `cells/organization/properties/mod.rs` | Required property defaults and repository overrides. |
| `api/organizations/properties.rs` | Projects only effective property values for public-only readers. |
| `cells/organization/repositories.rs` | Owner-authorized repository submissions. Binds initial property values to the creation ticket. |
| `cells/organization/invitations.rs` | Reinstatement window. Binds a restore offer to the exact removal version. |
| `api/organizations/` | Account-to-actor resolution, late permission checks after Directory enrichment, and browser routes. Its `POST /api/organizations` lets a registered signed-in account found an organization as first owner. |
| `server/management/organizations.rs`, `cells bootstrap-organization` | Operator bootstrap for an exact qualified account. |
| `api/organizations/collaborators/mod.rs` | Groups direct catalog grants for owners and checks them against current Organization Cell membership. |
| `api/organizations/collaborators/removal.rs` | Signs the reviewed outside-collaborator selection against both revisions. |
| `api/organizations/membership_changes.rs` | Finalizes the exact member incarnation for removal or conversion. |
| `api/organizations/repository_access.rs` | Owner-only member grant inspection from a catalog revision and the Organization Cell's current team memberships. |
| `api/organizations/audit/` | Pages and exports owner-only audit history from immutable Organization events and catalog membership events. |
| `api/notifications/team_requests.rs` | Pages Directory candidates for team review requests. |
| `catalog/` | Durable catalog persistence and membership. Atomic complete ACL edits and the audit outbox. Binds repository and organization UUIDs and audits grant replacements. Tests stay with this owner. |
| `catalog/mod.rs` | Applies the reserved visibility at the catalog write that makes the repository ready. |
| `catalog/audit.rs` | Records event-time scope and chain links in the catalog outbox. |
| `cells/catalog/transaction.rs` | Versions catalog participants and resolves prepared values against durable transaction decisions. |
| `cells/xet_index.rs` | Binds the native transaction to `server/crates/xet-index/`, which owns the schema, placement and publication operations. |
| `catalog/outside_removal.rs` | Commits outside-collaborator revocations across live and deleted repositories with their audit receipt. |
| `catalog/membership_changes/` | Commits departure and managed projection grant/fork edits and their recovery record together. |
| `catalog/transfer.rs` | Commits transfer consent, the complete address and grant change, and the membership audit together. |
| `catalog/rename.rs` | Historical addresses and the versioned name and redirect transaction. |
| `api/catalog.rs` | Personal and organization repository creation, using the durable catalog reservation and the shared Git and Cell initializer. |
| `api/repository_transfer/` | Checks current source and destination authorities. Prepares destination property values in the receiving Organization Cell. |
| `api/repository_name/` | Binds the rename action to the durable repository UUID. |
| `server/repository_route.rs` | Resolves catalog name claims and checks current grants before redirecting. |
| `repository/access.rs` | Resolves current owner grants. Grants an organization fork creator Write. |
| `app::membership` | Applies owner grants alongside repository members and groups across browser and Git. |
| `app::require_related_read` | Checks the upstream grant separately before fork actions read or publish upstream data. |
| `api/members/`, `packages/ui/src/features/settings/groups.tsx` | Compose access administration. |

### Integrations, webhooks, notifications, and email

| Owner path | Owns |
| --- | --- |
| `api/actions.rs`, `actions/` | Workflow discovery, source locations, bounded expression evaluation, frozen dependency scheduling, event previews, authorized manual planning, trusted pushes and same-repository PR test merges. Execution defaults off. Enrolled hosts can run approved plans. Writers can page through job logs, which show only the text that the signed approval allows. Approved automatic runs can publish advisory checks. |
| `cells/repository/integrations/mod.rs` | CI connections, separate repository target and credential documents, bounded run history and required connections. |
| `cells/repository/integrations/pipelines.rs` | Crab-dispatched pipeline runs: target leases, claim attempts, provider build binding, exact-SHA confirmation, and check and advisory review reports. |
| `api/integrations/` | CI connection settings, credentials, run history, and retry. `outbound.rs` owns outbound webhook settings. |
| `api/integrations/pipelines/` | Provider-neutral pipeline engine: repository-managed encrypted jobs and operator bindings, dispatch IDs, lost-reply recovery, the `CRAB_*` run contract, and `/ci/runs/` checkout, confirm, and review endpoints. `external.rs` dispatches to an operator-configured connector over the versioned HTTP contract. |
| `cells/repository/webhooks/mod.rs` | Destination-bound subscriptions, leased deliveries, and bounded completed history. |
| `webhooks/events.rs` | Typed event operations. |
| `webhooks/catalog.rs` | The UI and validation event catalog. |
| `webhooks/producers.rs` | Adapts committed native mutations into webhook events. |
| `webhooks/sync.rs` | Expands committed branch updates into signed PR deliveries using bounded open-pull pages. |
| `server/webhooks.rs` | Signs and sends webhook deliveries. |
| `cells/organization/integrations.rs` | Shared job metadata, provider account references, credential versions and atomic retirement of dependent jobs. |
| `api/integrations/pipelines/managed/organization/vault.rs` | Owner-managed provider credentials, endpoint and permission scoping, reuse and rotation. Jobs persist only an optional account reference and pinned settings. |
| `api/integrations/outbound_tests/refs.rs` | Tests independent subscriptions, multi-ref Git pushes, and automatic browser delivery. |
| `server/mentions.rs` | Expands current eligible recipients and delivers the durable mention outbox to the Directory inbox. |
| `api/notifications/` | Inbox HTTP routes. |
| `api/notifications/discussions/timed.rs` | Merges authorized Repository pages. |
| `notifications/triage.rs` | Binds all selected rows to observed activity in one transaction. |
| `notifications/filing.rs` | Retains saved and completed conversations with private activity-order indexes. |
| `notifications/filters.rs` | Account-private, revisioned inbox filters. |
| `notifications/retention.rs` | Sweeps expired completions and fences replay. |
| `server/email/mod.rs` | Sends generic inbox links with durable provider idempotency keys. |
| `server/email/transfers.rs` | Discovers committed personal transfer offers from the catalog. |

### Checks and code scanning

| Owner path | Owns |
| --- | --- |
| `api/checks/sarif/mod.rs` | Normalizes scanner uploads into the exact-commit check owner. Finding output and replay use existing check records. |
| `cells/repository/checks/scans.rs` | Code-scanning evidence and the latest report index by author, category, and commit. |
| `api/checks/sarif/history.rs` | Binds scan discovery to a verified first-parent branch window. Joins report counts through the Repository Cell. |

### Browse, code search, and repository metadata

| Owner path | Owns |
| --- | --- |
| `api/` | Browser HTTP feature handlers and route assembly. Shared request policy stays in `app.rs`. |
| `api/pulls/merge/` | Pull merge-tree mechanics. |
| `api/pulls/comments.rs` | Pull comments. |
| `api/pulls/review_threads/replies.rs` | Review thread replies. Thread persistence is in `api/pulls/review_threads/`. |
| `api/repository_metadata/` | Authorizes description and topic edits under the catalog CAS. |
| `api/pulls/merge_methods.rs` | Queue and automatic head deletion settings, at the administrator boundary. |
| `api/pulls/head_branch/` | Manual and automatic head branch deletion, through the shared publication boundary. |
| `head_branch/stacked/` | Reuses the base change transaction for stacked pulls. |
| `api/catalog_browse/` | Filters, sorts, and pages catalog matches. |
| `api/agents/` | [Ask source preview](docs/repository-apis.md#preview-crab-agent-sources). Check the original login, actor, grant, ownership, profile and queue before and after each bounded source read. [Offline browser](docs/repository-apis.md#inspect-a-running-html-change) entry pages use the reviewed workspace over the private pin. [Profile selection](docs/repository-apis.md#restrict-agent-profiles) requires current admin access. Commit restrictions and grant revocations together in the repository queue. |
| `api/code_search/` | Searches authorized Git snapshots under bulk read admission. |
| `api/code_search/qualifiers.rs` | The bounded Boolean grammar, term predicates, and regex compilation. |
| `code_search/evaluate.rs` | Evaluates the same query at repository, path, index, and verified Git boundaries. |
| `repository/code_index/` | Publishes the bounded, checksummed default-tree artifact through the background lifecycle. Stores paths and separate text and definition filters. |
| `code_index/symbols.rs` | Reparses definition locations during search. |
| `api/contracts.rs` | Exports the public identity/access/organization/team wire types to `packages/ui/src/lib/contracts.ts` during tests. |
| `repository/` | Pinned reads, catalog materialization, maintenance, and browse projections. |
| `settings.rs` | Repository policy for both browser and native Git paths. |

### GitHub compatibility

| Owner path | Owns |
| --- | --- |
| `github/` | GitHub-compatible REST (`/api/v3`) and GraphQL (`/api/graphql`) surfaces that GitHub clients such as `gh` use. |
| `native.rs` | Dispatches each operation in process to the native routes through the shared boundary with a `Delegated` principal. |
| `server/crates/graphql/` | Bounded parser, validator, and executor. |
| `schema.graphql` | The served GitHub subset. |
| `objects/` | Resolves GitHub types from native JSON. |
| `rest.rs` | REST endpoints that run internal GraphQL documents against the same resolvers. |
| `ids.rs` | Opaque node IDs, which embed repository UUIDs. |
| `COMPATIBLE_VERSION` | The GitHub Enterprise release reported to clients. Changing it changes which gh features run. |

### S3

| Owner path | Owns |
| --- | --- |
| `s3_gateway` | When configured, `serve` hosts `crab_s3_gateway::serve_until` in its lifecycle. The gateway keeps its own listeners, catalog, credentials, limits, and drain. Its repositories are not catalog repositories. |
| `src/s3/` | With `[s3]`, `serve` runs this S3 protocol adapter for catalog repositories. Bucket = owner, key = `<repository>/<ref>/<path>`, in the gateway's grammar (`crab_s3_gateway::{namespace, protocol}`). |
| `.crab/http-server/v1/s3-uploads` | Multipart upload state, in the storage root. |
| `src/s3/tables.rs` | Iceberg table storage: bucket `<repository id>--tables`, keys `<table uuid>/<path>` at `StoreLayout::table_path`. Verified create-only writes of at most 5 GiB, ranged reads, and listing. |
| `src/iceberg/` | Iceberg REST catalog at `/api/iceberg/v1`, served with `[s3]`. The native receive observer validates `.iceberg/` pointers and their files across Git and catalog publication. Keyed mutations use Repository Cell reservations and native receipts. Design and preview gaps: `docs/architecture/iceberg-tables.md`. |
| `src/iceberg/append.rs` | Advisory append turns on the repository owner. A turn coordinates manifest preparation only. Publication must still check Iceberg requirements and the Git head after expiry or failover. |
| `src/iceberg/snapshot.rs` | One retained Git view for browser preview capture and native SQL. Keep the pin live throughout query execution. Only local SQL scans can extend ownership briefly between reads. Distributed scans drain their claims on completion. |
| `src/iceberg/query/mod.rs` | SQL route. `src/iceberg/query/access.rs` checks admin or member compute grants for submission, peers and delivery. `src/cells/repository/iceberg_query.rs` owns leases and pinned retries. `batch.rs` groups admissions and fenced completions. `crates/sql-worker/src/` plans and executes one DataFusion statement in the same child. Only the server chooses storage ranges. Keep prefetch bounded and publish join ranges only after a complete build scan. See `docs/architecture/iceberg-query.md` for qualification commands. |
| `src/iceberg/scheduler/mod.rs` | Use `server/crates/query-placement` for deterministic weighted placement across up to 16 partitions for additive scalar scans and exchanges and four queries per repository. Check assigned file pages against the Cell digest before data I/O. Bind row-group splits to the same footer and generation across replicas. Share 32 MiB across each mapper’s buckets. Reserve mapper and reducer scratch through local staging. Fetch only the assigned bucket and expand one map at a time. Only a fresh coordinator’s final output bypasses durable checkpoints. Each replica checks the persisted actor, Git pin and plan fingerprint. The Repository Cell fences task completions and the table maintenance loop recovers abandoned attempts. `crates/sql-worker/src/partial.rs` owns scalar reduction and `exchange.rs` owns Arrow repartitioning. |
| `src/iceberg/dependencies/scan/` | Native SQL manifest, partition and row-group pruning, ordered range reads, byte budgets and file-relative delete offsets. Keep possible vector targets in scope when pruning manifests. Per-input hints from `crates/sql-worker/src/planner.rs` via `crates/sql-protocol/src/lib.rs` never replace the SQL filter. |
| `src/cells/repository/iceberg_history.rs` | Private SQL and comparison receipts, payloads and expiry. Commit expiry with the receipt and manifest. `iceberg_outputs.rs` charges private SQL objects until confirmed deletion. `iceberg_queue.rs` holds recoverable submissions before active leases. Keep the queued reader and statement bound to the accepted commit. Check retention on every read, including cached comparisons. `iceberg_wakes.rs` shares the Repository alarm with SQL recovery, issue transfers and Actions. |
| `src/iceberg/query/compare.rs` | Foreground comparisons hold two Git pins under one compute lease. `crates/sql-worker/src/compare.rs` merges two sorted streams by unique key. Owner-local progress, cancellation and result pages recheck actor and compute access. |
| `server/crates/iceberg-metadata/src/schema.rs` | Schema evolution, nested field identity and default consistency across retained schemas. |
| `server/crates/iceberg-metadata/src/primitive/` | Shared typed literals and promotions for metadata checks and physical projection. |
| `src/iceberg/dependencies/scalar.rs` | Avro and Parquet projection and identity partitions for equality deletes and rewrites. |
| `src/iceberg/dependencies/deletes/rewrite/mod.rs` | Retained v3 replacements compare live values, partitions and row identity before Git publication. |
| `src/iceberg/manifest_cache.rs` | Disposable manifest, physical verification and replacement index under the Cell data directory. Every publication verifies current object presence and size. |
| `deploy/iceberg_jobs.py` | Trusted Spark operator entry point for SQL and partitioned rewrites. The engine qualification imports its catalog configuration and rewrite procedure. |
| `auth/s3_keys/sigv4/` | SigV4 verification of catalog requests with S3 access keys, under any signing name. |
| `app::Membership::s3_access` | How admission reads an organization's `s3_access` repository policy. An organization turns S3 off with it. |

### Hugging Face Hub

| Owner path | Owns |
| --- | --- |
| `src/huggingface/mod.rs` | With `[huggingface]`, `serve` runs this Hub listener. Owner dispatch, the Bearer `Caller`, admission, and Hub error codes. |
| `src/huggingface/hub.rs` | Repository info, trees, paths-info, and resolve. Git, LFS, and Crab files map to Hub file metadata. |
| `src/huggingface/xet/mod.rs` | Xet CAS tokens and verified metadata caches. |
| `src/huggingface/xet/reconstruction.rs` | Xet reconstruction plans and signed frame downloads. |
| `src/huggingface/staging/mod.rs` | Xet xorb and shard staging, the staging sweep, and rebuilding and preparing the files a commit adds. |
| `src/huggingface/repos.rs` | Repository and branch creation through the native API, and upload modes. |
| `src/huggingface/commit.rs` | NDJSON commits, published natively. |
| `.crab/http-server/v1/hugging-face-uploads` | Staged xorbs, shards, and the SHA-256 file index, in the storage root. |

## Invariants

These are the cross-path rules. Read them before changing any owner above.

### Boundary and admission

- Keep transport identity/session checks and repository authorization before storage or Git effects. Inspect auth and the app boundary together.
- `server/http/boundary.rs` binds browser mutation headers to the repository UUID before domain effects.
- The admitted principal keeps its repository constraint across route/grant refreshes. This includes local trust and case-insensitive membership resolution.
- Membership checks run inside the shared native transaction before receipt replay. Repository grants stay catalog-owned.
- Public sessions and Git tokens cannot bootstrap authority.
- SSO groups do not grant native Organization or team authority.
- Mention autocomplete probes durable sessions for qualified profile candidates. It applies the same group grant rule against the latest repository ACL.
- Handlers recheck durable membership after Directory reads. Assignment and reviewer owners refresh grants after Directory reads.
- `api/discussion_search/people/` composes public choices with final membership checks.
- Read membership permits saving a private issue view.
- Serving requires the current runtime and record formats. Private preparation owns any supported conversion.

### Credentials

- A successful check of a Git or personal access token may serve the same process for `auth::state::CHECK_REUSE`. Check expiry, local revocation and a personal token's secret on every use. Every durable revocation awaits `revocation_settled` before it reports success. A push asks `Principal::is_admitted` again right before it commits. Never reuse a failed check, a browser session or an S3 key.
- An earlier admission (`owner::admit`) grants nothing. It only lets the owner check a request first, which checks every request that arrives. Only a request that this node checked itself can end with the owner's refusal. Never send the owner an unchecked request of a client without an admission: the time or the kind of the answer would tell that a private repository exists. For the same reason, no request waits for what this node reads ahead of its checks until the last of them admitted it.
- Personal access tokens are issued, listed, and revoked from a browser session only. Verification uses the account revision pinned at issuance.
- Personal access tokens carry no OIDC group evidence. Without `repo` scope they hold no member grant.
- The boundary accepts personal access tokens only in the `Authorization` header of GitHub API requests and as the Basic password on Git transport. The Hugging Face listener accepts them as Bearer credentials on its own port.
- Xet access tokens and chunk URLs are keyed by a derivation of the state key. They bind one repository UUID and the issuing PAT or anonymous access, expire within five minutes, and recheck current repository access and the issuing credential on each request. Only the Hugging Face listener issues and verifies them.
- S3 key secrets derive from the state key and a per-key salt. Only the S3 listener resolves them.
- Deploy tokens: the Repository Cell stores versioned digests and expiry. Authentication verifies each transport request before binding the principal to that repository UUID.
- Remember only which account and which material belong to a personal access token or an S3 key. Every check reads the current primary, inventory and account, because each of them can end the credential.
- Automation credentials hold an independent grant. It stays out of human membership and ruleset bypass. The Organization Cell owns issuance, token ceilings, revocation, and audit.
- SCIM reconciliation applies managed state through the same account revision authority. It preserves independent operator holds.
- `cells/organization/teams/sync.rs` checks the current owner on link changes. It fences delayed refreshes by link generation and group revision.
- Identity provider sync owns managed rosters. It clears dormant edges before unlinking a team.
- Security-event deltas commit at their own authority boundary. Negative fences do not wait for delivery. Clear pending delivery only on exact event ID, digest, and nonzero sequence acknowledgement. Terminal credential authority survives material/index cleanup.
- See [account security event persistence](CELLAR.md#account-security-event-persistence) for source preparation, exact export bounds, and the shared sweep budget.

### Git receive and publication

- Git receive validation, publication outcome, and protocol acknowledgement are distinct steps. Trace validate/publish and fault tests before changing error mapping. Source: `server/src/git/receive/mod.rs`.
- An eligible push of branches and tags commits in the push log. Its receipt, webhooks, pull request updates, Actions reservations, issue closures and push hints commit in that same `Append`. Changes that need private roots, workflow discovery or webhooks for more than 256 refs retry directly after settlement. Every other ref write is a direct publication. See [the push log](DESIGN.md#log-branch-and-tag-pushes-in-the-cell).
- A direct publication, and every other writer that holds ref leases, starts with `fence::hold_refs` or `Fence::start_for`. Both settle the log first. Writing the origin beside an open session forks the ref chain.
- Read refs, roots and leaves of a managed repository through `push_log.capture()` and what derives from it. `Repository.layout` is the origin alone. It lacks accepted pushes until the worker installs them, and names them by run afterwards.
- Publish the exact push at the origin before advancing the owner's live view or reporting Git success. A Cell receipt alone proves only the decision. Background work that acts on refs runs on the owner, through `Server::owned_repositories` or `local_repository_owner`. A handler that decides something from another repository's refs calls `Server::catch_up` on it first. Forks need neither: their pushes are direct and they open no session.
- The push log worker never overwrites a head that it did not expect and never drops an accepted push. It keeps the entry and retries. Recovery reads every page of the log before it installs, because the origin can already show a head from any of them.
- A push log session outlasts its log, but not its loaded Cell. Other nodes ask the owner of every publication pin whether it still runs, and each question loads the Cell. So the worker closes a session without a log once `CellClient::unloaded` tells. See [how long a session stays open](DESIGN.md#stay-open-after-a-push).
- Pushes and reads of an open push log session continue one opened Git view. Take it from `PushLog::git_view` or `Turn::git_view`, and never change a view in place.
- A view that `LastViews` keeps tells nothing about a repository's current refs. Capture them first, with `CapsuleRepositoryCapture::current`, and open their view through `LastViews::open`. It keeps no view that names leaves of a push log.
- The `Append` of a push reports whether webhook deliveries wait, and only then does the push wake their sender. A wake for every push would make each next append wait for the sender's reads.
- The `Append` keeps no transport receipt. It finds its own repetition by the transactions of its group, which are new for every attempt. Any other operation that must not run twice needs the receipt.
- Every node that proves a commit writes each changed page several times, so a push adds one row to the Cell and no index entries beside it. What only readers need waits in that row until later appends file many pushes at once. Such readers go through `git_log::unfiled` first. A session ends only once every push is filed, so a direct publication never records anything ahead of an older push.
- A maintenance pass that no reader asked for builds no browse indexes while accepted pushes wait for object storage. The next push would replace them. Its `BranchMove` pass, or the poll, builds them once the log is empty.
- After a long build, such passes also leave the indexes out for twenty times as long as it took (`maintenance::IndexDemand`), because its cost grows with the repository. So anything that needs an index of the current refs must ask with `MaintenanceTrigger::Repair`.
- After a failed build even that waits, and longer after each further failure. A build that can never succeed, such as one of an index beyond its size limit, would otherwise run again for every request of an open browser tab. The pass still brings the refs in the Cell up to date, because filters on pull requests need no index.
- Direct Git ref writes from HTTP Git and the browser reserve webhook work before publication. They recover through the immutable plan receipt.
- Their branch/tag `create` and `delete` webhook events share that reservation. Each ref is verified against the committed plan.
- An Actions push event needs no private root while its branch reaches its commit. `cells/repository/actions/lines.rs` tracks the branches with such events. If a publication rewrites or deletes one, `git/receive/action_push.rs` derives a root for the previous tip from the public update and immutable plan. Each created ref stores the object list of its whole history and leaves its head object behind, so never add one for a commit that another ref keeps. For direct publication require one Git transaction and a durable publication decision before handing off the event or the root. Keep private edits out of user commands and webhook payloads. Read a command's receipt through `requested_edits`, because it also names these roots.
- Every publication through `git/receive/publish.rs` that moves the trusted branch is a push event, also a merge by hand, auto-merge or the queue. Imports and mirror syncs publish separately and start no run. Only a full queue may refuse a Git push or file command for its run (`Push::refusable`). Return that refusal as `Rejected(false)`, because an error keeps the garbage collection pins of the publication. Any other command is already committed to its result, so it completes and loses the run instead.
- Pushes that Actions observes can share a publication decision. The command that deletes it hands over the event and the pull request refresh of each member with the transaction of its own branch. A refused event would reject the pushes of all members, so `git/receive/batch.rs` makes grouped events not refusable. A push that keeps a previous tip for Actions stays alone, because its transaction also creates the private root.
- `cells/repository/actions/publication.rs` keeps the workflow identities of the default branch. Receive validation compares the workflow directories of its old and new commit. If every member of a decision keeps them, completion moves the known head without a look at the new commit. Any other publication, also one that saw another commit there, reads the published directory before its decision is deleted.
- Cellar gives a Cell a new epoch each time it loads it, and the Repository Cell refuses a decision from an earlier epoch. `cells/loaded.rs` therefore keeps the Cell loaded while this server publishes to the repository.
- Browser uploads stage large files through `git::lfs::upload_object` before `api/contents/` builds the pointers and tracking rules. Browser file reservations contain metadata only. Resolve uncertain publication from the original Git plan and committed transaction proof retained through GC. See [browser file command persistence](CELLAR.md#browser-file-command-persistence).
- Recent-push intent recording is advisory for Git receive. `api/pulls/recent_pushes.rs` checks committed receipts and live ref transactions before offering comparison links.
- Fork sync runs under the upstream ref lease. Copy receipts bind the requested tip and expected absence to a submission UUID.
- Review suggestion commits: the actor and exact batch bind the Capsule plan. Retry reads its durable branch receipt before checking live tips.
- Head branch deletion: the merge transaction promotes cleanup to pending work after Git publication. The worker rechecks the source setting generation and visible ref transaction under Git publication leases.
- Stock Git and the branch list resolve a stacked base only from same-repository merges of the branch and exact commit being deleted. The branch list uses the existing pull request deletion action with its confirmed impact.
- Direct Git pushes lease the combined ref set and commit all dependent comparisons together. Logged pushes hold local locks on the same refs.
- On one owner, queue receive recovery and final publication separately. Release the local turn before taking ref leases or preparing packs. The Repository Cell epoch and storage leases still fence publication across owners.
- Share GC admission only within the same physical repository and owner epoch. Pin uploads before checking both gates. Keep separate decision pins until durable materialization. Recheck policy versions in the Cell decision. See [managed push admission](DESIGN.md#admit-managed-git-pushes).
- Only share Git advertisements between callers admitted before the origin read starts. A new head can be visible under an unchanged root. An open push log session answers them from its live view.
- An owner lists and fetches refs with a proof of ownership that is up to 100 ms old. So a new owner calls `PushLog::outlast_leases` before it shows a ref that the last one may not have. Add that wait to any new path that does. Every other request needs a proof from after its arrival. While four lookups for a repository run, all requests that arrive share the next one.
- Open a repository with `without_ref_namespace(git::ACTIONS_EVENTS)` wherever a client can name a commit. A private Actions root keeps a commit for its run and must show it to no client.
- Only a fetch may use refs that a client listed up to ten seconds earlier, and only if they name every commit that it wants. They can lack later pushes, so nothing else may read them. See `Repository::listed`.
- Renames and name-changing transfers check the current name's active rules under the source policy lease before catalog publication.
- `server/repository_route.rs` rechecks current authority before serving a historical address.

### Lease ordering

- Classic branch protection and active branch rulesets can require merge queues.
- A logged push holds none of these leases. The Cell checks the repository's own policy version in the append. Access and organization policy bind it by time instead: it must execute within `git_log::AUTHORITY_TTL` of starting to read them.
- Pushes and fetches share access reads only inside `cells::recent::authorize`, through `app::push_membership` and `app::fetch_membership`. Lower the push's own authority to the one that comes back. Never refuse a request, start a direct publication or serve a fork on a shared answer: read again.
- Send the Repository Cell only the `Append` of a push to an open session. The Cell answers nothing until its earlier commits are durable, so every other request waits for them. Keep what a push needs from that Cell in the session, and compare it in the append.
- So every change that can refuse a push or a fetch awaits `settings::Authority::settled()` once it is durable, after it releases its lease and before it reports success. Add that wait to any new command that removes access or tightens policy, and to every reply that finds such a command applied by an earlier attempt.
- The policy lease covers neither a credential nor the collaborators of a repository, and a direct publication can spend minutes storing its capsule. `fence::admit` therefore reads both again right before the decision, which has the same time limit as an append.
- Keep the refs that a direct publication replaces (`PushLog::replace`) only once it holds the publication turn. A view from before can lack a push that a client already lists.
- Classic protection transitions share the branch ref lease with direct publication.
- Ruleset settings and final direct branch publication share a repository or organization policy lease, taken after any ref leases.
- Default-branch changes hold the same policy lease, because they affect ruleset matching.
- Direct Git publication and organization policy writes share the existing organization ruleset lease.
- These share the organization policy lease: membership changes, invitation decisions, direct ref publication, outside-collaborator removal, team commands, and provider projection.
- Team commands and provider projection share the lease so member conversion captures current team roles.
- Foreign organization fork publication holds both organizations' policy leases in UUID order. This serializes upstream deletion and detachment with fork writes.
- `api/discussion_bulk/` holds the organization policy lease when applying issue types.
- Project guest writes and qualification changes share the organization policy lease used by repository access updates and transfers.
- Linking a Project from a repository shares the organization policy lease with ownership and repository grant changes. The Project's default issue repository shares it too.
- Browser creation of an organization repository holds the organization policy lease through catalog reservation and property value initialization. Publication follows.

### Merge, auto-merge, and queue

- `git/receive/push_attribution.rs` records attribution under the ref and policy leases. It checks durable upstream Write access, including for private fork pushes.
- The active auto-merge request follows a continuous chain from its saved ref version. Final merge publication revalidates that version while holding the comparison leases.
- `api/pulls/branch_update/replacement.rs` holds both comparison tips and the new ref through the Cell mutation. If another node owns the upstream, it installs the upstream's accepted pushes first and holds only the storage leases.
- The worker uses the standard merge admission and publication under the per-PR merge lease. FIFO queue entries share this worker.
- The Cell assigns queue order per target branch. It admits tests within the configured build window and guards merge reservation for the first entry.
- A merge-when-ready request waits outside the queue index. The worker rechecks its exact head and current eligibility under the ref and ruleset leases.
- The Cell allocates the queue position and transitions the active request together.
- The discussion index captures queue membership in the same admission or removal transaction. Format 18 preparation backfills from active jobs.
- An administrator priority change advances the branch queue's order revision and cancels obsolete native runs in the same Cell transaction. Read the old build window before the move so the displaced candidate cannot escape cancellation.
- Candidate sources, CI admission, and begin-merge compare the order revision. A stale worker cannot publish or remove an entry for a superseded order.
- A pending publication prevents reordering until it settles.
- The CI build prefix must connect current candidate refs to the live base.
- Settings revisions bind queue entries to their effective merge method, including after removal of an exact branch override.
- Linear candidates carry source comparison metadata on their tip. Git receive owns the reserved ref and leases the target, prospective parent, and PR head.
- Merge admission reads active providers and their exact-commit results from one snapshot.
- `cells/repository/checks/native.rs` owns native Actions check versions. Keep them separate from name-only requirements and external connections. Only the attempt holding the slot can update it.
- A pipeline result passes only after the trusted step confirms the run target's exact SHA through `/ci/runs/`. The pipeline engine, not an adapter, decides outcomes and never starts a second build after a lost create reply.
- Required checks evaluate a SARIF upload's conclusion through the existing provider policy.
- Code-scanning evidence and its pointer commit with the immutable check. Scan comparisons are read-only and bind two exact SHAs.
- A hidden review stays part of the merge decision. A hidden thread stays part of conversation resolution.

### Issue closures and links

- `cells/repository/collaboration/links/closure.rs` captures opt-in closures under the Git publication policy lease.
- `links/commits.rs` reserves closures and applies them once the publication receipt proves the ref edit. A logged push closes issues of its own repository in its append.
- The discussion index projects pending closing references by base ref. It projects completed references from the publication snapshot used for receipt recovery.
- A link writes a single activity event, indexed into both timelines.
- `dependencies.rs` shares one dependency event between both issues. It computes blocked status for issue and Project reads in the source snapshot.
- The canonical issue and PR comment writers call `duplicates.rs` before their native receipts commit.
- Issue template inheritance uses a readable `.github` repository in the same namespace and binds the proof to that source. The ordinary native issue creation transaction owns the receipt.

### Same-transaction commits

- Activity append calls stay inside domain commands, so their SQL/KV changes and events commit together.
- Plain and combined comments share their canonical issue/PR writers.
- Both create writers commit labels/assignee snapshots at version one.
- Mentions, review requests, and assignments queue in the native transaction that writes the source activity.
- PR, issue, top-level comment, and review mutations queue webhook events in their own Cell transaction. Private pending reviews queue only on publication.
- `webhooks/sync.rs`: page advancement and delivery records commit together. A private fork reserves this work in its upstream Cell.
- Release completion queues its watch notice in the publication transaction.
- Canonical milestone commands update the milestone projection in their transaction. Assignment changes dirty the discussion projection.
- Team search predicates project pending PR requests under the same index generation.
- Outstanding review request counts live in the transactional discussion projection.
- PR creation checks `pulls/branch.rs` inside the Cell transaction. It records duplicate rejections through the existing submission ledger.
- Removing or converting a member also cancels their pending invitations in that membership transaction.
- `catalog/outside_removal.rs` commits revocations and the audit receipt in one CAS.
- Issue transfer receipts capture mentions from the source description. Destination publication enqueues them in the same transaction that installs the issue.
- `api/repository_transfer/`: the catalog's ownership CAS selects the prepared property key. A failed transfer attempt cannot change live values.
- Linking a Project's default issue repository and its ownership-bound choice commit in the same native transaction.
- Project domain commands append history within their transaction.

### Recheck before delivery or disclosure

- `server/mentions.rs` delivers to the Directory inbox before acknowledging the event.
- `api/notifications/` rechecks access before exposing source links or titles. It checks repository access and mute state before listing entries or changing their state.
- `server/email/mod.rs` rechecks current delivery authority before sending.
- Transfer offer email: Directory receipts fence replay. The sender checks the exact pending offer again before delivery.
- Transfer inbox entries carry their source repository. They require current grants to both repositories for delivery, viewing, and triage.
- An opted-in transfer email uses the same notice ID. The sender rechecks both grants and the destination issue before sending an authenticated inbox link.
- `api/issues/transferred.rs` rechecks every traversed repository grant before disclosure.
- `server/webhooks.rs` rechecks each approved destination before signing and sending.
- Webhook operation filters are enforced at the final queue boundary, including sync expansion.
- `api/pulls/rollups/` checks source versions before composition.
- `api/organizations/collaborators/mod.rs` rechecks both snapshots before returning a page. Repository access edits still use the revision-guarded repository membership route.
- `api/organizations/properties.rs` rechecks the repository grant.
- `api/notifications/team_requests.rs` rechecks review authority in each Organization Cell.
- Edit history: the HTTP owner enriches editors and checks current membership before returning text. Retained text is available only through the addressed revision's authorization.
- `api/catalog_browse/` reads lifecycle settings only for the result page. It rechecks access before returning results and continuations.
- Organization disclosure and email eligibility come from live Organization Cell reads. Candidate discovery starts with fresh organization state.

### Notifications and watches

- Activity writes enroll participants under their qualified identity before scheduling delivery.
- Watch outbox events carry the activity number. They advance by bounded pages after Directory delivery.
- The mention outbox pins enrollment sources to committed activity. It gates later watch pages until the inbox delivery and follow commit.
- The Directory groups inbox entries by typed discussion.
- Applying an inbox filter uses the ordinary inbox query and its current repository grants.
- An inbox filter stores repository and organization IDs without labels.
- Author filters bind the viewer or public actor ID to a qualified identity. The Repository Cell matches the original discussion or release author.

### Discussion content

- Posting, edit, review batch, state-with-comment, and reaction commands read the parent lock before mutating.
- Published submission receipts remain recoverable.
- Minimization: the API checks the same discussion moderation roles. Contribution responses read visibility in the batched reaction summary query.
- The native body and inline suggestion writers own edit history capture.
- Issue content edit admission separates author or Moderate authority from Triage state changes.
- The native transaction attributes edits to the current editor while preserving the original author.
- The repository bulk command checks the captured type assignment versions and reuses the canonical issue-type projection.
- Nested SDK scopes discard domain work before a terminal rejection commits.
- Each lifecycle owner recovers only matching transition events.
- Repository metadata: the original description stays bound to creation replay. Maintain can edit repository metadata and ordinary PR merge options.

### Organizations, catalog, and ownership

- The catalog's explicit organization UUID owns the repository relationship.
- A personal namespace is the account's Directory username, or its derived `user-<id>` namespace. The catalog's `personal_owner` or `fork_owner` binding owns it.
- Validation keeps one account per owner address. Never infer ownership from the address alone.
- Never infer a historical organization from a repository's current placement.
- `api/organizations/` records the Directory candidate before Bootstrap.
- Registration does not grant permissions.
- Schema 3 requires fresh Organization Cell UUIDs. Ordinary serving never installs feature DDL.
- Serving never creates the Directory schema implicitly.
- Property validation requires explicit values for eligible fields on new organization destinations and property saves. The stored default still applies to repositories without an override.
- Organization Git imports bind the submitter and property values to the saved job. `git_import/authority.rs` initializes values under the policy lease before Git receive evaluates property-targeted rulesets.
- Owners can recover an import job for another member without replacing the original creator grant.
- An import job binds visibility and fork branch selection to the import intent.
- `api/catalog.rs` reserves browser-created organization repositories under the organization policy lease.
- Repository transfer: the incoming view reads pending offers from the current catalog. It applies recipient and organization-owner checks independently of source access.
- An accepted transfer or a restore reports its ownership epoch to the Repository Cell, which fences the former owner's Actions runs. The next Git publication or approved pull request event repeats a lost report. Source, cache and output cleanup accept every earlier ownership epoch.
- A deleted repository refuses Git publications. `server/management/action_sources.rs` reports the deletion, and the Repository Cell stops waking for Actions work that needs one until a restore. Outputs still expire through the catalog tombstone.
- Membership departure: owners remove or convert members. A member may remove only themselves (`Departure::is_self_removal`) and read only their own member record.
- Rejoining consumes the archived grants after exact invitation consent. Compare repository ownership epochs and preserve newer direct grants.
- Only recipient acceptance may reactivate eligible manual team edges.
- Member removal moves their personal forks into catalog tombstones. Reinstatement checks source ownership and restores the same UUID.
- Membership work holds the organization policy lease from source readiness and exact pending recovery through catalog Prepare, native Finalize, and catalog Finish. Only actual active-to-inactive transitions retire grants or forks. A completed native replay cannot edit newer grants.
- Record Directory candidates before enrollment. Managed access events and fork tombstones keep the typed provisioning initiator. Owner consent and automated projection are separate events.
- See [membership-source preparation](CELLAR.md#membership-source-preparation) for the admission gate and frozen human journal recovery.
- Member grant inspection shares the same team-epoch predicate as repository authorization. The public view omits provider identity and claims.

### Forks

- Personal private forks keep their account address and inherit the source organization's authority.
- Fork publication verifies source access under the organization lease. It captures the current base grant in the catalog commit.
- Foreign organization forks use the destination catalog owner and source UUID independently. Admission checks both authorities.
- Organization members can fork when the destination allows private repository creation. The creator's Write grant comes from current destination membership and upstream read access.
- Membership departure clears the fork creator grant. Organization fork job status requires upstream read.
- Later policy edits leave the fork creator grant intact while current membership and team grants still apply.
- Public forks use their destination's own grants and rulesets.
- Source visibility changes and deletion atomically move ready forks to a separate public network and release pending reservations.

### Projects and planning

- Project access cannot authorize a linked repository. Never treat project access as a repository grant.
- Never copy source titles/states into organization records.
- The Organization Cell owns an outside collaborator's per-Project role. The role cannot survive a new membership incarnation.
- Team Project listings and linking use the same Project policy. They call the team owner for visibility and current maintainer authority.
- Repository Project discovery uses the existing link relation. It rechecks current repository access and ownership.
- Draft conversion reserves its item revision against edits and removal. Only the destination issue receipt can replace its source and advance the item revision in the Organization Cell.
- Board column limit changes use the Project revision, submission receipt, and history. Reordering uses the same boundary and requires an exact permutation of the saved view UUIDs.
- Ordinary planning reads require the prepared format.
- Never rebuild a pending command from current form values. Never rebase a restored draft silently onto the latest item/project revision.

### Browse projection and code search

- Existing repositories require `cells prepare-projection-state`.
- Projection preparation clears bounded full-key batches before dropping empty old tables. DROP deletes row by row while another table refers to the dropped one. `retired.rs` drops large tables whole, because each one goes before the tables that it refers to.
- The Cell keeps refs only. Never copy path state into it: each follower stores such a copy as well, and a long history kept the owner busy for minutes. `tree-attribution` reads the index pages in object storage. See `docs/browse-projection.md`.
- Collection seals retired epochs. Each step deletes at most 2,048 rows by full key, and the refs leave before their epoch.
- Never revive a collecting epoch.
- Unchanged-source reconciliation remains read-only while pending cleanup resumes.
- Before path state, `tree-attribution` answers only the default root's first page that the capture's browse-index record names (`BrowseRepository::first_page`). Serve it only when the reader's listing has the page's commit and exact rows; everything else, including an unreadable page, stays 202. The complete record names no page. A first-page request may wait (`api::read`) for this server's running pass, but never while holding read admission.
- Repository code searches bind the UUID, commit, and query filters.
- Keep unknown evidence under negation. Apply trigram pruning only to byte runs required by every match, after parsing flags and Unicode case folding.
- The indexed reader bounds path rows for Boolean and regex queries.
- Workspace search reuses the catalog's current grants and the same bounded Git scans. Its cursor also binds the actor and readable repository scope.
- Search verifies candidates against the pinned Git tree. Reuse filters by blob and parsing language.
- Change the code index artifact version if parser upgrades change which definitions the filters can rule out.
- Missing or stale derived data leaves the authorized Git scan available.
- `api/catalog_browse/` reuses `api/catalog.rs` for current direct, group, organization, and fork grants, topic metadata, and the catalog's committed metadata update time.

### Preparation and migrations

- Private preparation commands: `cells prepare-agent-state`, `cells prepare-issue-state`, `cells prepare-pull-state`, `cells prepare-review-state`, `cells prepare-projects`, `cells prepare-organization-projects`, `cells prepare-projection-state`.
- `cells prepare-review-state` installs the empty feature relation on existing repositories. It does not rewrite reviews or receipts.
- `cells prepare-projects` reuses `server/management/lifecycle.rs` and `cli/lifecycle.rs`.
- Existing issue/pull state preparation commands also prepare the submission ledgers. Ordinary mutations require their prepared format.
- State format-2 records remain unchanged by the submissions extraction.
- Ready format-14 indexes copy the lock records through bounded format-15 preparation frames.

### Process, S3, Hugging Face, and GitHub

- Repository operations and maintenance share long-lived runtime ownership. Preserve explicit shutdown/draining when changing listener lifecycle. Source: `server/src/server/mod.rs`.
- `src/billing/` owns the managed test billing ledger, Stripe checkout,
  and the owner-only billing APIs. HTTP responses, integrity snapshots, and
  native asset commits provide shadow data. A billing period seals only from
  matching certified retention and delivery records. Keep partial
  measurements out of Stripe collection. Billing deployments exclude
  unqualified data paths. See `server/docs/billing.md`.
- `src/billing/collection.rs` owns Stripe invoice mutations and restore
  reconciliation. Persist each mutation before dispatch. Recover a draft or
  finalized invoice over private management during a collection hold after
  checking its intent and lines against a sealed period. Preserve recovered
  item IDs so a disappearing or replaced line holds collection.
- `src/billing/observability.rs` samples the durable billing backlog for
  private management metrics. Keep the sampler independent of close and
  Stripe workers. Keep payer, repository, and payment identifiers out of labels.
- `src/billing/history_retirement/mod.rs` owns the private managed history job.
  Hold the repository ownership lease while binding each root CAS. Complete
  the job only after billing applies its fence-release receipt. Trim retired
  capture records after replay under exclusive GC admission. The separate sweep
  persists its fence before publication, observes provider grace and keeps
  exclusive admission through admitted deletes and native fence release.
  Mark claims before dispatch. Resolve interrupted batches under fresh
  admission before clearing the job, even after native fence release.
  Detach a retired Xet claim only after readers drain and the interval
  proof excludes reuse. Never pass shared keys to repository-local deletion.
- `src/billing/capacity.rs` owns per-payer physical payload reservations.
  Reserve before a publication becomes irrevocable. Release only after
  verified cleanup or custody transfer. Copy claims and fence the sending
  epoch in one Billing Cell mutation. Verify custody in the same transaction
  as each ordinary claim or release. Commit LFS protection with its claim.
  Customer charges use independently projected intervals. See private `billing storage` in `docs/billing.md`.
- `src/billing/lifecycle.rs` captures audit pages in Cellar before applying
  them to repository inventory. Preserve the original observation timestamp
  and outgoing epoch on replay. Serialize inventory projection with baseline
  creation using the catalog cursor.
- `src/billing/transfer_capture.rs` owns the pending transfer reservation.
  Require complete source audit replay and a superseded or fenced catalog
  revision before discarding a preparation. An accepted transfer releases
  source claims only after verified custody.
- `src/billing/uploads/mod.rs` owns per-organization active upload slots and
  staging reservations. Keep tickets through worker cleanup. Its multipart
  module keeps staged part bytes reserved across requests. Fence writes
  before deleting parts and release only after provider cleanup. Read the
  session fence before the provider record so a completed upload keeps its
  retry ETag. Isolate per-upload failures in the hourly sweep. Never expire
  a ticket by age or add its reserved bytes to usage. Private
  `billing recover-upload` binds a fenced worker's exact reservation to an
  audit receipt. Retain bound part bytes through cleanup. See `docs/billing.md`.
- `src/billing/egress.rs` reserves outgoing capacity for the shared delivery
  observer. Keep reservations distinct from confirmed bytes. Recheck the
  segment cutoff after waiting, including when switching to free export.
  `billing egress` is a private management command.
- `src/billing/delivery_coverage.rs` owns the delivery-month audit binding,
  admission freeze, and certificate. Freeze in the same Cell as admission
  and compute the certificate from immutable terminal attempts in pages.
- `src/billing/activation.rs` owns the deployment enrollment approval and
  first paid service timestamp. Recheck consent and native source heads, then
  serialize the service start with delivery admission.
- `src/billing/storage_coverage/mod.rs` owns retained-storage certification. Bind
  reviewed scope cutoffs to native replay. Publish staged intervals and their
  source certificate in one Billing Cell transaction.
- `src/billing/storage_coverage/restoration.rs` verifies adjacent native
  lifecycle events and the matching outbound and inbound physical inventories
  before reopening storage charges for a restored epoch.
- `src/billing/inception.rs` records the zero Git and asset baselines for a
  fresh paid browser allocation. Commit both baselines before making the
  catalog entry writable, so the first Git publication has a replay anchor.
- Never route `s3_gateway` traffic through the server's boundary. Never add gateway policy here.
- `src/s3/` admits through `app::membership` and writes only through `receive::publish_objects`. Keep S3 policy out of it.
- `src/iceberg/` admits like `src/s3/` and publishes each catalog change as one commit through `receive::publish_objects`, so branch policy applies. Table file writes publish nothing; `iceberg::writable` is their only write check.
- Table storage never replaces or deletes a key. Pointers anywhere in history may name it, and nothing yet proves a file unreferenced.
- `src/iceberg/browser.rs` serves browser metadata reads through ordinary repository access. `src/iceberg/maintenance/` expires snapshots through native Git publication. The Repository Cell snapshots settings when it leases a run so a new owner recovers the same publication.
- SQL POSTs retain the public mutation checks but never enqueue webhooks. Validate each attempt before writes or isolate staged chunk cleanup in its own savepoint.
- Catalog requests authenticate only by SigV4 in `server/http/boundary.rs`: no cookies, so no browser CSRF check. Their prefix names the repository for owner dispatch.
- S3 content over the gateway's Git blob limit uploads to the repository's LFS store before its pointer publishes.
- S3 content replacing a Crab file is prepared as Xet artifacts. `receive::publish_objects` attaches them to the capsule.
- `src/huggingface/` admits through `app::membership`, creates repositories and branches through native dispatch, and writes only through `receive::publish_objects`. Keep Hub policy out of it.
- Buffered Hub writes reserve process capacity before reading the request body. The tracked commit owns that reservation and its scratch files through publication, including after disconnect.
- Package registry uploads reserve the same budget through `WriteAdmission::read_body` before reading the request body. A spent budget answers 503 at once rather than queueing.
- A Hub commit never trusts uploaded shards: it rebuilds each file from staged xorbs, checks its SHA-256, and prepares Crab artifacts with `prepare_native_content`.
- A Xet reconstruction retains what its chunk URLs name until they expire. Chunk URLs serve only xorbs a signed reconstruction named.
- `github/native.rs` keeps repository admission, grants, archive checks, and Cell transactions with their native owners. Never add repository policy in `github/`.
- `/api/graphql` names its repository in the body, so its handler dispatches to the owner itself. Add a new mutation's target input to `MUTATION_TARGETS` in `github/mod.rs`.
- A field missing from `schema.graphql` fails with GitHub's own validation message. gh uses that message for feature detection.
- The `provider-cdn` composition feature is operator-owned and bound to an exact native catalog placement. Attach it to verified browse and upload-pack readers. Catalog records, Cellar, receive, and maintenance use origin layouts. The push log's overlay adds accepted leaves to reads and leaves every write on the origin. Source: `server/src/app.rs`.

## Module layout

- Follow the root [Rust module layout](../AGENTS.md#rust-quality-and-module-layout). Use `feature/mod.rs` with named production children.
- Keep small leaf tests inline. Mount larger suites from a sibling `feature_tests.rs` with `#[cfg(test)]`, `#[path]` and a private `mod tests;`.
- Keep component suites in `feature/tests.rs` or `feature/tests/mod.rs`. Never pair `feature.rs` with Rust sources under `feature/`.
- Share only reusable setup through `src/tests/`, gated by `cfg(test)`.
- `api/contracts.rs` generates UI contract types. Update the actual Serde owner, regenerate with `npm run contracts:generate` in `packages/ui`, and verify with `contracts:check`. Never hand-edit generated declarations.
- Keep detailed API preconditions in rustdoc. Do not copy them into a second specification.

## Common changes

| Task | Start here | Also inspect |
| --- | --- | --- |
| HTTP receive | `server/src/git/receive/mod.rs` | `src/git/receive/push_log/mod.rs`, `src/cells/repository/git_log/mod.rs`, `crates/crab-write/src/capsule_protocol/logged/mod.rs` |
| Package registries | `server/src/api/packages.rs` | `src/packages/`, `src/cells/package_registry/`, `src/cells/package_registry_catalog.rs`, `packages/ui/src/features/packages/`, `docs/packages.md` |
| Content reads | `server/src/api/contents/mod.rs` | `crates/crab-remote-git/src/snapshot/mod.rs` |
| Auth or routing | `server/src/server/http/mod.rs` | `server/src/server/http/boundary.rs`, `src/auth/mod.rs` |
| Read readiness | `server/src/repository/mod.rs` | `src/server/background.rs`, `src/repository/maintenance.rs`, `crates/crab-write/src/generation/mod.rs` |
| Dataset SQL and worker protocol | `server/src/api/datasets/sharded/sql.rs` | `crates/sql-worker/src/lib.rs`, `src/iceberg/query/mod.rs`, `crates/sql-protocol/src/lib.rs`, `src/api/datasets/queries.rs`, `src/cells/repository/dataset_sql.rs`, `src/api/datasets/tests.rs`, `src/server/peer_e2e_tests/datasets.rs` |
| Native Lance retrieval and PR comparison | `server/src/api/datasets/lance/nearest.rs` | `lance-reader/src/nearest.rs`, `src/api/datasets/lance/worker.rs`, `src/s3/tests/lancedb.rs`, `scripts/e2e/qualify_lance_commit.py` |
| Replica-local Lance serving | `src/api/datasets/search/live.rs` | `src/api/datasets/lance/releases.rs`, `src/cells/repository/lance_releases.rs`, `scripts/e2e/qualify_lance_releases.py`, `scripts/e2e/verify_lance_replicas.py`, `src/server/peer_e2e_tests/lance_fleet.rs` |
| Protected Lance release checks | `examples/ci/retrieval_checks.py` | `examples/ci/lance_release.py`, `src/cells/repository/integrations/policies.rs`, `src/api/integrations/pipelines/tests/policies.rs`, `scripts/e2e/qualify_lance_release.py` |
| Git LFS dataset qualification | `server/src/api/datasets/qualification/taxi.rs` | `scripts/e2e/run_dataset_scale.py`, `scripts/verify-dataset-scale-report.py` |
| Sharded Parquet queries and preparation | `server/src/api/datasets/sharded/mod.rs` | `src/api/datasets/index/worker.rs`, `src/cells/repository/dataset_jobs.rs`, `src/metrics/datasets.rs`, `docs/repository-apis.md` |
| Management and capacity | `server/src/server/management/mod.rs` | `src/server/capacity.rs`, `src/metrics/mod.rs` |
| Git imports and private organization forks | `server/src/git_import/mod.rs` | `src/git_import/source.rs` (validation), `src/git_import/native/mod.rs` (diskless protocol-v2 import), `src/git_import/lfs.rs` (source LFS copy), `src/git_import/git.rs` (fork process isolation), `src/git/receive/fork_lfs.rs` (fork LFS copy), `crates/crab-remote/src/prepare/capsule.rs` (shared Xet verification), `src/catalog/mod.rs` (fork lineage and access) |
| Read-only pull mirrors | `server/src/git_import/mirror.rs` | `src/git_import/native/mod.rs` (diskless sync publication), `crates/crab-remote/src/prepare/mod.rs` (`plan_verified`), `src/git/receive/publish.rs` (read-only refusal), `src/catalog/mod.rs` (mirror upstream) |
| Fork branch synchronization | `server/src/api/fork_sync.rs` | `src/git/receive/fork_sync.rs` (upstream pack and branch lease), `src/git/receive/publish.rs` (policy and receipts) |
| Create a branch from an issue | `server/src/api/links/branches.rs` | `src/repository/development_branches/mod.rs` (publication authorization and reconciliation), `src/cells/repository/collaboration/links/branches/creation.rs` (reservation and link), `src/api/links/branches_tests.rs` (Git and browser proof) |
| Open a pull request from a linked branch | `server/src/cells/repository/collaboration/links/branches/promotion/mod.rs` | `src/cells/repository/pulls/operations.rs` (atomic promotion), `src/git/receive/publish.rs` (receipt recovery before merge closure) |
| Link an issue and a pull request across repositories | `server/src/api/links/cross_repository.rs` | `src/cells/organization/development/mod.rs` (relationship and indexes), `src/cells/repository/issues/transfer/publication.rs` (stable issue origin) |
| Resolve qualified closing references | `server/src/repository/development_references.rs` | `src/cells/repository/collaboration/links/keywords/` (projection and publication), `src/cells/organization/development/descriptions.rs` (reverse index) |
| Fork pull request merges | `server/src/api/pulls/merge/mod.rs` | `src/git/receive/fork_merge.rs` (exact fork dependencies), `src/git/receive/publish.rs` (upstream policy and both ref leases) |
| Commit review suggestions | `server/src/api/pulls/review_threads/suggestions.rs` | `src/git/receive/publish.rs` (target lease and fresh review checks), `packages/ui/src/features/pull-requests/reviews/suggestion.tsx` (destination and commit dialog) |
| Browse APIs | `server/src/api/mod.rs` | `src/api/query.rs` (Git queries), `src/api/representation.rs` (encoding/ranges) |
| Add a CI pipeline provider | `server/docs/checks.md#external-ci-connectors` | Implement the v1 HTTP contract or supply a Python provider module to `examples/ci/external_connector.py`. Use Add integration for live setup, or provision an operator binding. |
| GitHub API and gh compatibility | `server/src/github/mod.rs` | `server/crates/graphql/` (execution), `src/github/schema.graphql` (served schema), `src/github/objects/` (resolvers), `src/github/rest.rs` (REST shapes), `src/auth/personal_tokens.rs` (credentials), `src/github/tests/` (gh documents and the real-CLI test) |

## Features and platform

- `provider-cdn` adds operator-owned physical-object CDN bindings and the bounded LFS read cache.
- `provider-cdn-qualification` enables the unqualified provider transport paths for dedicated validation builds.
- Default release HTTPS routes still require matching rows in `crates/crab-storage/src/cdn/qualified-scopes.txt`.
- Logical-file browser delivery is separate. `[downloads]` configures its viewer. The supplied browser deployment profile currently targets CloudFront.
- The crate has both a library and an auto-discovered main binary.
- `server/build.rs` requires packages/ui/dist/index.html and rejects symlink assets. Build the frontend before any Cargo check/test/build for this crate. Node requirements are in its README.

## Verification

Unit tests live with their owner. Examples include `src/api/links/branches_tests.rs`
for a leaf, `src/git/lfs/tests.rs` for a component and `src/catalog/tests/mod.rs`
for a component with several suites. Run `cargo check-layout` and
`cargo format --check` from the workspace root.

- `server/peer_e2e_tests.rs` exercises process composition and native peer handoff. `server/peer_e2e_tests/push_log.rs` pushes with stock Git while object storage is held, and hands accepted pushes to the next owner.
- `server/peer_e2e_tests/iceberg.rs` runs RustFS owner-loss checks. `rustfs_iceberg_mixed_compaction_failover` runs independent PyIceberg writers and current and tagged scans across two compaction interruptions.
- Shared setup lives in test-only `src/tests/`. Feature suites never import fixtures from another suite.
- `src/tests/http/`: HTTP fixtures and their deterministic identity provider.
- `src/tests/git.rs`: Git commands/history.
- `src/tests/server.rs`: server/Cell lifecycle fixtures.
- `src/tests/requests.rs`: counts, holds and releases a test server's object-storage requests.
- `src/tests/tls.rs`: peer identities.
- `src/tests/s3.rs`: S3 access keys, the S3 listener, and SigV4 signing for the S3 and catalog suites.
- `src/tests/archive.rs`: archive-race recovery checks.

Run from repository root. Root `AGENTS.md` owns build directories and caching.

```sh
npm ci --prefix packages/ui
npm run build --prefix packages/ui
cargo test -p crab-server --locked --lib auth::http::tests
cargo test -p crab-server --locked --lib git::receive::tests
```

These are focused checks, not full runtime qualification. Use affected-consumer
checks and dedicated CI for broader behavior. Existing interface/behavior slices
are in `scripts/check-crate-interface-builds.py` and
`scripts/check-crate-behavior.py`.

Dedicated and explicitly ignored qualifications:

- Replay [Crab's Linux CI baseline](../docs/architecture/crab-actions-implementation.md#1a-replay-the-linux-ci-baseline) with `cargo test -p crab-server --locked --lib linux_ci_tests -- --nocapture`. The planner tests use recorded GitHub evidence offline.
- Crab Agent uses the loopback-only `examples/qualify_agent/` and [Pi worker qualification](../packages/agent-worker/README.md). Default tests use the deterministic fixture. Live qualification requires an approved model and local credential.
- The [issue-to-PR trial](CELLAR.md#verify-a-rust-and-react-fix) runs only the fixed local fixture in `tests/agent_validation.py`. Keep the exact byte comparison before invoking either toolchain. Use the signed guest for arbitrary repository commands.
- Native Actions engine and Cellar qualification live in `tests/actions/`. Follow the [runner plan](../docs/architecture/crab-actions-runner.md#phase-0-results-and-remaining-gates). The Linux test needs a disposable daemon and must run serially.
- Image/service proof: `.github/workflows/http-server-container.yml`. Native fetch proof: `.github/workflows/git-protocol-v2-partial-clone.yml`.
- Browser UI changes require their own frontend checks.
- `packages::protocols::tests::embedded_registry_browser_round_trip` uses npm, Playwright Chromium, the embedded UI, OIDC and isolated native Cells. See [registry checks](docs/packages.md#check-the-embedded-ui).
- `packages::protocols::tests::registry_concurrent_publishes_and_reads_preserve_bytes_and_request_budgets` runs the [local Unix load check](docs/packages.md#measure-local-concurrency).
- `api::organizations::tests::browser` requires `agent-browser` and built embedded UI assets. It drives two real OIDC sessions through invitation, consent, and removal against isolated native Cells.
- `api::members::tests::team_access_browser` uses the same browser fixture. It verifies repository access before a grant, after saving it, and after revocation.
- `api::tests::large_downloads::browser_downloads_large_lfs_and_xet_without_cdn` is a local RustFS origin qualification. It drives directory downloads over 2 GiB for both formats and verifies saved hashes and range resume. `tests/qualify_browser_downloads.py` owns isolated storage setup and cleanup. Its external scratch and evidence command are in `README.md`.
- `browser_downloads_large_lfs_and_xet_through_cloudfront` uses real S3 and the deployed edge. `tests/qualify_cloudfront_downloads.py` owns its AWS resources, HTTPS relay, deployment evidence, and cleanup. Local policy tests do not replace a successful native CloudFront run.
- `tests/qualify_cellar_kubernetes.py` runs the Helm chart, container SIGKILL, large-file transfer, and complete-root restore on an explicitly selected three-node Kind cluster. Local setup and proof limits live in `deploy/operations.md`.
- `tests/qualify_billing_alerts.py` checks a signed event across process death and Cellar restart, then verifies private Prometheus scrapes and Alertmanager delivery. See `docs/billing.md` for the isolated fixture.

## Related documentation

- `server/README.md`: quick start and reading routes.
- [`server/docs/README.md`](docs/README.md): detailed contracts and qualification history.
- `server/Cargo.toml`: dependency and feature authority.
- `server/build.rs` and `packages/ui/package.json`: read these for embedding changes.

Update this guide when entry points, ownership, invariants, features, or test
routes change.
