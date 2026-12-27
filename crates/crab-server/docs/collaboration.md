# Issues, pull requests and reviews

Collaboration state lives in one native repository Cell whose committed LTX roots
are authoritative in object storage. Milestones and reactions use bounded typed KV
documents in that same SQLite transaction boundary. Collaboration does not mutate
Git refs unless a pull request merge publishes a ref update.

| Task | Start here |
| --- | --- |
| File an issue | [Profiles](#prepare-and-use-account-profiles) and [templates](#open-an-issue-from-a-repository-template) |
| Find or organize work | [Search](#search-issues-and-pull-requests), [saved views](#save-issue-views) and [triage](#bulk-discussion-triage) |
| Review a change | [Review requests](#request-pull-request-reviews) and [inline threads](#inline-review-threads) |
| Land a change | [Test a merge](#test-a-prospective-merge), [merge directly](#merge-a-pull-request) or [queue it](#merge-a-pull-request-through-the-queue) |
| Recover a missing response | [Retry an unchanged request](#retry-creations-safely) |

## Prepare and use account profiles

With the server running, explicitly initialize its shared native Directory:

```sh
"$SERVER" --config /secure/server.toml cells initialize-directory
```

The command uses the configured private mTLS management listener. It is
idempotent, leaves repository state unchanged and does not enroll accounts.
`cells directory-status` and `GET /internal/directory` report `missing`,
`outdated`, `migrating`, or `ready` with the current format/progress/revision. Missing preparation returns 503 `directory_unavailable` from profile
APIs and nonempty issue/PR lists; ordinary repository readiness does not imply
Directory readiness. Prepare it before enabling the updated UI/list contract.

Directory format 2 separates immutable qualified account identities from optional
public profiles. Existing format-1 directories require an explicit upgrade:

```sh
"$SERVER" --config /secure/server.toml cells directory-status
"$SERVER" --config /secure/server.toml cells migrate-directory
```

Deploy all serving peers together before migration. Initialization does not
convert an old directory. Ordinary Directory operations return a visible
503 `schema_upgrade_required` until the upgrade finishes. The private command
copies at most 100 profiles per native transaction and persists its cursor;
rerun after interruption to resume.

Existing UUIDs, names, handles, profile
versions, timestamps, enrollment reservations and command receipts are preserved.
Source table renames stop old code from creating new profile writes during the
copy, but mixed-version serving remains unsupported.

After the final atomic
format switch, retired tables and migration progress are removed. Only migration
code reads format 1. The 100-row limit also fits maximum-width Unicode identity
records within the native SQL byte bound. Repository records and the discussion
index do not change.

A trusted operator can reserve stable account UUIDs before public enrollment:

```json
[
  {"issuer":"https://identity.example","subject":"opaque-provider-subject"}
]
```

Save that array as a private identity file, then run:

```sh
"$SERVER" --config /secure/server.toml cells register-accounts --identities-file accounts.json
```

The private mTLS command accepts 1–100 explicit qualified identities in a file
of at most 256 KiB and returns ordered `ids` plus the native revision. Duplicate
or repeated keys return the same UUID without another account mutation. Different
issuers with the same subject remain separate accounts.

Registration creates no
public username, profile, repository, owner, organization, team or project grant.
Do not derive issuer/subject keys from names or owner labels. Profile enrollment
reuses a registered UUID; when no account exists it creates that identity and its
profile in the same native transaction.

Public profile/list DTOs stay unchanged,
and accounts without a chosen profile remain absent from public handle results.
Existing assignments require the explicit actor-ID preparation below; membership
remains catalog-owned and still needs its separate native-authority cutover.

Open `/-/profile` through the header's profile icon to choose a public username
and display name. The stable profile URL is `/-/users/{actor-uuid}`; `-` is a
reserved server route owner. These pages use the shared shadcn/Geist foundation
and retain request diagnostics behind `powerbar=1`.

| Endpoint | Contract |
| --- | --- |
| `GET /api/profile` | Current account's `{profile: object or null}` |
| `POST /api/profile` | Enroll with `{request_id, handle, name}`; returns 201 |
| `PATCH /api/profile` | Edit own profile with `{version, handle, name}` |
| `GET /api/actors/{id}` | Public profile by stable actor UUID |

Profiles require an active account session or trusted loopback local-operator
mode. Repository Git credentials alone cannot read or edit them. Mutations use
the existing session, Origin and CSRF checks and a 2 KiB body limit.

Inputs reject unknown fields; callers cannot supply an authentication identity or edit
another actor. Responses expose only `id`, `handle`, `name`, `version`,
`created_at_ms` and `updated_at_ms`, visible to signed-in users of this server.
Private `(issuer, subject)` keys are unique and never inferred from matching
email or display names.

Handles are unique, 1–39 lowercase ASCII letters/digits with single internal
hyphens. Display names contain 1–100 Unicode scalar values, without surrounding
whitespace or control characters. Enrollment retains its submission identity:
an identical retry resolves the current profile; conflicting payloads fail.
Edits use the captured version.

An identical immediate successor acknowledges a
lost reply without another write; other stale edits return 409. The UI retains
the draft and offers an explicit choice of saved values or rebasing that draft.
Renaming preserves the actor UUID and never changes repository permissions.

Issue/PR list and detail authors, comments, reviews, inline threads/replies,
thread resolving actors, activity actors and merge/pending-merge actors use `{name, profile}`: `name` is the recorded display-name
snapshot; `profile` is either `{id, handle, name}` from the current Directory or
null when that qualified account has not enrolled. The browser links the current
handle to the stable UUID; it never guesses a handle from the snapshot name.

The previous string shape is removed for these responses, including mutations
and submission replays. Git commit signatures and check/status
actors retain their separate contracts; reviewer invitations use the same
public author shape for reviewers and requesters. Actor-based
assignments use the separate contract below; catalog membership is unchanged.

The HTTP owner deduplicates page actors into one native Directory read
(at most 50 records, or 100 keys including thread resolving actors). Its private
`LookupActors` operation accepts at most 100 qualified keys,
returns minimal public summaries in input order and uses one Directory snapshot.

It performs indexed identity lookups rather than a catalog scan. Inputs count
Unicode scalar values, matching SQLite schema bounds and stored repository
identities. Native receipt/class checks still apply. Handlers recheck durable
repository membership after enrichment; thread reply/resolve controls use those
refreshed grants.

Repository counts/cursors and
Directory display names have separate snapshots; enrichment is not a distributed
transaction or an access grant. A rename neither rewrites source records nor
requires a discussion-index rebuild. Prepare the Directory before these enriched
responses are deployed, and update serving peers and the bundled UI together
for the DTO change.

No missing-schema reader or old DTO alias is supplied.
Response enrichment follows the repository transaction, so an enrichment error
does not imply a rolled-back mutation. Retry creates with the same submission
ID; reload versioned edits before retrying.

Organization/team repository grants, owner registration and remaining actor-backed
contracts and predicates remain unfinished. Choosing a handle matching a catalog
owner label does not acquire ownership.

## Use the collaboration route families

| Surface | Routes |
| --- | --- |
| Issues | `GET/POST /api/repos/{owner}/{name}/issues`, `GET/PATCH /api/repos/{owner}/{name}/issues/{number}` |
| Issue templates | `GET /api/repos/{owner}/{name}/issues/templates` |
| Issue comments | `GET/POST /api/repos/{owner}/{name}/issues/{number}/comments`, `GET/PATCH /api/repos/{owner}/{name}/issues/{number}/comments/{comment}` |
| Pull requests | `GET/POST /api/repos/{owner}/{name}/pulls`, `GET/PATCH /api/repos/{owner}/{name}/pulls/{number}` |
| Pull request templates | `GET /api/repos/{owner}/{name}/pulls/templates` |
| Pull comments | `GET/POST /api/repos/{owner}/{name}/pulls/{number}/comments`, `GET/PATCH /api/repos/{owner}/{name}/pulls/{number}/comments/{comment}` |
| Reviews | `GET/POST /api/repos/{owner}/{name}/pulls/{number}/reviews`, `GET/PATCH /api/repos/{owner}/{name}/pulls/{number}/reviews/{review}` |
| Pending review | `GET/PUT /api/repos/{owner}/{name}/pulls/{number}/pending-review`, `POST .../pending-review/submit` |
| Inline review threads | `GET/POST /api/repos/{owner}/{name}/pulls/{number}/threads`, `GET/PATCH /api/repos/{owner}/{name}/pulls/{number}/threads/{thread}`, `GET /api/repos/{owner}/{name}/pulls/{number}/threads/navigation` |
| Thread replies | `GET/POST /api/repos/{owner}/{name}/pulls/{number}/threads/{thread}/replies`, `GET/PATCH /api/repos/{owner}/{name}/pulls/{number}/threads/{thread}/replies/{reply}` |
| Apply review suggestions | `POST /api/repos/{owner}/{name}/pulls/{number}/suggestions` |
| Apply upstream review suggestions to a fork | `POST /api/repos/{fork-owner}/{fork-name}/upstream-pulls/{number}/suggestions` |
| Merge | `POST /api/repos/{owner}/{name}/pulls/{number}/merge` |
| Label search choices | `GET /api/repos/{owner}/{name}/discussion-search/labels` |
| Milestone search choices | `GET /api/repos/{owner}/{name}/discussion-search/milestones` |
| Issue type search choices | `GET /api/repos/{owner}/{name}/discussion-search/issue-types` |
| Markdown suggestions | `GET /api/repos/{owner}/{name}/discussion-search/{mentions,team-mentions,references}` |
| Team mention settings | `GET/PUT /api/repos/{owner}/{name}/mention-settings` |
| Account notification inbox | `GET /api/notifications`, `GET /api/notifications/unread`, `PUT /api/notifications/{id}/state`, `POST /api/notifications/bulk`, `POST /api/notifications/unsubscribe` |
| Account email notifications | `GET/PUT /api/notifications/email` |
| Watched repositories | `GET /api/notifications/watched`, `POST /api/notifications/watched/unwatch` |
| Repository notification preference | `GET /api/repos/{owner}/{name}/subscription`, `PUT /api/repos/{owner}/{name}/subscription` |
| Discussion subscriptions | `GET /api/notifications/subscriptions`, `POST /api/notifications/subscriptions/unsubscribe` |
| Discussion notification preference | `GET` and `PUT /api/repos/{owner}/{name}/issues/{number}/subscription` or `/pulls/{number}/subscription` |
| Stable discussion links | `GET /api/discussion-references/{repository_id}/{kind}/{number}` |
| Discussion attachments | `POST /api/repos/{owner}/{name}/discussion-attachments`, `GET /api/discussion-attachments/{repository_id}/{id}` |
| Labels | `GET/POST /api/repos/{owner}/{name}/labels`, `PATCH/DELETE /api/repos/{owner}/{name}/labels/{number}` |
| Assignees | `GET /api/repos/{owner}/{name}/assignees`; issue and pull `PATCH` requests replace assignments |
| Milestones | `GET/POST /api/repos/{owner}/{name}/milestones`, `GET/PATCH /api/repos/{owner}/{name}/milestones/{number}`, `GET /api/repos/{owner}/{name}/milestones/{number}/items`; issue/pull `GET/PUT .../{number}/milestone` |
| Reactions | `PUT /api/repos/{owner}/{name}/reactions/{target}`; discussion responses include personalized summaries |
| Conversation | `GET /api/repos/{owner}/{name}/issues/{number}/conversation`, `GET /api/repos/{owner}/{name}/pulls/{number}/conversation` |
| Conversation lock | `GET/PUT /api/repos/{owner}/{name}/issues/{number}/lock` and `GET/PUT /api/repos/{owner}/{name}/pulls/{number}/lock` |
| Comment visibility | `PUT /api/repos/{owner}/{name}/comment-visibility/{target}` |
| Edit history | `GET /api/repos/{owner}/{name}/edit-history/{target}` and `DELETE ...?revision={number}` |
| Activity | `GET /api/repos/{owner}/{name}/activity`, `GET /api/repos/{owner}/{name}/issues/{number}/activity`, `GET /api/repos/{owner}/{name}/pulls/{number}/activity` |
| Linked work | Issue/pull `GET .../{number}/links`; `GET/PUT /api/repos/{owner}/{name}/pulls/{pull}/linked-issues/{issue}` |
| Cross-repository linked work | `GET/PUT .../issues/{issue}/linked-pulls/{repository}/{pull}` |
| Development branches | `GET .../issues/{number}/links?include_branches=true`; `PUT/POST .../issues/{number}/development-branches` |
| Issue dependencies | `GET .../issues/{number}/dependencies/{blocked_by|blocking}`; `GET/PUT .../issues/{number}/dependencies/{direction}/{other}` |
| Assign or clear an issue type | `PUT .../issues/{number}/type` |

Every route prefix is `/api/repos/{owner}/{name}`. Browser mutations require the session cookie, canonical `Origin`, and CSRF token.

## Transfer an issue

Open an issue and choose **Transfer issue** in its sidebar. The picker shows
repositories under the same owner where you have Moderate access or higher.
You need that access in both repositories.

The move preserves the issue,
comments, assignees, reactions, retained edit history, and discussion
attachments. Retained revisions keep their authors, timestamps, and
attachments. Removed revision text stays removed. Labels match by name.
Milestones match by title and due date. The original URL continues to work.

Current transfer support covers open issues. Crab keeps the source issue in
place when it detects linked work that the destination cannot preserve.

`GET /api/repos/{owner}/{name}/issues/{number}/transfer` lists up to 30 eligible
destinations and accepts optional `q` to filter by repository name. POST the
same route with `request_id`, the observed issue `version`, and the destination
repository UUID as `destination`. A committed move returns `202 Accepted`.
Repeat the same submission to recover a lost reply. Read the original issue
URL for the current transfer status.

## Follow a transferred issue

The original issue detail returns a `transfer` object after a committed move.
`ready` includes the current destination repository UUID and address and its
issue number. The browser opens that issue and keeps the comment anchor.

`pending` means destination publication is still in progress. `unavailable`
omits the destination when the reader lacks current access. A retry of the
original creation can return the original `number` with `transferred: true`.

## Open an issue from a repository template

Commit templates to `.github/ISSUE_TEMPLATE/` on the repository's default
branch. **New issue** shows the template picker when it finds a template or
contact link. A selected filename can be shared with
`/OWNER/REPO/issues/new?template=FILE`. Repositories without templates keep
the ordinary issue form.

- Markdown `.md` files use YAML front matter for `name`, `about`, `title`,
  `labels` and `assignees`. The title and Markdown body are editable prefills.
- YAML `.yml` and `.yaml` files use `name`, `description`, `title`, `labels`,
  `assignees` and `body`. Forms support Markdown instructions, single-line
  inputs, text areas, dropdowns and checkboxes. The browser validates required
  answers and turns them into an editable issue description when submitted.
  A text area's `render` language wraps its answer in a code block.
- `config.yml` supports `blank_issues_enabled` and HTTP(S) `contact_links`.
  Disabling blank issues in the picker reserves that option for writers and
  admins. Existing API clients can continue to create issues directly.

The picker resolves named labels and enrolled assignee handles against the
repository. Unknown defaults are skipped. A one-hour proof authorizes the
exact selected defaults for the repository and contributor, including readers
who can open issues.

The native issue mutation rechecks label and assignee
eligibility and uses the existing creation receipt on retry. Template browsing
reads at most 32 files of up to 32 KiB each, plus the chooser configuration.

An organization or personal account can publish defaults in a repository
named `.github`. Store the files at the same `.github/ISSUE_TEMPLATE/` path
on that repository's default branch. A destination with a valid template or
`config.yml` uses its own chooser in full.

Otherwise, the chooser can use the
shared templates, configuration and contact links together. It links to the
source repository and resolves label and assignee names in the destination.

Crab's private defaults require current Read access to both repositories.
Losing source access hides the inherited choices and invalidates outstanding
proofs for new writes. The original submission can still recover an issue
created while the proof was authorized.

## Link a branch to an issue

Open **Linked branches** in the issue sidebar and choose **Link branch**.
Select a repository and one of its existing branches. Write access to the
issue repository and Read access to the branch repository are required.

Each issue supports up to ten links. Readers see branches only while they
can read both repositories. Issue transfers retain the links and continue
to check each branch repository's access.

`GET .../issues/{number}/links?include_branches=true` returns a `branches`
object with `items`, `version`, and `can_manage`. Each item contains the
target repository address, the full ref, and `exists`. A ref that has since
been deleted remains removable and appears as unavailable. The link follows
the named branch as commits change.

Send `{branch: {repository, reference}, active, version}` to
`PUT .../issues/{number}/development-branches` using the target repository
UUID and the issue's observed branch-link version. The response includes
the committed version. A conflicting mutation returns HTTP 409.

Choose **Create a branch** to publish a new branch in the selected repository
and link it to the issue. The starting branch defaults to the selected
repository's default branch. The server verifies Write access in both
repositories and applies the destination's normal Git branch rules.

POST `{request_id, repository, name, source_oid}` to the same endpoint,
using the selected repository UUID and the exact starting commit SHA.
Keep the request ID and payload for retries. On a lost response, reload the
issue to see the linked branch or the original actor's pending request.
Recovery links only the exact Git creation, even if the new branch has moved.

When a pull request opens from a linked branch, it replaces the branch on the
issue. Both conversations show **From linked branch**. This works with fork
heads and with issues in another repository in the same organization. For a
cross-repository link, the pull request author needs Read access to the issue
repository.

Merging into the default branch closes the issue when the merger
has Write access to the issue repository and the link still closes on merge.
Crab promotes up to ten matching issues per pull request in each link scope.
After an upgrade, the background worker indexes earlier branch links in batches.

## Link a pull request from another repository

Choose **Link pull request** on an issue and select a repository and pull
request within the same organization. Creating or removing the link requires
Write access to the issue repository and Read access to the pull request
repository. Either sidebar shows the relationship to readers with access
to both endpoints. The link follows the issue through transfers within the
organization.

Leave **Close issue on merge** selected to complete the issue when the pull
request merges into its repository's default branch. The merging account
needs current Write access in the issue repository. Use **Keep open** on
either sidebar to keep the relationship without automatic closure.

Use the pull request repository UUID as `{repository}` in the edit route.
GET returns the link's `active` flag and `version`. PUT accepts the desired
`active` flag, observed `version`, and optional `closes_on_merge` flag.
Omitting the flag keeps the selection on existing links and leaves new
links as related work.

Repeating a completed transition returns its current
state. A stale conflicting write returns HTTP 409.
Cross-repository links appear under `cross_repository` on the first page of
each linked-work response and are limited to ten per issue or pull request.

Crab captures the authorized issue state versions before publishing the merge.
The exact Git publication receipt lets the job recover if the response is
lost or the default branch moves. An intervening closure or reopen takes
precedence over a delayed cross-repository update.

## Link an issue from a pull request description

Use `Fixes owner/repository#123`, `Closes owner/repository#123`, or
`Resolves owner/repository#123` to reference an issue in another repository
in the same organization. The pull request must target its default branch.
Crab reads up to ten distinct qualified references in Markdown prose.

Both sidebars show **From PR description** to readers with access to both
repositories. Editing the description or retargeting the pull request
updates active references. A manual link and a description reference to
the same issue share one row.

Qualified references use the same merge authorization and receipt as
manual cross-repository closure. After publication, the saved references
remain visible even if the description changes. Description-only entries
in `cross_repository` include `from_description: true` and omit `version`.

## Close a linked issue when its pull request merges

In the pull request’s **Linked issues** section, enter an issue number and leave
**Close issue when merged into the default branch** selected. Writers can change
this option on an existing link. The issue stays open until the pull request
publishes to the repository’s default branch. A completed closure records the
merging author and a link back to the pull request in the issue timeline.

The linked-issue `PUT` accepts an optional `closes_on_merge` boolean. Omission
preserves an active link’s selection. New links submitted without this field
start as related work, as do existing links from earlier server versions. A
pull request can mark up to ten linked issues for closure. Link selection and
version changes use the same request and conflict behavior as unlinking.

Crab captures the selected issues under the Git publication policy lease and
updates open issues to **Completed** in the same Cell transaction as merge
completion. A retry finishes the captured closure even after the default branch
or links change. The update preserves the reasons on already-closed issues.

In a description targeting the default branch, write `Fixes #123`,
`Closes: #123`, or `Resolves #123`. Crab accepts the singular, plural, and past
tense forms in any case, with an optional colon. Use a keyword for each issue.

Crab reads up to 32 distinct same-repository issue references in Markdown prose.
Code blocks, inline code, block quotes, Markdown links and escaped examples do
not create links. A number resolves in the issue namespace even when a pull
request has the same number.

Both sidebars show description links. Edit the description to change them
before merge. A manual link and a description link to the same issue appear in
one row. Linked-work API items sourced from the description include
`from_description: true`.

Items omit `version` when there is no manual link to
edit. The `linked-issues/{issue}` edit route addresses the manual link.
Default-branch changes and PR retargeting affect the active links.
Completed merges retain the captured links and the issue's closure event.

The same keywords in a commit message close issues when the commit becomes
reachable from the default branch through Crab Server. Use `Fixes #123` in
the same repository or `Fixes owner/repository#123` for another repository
in the same organization where the publisher has Write access.

This covers Git pushes, browser commits and the commits actually published by a pull
request merge. Git credentials require the explicit token option for qualified
references. A topic branch push leaves the issue open.

The issue timeline identifies the authenticated publisher and links to the
exact closing commit for readers with access to the source repository.
Commit messages alone create no pull request relationship in either sidebar.

Crab verifies the committed ref receipt before applying closures and recovers
pending closures after an interruption.

One push or merge closes up to 100 issues through commit messages. Crab
follows history back from the new branch tip and ignores the references after
the first 100, so you can push a project whose history names thousands of
issues.

Before serving existing repositories, deploy all peers and run
`cells rebuild-search --owner OWNER --name REPO` to prepare discussion index
format 13. This indexes existing descriptions and preserves prior issue states.

Person mention suggestions require a matching `repository_id` UUID. Person and reference endpoints
accept an optional `search` of up to 80 characters and return up to 12 items.
Mentions search handles and display names of repository collaborators with
Crab profiles, including group-only collaborators with an unexpired, verified
OIDC session. Group candidates must match current repository grants and
suggestions expose only profile fields.

Group candidate lookup is bounded,
with exact handles ranked first. References search issue and pull request titles or number
prefixes across all states. Empty searches return collaborators or recent work.
Reference items carry an explicit issue or pull request kind because the two
sequences can share a number. Both reads recheck repository access before
returning results.

Team suggestions use a matching `repository_id` and an optional `search` of up
to 129 characters. They return up to 12 configured `@namespace/team` aliases
for closed teams visible to the current organization member.

Repository administrators can read or clear the binding. Saving a binding requires the
current organization owner and its expected repository settings version.
Each binding accepts up to 24 distinct team aliases. A binding grants no access.

Discussion writes queue newly introduced mentions. Delivery checks repository
grants and rechecks current team membership and visibility for team mentions.
A recipient gets one notification per write, with a direct
mention taking priority when both kinds apply. Plain handles resolve only if
their current binding predates the write.

Selecting a suggestion stores a
stable Directory or team UUID. Delivery is capped at 20 distinct mentions
per body version. When a repository has SSO group grants, addressed mentions
for accounts without explicit access are retained separately. An offline
recipient sees a retained notice when their signed-in session proves current
repository read access.

The account inbox returns up to 20 visible conversations by default.
Each account retains up to 100 recent conversations for explicit grants and
100 for addressed notices in group-backed repositories. Saved conversations
are retained independently. Source titles, links, and the unread indicator
require current repository access. See [Read the notification inbox](#read-the-notification-inbox)
for the view, cursor, and mutation contracts.

Reference lookups can resolve an independently authorized repository by name.
The response supplies its UUID. With `exact=true`, only exact issue and pull
numbers match. Selected cross-repository links persist the UUID and typed
number. The resolver checks current access before redirecting.

Account settings use `GET /api/profile/saved-replies` and versioned
`PUT/DELETE /api/profile/saved-replies/{id}`. Version zero creates a new reply.
The private Directory account owns up to 24 saved replies, independent of
public profile enrollment or handle changes.

Discussion attachment uploads accept a raw file body, a client-selected UUID
`id`, and a `name`. Files are limited to 25 MiB. Resending an identical
upload with the same ID recovers the same result. The uploader alone can read
an unpublished draft. Issue, pull request, comment, and review writes claim
linked drafts inside the same native transaction as the body.

Current repository readers can open published attachments. PNG, JPEG, GIF, and WebP
signatures allow inline display. Other files download as binary attachments.
Unclaimed uploads expire after 24 hours and the background sweep removes
their blobs. Removing a link from a published body keeps the uploaded file
accessible to repository readers.

## Separate collaboration triage from code write access

Repository membership supports `read`, `triage`, `moderate`, `write`, `maintain` and `admin` roles.
The collaboration split follows [GitHub’s repository-role reference](https://docs.github.com/en/organizations/managing-user-access-to-your-organizations-repositories/managing-repository-roles/repository-roles-for-an-organization); full role parity remains incomplete.
Triage can close/reopen other authors’ issues and PRs, apply/remove existing
labels and assignees, apply milestones, and request/cancel reviews.

It cannot push code, issue write-scoped Git tokens, merge, change draft readiness on
another author’s PR, edit another author’s title/body, create/edit label or
milestone definitions, publish releases, or administer members/settings. Moderate
and higher roles retain Triage capabilities. Authors retain their existing description
and own-item state controls; archive, pending-merge and version guards still
apply inside native commands.

Issue detail responses include `can_close` separately from `can_edit`; the
browser uses that capability for state controls. PR `can_manage` controls state
while `can_merge` still requires code write permission. Role edits use the
existing revisioned membership catalog and audit chain.

Detail capabilities and
edit admission read durable membership instead of inferring it from a public
profile or delayed routing snapshot. Rechecks across awaited reads are not an
atomic cross-authority fence. Complete moderation and required-review
permission parity remain delivery work.

Moderate inherits Triage. It can edit any issue title, body, or comment, and
create and edit repository labels and milestones. The conversation records the
editor in its activity and keeps the original author on the issue and comment.
The label catalog exposes edit and delete capabilities separately. Label
deletion, Git write, merge, and required approval eligibility start at Write.

Maintain inherits Write and can edit the repository description and configure
ordinary merge methods and auto-merge. Assign it directly or through a team
or signed OIDC group. A ruleset can explicitly grant repository maintainers
bypass. Admin controls access, default branch, protections, merge queue
configuration, archival, and transfer.

Native issue/PR edit inputs carry `can_triage` instead of their earlier coarse
management flag. Update fleet peers together before assigning the new role.
No catalog, canonical repository or discussion-index schema change is needed;
existing member records remain valid. No alias accepts superseded native inputs.

## Lock a conversation

Open **Lock conversation** on an issue or pull request. Issue locks require
Moderate or higher. Pull request locks require Write or higher. Choose an optional
reason and a duration of one hour, one day, one week, or until unlocked.
The conversation displays its lock reason and expiry. The timeline records
the lock and its expiry or a manual unlock.

The posting restriction applies to comments, comment edits, reviews, inline
threads and replies, and comments submitted with a state change. People with
lock permission can continue posting. Nobody can change reactions while
locked. Authorized users can close or reopen a discussion without posting a
comment. Pending review drafts stay private and can be published when the
reviewer regains posting access.

`GET .../lock` returns `{version, locked, reason, can_manage, can_post}`.
Temporary locks include `expires_at_ms` and `expires_in_ms`. The Repository
Cell uses its clock to end the restriction at the recorded deadline. Expiry
keeps the version, and the open page refreshes the status at the deadline.
Archived repositories treat all conversations as locked.

An untouched conversation in an active repository starts unlocked at version zero.
`PUT .../lock` takes `{version, change}` with
`change: {kind:"lock", reason, duration}` or `change: {kind:"unlock"}`.
Omit `duration` for a permanent lock, or send `hour`, `day`, or `week`.
Supported reasons are `off_topic`, `too_heated`, `resolved`, and `spam`.

The lock, search entry, and timeline event commit together. An exact retry
keeps the original deadline even if the lock has since expired. Reload on
HTTP 409 before submitting a changed choice.
Blocked contributions receive HTTP 423 with code `conversation_locked`.
A previously accepted submission can recover its receipt while locked.

Update every API and Repository Cell peer before setting conversation locks.
Older collaboration writers lack the lock check, and older activity readers
lack the new event kinds. Existing format-14 indexes require bounded lock
preparation through `cells rebuild-search --owner OWNER --name REPO`.

## Hide or unhide a comment

Choose **Hide comment** and a reason on an issue comment, pull request comment,
review, or inline review comment or reply. Issue comments require Moderate.
Pull request contributions require Write.

Repository readers can use **Show
comment** to expand the original content. Expanded comments offer **Unhide
comment** to current moderators. Hidden review bodies leave decisions in force.
Hidden inline comments keep their anchors, resolution controls, and replies.

A contribution's `minimization` value is `null` before the first change and
`{version, reason}` thereafter. Visibility begins at version zero. A null
reason marks a restored contribution. Write through `PUT .../comment-visibility/{target}`
with `{version, change}`. The change is `{kind:"hide", reason}` or
`{kind:"unhide"}`. Use a relative contribution address such as
`issues/42/comments/3` or `pulls/42/threads/1/replies/2`.
Reasons are `abuse`, `duplicate`, `low_quality`, `off_topic`, `outdated`,
`resolved`, and `spam`.

Visibility changes commit with their activity events. Retry a lost response
with the original version and change. If the version and desired state conflict,
reload on HTTP 409. Minimization controls the default display.

Authorized API reads, attachments, and discussion search retain the original content. Update
serving peers together before hiding comments to enable the new activity events
and batched presentation response. Existing comments need no migration.

## Mark duplicate issues and pull requests

Repository writers can post `Duplicate of #42` on its own line in a new
issue or pull request comment. The number resolves within the same repository
and discussion kind. Crab records the comment and an attributed event that
links the duplicate and canonical discussion. The same instruction works when
posting a comment with a close or reopen action. Closing remains an explicit
action.

The source conversation shows **Undo** on its current duplicate mark. An
authorized writer can remove that mark while retaining the original comment
and both events. The conversation response includes `undo_duplicate_event`
for writers. Use `PUT .../duplicates/{issue|pull}/{number}/undo` with
`{event}`. An exact retry returns the same result, and a stale event cannot
remove a newer mark.

## Track issue dependencies

Open **Issue dependencies** in the issue sidebar to see **Blocked by** and
**Blocking** relationships within the repository. Each entry links to the issue
and shows its current state. Repository readers can view relationships. Triage
and higher roles can find issues by title or number, then add or remove a
relationship from either issue.

Members can request `GET /api/repos/{owner}/{name}/issues/{number}/dependency-impact`.
The response contains issue summaries in `nodes`, directed `edges` from
`blocker` to `blocked`, and the direct issue numbers that would become
`ready` on closure. An already closed issue returns only itself.

The read follows open dependencies in both directions in one snapshot.
Each direction includes up to eight hops, 64 other issues and 160 edges.
When `partial` is true, paths and counts cover only the returned subgraph.
The ready list still checks every direct dependent against all open
blockers, including those outside the graph.

Issue details, issue lists, and repository and organization Projects show
**Blocked** when an open issue has at least one open blocker. Closing the last
open blocker clears the badge on the next read.

Closing or unlinking the final open blocker queues an `issue_unblocked`
notification for the open issue. The dependent issue’s followers, including
state-change subscribers, and repository issue watchers are eligible.
Normal mute, unsubscribe, actor exclusion and access rules apply. The
notification identifies the dependent issue. A direct mention or assignment
retains priority in the inbox.

The close transaction reads the reverse dependency index and checks the
remaining live blockers. Each direction is limited to 50 issues. One watch
outbox document records the transition and stable delivery IDs. Workers
advance one page of watchers for one issue per acknowledgement. No new
background scan or polling loop is required.

Reopening a blocker restores the badge while the relationship is active. Project rows expose the badge only to
readers with access to the source repository. Planning status remains editable
independently of the dependency graph.
Repository Project links open directly and support browser reloads.

The two directions share one version. Use the pair's GET to obtain
`{active,version}`, then PUT the desired `active` state with that version.
Version zero describes a pair that has never changed. Repeating the last
successful change recovers a lost response. Reload after an HTTP 409.

List requests return `{items,next,can_manage}` with up to 30 rows. Use
the exclusive `after` cursor to continue. Each direction supports up to 50
direct dependencies, and Crab rejects self-links, cycles, and graphs that
exceed the validation work limit. Dependencies track work state and leave
issue completion to the normal close action.

## Classify issues with organization issue types

Organization owners open **Issue types** to manage up to 25 shared types.
New organizations start with Task, Bug, and Feature. An owner can add a type,
edit its name, description, and color, disable or enable it, or delete it.
Settings changes appear in the organization audit log.

Repository members with triage access or higher can assign or clear a type
from an issue's **Issue type** control. Readers see the type in the issue
header and issue list. Renaming a type updates existing badges when the view
reloads.

Disabling hides its badges and removes it from the picker. Enabling
restores the existing badges. Deletion permanently removes that type from
the picker and existing issues. Repository transfers clear the effective
assignment because the receiving organization has its own types.

Owners read `GET /api/organizations/{id}/issue-types` for
`{version,definitions}` and send `{expected_version,definitions}` to the
same path with PUT. Each definition has an ID, name, description, color, and
enabled flag. Issue detail returns `issue_type` and includes `issue_types`
and `issue_type_version` for triage and higher roles. Send
`{expected_version,type_id}` to the issue type route to assign, with a null ID
to clear.

An exact retry at the same version recovers a lost response.
Reload the latest data after HTTP 409.
Update all serving peers before using the new settings so every peer can
read the new audit events and handle issue type requests.

## Edit multiple Project items

In a repository or organization Project table, select rows with their
checkboxes. The header checkbox selects the editable items on the current
page. Choose a status, priority, planning date or custom field, then select
**Apply to selected**. A blank optional value clears that field. Organization
Project edits require access to every selected item's source work.

**Undo** restores the previous values as one new edit. If another change
advanced any of the selected item revisions, refresh and make a new selection.
After an interrupted request, use **Retry submission** to recover its decision.

The existing Project commands endpoints accept
`{kind:"bulk_fields",project,items:[{item,version,change}]}`. A selection
contains 1–50 unique item UUIDs with their current revisions. Each change sets
`status`, `priority`, `start`, `end`, or `custom` using a `field` tag and
`value`. A custom change also identifies the field by UUID in `id`.

Planning dates and custom fields use `null` to clear a value. The entire
command commits or rolls back together and keeps one payload-bound receipt.
Upgrade the serving peers and embedded UI together before using this command.

## Show issue types in Projects

In **Settings** → **Views**, turn on **Show issue type** for a saved Project
view. Table views gain a **Type** column. Board and roadmap views show the
type beside the issue title. Organization Project views show this field for
same-organization issues from repositories the viewer can read.

In table view, select a type badge or **Set type** to edit the issue. Source
repository triage access authorizes this action. Archived repositories and
Projects show the type for reference. Changes appear on the issue and in
other views of the same issue when they reload.

Saved view definitions use `show_issue_type`, which defaults to false. Project
item pages supply the enabled `issue_types` and an `issue_type` per available
issue. The item has an `issue_type_version` when the source repository permits
an edit. Submit changes through the source issue type route.

Choose **Filter by issue type** above the Project view to narrow its items.
Use **No type** to find issues without an enabled type. Set **Issue type
filter** in **Settings** → **Views** to save that filter. A saved filter uses
the type ID, so it follows a renamed type.

Both Project item endpoints accept `issue_type` with an enabled type UUID
or `none`. Organization Project filters count issues from readable
same-organization repositories. Counts and pagination use the complete
matching set. Include the returned `type_cursor` with a filtered continuation.
A stale result or changed access requires restarting from the first page.

Use **Group by** in a table or roadmap to organize work by workflow status,
issue type, or a custom Project field. Boards offer status, issue type, and
single-select fields. Save the choice for a view under **Settings** → **Views**.

### Count and reorder groups

Group counts cover every matching Project item across its pages. For text,
number, and date fields, each page includes counts for its displayed groups.
Issues without an enabled type use **No type**. Drafts, pull requests, and
issues whose type is unavailable to the viewer use **Other work**.

Project managers can drag a saved view by its tab handle, or use the active
tab's **Reorder view** menu to move it left or right. The selected view stays
open, and the saved order applies to the whole Project. **Overview** stays
first where available, and **History** stays last.

Both Project command endpoints accept `reorder_views` with `project`,
`version`, and `order`, a list containing every saved view UUID exactly once.
The command updates the view order and records it in Project history.

Organization owners can change **Default Project access** under organization
**Settings** → **Project policy**. It starts at **Read**. The confirmation shows
how many existing Projects inherit the default. The change also applies to new
Projects. Projects with explicit base roles keep them.

In an organization Project, **Manage access** lets Project administrators set
an explicit base role, select **Organization default**, or grant **Read**,
**Write**, or **Admin** to current members, teams, and outside collaborators.
**No access** hides the Project from members without a grant. A current direct grant takes precedence
over the base role. Active team memberships can add access.

Organization owners and the creator's original membership retain administrative access.
Write includes editing planning data and views. Admin also includes managing
access and opening or archiving the Project. Linked issues and PRs still follow
their repository permissions. Work and history from an unreadable linked
repository omit its identity, custom field values, and history field changes.

To share a Project with a guest, select **Outside collaborator** and search by
Crab username. The guest must have a current direct grant on a repository owned
by the organization. The Project appears in the guest's organization Project
library.

Guests see only the Projects shared with them. They can neither create
organization Projects nor access the organization roster. Project Admin grants
let guests manage individual collaborators, with team grants reserved for
organization members.

Removing the last qualifying repository grant makes the saved Project role
inactive immediately. Restoring repository access reactivates the saved role
unless the Project grant was removed or the guest joined the organization in
the meantime. Organization membership uses its own Project access rules.

### Assign project roles

Project admins can call `GET /api/organizations/{id}/projects/{project}/access`
to read the effective base role, optional override, organization default and
its version, grants, and Project version. Post `set_access` to the organization
Project command endpoint with `project`, `version`, `target` (`{kind:"base"}`,
`{kind:"member",id}`, `{kind:"team",id}`, or `{kind:"outside",id}`) and `role`
(`none`, `read`, `write`, or `admin`).

For a base role, pass `role: null` and the
displayed `default_version` to inherit the current default. `none` removes an
explicit grant.
A Project supports up to 100 explicit grants. A grant to a member expires when
that membership ends. Team grants check the active roster on every operation.

`GET /api/organizations/{id}/projects/context` returns the library name and
whether the caller can create Projects. Project administrators can call
`GET /api/organizations/{id}/projects/{project}/collaborators?q={prefix}` to
find eligible guests and their account UUIDs. With `member=true`, the search
returns current organization members matching the username prefix.

Organization owners can call `GET /api/organizations/{id}/project-policy` for
the current `role`, `version`, `affected_projects` count, and opaque `scope`.
Submit `set_default_access` with the new `role` and the displayed `version`
and `scope`. A different set of inheriting Projects or changed default requires
a fresh confirmation. A successful change appears in the organization audit log.
Upgrade all serving peers before using Project access policies or guest links.

Open **Teams** → a team → **Projects** to search its linked Projects and browse
the active and archived lists. The list requires current access to both the
team and the Project.

An organization owner, or a maintainer who also has
Project Admin access, can choose **Link a project**. Linking an active Project
adds a Read grant for the team. Existing Write and Admin grants remain in
effect. Manage or remove the grant under **Manage access** on the Project.

`GET /api/organizations/{id}/projects?team={team}` scopes the Project
collection to that team. Add `linkable=true` to search unlinked active Projects
the caller can administer. Submit `link_team` to the standard Project command
endpoint with `project`, `version`, and `team`. Current team and Project roles
are checked in the same native transaction as the grant and its receipt.

In an organization-owned repository, open **Projects** → **Linked projects**
to search active and archived shared Projects owned by that organization.
The list requires current Read access to both the repository and the Project.

On the **Active** tab, choose **Link a project** to list an active Project you
can edit. The same link appears in the Project's **Repositories** panel and lets Project editors
add issues and pull requests from the repository according to source access.
Use that panel to remove the link.

### Find projects by repository

`GET /api/organizations/{id}/projects?repository={repository}` scopes the
collection to links for the repository UUID. Add `linkable=true` to search
unlinked active Projects you can edit. Submit `link_repository` with
`project`, `version`, and `repository` to the organization Project command
endpoint. Publication rechecks access and ownership under the organization
policy lease.

An organization Project administrator can set **Default repository** under
**Repositories** → **Manage**. The destination must be an active, readable
repository owned by the organization. Saving the default also links the
repository and lists the Project on its **Linked projects** page. Clear or
change the default before removing that link.

In the Project's **New issue** form, the default is preselected for people
who can write to it. They can choose another writable linked repository.
If the default is unavailable, the form asks for a destination. A saved
draft or retried submission retains its chosen repository.

Submit `set_default_repository` with `project`, `version`, and a repository
UUID or `null` to the organization Project command endpoint. The server binds
the default to the repository's current ownership epoch. Project detail
returns `default_repository_configured` and the currently visible, active
`default_repository`. A Project membership grants no repository access.

With source repository triage access, drag an issue to another type group in
a table or board, or use the **Change issue type** control in any layout.
Moving to **No type** clears the assignment. The item retains its Project
workflow status and dates.

Project editors can drag work between status or custom field groups on a
table or board. Dropping into **No value** clears the custom field. These
moves use the versioned Project item command and preserve other item fields.

On a board grouped by workflow status or a single-select Project field,
select cards individually or with the checkbox in a column header. Drag any
selected card to a destination, or choose a column under **Move selected to**.

The selection covers editable cards on the current page, including selections
from different columns. The move uses one bulk Project submission and offers
**Undo** after saving. Cards already in the destination keep their revisions
and still participate in the batch's conflict checks.

In a saved board view, open a column's menu and enter an **Item limit**.
The header shows the matching item count and the limit, with a warning when
the count exceeds the limit. A limit is advisory, so moves and additions can
still put work into the column. Each saved view and grouping has its own
limits. Project managers can change or remove them.

Both Project command endpoints accept `column_limit` with `project`,
`version`, and `column: {view, group_by, value, limit}`. The limit is a positive
32-bit integer. Use `null` to remove it. Saved board views expose the optional
`column_limits` map keyed by grouping and column value.

Group values are status
names, issue-type UUIDs or `none`/`other`, or single-select option names (the
empty string means **No value**). Older records without this field load with
no limits. Update all server replicas before first saving a limit so each
replica can read the updated view definition.

Choose **Add work to** on a status or custom-field group to start an item
with that value. The editor keeps the prefilled value when you switch work
sources. Unfinished items started this way have separate recovery drafts.

In a repository Project, **Create issue in** on an issue-type group opens
the new issue editor with the type selected. The issue, its type, and its
Project membership save together. This action also supports **No type**.

If a type is disabled before submission, the editor can select an enabled
type and keep the draft. The repository Project `create_issue` command
accepts an optional `type_id` with the enabled organization type UUID.

In an organization Project, choose **New issue** when adding work, or
**Create issue in** on an issue-type group. Choose a linked repository
owned by the organization where you have Write access. The editor keeps
the selected issue type and planning fields in its recovery draft.

Open a saved draft note and select **Convert to issue** to publish it in
one of those repositories. The issue replaces the draft in the same
Project row with its planning fields intact.
Organization Project `create_issue` commands take `project`, `repository`,
`item` (with no subject), and an optional `type_id`.

Include `draft_version`
with the saved item's current revision to convert it. The revision stays
reserved until the destination returns a receipt. Rejection or cancellation
before publication releases the reservation and leaves the saved draft intact.
The server reserves the Project item, commits the issue and type in the
repository, and then links the issue.

Retry an interrupted submission with
the same request ID to recover the original result. **Cancel if not
applied** fences a pending creation or completes the link if the issue
already exists.
After five minutes, Crab automatically finishes the link for a published
issue or cancels a submission that never published, even if the browser
has lost its saved request.

Use `group_by=status`, `group_by=issue_type`, or `group_by=field:<UUID>` with
either Project item endpoint to receive `group_counts`. Issue-type groupings
include `issue_type_group` per item and carry `type_cursor` on continuation.

## Edit pull requests and review summaries

Pull request authors can choose **Edit pull request** beside the title to update
the title and description. Review authors can choose **Edit review summary** on
a submitted review. These edits preserve the review decision, reviewed commit,
and permalink. If a newer version was saved, the editor keeps the draft and
asks the author to compare it with the current content before saving again.

## View edit history

Choose **edited** on an issue or PR description, comment, review, inline
comment, or reply. Repository readers can compare the text before and after
an edit and see its time and editor. Inline history includes suggested
replacements. History starts with the first recorded edit after upgrading.
Title, state, and metadata changes do not create a body revision.

The original captured version and the 99 newest intermediate versions are
retained. The after panel is unavailable when the adjacent version was
removed or fell outside retention. The content author or a repository
writer can remove a historical version.

The timeline of edits still shows
when it was edited and who edited it, along with the removal attribution.
Removal applies to served history. Backups and object versions follow
the deployment’s retention policy.

`GET .../edit-history/{target}` returns `{items,next}`. The page lists up
to 30 edit headers newest first. Continue with the exclusive `before` cursor.
Use `?revision={number}` to receive `{revision,before,after,can_redact}`;
each available text version contains a `body` and an optional `suggestion`.
Use `DELETE .../edit-history/{target}?revision={number}` to remove that
retained version. The action is idempotent. The `has_edit_history` field
on discussion cards identifies contributions with recorded versions.

## Search issues and pull requests

List endpoints accept `q` (up to 256 characters), `limit` (1–50), `sort`,
`direction`, and an opaque exclusive `before` cursor. State belongs in the query,
for example `q=is:closed label:bug`. Use `is:locked` or `is:unlocked` to
filter by effective conversation lock. The **Conversation** menu changes the
global lock filter while preserving other conditions.

A lock-filtered cursor
can expire when a temporary lock ends, and an archive state change invalidates
the cursor. Restart the search to use the current matches. An absent `q` defaults to
`is:issue is:open` for the issue workspace and `is:open` for the PR workspace.
An explicit query has no additional hidden state filter.

The issue endpoint
searches both discussion kinds; the PR endpoint retains its PR scope.
Use `is:queued` to find open pull requests admitted to a merge queue in
repository or workspace search. Combine it with `base:main` to narrow to a
target branch, or use `-is:queued` to exclude queued work.

An auto-merge request
waiting for eligibility starts matching when it takes a queue position.
The qualifier uses member access, including read-only members. Queue membership
changes invalidate continuations for queued searches.
Use `is:issue` or `is:pr` to include all states of that kind.

The former separate
`state` parameter is rejected; milestone and release state parameters keep their
own contracts. Text terms search titles, bodies, conversation comments, submitted reviews, inline threads and replies. Spaces and `AND` require both terms; `OR` matches either; parentheses
support up to five nested groups. Quote phrases and multiword label names.

Common qualifiers include `is:open`, `is:closed`, `is:merged`, `is:unmerged`,
`is:issue`, `is:pr`, `state:open`, `state:closed`, `draft:true`, `draft:false`,
`label:name`, `milestone:"title"`, `author:username`, `author:@me`, `no:label`,
`no:assignee`, `no:milestone`, `assignee:username`, `assignee:@me`,
`assignee:*`, and `assignee:actor/UUID`. `is:closed` includes merged PRs.
Repeated label qualifiers mean AND; comma-separated label names mean OR.
Milestone titles match exactly, case-insensitively, including closed milestones.

Quote spaces, commas, colons or escaped quotation marks as literal title content.
`-milestone:"title"` excludes that milestone; `no:milestone` finds unassigned
issues and PRs. Counts use the same authoritative predicate as results.
Prefix a term or qualifier with `-` to exclude it. Missing-metadata qualifiers
cannot be negated. Unknown qualifiers and malformed syntax return 400.

Use `base:release/2.0` for pull requests targeting that exact branch, or
`head:backport/` for source branches beginning with that prefix. Use short
branch names with their original case. Repository search suggests both
qualifiers; they also work in workspace search, grouped conditions, and
exclusions.

A merged pull request remains searchable by its recorded branch
names after the source branch is deleted.
Public readers can filter by visible local source and target branches. A
fork source name that is hidden on the PR cannot match a source branch filter
or contribute to its counts.

For organization repositories, open **Types** above the issue list or add
`type:"Incident report"` to the search. Names match case-insensitively. Use
`no:type` to find issues without an enabled type. Disabling an issue type
hides it from search and puts its assigned issues in the **No type** results
until it is enabled again.

Type filters compose with text, state, and other
qualifiers. The menu replaces top-level type filters and preserves grouped
conditions. Search suggestions include enabled type names as you type.

Counts and pages use the same indexed type filter. Type changes or assignment
changes can invalidate a continuation cursor. Return to the first page after
a stale-cursor response.

Count qualifiers `comments`, `reactions`, and `interactions` accept a nonnegative
integer, `>n`, `>=n`, `<n`, `<=n`, inclusive `n..n`, `n..*`, or `*..n`.
For example, `is:open comments:>=3 -reactions:0` finds open work with at least
three conversation comments and at least one reaction. Interactions are the sum
of conversation comments and reactions on the issue/PR itself; inline review
replies and reactions on individual comments/reviews remain separate targets.

Each bound must fit a signed 64-bit integer. Negative/fractional counts,
overflow, empty or reversed ranges return 400. Boolean grouping, exclusions,
state counts, sorting and query-bound cursors use the same native predicate.
No new schema/preparation is required: domain mutations already update these
metrics in the discussion index transaction. Completion offers numeric examples.

Date qualifiers `created`, `updated`, `closed`, and `merged` work in repository
and workspace search. Compare with `>`, `>=`, `<`, or `<=`, or use an inclusive
range such as `merged:2025-01-01..2025-01-31`. Use `*` for one open end.
Calendar days are in UTC. RFC 3339 timestamps accept a UTC offset and up to
millisecond precision.

For example, `updated:>=2025-01-15T09:30:00-05:00`
uses 14:30 UTC as its lower bound. An exact second includes its stored
milliseconds. `closed:` reads the current close timestamp, including merged
PRs. Reopening clears that timestamp. `merged:` reads the recorded merge
completion time. Unavailable dates match no positive date filter.

Author usernames match current Directory handles case-insensitively; `@me`
binds the authenticated qualified account even without a public profile.
Unknown handles match no records; exclusion, AND/OR and grouping retain their
normal meanings. Display names never resolve identities. Renames release the old
handle without rewriting discussion records; handles are not access grants.

Private native list inputs carry exactly the ordered bindings extracted from
the query. Public HTTP parameters cannot supply those bindings. Directory reads
7/8 resolve at most 64 handles or return up to 20 public actor summaries from
one indexed handle prefix.

Read 8 returns `items` and `truncated`, rather than a
bare array; update all native peers together. No older-output reader is supported.
Integration-account author syntax, mention search predicates and complete
involvement predicates remain open.

### Measure issue list work

Run `cargo test --locked -p crab-server --lib issue_page_read_budget -- --nocapture`
from the workspace root. The native fixture reports elapsed time for 1, 10 and
30 open issues and limits the number of SQL, document and prefix reads used to
assemble summaries. Elapsed time is diagnostic and varies with the host.

At debug level the `discussion page` event separates counts, candidate selection
and summary serialization in microseconds. It includes the returned row count,
serialized summary bytes and whether this was a continuation. Query text, cursor
contents and issue titles are excluded. These timings end before label and HTTP
enrichment. Cell reads do not correspond one-to-one to object store requests.

### Qualify Issues at repository scale

From the workspace root, use Python 3.12+, native RustFS, AWS CLI, OpenSSL
and a release build of Crab Server. Keep the artifact directory private.
Each run starts two loopback servers and a fresh local RustFS bucket, then
leaves the synthetic data, test keys, logs and `results.json` in that directory.

```sh
python3 crates/crab-server/tests/benchmark_issues.py \
  --server target/release/crab-server --artifacts "$HOME/Workspace/issue-qualification" \
  --size 1000 --concurrency 8 --samples 100 --enforce-budgets
```

Start with 100 issues for a smoke test. Compare identical runs at 1,000,
10,000 and 100,000 issues on an idle host. Check disk and time before going
larger. At the one-million limit, setup alone issues a million creates and
900,000 closes. The cluster uses a 32 GiB local limit per node and one-day
peer certificates. Use `--max-load` to reject runs exceeding a chosen
one-minute load average at either end.

The runner times warm reads with one client and again at the requested
concurrency across both listeners. It records latency percentiles for valid
responses, throughput, response bytes, statuses and failures. Incorrect
results always fail the run. With `--enforce-budgets`, provisional p95 limits
are 100 ms for lists, continuations and details, 75 ms for hierarchy,
200 ms for subtree and blocked queries, and 150 ms for dependency impact.

Clients share the local operator. They compete to rename one issue and each
post a comment. Both listeners must agree on the winner, persisted comments,
search counts and rejection of the old cursor. Run the separate two-account
test to race an administrator and a triager closing the last blocker.

```sh
cargo test --locked -p crab-server --lib concurrent_triagers_observe_one_close_and_the_same_unblocked_issue
```

## Search issue relationships

Repository members can combine these filters with other search terms.
Issue numbers resolve in each searched repository. A subtree excludes its root.

| Filter | Matches |
| --- | --- |
| `parent-issue:42` | Direct children of #42 |
| `descendant-of:42` | Descendants at all levels, including closed work |
| `has:parent-issue` / `no:parent-issue` | Issues with / without a parent |
| `has:sub-issue` | Issues with at least one child |
| `is:blocked` | Open issues with an open blocker |
| `is:blocking` | Open issues blocking other open issues |
| `is:ready` | Open issues with no open blockers |

## Save issue views

`GET /api/repos/{owner}/{name}/issue-views` returns `{version, items}` for the
current qualified account and immutable repository UUID. Each item contains
`{id, name, icon, query, sort, direction}`. `PUT` replaces that collection with the
expected `version`; an exact retry recovers a completed write, and a stale
change returns `409`.

JSON schema mismatches return `422`; invalid names,
queries or collection limits return `400`. Deleting the last view retains the collection version so
an older request cannot recreate it.

A signed-in repository reader may save up to 24 views per repository, without
public profile enrollment or write access. IDs must be unique nonnil UUIDs;
names are 1–80 characters without controls or surrounding whitespace. Queries
use the existing 256-character discussion search grammar; sort and direction
use the same enums as issue lists.

Account and repository scope are derived
from authentication and the route, never accepted from the request body.
Storage uses native Directory documents and needs no schema migration or
discussion-index rebuild. Update native peers together.

`GET /api/repos/{owner}/{name}/issue-views/shared` reads the separate
repository collection for signed-in members. Maintainers can use `PUT` on
that route with the same version and validation rules. The repository cell
rejects edits while archived. Switching visibility starts a new draft.

The Issues sidebar groups Assigned to me, Created by me, Mentioned and Recent
activity above Views, Projects, Milestones and Labels. Mentioned opens the
repository’s issue mention notifications, since mention search predicates remain
unfinished.

Recent activity sorts open issues by latest update. Save view copies
the current query, sort, direction and workspace layout. The optional
`layout` object stores `mode` (list, tree, table, board or timeline),
`group` and unique `hidden` column names. Views without a layout use the
browser defaults. Opening a saved view applies these values to the issue list. Personal views stay private to the account across devices.

### Populate the author menu

The shared Author menu uses `GET .../discussion-search/authors` with `query` and
`search`. It searches registered public usernames by prefix, ignoring ASCII case
and an optional leading `@`; it does not resolve display names or infer accounts
from repository member names.

The response includes public `actor` summaries,
validated query destinations, selection state, `self`/`clear` choices and an exact
truncation flag. No issuer/subject claims cross HTTP. Native query navigation
replaces global author conjunctions and exclusions while retaining predicates
inside OR groups. Maximum-length queries disable destinations that cannot fit.

Selecting a username or Yourself closes the menu, clears pagination, and preserves
sort, direction and diagnostics in the URL. Clear removes global author terms.
Keyboard navigation, focus return, reload, failed-read retry and narrow layouts
use the same shadcn picker as labels and milestones.

`@me` remains useful without
a registered profile. Non-enrolled authors have no selectable username; recent
contributor ordering, integration accounts and complete participant filtering
remain unfinished. Directory reads recheck current repository access before
returning choices. No canonical schema or discussion-index rebuild is needed.

`GET .../discussion-search?query=label:he&cursor=8` returns authorized
repository suggestions and syntax feedback. `cursor`, `start`, and `end` count
browser UTF-16 units; replacement offsets enclose the current token.
Suggestions discover both kinds, draft/merge predicates, and up to 20 active
labels or public author usernames without crossing the repository authorization boundary.

Lists query a native SQLite/FTS5 projection across all matching records. Each
response includes `matching` for the exact query, `counts: {open, closed,
merged}`, `authored_by_me`, and `navigation`. `authored_by_me` identifies a
global positive `author:@me` conjunction; excluded self terms and self terms
inside OR groups do not select the personal view.

The UI uses that native result
for its Created by me/Authored by me navigation. A global positive Open/Closed conjunction produces
`navigation: {kind:"state", selected, open, closed}`. Those counters describe
its destination queries; closed includes merged PRs.

Other searches produce
`navigation: {kind:"results"}` and retain the exact predicate, showing the total
matching result count instead of manufacturing state tabs. This includes
unrestricted searches, merge-state predicates, exclusions, conflicting states,
and states inside OR groups. Repeated identical global state terms remain one
state facet.

Non-state atom spelling, quoted literals, and boolean grouping
survive state changes. A state destination is null when it cannot fit the
grammar's size/depth/term limits; the UI disables that control and explains the
limit without truncating filters. Counts, ordered rows, selected label
names/colors, and navigation share a native snapshot.

### Read discussion list entries

Each list item carries
`kind: "issue"` or `kind: "pull"`; PR items also include draft and branch metadata.
Clients must use kind with number for identity and destination links because
issues and PRs allocate numbers independently. Summaries omit bodies;
`comment_count` counts conversation comments, and `reaction_count` counts
reactions on the issue/PR body.

`sort` accepts `created` (default), `updated`, `comments`, `reactions`,
`thumbs_up`, `thumbs_down`, `laugh`, `hooray`, `confused`, `heart`, `rocket`,
`eyes`, and `relevance`. `updated` uses the source discussion's update timestamp;
comment/reaction writes do not fabricate edit timestamps. Relevance combines FTS5
BM25 ranks for positive scoped text terms; terms shorter than three Unicode scalars
retain literal substring matching without trigram ranking.

`direction` is
`desc` (default) or `asc`. Discussion number, then kind, break ties in the same direction.
`next` is null on the last page. Cursors bind the repository, query, endpoint kind scope,
ordering, resolved author identities, generation and revision.

Reassigning a handle invalidates its old cursor even without a repository mutation. Malformed cursors return 400; changed
queries or index contents return 409 `stale_search_cursor`. Restart at the first
page to obtain a fresh snapshot. Comment pagination remains numeric.

The current discussion index format is 21. Preparing a ready format 20
replaces comment triggers without recopying rows. Issue comment and reaction
changes update counts in the same transaction. Issue text stays indexed when
its normalized title and body are unchanged. The index retains qualified author identities,
milestone catalog entries and stable actor assignment keys, and adds searchable
assignment name snapshots, transactional reviewer relationships and per-source
commenter identities, transactional contribution text/FTS, latest-review/decision
references, chronological conversation references, lock state, issue types,
check summaries, merge queue membership and dependency edges. Format 20 adds transactional
issue totals and created/updated ordering by state. Upgrading from format 19
copies up to 64 issue headers per step without rebuilding full-text content.
Run the existing discussion index preparation before serving searches.
Format 18
upgrades by copying active dependency edges in batches of eight. Issue
hierarchy filters use the existing Projects relationship indexes.

Issue summaries include `can_edit` for titles. Member hierarchy summaries
include the edge `version` for parent changes and zero-based `priority` for
manually ordered siblings. The versioned `parent` command accepts an optional
`restore_priority` to reinsert a returning child into an ordered branch.
It preserves the relative order of other children and clamps to the end
when the branch has shrunk.

Older indexes report `outdated`. Format 14 upgrades in place by copying canonical lock
records in bounded issue and pull phases. Earlier formats rebuild other derived
tables as well. Both preserve canonical records and resume through the management
CLI.

New empty repositories initialize their index. Existing native repositories
require `cells rebuild-search --owner OWNER --name NAME` against the running
private mTLS listener. This bounded operation resumes after interruption and
blocks fresh mutations and indexed reads until complete.

Missing/building
indexes return 503 `discussion_index_unavailable`; detail reads and recorded
command replays remain available. The command never recreates domain records.
Other actor qualifiers and advanced metadata predicates remain delivery work. Release
search retains its separate plain-text contract.

Assignee predicates resolve public handles to stable Directory accounts; `@me`
uses the authenticated qualified account even without enrollment. Unknown accounts
match nothing. A handle change/rebinding changes cursor identity; explicit
`actor/UUID` values retain stable identity without requiring a public profile.
The Assignee menu (`GET .../discussion-search/assignees?query=...&search=...`)
combines historical snapshots, current members and public handle completion.

It returns at most 20 deduplicated `person`/query choices, `truncated`, and
`clear`, `missing`, `self`, and `any` destinations. Results recheck durable grants
after awaited reads. Definitions, grants and canonical assignments are unchanged.
Both list outputs include `assigned_to_me` for global positive self predicates;
conditional/excluded predicates retain arbitrary-search navigation.

Reviewer predicates accept public usernames or `@me`: `review-requested`,
`reviewed-by`, `review-involves`, `user-review-requested`, and
`team-review-requested-user`.
`review-requested:USERNAME` includes direct requests and outstanding requests
to the user's current teams that the reader can see. Use
`user-review-requested:USERNAME` for direct requests and
`team-review-requested-user:USERNAME` for team requests.

Use `@me` to apply
any of these filters to your own account. A submitted review
fulfills its pending direct request and remains a participant. Cancellation
without a review removes participation. Qualified issuer/subject bindings
prevent cross-provider subject collisions.

Use `team-review-requested:<repository-owner>/<team-name>` to find PRs awaiting
review from a visible team in the repository's organization. Quote values
containing spaces. Type `team-review-requested:` in the search box to choose
a visible team with the qualified value filled in.

A fulfilled or cancelled
request drops out. Team visibility and roster changes invalidate affected
continuations in repository and workspace search. Existing repositories require `cells rebuild-search` for
discussion index format 14.

Exclusion, boolean groups, exact full counts and query-bound cursors use the
same native predicate on mixed and PR-only lists. The PR workspace selects
Review requests navigation when the query includes a positive, global self
predicate. Conditional and negated self terms keep search navigation.

Named reviewer predicates use shared public-handle completion. The Reviews menu
uses the status/personal destinations described below; the former unshipped
reviewer-picker endpoint and its choice builder are removed.

`commenter:username` and `commenter:@me` match conversation comments, all submitted
reviews (including empty approvals), inline thread comments and replies. An author
with no such contributions does not match. Merely being assigned or requested to
review does not match.

Public handles resolve against current Directory identities;
equal subjects under different issuers remain distinct. Exclusions, Boolean groups,
state counts and cursors share the native predicate on both list surfaces.

### Prepare the search index

Format 7 stores one source identity per canonical contribution, indexed by
qualified identity and discussion kind/number. Source deletion triggers preserve
other contributions by the same actor and follow canonical cascades. Bounded
rebuild clears this projection separately and scans each canonical composite key
in frames of eight, with a durable source cursor.

Private list inputs consolidate
author, reviewer and commenter names into one exact ordered `people` collection;
update and drain peers together. No old-shape decoder is supported. Commenter
completion includes public usernames and `@me`; no authentication claims cross
HTTP. Mentions and `involves` remain unsupported.

Text fields use `in:title`, `in:body`, `in:comments`, or a comma-separated
combination. Without `in:`, all three fields are searched. Repeated selectors in
the same conjunction combine; explicit inner field scopes override enclosing
fields, and OR branches retain their own scopes.

For example,
`(fix in:title) OR (workaround in:comments)` preserves each branch when another
facet is selected. Negated field directives are rejected; use `-word in:comments`
to exclude a word from comments. Unknown/empty fields return 400.

Phrase matches stay within one title, description or contribution body. Separate
terms may match different contributions to the same discussion. Text comparisons
use folded literal substrings, including the existing one/two-scalar path for
trigram-ineligible terms. Author names are not searchable discussion text; use
`author:username` or `author:@me`.

Best-match sorting sums positive-term header
ranks and each term's best matching contribution rank, avoiding a bonus solely
for repeating a word across many comments. This is native FTS5 ranking, not a
claim to reproduce GitHub's private ranking algorithm.

Format 8 adds a text row and contentless-delete trigram FTS entry for each
contribution. Composite foreign keys preserve identity/source ownership. Dirty-ID
triggers and bounded native flush keep inserts, edits, deletion cascades and
receipts atomic, without virtual-table writes from untrusted triggers.

During explicit preparation, header rows clear in bounded frames before their empty
shape is recreated without recorded-author text; all five contribution sources
then rebuild with their existing keyset cursor. Canonical records and versions
are unchanged. Both FTS indexes are checked before indexed readiness.

## Issue close reasons

Issue details and list summaries include nullable `state_reason`
(`completed`, `not_planned`, `reopened`) and `closed_at` (Unix milliseconds).
PATCH accepts optional `state_reason` alongside the expected `version`. Closing
without a reason chooses completed; an explicit not-planned close uses
`{"version":1,"state":"closed","state_reason":"not_planned"}`.

An already closed issue can change its reason without resetting the original close time.
Reopening clears `closed_at` and records reopened. Invalid state/reason pairs
return 400; permissions and version conflicts retain the existing contracts.
The native record, metadata, progress and events commit together.

Search supports `reason:completed`, `reason:"not planned"`, `reason:reopened`
and `no:reason`, including Boolean grouping and exclusions. Positive reason
predicates match only issues. Unknown historical reasons remain null; no-reason
also matches never-closed issues. Duplicate reasons/links and close-date search
are not implemented.

Existing repositories require private explicit
`cells prepare-issue-state --owner OWNER --name REPO`; absent or partial
preparation returns 503 `schema_upgrade_required`. The command pages existing
issues/activity and recovers only proven history, without changing record
versions or original command outcomes. No discussion-index rebuild is required.

## Comment and state submission

POST `/api/repos/{owner}/{name}/issues/{number}/state` or the corresponding
`pulls/{number}/state` accepts `{request_id, version, state, reason?, body?}`.
State is `open` or `closed`. Reasons are issue-only completed/not-planned closure
reasons; omit the reason when reopening. An optional nonempty body posts a
conversation comment in the same transaction as the state change.

Responses are `{comment: object or null}` using the existing public comment DTO. Reload the
subject for its current canonical state; a recovered action can predate later
changes by another user.

Retry an uncertain action with exactly the same UUID, expected version, state,
reason and body. Recovery returns the existing comment without changing state
again, even after later archive or version changes. Altered payloads conflict.
Current repository access is always required.

State permissions, archive, pending
merge and merged-state restrictions remain canonical; rejection cannot leave an
orphan comment or advance progress. Immutable-payload validation and confirmed
native domain rejection carry `X-Crab-Write-Outcome: rejected`. Context errors
(access, routing, transport, decoding) and submission-identity conflicts stay
unmarked: a previous attempt may already have committed.

Preserve the original
intent until it can be recovered. A confirmed native rejection is permanent for
that UUID; archive, version or permission changes cannot turn it into a new write.
After resolving a rejection, a deliberate new action uses a fresh UUID.

Existing repositories must run both `cells prepare-issue-state` and
`cells prepare-pull-state`. These now also convert historical successful state
submissions to decision format 2, eight records per restartable frame, preserving
keys, digests, comment references and canonical history. State writes remain
unavailable until their kind is prepared.

No discussion-index rebuild is needed.
The private mTLS GET/POST endpoint is
`/internal/repositories/{owner}/{name}/discussion-submissions/{kind}`; POST uses
`{version}` and returns the existing lifecycle preparation status. Kinds are
`issue`, `pull`, `bulk` and `pins`; issue preparation also prepares bulk/pins,
and pull preparation also prepares bulk.

Existing state format-2 records remain
unchanged. Update private CLI clients for the renamed management route. Drain requests,
update private peers and UI together, and reload browser sessions before resuming
state actions. Historical failed actions cannot be recovered from absent records.
See [native state decisions](../CELLAR.md#atomic-discussion-state-actions).

## Bulk discussion triage

Issue and PR lists expose the stable `repository_id` and `can_bulk_edit` from
current repository Triage authority.
Row checkboxes, Shift selection and Select all operate on the current page only.

GET `/api/repos/{owner}/{name}/discussions/selection?repository_id={uuid}&items=issue:1:3,pull:2:4`
checks 1–100 distinct subjects and their expected record versions in one native
snapshot. Its `{repository_id, items}` response contains `{item: {subject: {kind, number}, version},
milestone_version}` entries. Issue entries also carry `issue_type_version`.

A stale or missing subject rejects preparation;
current Triage permission is required. The UUID must match the resolved repository;
a reused owner/name cannot retarget the captured selection. The browser retains
these exact entries and UUID.

POST `/api/repos/{owner}/{name}/discussions/bulk` accepts
`{repository_id, request_id, items, action}`. Supported action shapes:

- `{kind: "state", state: "open" | "closed", reason?: "completed" | "not_planned"}`;
  explicit reasons require an issue-only closed selection. Merged PRs retain
  their state and pending merges reject state changes.
- `{kind: "labels", add: [label IDs], remove: [label IDs]}`;
  disjoint additions/removals preserve other active labels, with at most 20 per item.
- `{kind: "assignees", add: [actor UUIDs], remove: [actor UUIDs]}`;
  additions require current repository membership, with at most 10 per item.
  Historical assignees remain removable after losing access.
- `{kind: "milestone", number: milestone number or null}`;
  both source record and independent milestone assignment versions are checked.
- `{kind: "issue_type", type_id: type UUID or null}`;
  choose **Type** for an issue-only selection in an organization repository.
  The type must be enabled in that organization. **No type** clears the
  assignments. The organization policy lease protects type resolution and the
  repository transaction checks both the issue and assignment versions.

All selected changes, source versions, progress, activity, index effects and the
permanent submission receipt commit together. Any rejection rolls all items back;
there is no partial-success response. Success returns `{count}` for the selected
items processed, including items already carrying the requested value. Reload
counts/results; a changed list cursor starts again at the first page.

Uncertain retries must retain the original repository UUID, request UUID, entries
and action. Qualified
actor and payload bind the permanent receipt; name, role and eligibility snapshots
do not alter it. Recovery cannot reapply an edit after later versions, archive or
membership changes, but always requires current repository read access.

The shared `X-Crab-Write-Outcome: rejected` marker has the same commit-aware meaning as the
combined comment/state endpoint. An explicit reload permits a new selection after
a confirmed conflict. Context and repository-identity errors cannot release a
retained intent; native submission-identity conflicts also remain unmarked.

Confirmed native rejections are permanent for that UUID, including after a role,
eligibility or archive change. A deliberate revised action uses a fresh UUID.
Existing repositories must prepare the bulk decision ledger through either
issue/pull state preparation. Historical successful counts/digests/keys are
preserved in bounded frames; old failed decisions cannot be reconstructed.

No discussion-index rebuild is required. HTTP defers archive policy to the native
command so a committed submission can recover after archive.
Catalog-owned grants remain the authority. Native grant cutover, broader
cross-Cell fencing, and wider GitHub parity remain delivery work.
Coordinate private peer and UI updates before using bulk issue type assignment.

## Browse activity

Repository activity lives at `/{owner}/{name}/activity`. Its feed APIs use `limit`
(1–50, default 30) and an exclusive numeric `before` cursor, ordered newest first
by event number. Issue and PR pages use the unified chronological conversation
below; they do not render a second activity panel.

Events record new discussion changes, review decisions, inline conversations,
merge completion, and milestone assignments. They capture actor names and subject
titles at the action, without exposing private identity claims or copying bodies.

Existing history is not backfilled. Edits that change no content/state and
creation retries do not add events. Reassigning milestones records removal and
addition in the same transaction as the assignment and progress updates.

## Draft pull requests

Create with `"draft":true` to open a draft; omission opens a normal ready PR.
The creation reservation binds this mode alongside the original title, body,
branches, and author. Retrying that original payload recovers the existing PR,
including later edits and current readiness; changing the creation mode is a
submission conflict.

Authors or repository writers convert an open PR with
`PUT .../pulls/{number}/readiness`, for example `{"version":1,"draft":false}`.
Readiness and the PR version come from one native read transaction. Conversion
advances the version only when readiness changes.

Stale opposite changes return 409; closed or merged PRs and pending merges reject conversion. Closing
and reopening preserves readiness. Drafts allow discussion/reviews but cannot
reserve or begin a new merge. Readiness changes invalidate old merge versions.

Fresh PR commands enforce archive transactionally, including comments, reviews,
inline conversations, and merge admission. Existing receipts remain replayable.
A retry may complete an already-published merge after archive; unpublished work
is aborted without changing Git.

Archived conversations retain merge status and
allow recovery of a pending publication, with explicit refresh after an abort.
These recovery paths retain ordinary membership, writer, Origin, CSRF,
immutable-submission, and exact-ref checks.

## Request pull request reviews

The reviewer sidebar uses a searchable shadcn popover and stable actor UUIDs.
`GET /api/repos/{owner}/{name}/pulls/{number}/reviewers` returns participants,
including people who submitted a review without an invitation. Each item has
an opaque `id`, a public `reviewer` author, nullable current `candidate_id`, and
nullable `request`, `review`, and `decision` records.

The request contains its
own cancellation `id`, state, public `requested_by`, and timestamps. `review`
identifies the latest submitted review; `decision` identifies the latest
approval or change request. A later comment does not replace a decision.
Summary records contain `number`, `state`, `commit_oid`, and `current`.

For an active decision on an open PR, `merge_eligible` reports whether the
reviewer has a current durable Write or Admin grant. A current eligible approval
shows **Eligible approval**. A reader's approval stays visible with **Write
access required**. An eligible change request remains active after a source push.

Freshness compares the recorded commit with the selected source ref, including
when the fork and upstream have branches with the same name. `current` is true
for the observed head, false for an older commit, and null if the head is missing.
Merged PRs use their recorded source head. A re-request remains visible alongside
the previous review.

Fulfillment alone never implies approval.
Conversation review responses and their timeline use the same three-state
freshness contract. The review list envelope includes nullable `head_oid` from
that read; all loaded review cards follow this head, including older pages kept
during refresh. Storage errors remain errors rather than missing refs.

Issue and PR pages read `GET .../{issues|pulls}/{number}/conversation`. The
response contains chronological tagged `items` (`comment`, `review`, `activity`),
nullable opaque `start`/`end` cursors, `has_earlier`/`has_later`, and nullable
`head_oid`. `limit` is 1–50 (default 30); the native page is also byte bounded.
Use exactly one of `before`, `after`, or `focus=comment:N|review:N|activity:N`;
omit all three for the latest window.

Focus seeks a window ending at that entry,
without walking intervening pages. Cursors bind subject, creation time, source,
number and index generation. Malformed/cross-subject inputs return 400; a
changed index generation or absent cursor boundary returns 409. Missing focused
entries return 404. Storage failures remain errors.

Native index format 10 references existing canonical records and events without
copying bodies. Creation time, source and number define order even if historical
timestamps run backwards. Opening and contribution activity snapshots do not
duplicate the description or editable cards. Inline and metadata/lifecycle events
remain compact linked entries. `cells rebuild-search` prepares historical source
rows in bounded, restartable frames; no serving scan or fallback is used.

The shared UI offers earlier/later windows and same-range retry while retaining
loaded content. Explicit refresh returns to the selected/latest window. Cached
editors retain their drafts and captured versions; stale pages cannot replace a
newer record. All review cards use the settled window's selected source head.

Comment timestamps use `#issuecomment-N`, reviews/sidebar decisions use
`#pullrequestreview-N`, and compact events use `#event-N`. Window reads support
reload/back/forward, focus the requested entry, and expose failures for recovery.
There is one whole-conversation timing widget, shown only with `powerbar=1`.

PR detail retains comment drafts, pending writes and submission identity across
tabs and metadata refreshes. Hidden panels pause conversation reads and remove
portaled controls, while cached editors and pending writes stay mounted until
the discussion actually unmounts.

Successful recovery clears the submitted draft; intentional same-text posts get a new identity.
Posting from an old window preserves navigation and offers an explicit View
comment link; posting at the end extends the window with a bounded forward read.

Pages contain at most 50 accounts, an opaque exclusive ascending `after` cursor,
current PR version, management permission, and public `candidates` in
`{id, name, profile}` form. Cancelled invitations with no submitted review are
omitted. Cancellation preserves previously submitted participation. No private
issuer or subject is exposed. The old request-only GET route and private read
are removed; there is no response alias or history-scan fallback.

`PUT .../review-requests` retains versioned selection:
`{version, change: {kind: "request", actor_id: "UUID"}}` or
`{version, change: {kind: "cancel", id: "opaque request ID"}}`.
Directory UUIDs bind immutable qualified accounts to current repository members.
Another provider's account, a removed member or an unknown UUID cannot acquire
eligibility through a name or profile.

Private registration creates no grants
or handles. Public enrichment precedes the final durable membership read.
Following [GitHub’s review permissions](https://docs.github.com/en/pull-requests/reference/pull-request-reviews#requesting-and-requiring-reviews),
HTTP and native commands require triage/write authority, including for a pull
author. Read access still permits submitting reviews.

Profile renames update
presentation without changing the source request or review. Historical names
remain visible when no public profile exists. Removed members cannot receive a
new request, but an authorized manager can cancel their outstanding request.

New reviews fulfill a matching request atomically. A retry cannot fulfill a
later re-request. Fulfillment and a decision advance the PR version once in the
same transaction. Requests do not add a merge gate or change approval policy.
Pending merges and archived repositories reject fresh changes. The picker
retains failed choices and requires explicit refresh after a version conflict.

Discussion index format 9 stores one latest-review reference and optional
request reference per qualified participant. The native page uses primary-key
seeks and point joins, independent of review-history length. Run
`cells rebuild-search` before serving existing indexes.

Preparation clears eight
participants per frame, replaces the empty derived table, and replays review
and request sources in bounded frames. It preserves canonical records and
submission receipts. Update serving peers and bundled UI together for the new
native read and public DTO; see [reviewer status preparation](../CELLAR.md#preparation-details).

In organization repositories, the picker searches visible teams that have a
repository grant. `GET .../reviewers` returns a `teams` list with `id`, `name`,
`state`, and `can_request`. A request's state links to the review that fulfilled
it. Use `{version, change: {kind: "request_team", team_id: "UUID"}}` or
`{version, change: {kind: "cancel_team", team_id: "UUID"}}` on the same
`PUT .../review-requests` route.

Request admission checks current Triage or
higher, the team grant, and team visibility. Cancellations still work after a
grant is revoked for managers who can see the team. Organization owners can
remove requests for a deleted team, shown with a null name.

An ordinary or pending review submitted by a current team member fulfills the
request in the review transaction. The author's own review and a replay of an
earlier review leave the request pending. The request sends inbox notifications
to current members other than the requester and pull author.

Activity and inbox
lines omit team identity, so notifications can remain in users' history without
exposing a team name after membership changes. The current limits are 100 team
requests per PR and 256 members per team request. The Reviews filter offers
direct and team-aware personal queues. Team-specific search matches pending
requests. List rollup counts cover individual requests.

## Automatically assign team reviews

Organization owners and team maintainers can open **Teams → Settings →
Automatic review assignment** and select an assignment method and up to ten
reviewers per request. Both methods look across the organization's ready,
unarchived repositories. Round robin gives priority to the members least
recently assigned through that team, including CODEOWNERS assignments.

Load balance combines outstanding requests on open PRs with requests made in the
past 30 days. Cancelled requests are excluded. Outstanding requests count
toward the score even when they are older than 30 days. Ties prefer fewer
outstanding requests, then use the team's rotation.

New assignments record their order within the team when the PR request commits.
Earlier assignments without a comparable timestamp contribute to local
tie-breaking. Each assignment reads committed sibling history. Two simultaneous
requests in separate repositories can choose the same eligible reviewer. When
the routing history is unavailable, the review stays with the team.

Under **Never auto-assign**, select team members to skip in either assignment
method. Excluded members can still receive a direct request, fulfill a team
request, and count toward CODEOWNERS requirements if otherwise eligible.

From **Your profile → Review availability**, a reviewer can set **Busy** for
a fixed duration or until they clear it. The preference belongs to their
private account and works without a public profile. Both assignment methods
skip Busy reviewers until the saved expiry or a manual change to **Available**.
Direct requests and review eligibility continue to use repository permissions.

Crab considers current team members with durable repository Write or Admin
access. It skips the PR author, the requester, and people who have already
reviewed or received an individual request on that PR. Manual team requests
appear as individual requests when members are assigned.

A request with no
available members stays on the team. CODEOWNERS keeps the team request visible
alongside any individual assignments, and any eligible code owner can satisfy
the merge requirement. Only assigned individuals receive routing notifications.

**Count existing review requests** reduces new assignments by the number of
current team members with Write or Admin access who already have a pending
individual request on the PR. Existing requests count even if their reviewers
are now Busy or excluded from automatic assignment.

**Keep the team requested
after assignment** leaves an explicit team request visible alongside the
individual assignments. If automatic routing creates zero new assignments,
the request stays with the team.

## Require code owner reviews

In **Settings → Branches**, enable **Require review from code owners** on the
protected branch. The corresponding field on a protection rule is
`required_code_owner_reviews`. The gate is independent of the numeric approval
count. Direct updates to the protected branch still require the normal PR path.

Crab reads the first CODEOWNERS file it finds on the PR's exact base commit in
this order: `.github/CODEOWNERS`, `CODEOWNERS`, `docs/CODEOWNERS`. It applies
case-sensitive patterns in file order to the merge-base diff. The last matching
line determines ownership. An ownerless match clears inherited ownership.

Each matched rule requires a current-head approval from any eligible owner on
its line. Listed people use `@handle` and need a current durable Write grant.
Organization teams use `@<repository organization namespace>/<team-slug>`, with
lowercase words from the team name separated by hyphens.

A team must be visible
within the organization and have its own Write or Admin repository grant. A
current member's approval can then satisfy the rule. Ambiguous slugs do not
resolve. Secret teams and email references are ineligible.

**Files changed** shows matched ownership, and the merge panel shows outstanding
approvals when required. `GET .../pulls/{number}/codeowners` reports the base and
head OIDs, source file, affected and missing path counts, and up to 30 rule
summaries. Crab re-evaluates the same policy before Git publication while the
refs are leased.

A changed path whose matched line has no eligible owner
blocks a required review. Unreadable or over-budget policy also blocks the
required gate. Invalid pattern lines are skipped. Policy files must be regular
UTF-8 Git blobs under 3 MiB, with up to 4,096 rules and 1,024 distinct owner
references per comparison.

On a merged PR, **Files changed** shows the rules from the recorded base
commit and the paths they matched in the recorded comparison. The saved
report omits approval counts and eligibility fields. **View CODEOWNERS at
merge** opens the exact policy as text at
`GET .../pulls/{number}/codeowners/source`. Both reads require current access
to the PR repository and any source fork, including after source-branch
deletion.

Opening a ready PR or marking a draft ready requests its eligible code owners
even on branches without a required-owner protection rule. Draft creation
sends no requests. Requests appear in **Reviewers**, and the inbox notification
links each recipient to the PR.

A recipient named both directly and through a
team receives one notification for the transition. Converting to draft keeps
existing requests and inbox history. Later readiness transitions preserve
existing or cancelled requests and may add newly eligible owners. Managers can
change the resulting user and team requests through the usual reviewer controls.

The current delivery limits are 256 members
per team, 1,024 distinct accounts per transition, and 1 MiB for the resolved
delivery plan. Invalid or unresolved owner references are skipped for delivery
and remain visible in the PR ownership report.

The file toolbar shows **Code owners** when a rule applies to the displayed
file. It lists currently eligible owners and links to the rule line in the
CODEOWNERS file at the exact commit being browsed. Historical commits use
their own policies and current repository grants. An ownerless override hides
the ownership indicator.

`GET /api/repos/{owner}/{name}/file-codeowners` accepts an exact `rev` commit
ID and the file’s `path_hex`. It returns the pinned `commit`, `path_hex`, and
the applicable `source` with policy path, line, and owner eligibility. `source`
is null when no rule assigns owners.

An invalid policy includes a `problem`
and its source path. Missing file paths and inaccessible repositories return
404. Verified email owner lookup remains open. See [GitHub’s CODEOWNERS reference](https://docs.github.com/en/repositories/managing-your-repositorys-settings-and-features/customizing-your-repository/about-code-owners).

## Read the notification inbox

Signed-in users open **Notifications** from the global header. Unread, All,
Saved, and Done support repository and reason filters. Each issue, pull
request, or release has one row, ordered by its latest activity. The link opens the latest
contribution and the strongest retained notification reason stays visible.
A personal mention takes precedence over a team mention, review request,
assignment, or watch update.

**Save** keeps a conversation beyond rolling inbox history and through later
activity. **Mark as done** reads the current activity and removes it from
Unread and All. Done shows activity completed in the last 90 days.

Crab cleans up expired completions in the background and keeps a compact activity
cutoff so delayed copies cannot bring them back. Saved conversations stay in
Saved until you unsave them. A newer contribution
reopens the conversation as unread and keeps any bookmark. **Move to inbox**
restores the current activity with its read state.

Assignments, individual and team review requests, Markdown `@handle` mentions,
and configured closed-team mentions enqueue a notification with the source
activity. The server checks current repository access before displaying it in
the recipient's private inbox. Retried delivery preserves read state. Pending
review comments enqueue mentions when the reviewer publishes the review.

A newly added assignee on an issue or pull request receives an assignment
notification. Creation, individual edits, and bulk edits use the same rule.
Unchanged assignees, removals, and self-assignment produce no new assignment
reason. Subscribers can still receive discussion updates.

`GET /api/notifications` accepts `view` (`inbox`, `saved`, or `done`),
`repository` (repository UUID), `unread` (default false), `reason` (`assigned`,
`review_requested`, `mention`, `team_mention`, `release`, or `subscribed`), `limit`
(1–50, default 20), and the `before` cursor from `next`. The default inbox
view excludes completed conversations.

Rows have a stable `id`, an `updated`
stamp with `id` and `created_at_ms`, and `read`, `saved`, and `done` flags.
Issue, pull request, and release numbers address distinct inbox rows. The
unread endpoint reports accessible unread activity in the inbox view.

`PUT /api/notifications/{id}/state` accepts the row's `repository_id`, its
`updated` stamp as `expected`, and one `action` such as `{"done":true}`.
Actions set a desired `read`, `save`, or `done` flag and return the
confirmed state. The write requires CSRF protection. A missing or changed row
returns 409 so the client can refresh. Reads and writes check current repository
access and mute preferences.

Select up to 50 loaded conversations and choose a bulk action to mark them read
or unread, save or unsave them, mark them done, or move them back to the inbox.
`POST /api/notifications/bulk` accepts one `action`, a `request_id` UUID,
`issued_at_ms`, and `items` with each row's `id`, `repository_id`, and `updated`
stamp as `expected`. Selection spans loaded pages.

If any row is stale, the
batch makes no state changes. Inaccessible or muted repositories reject
admission, and the server rechecks access before returning results. The
response has `items` with each row ID and its confirmed flags. Retry the same
body after a lost response to recover the stored result within the receipt
window.

Use **Unsubscribe** on an inbox row or on selected rows to stop ordinary
discussion updates and dismiss the observed activity. Saved bookmarks remain
available. A newer personal or team mention or review request can reopen the
conversation. Following the discussion again enables future activity.

`POST /api/notifications/unsubscribe` accepts `items` with each row's `id`,
`repository_id`, typed `subject`, and `updated` stamp as `expected`. Each row
returns `unsubscribed`, `changed`, or `unavailable`. The server applies
eligible rows and leaves changed and inaccessible rows alone. Retry the same
selection after a lost response. The repository remembers what was dismissed
and a replay preserves any newer follow.

### Receive inbox notifications by email

In **Notifications → Email settings**, opt in to email delivery. Crab uses
the verified email from your OIDC sign-in or the verified primary email from
GitHub sign-in. Sign in again after the server enables email or after updating
your address with your identity provider. A changed or unverified address
turns delivery off. Opt in again to send alerts to a newly verified address.

Emails link to the inbox. Discussion titles and contents stay inside Crab,
behind the current repository access checks. The sender checks repository
access, account suspension, mute, and opt-in before sending queued activity.
Repository watches and discussion follows apply to both delivery channels.
Delivery is limited to future inbox activity and can be turned off at any time.

The same opt-in enables email for pending personal repository transfer offers.
The email links to **Notifications → Repository transfers**. Recipient
addresses come from the verified sign-in binding. Repository names and
private offer links stay inside Crab.

Delivery rechecks the exact offer,
the recipient's account status, and the saved preference. Organization
offers appear in the in-app transfer list. The transfer scanner recovers from
the committed catalog, and the Directory uses the same idempotent provider
delivery and 23-hour retry window as discussion email.

`GET /api/notifications/email` returns `configured`, `address`, `enabled`,
and `version` for the signed-in account. Send `enabled` and the captured
`version` with `PUT`. A stale request for a different choice returns 409.
The verified address comes from sign-in.

Operators can enable delivery across serving peers with browser authentication
and a [Resend API key with sending access](https://resend.com/docs/dashboard/api-keys/introduction).
Mount the key as a readable secret file and use a From address on a verified
Resend domain. Use the same sender, provider account, and public URL on each
serving peer so a retried message keeps the same payload and provider
idempotency scope.

```toml
[notification_email]
from = "notifications@example.org"
api_key_file = "/run/secrets/crab-notification-email"
```

OIDC must issue both `email` and `email_verified=true` in the signed ID
token. When enabled, GitHub OAuth requests the
[`user:email` scope](https://docs.github.com/en/rest/users/emails#list-email-addresses-for-the-authenticated-user).
Omit the section to disable delivery. Deploy the serving peers together when
enabling or disabling email.

Open **Watch** in a repository to choose direct notifications, new issue
activity, new pull request activity, both kinds, or mute. Enable **New
releases** on its own or with issue or pull request watching. Watching adds
notices for activity after the preference takes effect and excludes your own
activity. A release notice is queued when publication commits.

Drafts and edits to a published release do not queue notices. Opening a release notice
uses its tag and release number. Withdrawn or deleted releases are hidden
from the inbox and unread badge. Muting clears the release watch and hides
existing repository notices until you change the preference.

`GET /api/repos/{owner}/{name}/subscription` returns the signed-in reader's
current mode and version, defaulting to `{"mode":"direct","version":0}`.
`releases:true` indicates release watching. Send the captured version and
desired mode and release choice with `PUT`. Omit `releases` or send false to
disable release watching.

The allowed modes are `direct`, `issues`,
`pull_requests`, `issues_and_pull_requests`, and `muted`. A successful retry
of the same choice returns the current preference. A stale request for a
different choice returns 409. Both endpoints require current repository access. The private preference
can be changed on an archived repository.

Open **Watched repositories** from the notification inbox to see and edit your
repository watches in one place. Each row shows which updates you selected.
To stop watching, choose **Direct notifications** and turn off **New releases**.
Your discussion subscriptions and direct notices remain available.

`GET /api/notifications/watched` returns `items` with the repository address
(`id`, `owner`, `name`) and the signed-in account's current preference.
Each page scans up to `limit` currently readable repositories (1–50, default
32) in owner/name order, and includes only active watches. A page can be empty
with additional repositories left to scan. Pass `next` as `after` to continue
until `next` is null.

Access is refreshed after the preference reads. A change
to the scanned portion returns 409 so the client can reload from the first
page. An optional `owner` restricts the results and cursor to that repository
namespace. Watch edits use the versioned repository subscription endpoints.

In **Watched repositories**, choose **Unwatch all**, select an owner, and
confirm the count of active watches across the owner's pages. The owner picker
lists owners from loaded rows. Load more repositories to see additional
owners. Crab stops
repository-level issue, pull request, and release updates for those watches.
Direct notices and individual discussion preferences remain available.

`POST /api/notifications/watched/unwatch` accepts the `owner` and 1–50
`items` with each repository's UUID as `id` and its previewed preference
`version`. It requires CSRF protection. Each item returns `unwatched`,
`changed`, `unavailable`, or `unconfirmed`.

The server checks current
ownership and read access and edits each repository independently. Newer
watch or mute settings survive. Retry an unconfirmed item with its original
version to recover a possible completed write. The browser splits larger
selections into bounded requests.

Open **Subscriptions** from the notification inbox to manage discussions you
follow, including those with no inbox activity. Filter by repository,
discussion type, or subscription reason. Sort by most or least recently
subscribed across accessible repositories, or choose repository order.

Each row shows the discussion state, follow choice, recorded source, and repository
mute state. Earlier follows with no recorded source or date remain available
and appear last in the time sorts. Use **Notification settings**
on a row to change which updates you receive or stop following it.

`GET /api/notifications/subscriptions` accepts optional `repository` (UUID),
`kind` (`issue` or `pull`), and `reason` (`manual`, `participation`, `mention`,
`assignment`, or `unknown`) filters. It returns `items` with the repository
address, typed subject, title, state, versioned preference, repository mute flag,
and `origin` with a reason and `subscribed_at_ms` when available.

`sort=recent` and `sort=oldest` order dated subscriptions across repositories.
Default results follow catalog order, then issue and pull request numbers
within each repository. Undated subscriptions use that same order. Pass
`next` as `after` to continue with the same filters and sort.

A page can be empty with more discussions to scan. The server
checks repository grants before reading preferences and refreshes them before
returning titles or continuation positions. Edits use the existing
discussion subscription endpoints.

Select up to 50 loaded rows and choose **Unsubscribe selected** to stop
following several discussions. Selection spans loaded pages and repositories.
Earlier inbox activity keeps its read and filing state.

`POST /api/notifications/subscriptions/unsubscribe` accepts `items` with
each row's `repository_id`, typed `subject`, and captured preference `version`.
It returns those addresses with `unsubscribed`, `changed`, `unavailable`, or
`unconfirmed` for each item. The request requires CSRF protection and current
repository read access. Eligible changes commit within each Repository Cell.
Newer preferences survive. Retry unconfirmed items with their original
versions to recover a possible completed write.

Use **Notification settings** in the issue or pull request sidebar for a private
override. Each discussion starts with the repository setting (`inherit`).
Choose all future discussion activity (`follow`), close, reopen and merge events
(`state_changes`), or unsubscribe from activity (`unsubscribed`). The repository
mute applies to every mode. Direct mentions, assignments, and review requests
still use the repository setting. Past inbox items keep their read state.

Use the issue or pull request subscription endpoint with the same versioned
`GET` and `PUT` contract. The endpoints require current read access and return
404 for a missing discussion. Issue and pull request numbers address distinct
preferences.

Opening a discussion, publishing a comment or review, or changing
its open, closed, or merged state automatically follows that discussion for
the participating account. Participating again after unsubscribing starts a new
follow with the activity as its cutoff. New mentions and assignments also
follow the discussion when the worker confirms eligible recipients.

The follow applies to activity after the source change, including replies that arrive
before delivery runs. A newer private choice takes precedence, and repository
mute suppresses automatic following. Group-only recipients need current
signed group evidence for automatic following. Direct inbox notices retain
their existing delivery and access rules. Email delivery remains open.

## Link related work

Writers link issues from the PR sidebar and can unlink from either subject.
Readers can follow backlinks. Links are repository-local relationships; linking
does not automatically close issues or satisfy merge requirements.

Read the pair endpoint for its current `active` and `version`, then send a desired
state such as `{"active":true,"version":0}` with `PUT`. A changed relationship
increments its version; an unchanged desired state returns the current version
without another event. An opposite change with a stale version returns 409.
Unlinking retains its version, so delayed retries cannot overwrite later changes.

Both lists use `limit` (1–50, default 30) and an exclusive numeric `before` cursor
ordered by the related issue/PR number. Items include the current title, state,
subject address, and relationship version. Relationship changes update both
indexes and one canonical activity event atomically; that event appears in both
timelines and once in the repository feed. Archived repositories keep backlinks
readable and reject fresh relationship mutations.

## React to discussions

Members with read access can add or remove reactions on issue and PR bodies,
comments, reviews, inline threads, and replies. The target is the resource path
relative to the repository API, for example `issues/1/comments/2` or
`pulls/1/threads/2/replies/3`. Parent IDs are validated; equal-numbered resources
have independent reaction memberships.

Send a desired state such as `{"kind":"heart","active":true}`. Supported kinds
are `thumbs_up`, `thumbs_down`, `laugh`, `hooray`, `confused`, `heart`, `rocket`,
and `eyes`. Repeating the same desired membership does not increment counts.
Responses expose counts and the current actor's membership, without listing
identity claims. Archived repositories retain readable counts and reject fresh
reaction mutations.

Discussion detail responses include a `reactions` summary. List summaries expose
body `reaction_count` through the transactional search projection. The summary's native `revision` orders
completed writes and refreshes so delayed responses cannot replace newer browser
state. Reaction writes do not change discussion edit versions.

## Retry creations safely

```mermaid
sequenceDiagram
    participant B as Browser
    participant R as Crab Server
    B->>R: Submit issue with request ID A
    R->>R: Commit the issue and its decision
    R--xB: Response lost
    B->>R: Repeat A with identical fields
    R-->>B: Return the recorded decision
```

Issue, pull, comment, review, label, release, status, check, and merge creations use immutable UUID request reservations. Retry a lost response with the same UUID and identical payload.

```json
{
  "request_id": "01931b9e-4b3c-7b2a-b9f0-0123456789ab",
  "title": "Document repository setup",
  "body": "Include prerequisites and one working configuration."
}
```

Reusing a UUID with changed content returns HTTP 409. A retry can finish an interrupted reservation without allocating another visible number. Number allocation can contain gaps.

Edits include the displayed `version`. A stale version returns HTTP 409 and never overwrites newer content. The browser presents saved and draft content for manual conflict resolution; neither conflict action writes until the account saves again.

## Work with issues and comments

Members can list and read issues. Members can create issues and comments. Authors can edit their own content and close or reopen their issues.

Identity uses the exact OIDC issuer and subject. Display names do not establish ownership. The loopback server uses one trusted operator identity.

Issue lists use the indexed search/count/sort/cursor contract above. Comment
lists retain exclusive numeric cursors and descending comment-number order.

Issue responses load the label catalog only when returned issues have selected
labels or an edit needs to validate nonempty label input. Repository archive
checks and label permissions still apply, including when clearing labels.

A retried creation returns the existing issue with its current labels.
Response enrichment may fail after a mutation commits; retry creations with
the original submission ID, or reload an edited issue and reconcile its version.

## Pin repository issues

`GET .../issues/pins` returns the ordered collection `version`, up to three
current issue summaries and `can_manage`. Any current reader can view the cards,
including closed issues. Current Write access is required to change pins;
Triage alone does not grant it. Archived repositories retain their visible pins.

`PUT .../issues/pins` accepts `{request_id, version, numbers}`. `numbers` is the
complete ordered set of distinct existing issue numbers, with a maximum of three;
an empty set removes all pins. The native transaction compares the collection
version and changes the whole set atomically. Pinning leaves issue edit versions
unchanged.

The collection lives in native Repository KV storage, alongside its
permanent submissions; cards use at most three indexed issue reads and maintained
comment counters. Existing repositories must explicitly prepare its decision
ledger with `cells prepare-issue-state`; historical successful versions, digests
and keys remain intact. No discussion-index rebuild is needed.

A submission UUID binds its original ordered set, expected version and qualified
actor. Exact retries recover the original version after reordering, archive or
loss of Write access, provided current Read access remains. They do not restore
the old collection. Reusing a UUID for another intent returns an unmarked
submission conflict.

Proven native rejections carry `X-Crab-Write-Outcome:
rejected`, including when archive middleware changes their error presentation.
Those native rejection decisions remain terminal after roles/archive change.
A deliberate new action uses a fresh UUID; uncertain errors keep the original intent. The UI reloads the current collection
after success/recovery and records pin/unpin events in each issue conversation;
pure reorder does not add a timeline event.

## Work with pull requests and reviews

After a stock Git push, the repository Code and Pull requests pages can show
**Compare & pull request** for up to three of the signed-in user's recent
branches. Same-repository comparisons start at the current default branch.

Fork links use the upstream comparison flow and its existing access rules.
The shortcut disappears while an open PR uses the branch, or after a PR merges
that exact tip into the default branch.

`GET /api/repos/{owner}/{name}/pulls/recent-pushes` returns `base_ref` and
`items` with branch `name` and `oid`. The server considers the last four
eligible pushes in 24 hours, up to eight branches per push. It checks the
committed Git receipt against the transaction that owns each current ref.

An unpublished push, deletion, or replacement by another transaction
cannot supply a shortcut. Imports and automation pushes are excluded. The
shortcut uses a fresh comparison before authoring and publication.

The pull request composer fills the description from `pull_request_template.md`
on the destination repository's default branch. Crab looks in `.github/`, the
repository root, then `docs/`. Put named Markdown templates in a
`PULL_REQUEST_TEMPLATE/` directory under any of these locations.

Authors can choose a template in the composer or open a comparison link with
`?template=release.md`. A `body` parameter supplies the initial description
when both parameters are present. Choosing a different template requires
applying it explicitly, and changing the comparison branches keeps edits.

When a repository has no local pull request templates, Crab looks in the
namespace's `.github` repository. Inheritance requires current read access
to both repositories. A local empty default template provides a blank initial
description and overrides the shared catalog. The composer lists up to 32
named templates and accepts ordinary UTF-8 Markdown files up to 32 KiB each.

The browser compares the head to the Git merge base. It sends the exact
base tip and head from that preview when creating the pull request. If either
tip changes before submission, the API rejects the request before creating a
pull, and **Review inputs** refreshes the comparison while keeping the draft.

The composer checks for an open or draft PR for the selected source repository,
head branch, and base branch. **View pull request** opens that review.

The Repository Cell repeats the same check when creating a PR, so concurrent
submissions can create only one new review for that comparison. Different base
branches and forks are independent. A comparison becomes available when it has
no open PR.

`GET .../pulls/open-comparison` accepts `base_ref`, `head_ref`, and optional
`head_repository`, and returns a nullable `pull_number`. A duplicate creation
returns HTTP 409 with error code `open_pull_exists`, the existing
`error.pull_number`, and the terminal write rejection marker. Repeating that
submission recovers its original decision, including after the other PR closes.
The browser preserves the draft and links to the existing review.

The opt-in real-change fixture takes the base, head and common-ancestor trees
from pinned Next.js and Neovim commits and publishes them as short divergent
histories. It checks every changed path, mode and object ID against stock Git,
checks the full bytes of one lazily loaded file, and moves the source branch
while the browser holds an open draft.

Chromium checks that the author must
refresh and resubmit, that an inline comment appears on the expected change,
and that viewed progress survives reload. The Next.js case saves 1,178 marks
through the HTTP API and uses Chromium to save the final mark and reload the
full count.

The fixture also checks that the server rejects a continuation
from the earlier snapshot. It reports cold comparison and warm concurrent
comparison and file-read latency with unrelated repository maintenance paused.

One local RustFS run recorded the following timings. Each warm p95 uses eight
requests of its type, with two comparisons and two file reads in flight per
round. Browser timing includes navigation to **Files changed**, path filtering,
and rendering the inline comment.

| Source trees | Changed paths | Cold comparison | Warm comparison p95 | Warm file p95 | Browser filter and thread |
| --- | ---: | ---: | ---: | ---: | ---: |
| Next.js | 1,179 | 4,572 ms | 148 ms | 48 ms | 830 ms |
| Neovim | 536 | 196 ms | 77 ms | 43 ms | 445 ms |

With `agent-browser` and the built UI available, set `CRAB_REVIEW_CORPUS_DIR`
to a directory holding `vercel/next.js.git` and `neovim/neovim` at the commits
pinned in the fixture. Use the per-checkout `CARGO_TARGET_DIR` and the same
isolated loopback RustFS variables as the search corpus test. Run
`cargo test -p crab-server --lib --locked real_repository_pull_review_matches_git_and_reconfirms_a_moved_head -- --ignored --nocapture`.

The **Commits** tab lists commits reachable from the pinned PR head and absent
from the pinned base. The verified ancestor index lets the server exclude shared
commits without reading the entire base history for each page.

While the index
is building, the server can also exclude older history if a bounded read of
verified parent links proves that all topic paths end in the known shared
history. Inconclusive cases retain the bounded base walk. The native RustFS
fixture builds 10,050 shared commits and a topic merge with a parent below the
merge base.

It checks the unindexed merge base with a ten-commit read budget and
opens a PR against the inspected tips. Two unindexed pages cover both topic
lanes, and their commit membership matches `git rev-list`. New continuations
page in stored Git parent order.

While Chromium displays the commits, the
fixture publishes the graph and verifies that the existing cursor yields the
same page and that the browser retains the same lane order. Run with the
same RustFS environment and built UI using
`cargo test -p crab-server --lib --locked deep_pull_commit_pages_match_git_and_render_in_the_browser -- --ignored --nocapture`.

Pull details and summaries expose nullable `closed_at` and `merged_at` in Unix
milliseconds. A successful close records its transition time; reopening clears
it. A completed merge sets both to the native completion time, independently of
`merge.created_at` (reservation time). Later metadata edits, no-op closure changes
and merge retries preserve these dates.

### Read pull request rows

List rows distinguish opened, closed and merged states and retain draft labels.
The pinned MIT-licensed `@github/relative-time-element` 5.3.1 owns date rounding,
live refresh and its default 30-day calendar-date threshold. shadcn tooltips show
localized exact dates on hover or keyboard focus. Unknown historical dates remain
explicitly unknown, including in the merge summary. See the [upstream component
contract](https://github.com/github/relative-time-element) and [documentation](https://github.github.com/relative-time-element/).

Existing native repositories require `cells prepare-pull-state --owner OWNER
--name REPO`. This bounded, restartable preparation derives metadata only from
matching immutable activity and leaves original records, versions and command
receipts unchanged. Unprepared reads/writes return 503 `schema_upgrade_required`.
No discussion-index rebuild is needed. See [native lifecycle preparation](../CELLAR.md#preparation-details).

Pull list rows, including PR rows returned by issue search, include `rollup` with
`number`, captured `head_oid`, `checks` and `reviews`. Check counts distinguish
success, neutral, skipped, pending and failed outcomes. Latest commit statuses
and latest check runs remain separate sources.

The newest run wins within
each case-insensitive name and provider connection.
Each accepted CI report updates its commit's counts in the same Repository Cell
transaction. PR lists read the saved counts for the selected commit without
scanning report history. Existing repositories prepare these counts through
[`cells rebuild-search`](../CELLAR.md#preparation-commands).

Review counts include selected-head approvals, unresolved requests for changes,
outstanding review requests and decisions anchored on earlier commits. Requested
changes remain active after a new push until the same reviewer replaces the
decision or an authorized user dismisses it. They describe recorded reviews, not merge
eligibility or current branch-protection satisfaction.

The API captures the selected source refs in one verified ref view, then one
native read compares the selected PR versions and computes the summaries in one
Cell snapshot. Concurrent source record changes return `page_changed`; failed
ref/storage reads fail the list rather than returning green or empty counts.

Missing source refs produce null head/check/review fields. Merged rows use the
recorded merged source head, including after branch deletion. Issue-only pages
open no Git ref view for this enrichment.

Discussion index format 11 adds a per-PR outstanding-request counter, maintained
by the reviewer projection's insert/update/delete triggers. It avoids scanning
historical participants. Existing Cells require explicit `cells rebuild-search`
preparation; serving never upgrades implicitly.

The bounded clear/rebuild resets
aggregate rows before clearing participants, then reconstructs them from canonical
review/request records. SQL/KV records, issue/PR versions and original reviews
remain unchanged. Update serving peers and the bundled UI together.

### Pin the base and head

Pull creation records exact base and head branch names plus their opening commit OIDs. Detail reads refresh both live tips without rewriting the immutable opening evidence.

Browser creation supplies `expected: {base_oid, head_oid}` from its completed
comparison. The server rechecks both refs under the same leases native Git
writes use and holds them through the Repository Cell decision. For a fork,
it leases the upstream base before the fork head.

A busy ref returns HTTP 429
and the same submission can be retried. A stale or deleted ref records a
terminal 409 `comparison_changed` with the rejected write-outcome header.
Review the refreshed comparison and use
a new submission UUID. Exact retries recover the original result even if refs
have moved again.

Tagged ref-only create clients retain server-side tip capture.
Inline review `base_oid` identifies the effective comparison base while PR
detail `base_oid` identifies the destination tip for merge publication. Existing
threads keep their original anchors and may appear as outdated after this change.

The Files changed tab stores Viewed progress per signed-in account and PR.
`GET /api/repos/{owner}/{name}/pulls/{number}/viewed` returns `version`, a
map of path IDs to file revisions, and a nullable `next` cursor. For another
page, send `after` with that cursor and `version` from the first page.

The server returns `409 page_changed` if a write changes the snapshot. The browser
loads the complete snapshot before showing progress or enabling **Hide viewed**.
`PUT` takes `version`, `file` (the `view_id` from the comparison), and `viewed`,
and returns the resulting `version`. A stale write requires reloading progress.

A new commit retains marks for identical diff entries and clears them for files
whose compared content or mode changed. Each account can save up to 100,000
path identities per PR across its comparisons. Existing marks remain readable.
Progress writes stay separate from PR versions, checks and activity.

Use **Filter changed files** to narrow the file tree and diffs by path on
pull requests, branch comparisons, and commits. **Hide viewed** in a pull
request uses the saved progress for the exact comparison. **Jump to diff**
reveals a filtered file and focuses its review annotation. The filter
controls retain their values so you can resume the same review scope.

**Hide whitespace** compares complete text files without spaces, tabs, or
other ASCII whitespace within each line. The diff keeps line breaks,
original text, and original line numbers. Added, deleted, binary, and truncated
files use their normal presentation.

### Locate review comments

If a review comment is outside the shown
hunks, **Jump to diff** opens the original hunk without changing the preference.
The browser remembers the choice per pull request. Branch comparisons and
commit pages share a separate preference.

Use **Previous unresolved** and **Next unresolved** on **Files changed** to
step through all unresolved conversations in newest-first order. The controls
reach conversations beyond the loaded pages. Current comments open at their
diff anchor without clearing file filters.

Outdated comments open in the
outdated conversations list. The review header counts all conversations for
the current comparison, and file badges indicate when their counts cover only
loaded conversations. Sign-in preserves conversation and diff anchors in
shared review links.

`GET .../threads/navigation` accepts an optional `around` thread number and
returns `base_oid`, `head_oid`, and a `summary`. The summary contains
`open` and `resolved` counts for the current comparison, `outdated` and
`outdated_unresolved` counts for earlier comparisons, and nullable
`previous` and `next` unresolved thread numbers.

Without `around`, `next`
is the newest unresolved conversation. A resolved anchor can still be used
as the starting position. The endpoint requires current repository read
access.

If either branch is deleted, the conversation and original OIDs remain visible.
A completed merge retains its pre-merge base and head IDs after source deletion.
**Files changed** and **Commits** read the recorded comparison while its Git
objects remain in storage, including after squash or rebase.

The server checks
current access to the PR repository and any source fork. Inline review anchors
use the same recorded comparison as the base route
`GET .../pulls/{number}/merged-comparison`.

| Path | Response |
| --- | --- |
| Base route | Changed files from the recorded comparison. |
| `/file?path_hex=...` | One changed file from that comparison. |
| `/commits?limit=50&cursor=...` | Original commits reachable from the recorded head and excluded from the recorded base, with a signed `next` cursor when another page exists. |
| `/commits/{oid}` | Commit metadata and changed files relative to its first parent. The OID must belong to the recorded range. |
| `/commits/{oid}/file?path_hex=...` | One file changed by that commit. |

Ordinary repository commit browsing requires Git reachability. The **Checks**
tab reads stored reports for the recorded merge commits independently of their
Git objects.

The active v2 pack inventory supplies saved PR comparisons. Repack preserves
the object IDs in its replacement packs. Pruning recovery history drops old
checkpoint references and capture indexes while the active inventory continues
to supply the recorded commits. Repository GC keeps the pack sources in that
active inventory. Restoring an older repository state or removing stored Git
objects can make a saved comparison unavailable.

Reviews record `commented`, `approved`, or `changes_requested` against the exact current head. Pull authors cannot approve or request changes on their own pull. Advancing the head marks older reviews as not current.

On branches with required approvals, only current explicit repository Write and
Admin grants count toward the requirement. Other participants can still review.
OIDC group claims belong to the signed-in session alone, so group-only grants
provide no durable evidence about another reviewer. The protected `review:required`
and `review:approved` filters use the same eligible reviewer scope. List rollups
and `review:changes_requested` continue to describe recorded participation.

Review submission opens a shadcn “Review changes” dialog above the diff. The
modal stays fixed while asynchronous file content loads. Comment, Approve and
Request changes use the shared radio-group component.

Draft text and submission
identity stay with the pull detail, surviving dialog closure and data reloads.
The summary editor and in-flight submission persist for the lifetime of the pull
detail. Pending inline comments persist on the server across browser reloads.

Choose “Add to review” in the inline editor to save a private comment with an
optional suggested replacement. Choose “Comment” to publish that comment
immediately. The signed-in reviewer can edit, remove, or discard their pending
comments and submit them from “Review changes.”

`GET .../pending-review` returns the current account's `{version, comments}`.
`PUT .../pending-review` accepts `{expected, request_id, edit}`. The edit is
`{action:"save", comment, replace?}`, `{action:"remove", id}` or
`{action:"discard"}`. The saved comment uses the inline thread creation
shape and the same request UUID as the top-level edit.

One draft holds up to
20 comments and 96 KiB of encoded draft data, pinned to one comparison.
Reload after a version conflict to see the current private draft.

`POST .../pending-review/submit` takes `{expected, request_id, body, state}`
and returns `{review, threads}` with the published record IDs. The summary
may be empty when the draft contains comments. Stale comparisons reject
submission and preserve the draft. A single repository Cell transaction
writes the review, threads, activity, and submission receipt and then clears
the draft.

Retry the same submission UUID and payload to recover the resulting
IDs after a lost response, even if a new draft or comparison now exists.
Deploy the updated server peers and bundled browser UI together.

Repository writers can apply a single suggestion or select up to 20 and commit
them together. A batch keeps its selected comment versions while the writer
navigates between threads, including threads beyond the loaded page.

The commit dialog lists the selected paths and lines, allows removing suggestions,
and shows the destination branch and editable commit message. Crab uses the
writer's ordinary Git identity and credits each other suggestion author once in
`Co-authored-by` trailers.
`POST .../suggestions` takes
`{request_id, expected_head, threads: [{number, version}], message?}` and
returns `{commit}`.

Use a fresh UUID for a new batch. Retry the same UUID,
expected head, selected versions, and message to recover the original commit
after a lost response or a busy reply. Recovery requires current write access
and uses the durable publication receipt, including after the branch advances.

The browser saves the original request for the signed-in account and exact PR
and destination repository in the current tab. After refreshing **Files
changed**, choose **Resume suggestion commit** to retry, even if the original
head has moved or its branch was deleted. The tab clears the saved request after
confirmation, an initial definitive rejection, or dismissal.

Crab prepares the selected comment versions and anchors in a single Repository
Cell snapshot, then verifies current file blobs and nonoverlapping line ranges
before building one commit against the expected head. The publication worker
rechecks the pull and verifies all selected comment versions together while
holding the target ref lease.

Edits preserve untouched bytes and executable modes. Each
edited file is capped at 900 KiB and the resulting files at 4 MiB combined.
Archived repositories and branch protections follow existing Git publication
rules. A stale selection leaves the branch unchanged.

For a private fork PR, send the same request to the fork's
`upstream-pulls/{number}/suggestions` route and bind the repository identity
header to that fork. The fork's recorded upstream supplies the PR and review
records. Crab verifies that the PR names this fork and applies the fork's
current write permissions, branch rules, and archive state to publication.

The native Chromium qualification selects 20 suggestions across thread pages,
reloads after a lost reply, and recovers the original commit. Stock Git verifies
the result and its parent on the fork and the unchanged upstream ref.

`POST .../pulls/{number}/reviews` requires `request_id`, `body`, `state` and
`commit_oid`. The latter is the exact lowercase, nonzero SHA-1 inspected by the
browser. A fresh submission is rejected with 409 `conflict` if the live head
has advanced.

Reloading preserves the draft and its old commit pin; the user
must explicitly choose “Use current comparison” after inspecting the updated
comparison. A changed pin creates a new submission identity. There is no
implicit latest-head default or old-payload decoder.

Existing submissions are verified by the native immutable ledger, including
the original body, decision and commit. Editing the current review does not
invalidate a valid retry; a mismatched payload returns `submission_conflict`.
Replays do not add another review or fulfill a newer request. Current native
permission and archival policy still applies.

Review freshness after merge
uses the recorded source head, matching the PR comparison, rather than the
synthetic merge commit. Review `current` is nullable when the source ref is missing. Canonical records and native inputs are unchanged.
Deploy the API and bundled UI together for the required commit pin.

Inline threads store a raw Git path, old/new side, inclusive line range, exact
base/head OIDs, and the anchored blob OIDs. Root comments publish immediately;
repository members can create and reply, replies are durable child records, and
every creation is idempotent by UUID.

Pull authors and writers can resolve or reopen a thread, while only the thread
author can edit its body or suggestion. A thread is marked outdated when the
comparison OIDs or anchored blob no longer match; deleted paths remain listed
with the original anchor evidence.

Suggestions are allowed only on new-side text anchors. The browser commits a
current suggestion against the exact reviewed head and file blob. Stale
branch or blob tips return a conflict.

For protected branches requiring review, only each reviewer's latest approval on the current head counts. Unresolved requests for changes also block merging when anchored on an older commit; pushing new commits cannot resolve another reviewer's decision. The same reviewer must submit a current approval, or an authorized user must dismiss the active review. This follows [GitHub's required-review behavior](https://docs.github.com/en/pull-requests/how-tos/review-pull-requests/approving-a-pull-request-with-required-reviews).

## Review status filters

Both discussion list kinds accept `review:none`, `review:required`,
`review:approved`, and `review:changes_requested`, including negation and Boolean
expressions. These predicates, matching totals, state destinations and paging
operate over the whole repository in one native snapshot. Comment-only reviews
and dismissed opinions do not count as an active decision for `review:none`;
`reviewed-by` still includes their historical participation.

Changes requested remain active across pushes. Required/approved compare selected-head approval
counts against the effective base-branch rule; unresolved changes take precedence.
An unprotected branch is never review-required, and an approved match still needs
at least one active approval. Checks and other merge conditions are independent.

Head-dependent filters bind the verified Git source token to a ready immutable
ref projection and capture current private fork heads from their own repositories.
When a query requires `base:` or `head:` across all results, fork discovery
uses the projected exact base or head prefix before reading object storage.

The same scope covers matching rows and open/closed totals. Mixed Boolean
queries retain the fork heads needed by every arm.
Pending reconciliation returns 503 `review_index_pending` with visible retry.
Source changes and effective rule edits invalidate repository and workspace cursors.
An empty repository requires no Git manifest.

Completed merges use the recorded
source head, decoded by the canonical binary codec, even after branch deletion.
Filtered rollups retain the same captured source, including fork heads.
Missing unmerged source refs have no proven latest head: rollups report null
source/check/review fields. Retaining that historical source head remains parity
work; the opening OID is not used as a freshness fallback.

`GET .../discussion-search/reviews?query=...` returns grammar-preserving native
menu destinations and selection. The shadcn Reviews menu exposes the four status
filters plus reviewed-by-you, not-reviewed-by-you and awaiting-your-review.
Existing named reviewer search/completion remains available. Team requests are
explicitly unavailable until their native model exists. Menu reads do not enroll
a profile. Diagnostics remain behind `powerbar=1`.

Discussion index format 12 adds derived source-ref/merged-head columns. Run
`cells rebuild-search --owner OWNER --name REPO` explicitly for existing Cells.
Preparation preserves canonical SQL/KV records, versions and permanent submission
ledgers. Transport receipts retain their normal bounded expiry. Serving never
installs this relation. Upgrade all peers and embedded UI together
for the changed private search/rollup input contract.

## Pull request check status filters

Repository pull request and discussion lists, and workspace discussion search,
accept `status:pending`, `status:success`, and `status:failure` in ordinary search
expressions. The repository search box suggests each value. Failure takes
precedence over pending.

A known head with no reports counts as pending.
Successful, neutral, and skipped reports count as completed without failure.
An unmerged PR whose branch disappeared has no current result. Merged PRs
retain the result of their recorded source commit.

The filter and list rollup use the same per-commit CI counts. Both review and
check filters use the same head capture. Local heads bind
to the verified Git ref projection. Private fork branches are read from one
pinned ref view per upstream-authorized fork.

Fork lookups are concurrent and
the captured head map is limited to 1 MiB by the Cell request budget. An
oversized snapshot returns a request error.
Changes to the captured heads or CI summaries invalidate page continuations.
Workspace status search includes repositories with an active repository grant.

## Dismiss a pull request review

PUT `/api/repos/{owner}/{name}/pulls/{number}/reviews/{review}/dismissals`
accepts `{request_id, version, body}`. The nonempty reason uses the existing
64 KiB discussion-body contract. Repository Write permission is required.
Administrators can configure **Restrict who can dismiss pull request reviews**
in a branch ruleset with a pull request requirement.

The rule's optional
`review_dismissal` array contains up to 64 `{kind: "user" | "team", id}` entries.
Each matching explicit rule must allow the actor through a named account or
current team membership. An empty array prevents manual dismissal. If no
explicit rule matches, a protected base still requires Admin permission.

Repository rulesets offer collaborators and visible teams with repository
access. Organization rulesets offer active organization members and visible
teams. Organization team membership can authorize a writer with a separate
repository grant. Repository readers see that an active restriction applies,
and repository ruleset administrators can see its local selections.

The native transaction reads current
branch protection, archive and pending merge state, verifies the review version,
records the explanation, advances review/PR versions, removes only the matching
active decision and appends one conversation event. An older dismissal cannot
erase a newer decision or revive a prior approval. Merge publication blocks
fresh dismissals until its reservation resolves.

The configured version-zero policy applies before the first administrative save,
as it does for merge and Git publication. Native dismissal receives that initial
branch classification from HTTP composition; rules saved in the native transaction
take precedence, including an explicitly empty set.

Review create/edit/detail/list
and conversation capabilities use the same ruleset policy. A tracked write worker
refreshes membership inside the shared ruleset lease, which also serializes
default-branch changes. The native command verifies the evaluated base ref so a
concurrent PR retarget cannot use a decision made for its former base.

Public review details, lists and conversation entries expose effective state
`dismissed`, nullable `dismissal: {author, body, created_at}` and `can_dismiss`.
Original submitted state/body remain available to their native receipt contract;
dismissal is a separate canonical SQL relation.

Public attribution resolves both
actors without exposing provider-qualified keys and rechecks current membership.
Dismissed latest reviews remain visible in the reviewer sidebar; active decision
and list/merge summaries use the canonical decision table. Search participation
still records the submitted review. A discussion-index rebuild cannot revive it.

A permanent submission UUID binds actor, review, expected version and reason.
Exact retries do not reapply the action after later reviews, archive or Write
revocation; current Read access is still required. Changed intent conflicts.
Proven rejections carry the shared write-outcome header; uncertain errors retain
the original payload.

The shadcn dialog preserves the reason through cancellation
and conflicts, requires inspection of a newer version, and returns keyboard focus
to the review after success. Reasons appear with the original review; the later
conversation event links directly to it.

Run private `cells prepare-review-state --owner OWNER --name REPO` on existing
repositories. Upgrade peers and embedded UI together for the private dismissal
command contract. This
workflow follows [GitHub review dismissal](https://docs.github.com/en/pull-requests/how-tos/review-pull-requests/dismissing-a-pull-request-review)
and its [protected-branch permission contract](https://docs.github.com/en/rest/pulls/reviews#dismiss-a-review-for-a-pull-request), checked 2026-10-22.

## Change a pull request's base branch

An author or repository writer can select **Change base** on an open pull
request. Choose a branch in the upstream repository and inspect the merge-base
comparison before confirming. This also works when the head is in a private
organization fork. The new base and the inspected head must still match the
preview, and the pull request must be free of a pending merge.

Changing the base writes a conversation event and dismisses active approvals.
Requests for changes stay active. Review threads retain their original anchors
and may become outdated. The new target's branch policy and CODEOWNERS rules
apply immediately. Required checks continue to use the exact head commit.

`POST /api/repos/{owner}/{name}/pulls/{number}/base` takes `request_id`, `version`,
`base_ref`, `base_oid` and `head_oid`. Use the selected branch tip as `base_oid`
and the compared head tip as `head_oid`. A successful retry with the same
inputs returns `saved: true`. The pull request detail returns the current
`base_revision`. Include it when submitting reviews or pending review batches
after a base change.
[GitHub base branch changes](https://docs.github.com/en/pull-requests/how-tos/create-pull-requests/changing-the-base-branch-of-a-pull-request)

## Update the head branch from the base

Open a pull request's **Conversation** tab and choose **Update branch** when
the head lacks commits from the base. Crab creates a merge commit on the head
branch. The first parent is the head you reviewed and the second is the base
shown beside the action. The pull request stays open at the new head so it can
receive fresh approvals and checks.

The action requires Write access to the head repository and works for
same-repository and private organization fork pull requests. Crab verifies both
tips and applies the head branch's protections, rulesets and file locks before
publication. If the tips changed, refresh the comparison.

For overlapping edits to existing UTF-8 files, use the
[conflict editor](../../../packages/ui/docs/collaboration.md#resolve-merge-conflicts).
Resolve binary, structural and oversized conflicts with Git.

If head branch rules block a merge commit, Crab requires a new branch in
the editor. If the head is the default branch, Crab suggests a new branch.
Enter an unused name in the head repository. Crab checks branch creation
rules, publishes the resolved commit and switches the existing pull request
to the new head.

The switch records an activity event, expires prior approvals,
and starts a new review comparison. If the PR or a captured tip changes before
the switch, Crab shows a link to the branch and leaves the PR on its current head.

On a closed or merged pull request, **Delete branch** removes the recorded
head branch from the source repository. The current tip must match the saved
head, and no open pull request can still use the branch as its head.
**Restore branch** recreates a missing head at that same commit if its Git
objects are still present.

Merged pull requests use the original head recorded
at merge. Closed pull requests use the head saved in their comparison. Both
actions require current Write access and follow the source repository's branch
protection and rulesets. The repository's default branch cannot be deleted.

When the merged pull request's head and base are in the same repository,
**Delete branch** on the pull request and automatic deletion move eligible open
pull requests from that branch to the merged pull request's base. The confirmation
lists the affected pull requests and the new base.

Manual and automatic deletion lease the relevant
refs, including any dependent fork heads, and save the new comparisons as one
repository transaction before publishing the deletion. Base changes use the
same review invalidation and CODEOWNERS behavior as a manual base change.

The branch is kept if the batch would leave an invalid comparison or contains
more than 16 dependent pull requests. For a closed unmerged pull request or
a merged pull request from a fork, a branch used as a base is kept.

From the **Branches** page, the delete confirmation shows the same impact
when merged pull requests for the exact branch and commit agree on the new base.
Stock Git can delete these branches with `git push origin --delete <branch>`.

One atomic push can remove several independent branches and move up to 16
dependent pull requests in a single repository transaction. Push changes to a
replacement base or dependent head separately. If matching merges point to
different bases, use **Delete branch** on the intended merged pull request.

Repository administrators can enable **Automatically delete head branches**
in **Settings** under **Pull request merge methods**. Use the setting in the
source repository, including a fork. Crab records the opt-in and the source
branch's Git transaction during publication, then queues deletion when the
merge completes. Direct merges, auto-merge, and the merge queue use the same
cleanup.

The actor who publishes the merge needs current Write access in the
source repository. Cleanup skips archived repositories, the default branch,
protected branches, ruleset violations, branches with open pull requests that
cannot be moved, and branches that moved or were recreated. Changing the setting
invalidates pending cleanup from the previous setting. Restore an automatically
deleted branch the same way as a manually deleted branch.

`PUT .../settings/merge-methods` accepts the optional administrator-only
`delete_head_branches` boolean. It defaults to `false`.

`GET /api/repos/{owner}/{name}/pulls/{number}/head-branch` returns the available
`branch` action with its pull version, source repository UUID, and commit.
When dependent pull requests can move, `branch.retarget` lists their numbers
in `pulls`, their new `base_ref`, and a `token` for confirming that exact set.

`cleanup_pending: true` indicates that automatic deletion is queued for a
branch that still offers the delete action.
`POST` accepts `action` (`delete` or `restore`), `request_id`, `version`,
`repository_id`, and `head_oid`. Include `retarget_token` when confirming a
delete action with dependent pull requests. Publication checks the exact tip or its absence
under the Git ref lease.

Retrying a recorded request recovers its result
without repeating the ref edit or retargeting the same pull requests again.
For a private fork, use the fork's repository route and include the PR's
repository UUID as `upstream` in the query string.

`GET /api/repos/{owner}/{name}/branches/deletion?name=…&expected_oid=…`
returns `retarget: null` for an ordinary deletion or the matched pull request
number, version, destination, dependent numbers, and confirmation token. Submit
a stacked deletion through the returned pull request's `head-branch` action.

Reopening a closed pull request requires both branch names to exist, including
the exact source repository for a fork head. Conversation, bulk, and direct
state edits keep the selected refs leased through the native state decision.

A missing ref returns HTTP 409 `pull_branches_unavailable`. A combined comment
or bulk edit rolls back if reopening fails. Exact retries recover recorded
state submissions. Once the branch is restored, start a fresh reopen action.

Choose **Update with rebase** from the branch update menu to replay the head
commits on top of the captured base. Confirm **Rebase branch** to replace the
head history with the new commits.

Crab preserves authors and commit messages,
checks the final tree against a three-way merge, and applies the head branch's
protections, rulesets and file locks. A rebase that cannot reproduce the merge
result is rejected. Stock Git receive still rejects non-fast-forward pushes.

`GET /api/repos/{owner}/{name}/pulls/{number}/update-branch` returns `update`
with `request_id`, `version`, `base_oid` and `head_oid` when the head can be
compared and lacks the base commit. Submit that object with `POST` to the same
route. The `method` defaults to `merge_commit`.

Set it to `rebase` to replay
the commits. `resolutions` are valid for `merge_commit`. For a fork, use
`/api/repos/{fork-owner}/{fork-name}/upstream-pulls/{number}/update-branch`
and bind the write to the fork repository ID. Retrying the same submission can
recover the recorded commit after an interrupted response.

For cross-fork pull requests, `can_update_branch` and `can_apply_suggestions`
require upstream read access and fork write access. `can_merge` depends on
upstream write access and merge requirements. Check these independently.

Add `new_branch` with a short branch name to create a replacement head. The
reply includes the fully qualified `branch` and `pull_updated`. A false
`pull_updated` acknowledges Git publication and reports an incomplete PR switch.
Retrying the identical request can recover both results from their receipts.

Pass `?conflicts=true` to preview the marked text of conflicting files. The
response includes `conflicts` with each file's `path`, `path_hex` and `text`.
When an update is available, `merge_blocked` reports whether head protection
or rules prevent a direct merge commit for this writer. `head_is_default`
identifies the default branch of the head repository. Publication rechecks
the destination policy.

Submit the preview's `update` with a `resolutions` array of `path_hex` and
replacement `text` for every conflict. Remove all marker lines, including
indented markers and markers with their labels removed.

The preview and resolution support at
most eight conflicting files, 128 KiB per file and 512 KiB total. Crab rechecks
the exact tips and conflict paths before publishing. Retrying the same
submission recovers the original merge commit if publication already finished.

## Merge a pull request

Writers call `POST /api/repos/{owner}/{name}/pulls/{number}/merge` with a UUID
`request_id`, pull `version`, `method`, exact base and head OIDs, and an optional
message for methods that create a single commit.

| Method | Contract |
| --- | --- |
| `fast_forward` | Moves the base when it is an ancestor of the head |
| `merge_commit` | Creates a two-parent commit after bounded tree and text merging |
| `squash` | Creates one commit with the same merged tree and the base as its only parent |
| `rebase` | Replays the topic changes as separate linear commits with original authors and messages and new committer metadata |

The browser exposes enabled methods in the pull request. The confirmation
lets writers edit the merge or squash message. Repository maintainers use
**Settings → General → Pull request merge methods** to choose at least one
method.

`GET /api/repos/{owner}/{name}/settings/merge-methods` returns
`{version,enabled}`. The `PUT` accepts `{expected_version,enabled}` and rejects
stale writes. Merge queue fields in that request require Admin. Repositories
initially enable all four methods. Pull request
detail returns the enabled list in `merge_methods`.

Direct PR merges reject binary, type, delete/modify, and overlapping text
conflicts. Use [Update the head branch from the base](#update-the-head-branch-from-the-base)
to resolve supported text conflicts before merging. Individual text blobs can
contain at most 8 MiB. Rebase skips
empty and merge commits and checks the final tree against the three-way
merge result.

It refuses a history that would lose a merge-only edit or
produce a different result. Rebase is bounded to 256 topic commits and a
bounded set of generated Git objects. Signature headers are dropped from
rewritten commits. Both methods leave the source branch tip intact.

The server acquires source and destination ref leases and both GC fences. It
revalidates tips, grants, enabled merge methods, approvals, required checks,
pointer dependencies and visibility before publishing the destination. New reservations bind the exact
ref edit to a durable Git publication plan.

A retry checks the plan receipt
before reading current tips, so it can finish recorded PR state after a
subsequent destination advance. Ambiguous publication keeps the exact original
intent pending. Reservations from the tagged alpha retain their original retry
semantics because they predate plan receipts.

## Automatically merge a pull request

Repository administrators enable **Allow auto-merge** in **Settings → General
→ Pull request merge methods**. It is disabled by default. Writers can then
select **Enable auto-merge** on a blocked pull request, choose an enabled
method, and confirm the head commit and optional commit message. The PR author
and current writers can disable a waiting request.

Crab persists the request in the repository Cell. The background worker finds
waiting requests after startup and rechecks current approvals, conversations,
check results, branch policy, and the scheduler's durable Write grant. The
head commit and both branch names are pinned. The base tip can advance on the
selected branch.

A new head commit requires fresh consent, including a push by
a writer. Session-only OIDC group grants require a durable repository or team
grant before the user can schedule a merge. Automatic merges use the standard
leased publication and receipt path, with no ruleset bypass.

`GET .../pulls/{number}/auto-merge` returns the current request and actions.
`PUT` takes `request_id`, `version`, `base_oid`, `head_oid`, `method`, and an
optional `message`. `DELETE` takes the active `request_id`. The current request
reports why it stopped. `PUT .../settings/merge-methods` accepts an optional
`auto_merge` boolean alongside the enabled methods and `expected_version`.

## Test a prospective merge

On an open, ready pull request, writers can select **Prepare merge candidate**
on the **Checks** tab. Crab combines the captured base and head in a two-parent
commit by default. A branch that requires linear history uses the first enabled
squash or rebase method.

Crab publishes the tip at `refs/crab/merge-queue/<pull-number>` under
both source ref leases. Authorized Git clients can fetch that ref. Crab owns
its namespace and applies the normal repository and artifact access checks.
The protected branch advances only through its regular merge workflow.

Use **Candidate checks** to inspect CI for the prepared SHA. Crab starts each
[CI connection](checks.md#connect-a-ci-pipeline) that the target branch
requires on the candidate. Other CI can fetch the candidate ref and report on
its SHA.

A change to either source tip or the PR comparison makes the candidate
stale. Writers can prepare a new one or remove the stale ref. Candidate checks
appear separately from head checks. Crab retains the current candidate ref
until it is replaced or removed.

Select **Merge tested candidate** under **Candidate checks** to publish that
exact SHA. The base branch must require at least one check, the candidate's
method must be enabled, and the pull request and candidate must both satisfy the
base branch policy.

This includes head checks, reviews, conversations, and an
up-to-date head when required. Crab rechecks current write access, both source
tips, the candidate ref, file locks, and the current policy before publication.
The merged pull request records the tested SHA.

After merge, **Checks** opens the recorded reviewed head. If Crab published a
tested candidate, **Tested merge checks** shows reports for that separately
recorded commit. Both views list stored commit statuses and check runs,
including after squash or rebase and source branch deletion. These are the
reports currently stored for the displayed SHA.

`GET .../pulls/{number}/merge-candidate` returns `preview` and `candidate`.
Submit `preview` with `POST` to prepare the recorded comparison. It contains
the request ID, PR version, exact tip OIDs, prior candidate OID, and the
`method` when the branch requires linear history. `DELETE`
accepts the candidate's `commit` to remove that exact ref.

Retrying a completed
preparation returns its recorded commit, including after the ref is removed.
The candidate's `promotion` field describes tested-merge eligibility.
Submit `POST .../pulls/{number}/merge` with the candidate's `method`,
`tested_candidate_oid`, `request_id`, `version`, `base_oid`, and `head_oid`
to publish the candidate. Retry an interrupted response with the same request.

**Conversation** refreshes merge readiness while an open pull request is
visible. New reviews, head changes, and changes to approval counts trigger
fresh reviewer details. The latest conversation refreshes with the decision,
while earlier activity stays in view during pagination.
An open merge confirmation becomes unavailable when its requirements or
captured tips change. The author can keep editing their comment draft.

The **Checks** tab refreshes the open pull request’s head and queued candidate
while the tab is visible. Head reports and candidate reports identify their
tested commit separately. The newest check-run page refreshes more often while
runs are active and continues to pick up reruns.

The selected log refreshes when
its run version changes and keeps its expanded steps. Hidden tabs pause these reads and catch
up when visible again. Completed pull requests show their saved check history.

## Schedule auto-merge

Enable **Allow auto-merge** under **Settings → General → Pull request merge
methods**. A writer can schedule an open pull request from its merge box. Crab
checks the inspected base and head when saving the request. The merge box
shows the scheduled method and the head currently waiting for requirements.

Auto-merge follows branch updates when Crab can verify that every intervening
publication came from a person with durable Write access to the target
repository. This applies to same-repository branches and linked private forks.
A fork owner with only Read access upstream can push to the fork, and that push
ends the waiting request.

A branch recreation, base switch, or missing push
attribution also requires fresh confirmation. The request checks reviews and
CI against the latest head before merging. The request survives a lost reply
when the ref transaction committed and its attribution was saved.

## Merge a pull request through the queue

Enable **Require merge queue** on an exact branch in **Settings → Branches**
to make the queue the branch's merge path. The branch rule must name a
required status check or CI connection.

A required branch uses the queue even when optional
queues are disabled. Native pushes, direct PR merges, ordinary auto-merge,
and manual candidate promotion cannot publish to that branch. Crab still
recovers any merge whose Git publication committed before the rule changed.

The branch protection API accepts `require_merge_queue: true` in the rule.

To cover matching branches across repositories, enable **Require merge queue**
in a repository or organization branch ruleset. The rule can match the current
default branch, exact branches, or include and exclude patterns.

A matching rule protects existing branches from updates and
deletion through Git HTTP. Branch creation follows the ruleset's creation
policy. An explicit ruleset bypass applies only to the selected rule. Classic
protection and every other matching ruleset still apply.

To offer the queue on other branches, enable **Allow merge queue** under
**Settings → General → Pull request merge methods**. It is disabled by default. On a ready pull request with passing
head checks and reviews, select **Add to merge queue**. The target branch must
require at least one check.

When the branch requires the queue and the pull request is still blocked by
reviews or checks, a writer can select **Merge when ready**. The request
survives reload and worker restart.

Crab gives it a queue position once the
exact head satisfies current requirements, then builds and checks a candidate
against the live base and earlier queue entries. A new head needs fresh
confirmation. Writers can cancel from the pull request before it enters the
queue.

In the same settings section, **Queue merge method** chooses the repository
default of merge commit, squash, or rebase. It is independent of the enabled
direct merge methods and defaults to merge commit.

**Branch queue overrides**
let administrators override the method, build limit, and check timeout
independently for up to 100 exact branch names. Each unset field inherits the
repository default. Branch protection and rulesets determine where a queue is
required.

Changing the effective queue method, adding a method override, or removing
one invalidates waiting entries on the affected branches. Re-add those entries
to build and test candidates with the current method. Squash produces one commit on the base.
Rebase uses the existing bounded history replay and preserves the replayed
commit messages. Crab tests and publishes the tip of that exact history.

Crab keeps the admission order separately for each target branch. Set
**Concurrent queue builds** to a value from 1 to 100 in the repository's merge
settings or on an exact branch override. The repository default is 1.
The first entry tests the branch's latest tip.

Each following entry within the build limit tests a candidate that includes
the changes ahead of it. The server resolves the ordered prefix from one
Cell snapshot and reads its candidate commits together from one pinned Git
snapshot. If the base advances unexpectedly or an earlier
entry is removed, Crab rebuilds the affected candidates and requires checks on
their new SHAs.

When an earlier candidate becomes the base exactly as tested,
its successor keeps its existing check results.
Writers can inspect that commit under **Candidate checks**. Required
[CI connections](checks.md#connect-a-ci-pipeline) start a build for each
candidate and link it there. Other required checks can report on the candidate
Git ref.

Crab publishes each tested SHA automatically, in queue order, after
the required checks pass.
Later results cannot advance the branch while earlier entries are waiting.
Strict head freshness is satisfied through the tested candidate. The PR head
must still pass its own checks and meet current review and conversation policy.

A failed check, unresolved conflict, changed head, revoked Write grant, or
expiration of the configured **Queue check timeout** removes the entry and
advances the queue. Set the timeout from 1 to 720 minutes. It defaults to 60
minutes.

For a candidate that includes earlier entries, Crab evaluates failures
against the live base when the entry reaches the front. PR authors and writers
can remove an entry before publication is
pending. A PR in the queue can only merge through the queue.

Open **Pull requests → Merge queue** or follow **View merge queue** from a
queued PR to see the entries for one target branch in merge order. The queue
shows the requested head, whether a candidate is scheduled, and whether
publication is pending.

Open **Candidate checks** for the current result and
tested commit. Readers can inspect the queue. Writers and PR authors can
remove an entry by its exact request before publication is pending.
Repository admins can select **Move to front** for an urgent pull request.

Crab keeps the entry and its recorded requester and rebuilds candidates for
the reordered branch. Checks on earlier candidate commits cannot satisfy the
new order. Once the front entry has begun publication, the queue accepts
priority changes again after that publication finishes.

`PUT /api/repos/{owner}/{name}/pulls/{number}/merge-queue/priority` accepts
`queue_id` from the queue row and a new UUID as `request_id`. Retrying the
same accepted request returns its acknowledgement without moving the entry
a second time. The pull request conversation records the move.

`GET /api/repos/{owner}/{name}/pulls/queue` takes the full target ref as
`branch` (for example, `refs/heads/main`). Pass the returned `next` cursor
as `before` to continue on the same branch. Completed and removed requests
leave the queue.

The settings `PUT` accepts optional `merge_queue` (boolean),
`merge_queue_method` (`merge_commit`, `squash`, or `rebase`),
`merge_queue_builds` (1–100), and `merge_queue_timeout_minutes` (1–720).
`merge_queue_branches` replaces the override collection when supplied. Each
entry has a short `branch` name and at least one of `method`, `builds`, or
`timeout_minutes`.

Send an empty array to restore inheritance for every branch.
The settings response omits default-valued queue settings and an empty
override list.
Use `PUT .../auto-merge` with `queue: true`, the `queue_method` returned by
the state endpoint as `method`, the exact comparison and a `request_id` to
enqueue.

The state response gives the effective method, build limit, and
timeout for the target branch. It identifies the first entry and shows
whether candidate preparation has started. Disabling
optional queues invalidates optional entries, including across off/on changes.
Branches that require the queue keep their entries.

On a required branch, add `when_ready: true` to record consent and wait for the
head requirements. The request reports `waiting_for_queue: true` until it joins
the queue with the same ID. A waiting request takes no position or build slot.

## Manage labels and assignees

Assignments store stable Directory account UUIDs and explicit display-name
snapshots. `GET .../assignees` returns `{items:[{id,name,profile}],can_manage}`;
`profile` is `{id,handle,name}` or null. Issue/PR edits accept
`{version,assignee_ids:[UUID]}`. The old provider-subject request shape is removed.

Current membership determines eligibility and triage permission after awaited
Directory reads. Account registration creates no profile or grant. Historical
assignments remain visible after membership removal and link to a chosen public
profile when one exists.

The shadcn picker loads candidates when opened, searches names/handles, supports
keyboard focus/Escape, and permits removing unavailable historical selections
without re-adding them. It submits the record version captured when editing
starts; conflicts retain choices and require a refreshed record. This is a
metadata picker. The separate Assignee list menu supports native public-handle,
current-account, historical actor-ID and assigned/unassigned filtering.

Existing repositories need private `cells assignment-inventory`,
`cells migrate-assignments` and then `cells rebuild-search`. Nonempty legacy
assignments require explicit per-record qualified-identity JSON Lines mappings;
empty records convert without a file. Migration uses eight records per native
transaction, durable progress, conflict receipts and rename/update operations
that avoid whole-table rewrites. See [assignment preparation](../CELLAR.md#assignment-preparation)
for the exact format, prerequisites, interruption and fleet upgrade procedure.

Label constraints:

- 1 to 50 characters per name
- Case-insensitive unique names
- Six hexadecimal color digits without `#`
- Descriptions up to 100 characters
- At most 20 labels per issue or pull
- At most 500 allocated label IDs during repository lifetime

The Labels menu uses `GET .../discussion-search/labels` with `query` and a
bounded `search` substring. It searches the complete canonical active-label
catalog and returns up to 20 choices, exact matches first, with a truncation
indicator.

Colors and descriptions come from validated label records. Native
include, exclude, no-label and clear destinations retain the current query's
other terms and boolean grouping. Selection describes global label clauses;
labels inside OR remain conditional predicates rather than global selections.

Selecting several labels adds separate conjunctions. Clicking a selected label
removes it; Alt+click or Alt+Enter toggles exclusion. Editing a name within a
comma-OR clause retains its other members. Choosing no labels replaces global
label constraints; clearing the final constraint spells an unrestricted query
rather than resetting to the default open list. Oversized destinations are
disabled. Recent personal suggestions are not yet implemented.

The shared filter picker remains open during multi-selection and exposes
loading, unavailable, retry, selection and excluded states. Issue/PR result
ownership is shared: controls survive a refresh while counts and rows clear,
and one `powerbar=1` boundary encloses the complete list.

A failed request shows
unavailable counts rather than a permanent loading message.
Issue/PR lists share a collapsible icon navigation rail and comfortable/compact
rows. These are browser-local preferences, retained across reload and list
navigation without changing query parameters, native cursors or data requests.
Compact rows preserve the displayed metadata.

When browser storage is denied,
the current component's selection still works in memory. The sidebar measures
available viewport height with diagnostics present, and wraps on narrow screens.
Detail/create routes keep full-width layouts. The repository navigation opens
personal author, assignment, and review request filters for that repository.

Count/loading rows and the optional diagnostic header retain their height during
refresh so a completed request cannot move an open menu under a pressed pointer.
Before a measurement exists, the diagnostic header shows a dash and explains
that no request timing has completed; normal pages have no diagnostic header.

The Milestone dropdown on issue and PR lists searches the complete native
milestone catalog and switches between open/closed milestones. Its choice
endpoint accepts the current `query`, a bounded `search` substring and optional
`state=open|closed`. It returns at most 20 choices, an explicit truncation flag,
and native query destinations/selection for each choice, no milestone and
clearing the global facet.

Exact title matches sort first. Refine the search to
reach additional matches; filtering never uses only a browser-loaded page.
Both search metadata endpoints recheck durable repository membership after the
awaited native read, so a stale materialized grant cannot expose revoked choices.

Choosing a milestone replaces global milestone conjunctions while retaining
other filters and boolean groups. Milestone predicates inside OR remain intact;
the chosen facet adds a global conjunction. The UI preserves sort/direction and
`powerbar=1`, resets pagination, and disables destinations that exceed query
bounds rather than truncating other filters. Keyboard selection, Escape/focus
return, empty/loading, request failure and retry are supported.

Assignments contain at most 10 distinct stable account UUIDs. Current repository
triage permission controls changes to label or assignee sets.

Stored assignments retain stable IDs and name snapshots after grant removal.
Public profiles provide current presentation without granting access. Label
renames appear immediately; deleted labels disappear without rewriting discussions.

## Find your work across repositories

Open **My work** in the global navigation. **Pull requests** and **Issues**
each offer **Created by me** and **Assigned to me**. **Review requests** includes
open pull requests requested from you or your current teams.

Created and assigned work can be filtered by Open, Closed, or All states. Closed pull
requests include both merged and unmerged work. Rows are newest first by
creation time, with repository-qualified links and a draft or lifecycle label.

`GET /api/personal-work` requires a browser account. It accepts
`kind=pull|issue`, `relation=authored|assigned|review_requested`,
`state=open|closed|all`, `limit` from 1 to 50, and `after` from the previous
result. The default is 30 open authored pull requests. Review requests require
`kind=pull` and `state=open`. The response contains `items` and nullable `next`.

Upgrade server peers and the embedded UI together to expose **My work**. Each
readable repository supplies bounded summaries from its existing discussion index.
The server merges those ordered pages with at most eight repository reads in
flight.

It rechecks the readable repositories and applicable team membership
before returning results. Continuations bind the account, filters, and this
access scope. A changed scope returns HTTP 409 and the browser offers **First
page**. Refresh the first page to see new work created ahead of a continuation.

## Search issues and pull requests across repositories

Open **Search issues and PRs** from My work or the user menu. Use the same
text, Boolean expressions, and discussion qualifiers as the repository lists.
For example, `is:open label:"bug" deployment` finds open work that matches
both the label and text. The repository scope accepts an owner namespace or
an exact `owner/repository`.

Search both types together or choose Issues or
Pull requests. Sort in either direction by creation time, last update, comment
count, or reaction count. The selected count is displayed beside each match.
The browser URL keeps the query and filters and opens each result by its type
and repository UUID.

`GET /api/discussion-search` requires a browser account, plus `q` or `scope`.
It accepts optional `kind=issue|pull`, `sort=created|updated|comments|reactions`
(default `created`), `direction=asc|desc` (default `desc`), `limit` from 1 to
50, and `after` from the previous response. It returns `items` and nullable
`next`.

Each item includes `sort_value`, the selected timestamp or count.
Crab merges bounded pages from each readable repository's discussion index.
The account, search parameters, and readable scope bind the cursor. Current
repository access is checked again before results are returned. A changed
scope returns HTTP 409.

For date and queue filters and comment or reaction sorts, an
index revision change also returns HTTP 409. Open **First page** to refresh
the results.
An unavailable repository index returns its normal preparation error so an
incomplete search can be retried.

## Understand pagination and storage

Issue, pull, comment, and review lists default to 30 items and accept 1 to 50. Indexed discussion lists return matching summaries and use the opaque cursor contract above. Comment/review lists scan at most 200 allocated numbers; a page can be empty and still return `next`. Label lists return the complete bounded catalog of at most 500 active labels.

Titles accept 1 to 256 characters. Markdown bodies accept 64 KiB. Collaboration requests use an 80 KiB body limit, eight concurrent application slots, and a 30-second handler deadline.

Serving data currently uses these roots:

| Root | Content |
| --- | --- |
| Directory Cell/LTX namespace | Stable qualified accounts, optional public profiles, enrollment submissions, explicit migration progress and command receipts |
| Repository Cell/LTX namespace | Issues, comments, labels, commit statuses, check runs, branch protections, lifecycle, Pulls/reviews, Releases/asset references, counters, publication intent, and permanent submission ledgers |
| `app/v1/issues` | Retired issue documents; serving ignores them and operators delete them at hard cutover |
| `app/v1/pulls` | Retired Pull documents; serving ignores them and operators delete them at hard cutover |
| `app/v1/labels` | Retired Label documents; serving ignores them and operators delete them at hard cutover |
| `app/v1/releases` | Retired Release documents and asset bodies; serving ignores them and operators delete them at hard cutover |
| `release-assets/v1/sha256` | New immutable content-addressed Release asset bodies referenced by Cell metadata |
| `app/v1/statuses` | Retired status documents; serving ignores them and operators delete them at hard cutover |
| `app/v1/check-runs` | Retired check-run documents; serving ignores them and operators delete them at hard cutover |
| `app/v1/settings` | Retired policy documents; serving ignores them and operators delete them at hard cutover |

There is no remaining collaboration JSON serving backend. Preserve the Cell/LTX
namespace and immutable asset bodies in backups. Restoring visible records
without counters, claims, request ledgers,
control and immutable roots loses numbering, ownership and retry guarantees.

Discussion deletion and broader activity and email delivery qualification
remain pending. The isolated RustFS process qualification
restores version-selected product roots, including release asset bodies.
Cross-provider export and restore on a production deployment remain pending.

## Inline review threads

Pull request Files changed views support durable inline review threads in
addition to the existing summary review. Members can anchor a comment to an
old or new line range, reply and edit their own messages, resolve or reopen a
conversation, and keep exact-commit conversations visible when a later push
makes them outdated.

New-side suggestions use the existing exact-head
`/contents` mutation, so applying one creates the normal Git commit and keeps
branch/blob conflicts authoritative.
