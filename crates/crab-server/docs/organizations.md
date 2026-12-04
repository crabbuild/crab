# Organization authority foundation

The `Organization` native class uses schema 3 under `cells/organization/` and
shares the Cellar transaction, receipt and output gate. Explicit private
`cells bootstrap-organization --organization UUID --input-file JSON` resolves the
first owner's exact `{issuer, subject}` through Directory without profile
enrollment. It returns `/-/organizations/UUID`. Use fresh Organization Cell
UUIDs for schema 3.

Signed-in accounts with a public profile can also create an organization from
**New organization** at `/-/organizations/new`, or from the **+** menu.
`POST /api/organizations` accepts `{id, name, description}` and returns the
organization. The browser generates the fresh `id`, and the caller becomes the
first owner. Retrying with the same `id` and details returns the same
organization. Different details for that `id` conflict, and another account
cannot use it.
Signed-out sessions, repository Git tokens and automation identities cannot
create organizations. After creation, the browser offers **Add organization
members**, which sends ordinary invitations.

`/api/organizations/{id}` reads/edits metadata; `/members` lists bounded current
members, and `/members/{actor}` changes/removes active grants with expected
membership versions. `/invitations` lists bounded pending/expired offers;
`/invitations/candidates` searches public usernames;
`/invitations/{recipient}` reads, creates/edits/retries or cancels an offer.
`/invitation` reads/decides only the authenticated recipient's offer. Bodies deny
unknown fields. Repository Git tokens cannot access these account features.
Native authorization precedes receipt replay and mutations; last-owner guards,
invitation decisions, membership tombstones and audit append are transactional.

Removing a member or converting them to an outside collaborator also cancels
any pending invitations they sent. A pending edit keeps the original sender.
Cancelled invitations disappear from the recipient's invitation inbox and
remain visible in invitation history. The membership audit event records how
many invitations were cancelled.

Removing a member also revokes their direct grants on the organization's live
and deleted source repositories. Crab records those grants against the removal
version and repository ownership epoch. Conversion to outside collaborator
preserves repository access through direct grants.

In **People → Members**, select members on the current page, open the selection
menu, and choose **Remove from organization**. Review the members and the
access changes before confirming. `POST /api/organizations/{id}/members/removal`
accepts `{members: [{actor, version}]}` for 1–50 distinct current members and
returns `{removed}`. Crab validates the whole selection and requires a surviving
owner before committing any repository or membership changes.

Any member can leave with **Leave** in **Your organizations** or **Leave
organization…** in their own People row. Leaving is that removal naming only the
requester, with the same grant, fork and invitation effects. A member who is not
an owner can name only themselves, and can read only their own
`/members/{actor}` record for its version. Conversion and removing anyone else
remain owner-only, and the last owner cannot leave.

For 90 days after a member is removed or converted to an outside collaborator,
an owner can invite them from **People → Invite member** and choose **Restore
previous access** or **Start fresh**. Restoring access uses the former
organization role and restores manual memberships in surviving teams on
acceptance. The teams' current repository permissions apply. Eligible archived
direct grants also return where the repository still has the same ownership
epoch. Newer direct grants take precedence. **Start fresh** discards the
archived grants when accepted. An offer issued within the eligibility window
keeps the normal seven-day invitation deadline.

The catalog records pending departure and rejoin operations so the refresh
worker can complete interrupted changes. Grant edits and ownership transfers
can conflict until that pending operation finishes.

The owner-only invitation view includes `reinstatement` with the eligible
membership `version` and former `role`. Send that version as
`reinstate_version` alongside the role and invitation version to make a
reinstatement offer. Ordinary offers omit `reinstate_version`. Reinstatement
offers report `reinstates: true`. Stale membership versions conflict. Upgrade
serving and Organization Cell peers together before issuing these offers.

Current organization owners inherit Admin on their organization’s repositories.
Other organization members can inherit roles through repository team grants.
The account menu's **Your organizations** page and **Notifications →
Organization invitations** use `GET /api/organizations` with an optional
`after` continuation. The Directory index locates candidate organizations.
Current membership and pending offers are checked by each native Organization
Cell, including for organizations without repositories. Readable browser
links include the display-name slug and stable UUID. Organization invitation
emails use verified opt-in delivery and link to the inbox.

Discovery starts with fresh organization state. Bootstrap owners and invitees
are indexed automatically. People searches accept `q`, `role`, and an optional visible
`team` UUID. Invitation searches use `q`, `role`, and `status` for owners.
Search cursors bind the account, filters, and current organization revision.
Visible teams can choose a parent when created or be moved from **Team →
Settings**. Owners can move any team. Maintainers can move teams they manage
under visible parents they also manage. The Organization Cell rejects cycles,
secret parents, and a visibility change that would make a nested team secret.
A team's direct memberships control its administration. Its members inherit
repository grants from all ancestors. Descendant members receive parent team
mentions and appear in the parent roster without editable direct roles.

Maintainers who manage one side can propose the move from **Team → Settings**
or **Team → Child teams**. The other team's maintainers can approve or decline
under **Teams → Team requests**. The requester can withdraw their own request.
Approval rechecks both actors' current authority and the child version, then
applies the same cycle and visibility checks as a direct move.

`GET /api/organizations/{id}/teams/hierarchy-requests` lists the caller's pending
requests and those they are authorized to review. It accepts optional `team`,
`request`, `after`, and `limit`. `propose_hierarchy` takes the child `team` and `version`,
the proposed `parent`, and the requester's `side` of `child` or `parent`.
`decide_hierarchy` takes the child `team`, exact `request` UUID and an `approve`,
`decline`, or `withdraw` decision. The proposal submission UUID identifies the
request. Proposing, declining, and withdrawing leave repository access unchanged.

**Notifications → Team requests** lists requests the caller can review across
current organizations. `GET /api/notifications/team-requests` accepts an opaque
`after` continuation. Each row links to the exact pending request, with review
authority checked against current membership in the owning Organization Cell.

Use `GET /api/organizations/{id}/teams?parent={team}` for a paginated child
team list. A `reparent` team command takes the team's current `version` and a
`parent` UUID or `null`. A parent-team delete requires an organization owner
and the `hierarchy_version` returned as `tree_version` by the team detail.
Deleting a parent removes its entire subtree. Team **Repositories** distinguishes
roles inherited from ancestors from direct grants.

Cross-authority repository and project fencing remains separate work. See `CELLAR.md`
for preparation, expiry and coordinated deployment contracts. Native tests live
in `cells/organization/tests/`, HTTP tests
in `api/organizations/tests/`, and browser fixtures in
`packages/ui/tests/browser/organizations.e2e.ts`. The process qualifier also covers
private bootstrap, metadata persistence, profile enrichment and last-owner denial.

The manual `api::organizations::tests::browser` qualification uses two actual
browser/OIDC sessions and the embedded bundle. With `agent-browser` available,
build the UI, set the checkout's mounted `CARGO_TARGET_DIR`, and run
`cargo test -p crab-server --locked --lib api::organizations::tests::browser -- --ignored --nocapture`.
It creates a public profile, creates/accepts an invitation, observes the native
membership and checks that removal hides current metadata while retaining only
the recipient's historical decision. Browser cleanup is bounded and scoped to
its own sessions. The normal suite ignores it because it needs an external browser.


## Manage organization automation credentials

Open **Automation** as a signed-in organization owner. Create a named
identity, choose repositories, and assign Read or Write to each. Read supports
Git checkout and Git LFS download. Write additionally supports Git pushes and
Git LFS upload. Branch protection, rulesets and archive checks apply to
automation. Automation credentials are scoped to Git and Git LFS.

Issue a token for 1 hour, 1 day, 7 days or 30 days. Save the displayed token
in the CI secret store and use it as the password for Git username `crab`.
The server stores only a token digest. If the issuance reply is lost, refresh
the list, revoke the newly created token, and issue a replacement. Each
organization can have up to 32 identities, each with up to 50 repository
grants and four active tokens.

A token's grants are bounded by the identity's selected access at issuance.
Grant removals and downgrades reduce existing tokens. A new token is required
to use added or upgraded grants. Disabling the identity revokes all its
tokens. An ordinary rename retains access by repository UUID. A transfer
ends the grant, including when the repository later returns. Reapprove the
repository and issue a new token. Automation changes appear in **Audit log**.

`GET /api/organizations/{id}/automation` lists the current revision, identities,
grants and token metadata. `POST` uses `{expected_version, edit}`, where
`edit.kind` is `create`, `configure`, `enabled`, `delete`, `issue`, or
`revoke`. The browser session and CSRF checks govern writes. A stale revision
returns 409. Upgrade all serving replicas before using automation or
transferring repositories with the new ownership epoch.

The RustFS CI gate runs two `crab-server` processes against shared object
storage. It revokes a token through one replica while the other holds an
admitted Git push, verifies that neither replica serves or advances the
branch using the old token, and verifies that a replacement token can
still publish after restart.

## Review and export organization audit history

**Audit log** in the organization displays recorded organization, invitation,
membership, team, project, ruleset, and repository access events for current
organization owners. Records show the action, timestamp in UTC, actor and
affected account, team, project, or repository where recorded. Names from
account profiles reflect the current public profile. Historical repository
names reflect the event's own organization at the time it was recorded.

Filter by **Identity provider group sync** to see committed SCIM team links,
roster synchronizations, and unlinks. Events identify the team, Crab SCIM group
ID, group revision, and counts of roster entries added or updated and removed.
Link and unlink events identify the organization owner. Automatic roster
synchronization is attributed to SCIM. Replaying an already committed group
revision does not append another event. Upgrade all serving replicas before
recording the new event type.

`GET /api/organizations/{id}/audit-log` accepts an exact `action` (for
example `team_group_sync`), actor and affected `account` UUIDs,
`repository` name, inclusive `since_ms`, exclusive `until_ms`, and
`limit` from 1 to 50. The actor filter parameter is `actor`. Continue with
the returned `next` as `after` and the original filters, even after an
empty page. The signed continuation binds the owner and organization and
walks a fixed prefix of both event histories. Each source keeps its
append order. The combined view compares timestamps at the heads of both
sources.

Use **Export JSON** or **Export CSV** to save the current search. The API
accepts `export=json|csv` with the same filters. An export response contains
up to 500 matching rows and scans up to 512 events. A response with
`X-Crab-Audit-Next` has more history. Follow it as `after`, or use
**Export next part** in the browser. `X-Crab-Audit-Count` counts rows in the
response. The next part remains available after an empty response.
Organization ownership is checked on each request. Downloads omit the raw
provider identities, group names, and access digests in private storage.

Native Organization events are visible from the existing durable history.
Repository registration, access changes and transfers appear from the first
write that records an organization scope. Older repository records without an
event-time organization remain in the private catalog audit chain. Each side
of a transfer receives its own name and event, with access to its own preceding
history. Coordinate this catalog change across all serving replicas before
accepting new writes. Keep a pre-upgrade backup for rollback.

## Native standalone teams

`cells/organization/teams/` and `api/organizations/teams/` own direct teams,
current-incarnation memberships, visible/secret reads, maintainer controls,
creation policy, bounded pages and permanent submission cancellation/recovery.
Organization membership transitions update the same native authority. Fresh
private bootstrap prepares teams; existing organizations require
`cells prepare-organization-teams --organization UUID --actor OWNER_ACTOR_UUID`.
Read [the team preparation and API contract](../CELLAR.md#organization-teams).

The UI owner is `packages/ui/src/features/organizations/teams/`. Its account-bound
submission controller lives above application routing, so lost acknowledgements
can recover after navigation or organization removal without retargeting the
write. New native/HTTP tests live beside their team owners; responsive,
accessibility, conflict and recovery scenarios live in
`packages/ui/tests/browser/teams.e2e.ts`. Team Project listings and linking
reuse the organization Project collection and access policy.

Current team qualification: 13 native/HTTP team checks, all 476 native regressions
(six existing opt-in qualifications ignored), 13 CLI checks, 164 browser scenarios,
107 UI unit checks, strict all-target Clippy and architecture/format/build checks.
Real RustFS/two-account OIDC browser runs cover native side effects, a lost edit
reply followed by revocation, non-restoring rejoin, permanent rejected/cancelled
submissions, restart and team name reuse. Desktop and actual mobile dark screens
were inspected. The local preview preserves all 18 public repository resources
and 39 canonical tables per repository Cell. These results qualify the standalone
team slice.

Initial issue/PR metadata is owned by `cells/repository/collaboration/creation/`
and composed by `api/discussion_creation/`. Public create bodies optionally include
`metadata: {label_ids, assignee_ids, milestone}`. Initial values commit atomically at
record version one. Applied UUIDs recover current records without resetting later
assignments; metadata rejections remain terminal and permit explicit input review.
The private PR submission read returns original comparison tips for both outcomes.
See `CELLAR.md` for coordinated peer DTO deployment and native storage contracts.


SSO repository access uses exact signed OIDC group IDs alongside individual
members. `auth/oidc/` validates claims, `auth/principal/` resolves the current role
union/token ceiling, and `catalog/` commits complete access-list changes with their
audit outbox. The Members settings page edits both sources. Group-backed sessions
have a fifteen-minute ceiling; IdP synchronization and native organization/team
authority remain separate. See `README.md` for provider setup and `CELLAR.md` for
fleet deployment, proof and limits.
