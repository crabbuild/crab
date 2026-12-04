# Team sign-in

Team deployments use a provider-neutral authorization-code client with Proof Key
for Code Exchange (PKCE) and the S256 challenge method. The default `oidc`
provider discovers metadata and signing keys; the `github` provider uses
GitHub's OAuth endpoints and performs the code exchange and user lookup on the
server. The browser only receives the Crab session cookie. Neither mode stores
passwords or uses email as the authorization identifier.

## Configure the identity provider

Register this redirect URI with the provider:

```text
https://git.example.com/auth/callback
```

Use the provider's exact issuer string, including its path and trailing-slash policy.

```toml
listen = "0.0.0.0:8788"
management_listen = "0.0.0.0:8789"

[cells]
data_dir = "/var/lib/crab/cells"
local_disk_limit_bytes = 34359738368
peer_advertise = "https://node-1.internal.example:8789"
failure_zone = "us-west-2a"
peer_tls_server_name = "node-1.internal.example"
peer_certificate = "/run/secrets/crab-peer/tls.crt"
peer_private_key = "/run/secrets/crab-peer/tls.key"
peer_ca = "/run/secrets/crab-peer/ca.crt"

[storage]
url = "s3://your-bucket/repositories"

[auth]
provider = "oidc"
issuer = "https://identity.example.com/realms/team"
client_id = "crab-browser"
public_url = "https://git.example.com"
client_secret_file = "/run/secrets/crab-oidc-client-secret"
state_key_file = "/run/secrets/crab-state-key"
```

Omit `client_secret_file` for a public PKCE client. A secret file can end with one newline; other whitespace remains part of the secret.

To use a GitHub OAuth App directly, set `provider = "github"`, use
`https://github.com` as the identity namespace, and keep the same callback URI:

```toml
[auth]
provider = "github"
issuer = "https://github.com"
client_id = "1234567890abcdef"
public_url = "https://git.example.com"
client_secret_file = "/run/secrets/crab-github-client-secret"
state_key_file = "/run/secrets/crab-state-key"
```

GitHub OAuth requires a confidential client secret. The default endpoints are
`https://github.com/login/oauth/authorize`,
`https://github.com/login/oauth/access_token`, and `https://api.github.com/`.
An optional `[auth.github]` table can override all three for a provider proxy or
a loopback test service; `api_url` must end with `/`. The server sends the
short-lived GitHub access token only to GitHub's `/user` endpoint, never stores
it, and uses the stable numeric GitHub user ID as the repository membership
subject. No GitHub repository scopes are requested.

Terminate Transport Layer Security (TLS) at a reverse proxy and forward the original canonical `Host` to the private loopback listener. Forwarded headers cannot replace the configured origin.

HTTP identity endpoints are allowed only when the issuer, public URL, and listener are loopback addresses. Production identity endpoints require HTTPS.

## Define repository membership

Each catalog member record binds the provider's stable subject (`sub` for OIDC,
the numeric user ID for GitHub) to a display name and explicit grant. Supply records through `--members-file` when creating
or adopting a repository. Use `--members-file -` to read the document from
standard input, including through `kubectl exec --stdin`:

```sh
kubectl --namespace crab exec --stdin deployment/crab-server -- \
  crab-server --config /etc/crab/http-server/server.toml \
  repository set-members --owner your-team --name your-project \
  --members-file - < /secure/crab-members.toml
```

| Access | Capabilities |
| --- | --- |
| `read` | Browse, fetch, download LFS, and participate in issues, pull requests, comments, and reviews |
| `triage` | Read actions plus closing/reopening discussions, assigning existing labels, assignees and milestones, and requesting reviews; no code writes or definition management |
| `moderate` | Triage actions plus editing issue content and creating and editing label and milestone definitions |
| `write` | Moderate actions plus Git writes, LFS upload, merge, releases, label deletion, statuses, checks, and scoped write-token issuance |
| `maintain` | Write actions plus editing repository descriptions and topics and configuring ordinary PR merge settings |
| `admin` | Maintain actions plus access management, protected settings, archival, and transfer |

Subjects can contain at most 512 characters. Names can contain at most 160 characters. Subjects and case-insensitive names must be unique within a repository.

When browser authentication is configured, the repository administration CLI requires at least
one `admin` member. It rejects an empty or read/write-only membership before
touching repository storage, preventing creation of a repository that no
authenticated operator can administer. Unauthenticated loopback deployments
may omit membership.

`repository set-members` replaces the complete membership array with one
conditional catalog update. A concurrent catalog mutation returns a conflict;
inspect `repository list`, reconcile the desired membership, and issue the
command again. Every healthy replica observes the change on its next
five-second catalog poll and swaps routing only after materialization succeeds.
Requests already holding the previous repository handle finish against that
snapshot.

Administrators can make the same full replacement in **Settings → Members**.
The browser loads membership only when that section opens, presents stable
subject, display name, and `read`/`triage`/`moderate`/`write`/`maintain`/`admin` access, and sends the session
CSRF token with a single revision-guarded replacement. Add, edit, and remove
are staged locally; removal requires an explicit confirmation. A conflict keeps
the unsaved draft and requires **Reload members** before another save; it never
replays a stale array. If an OIDC administrator removes their own admin grant,
the browser confirms the accepted update and returns to the repository root.

`GET /api/repos/{owner}/{repo}/members` returns:

```json
{
  "revision": 42,
  "members": [{"subject":"alice-id","name":"Alice","access":"admin"}]
}
```

`PUT` accepts the same array with `expected_revision` and returns the accepted
replacement with its next revision. It is limited to 256 KiB and rejects
unknown fields. Missing repositories and non-administrators both receive `404`
`repository_not_found`; a stale revision or catalog ETag race is `409`
`membership_changed`; invalid fields are `422` `invalid_membership`; removing
the final administrator is `422` `administrator_required`; unavailable catalog
or audit storage is `503` `membership_unavailable`. The server does not return
the competing array on a conflict. Browser requests inherit the canonical Origin
and CSRF checks used by every other unsafe repository API.

Each changed CLI or browser replacement writes a catalog v3 membership audit
event in the same commit. Only version 3 catalogs and canonical relative audit
references are accepted; there is no automatic catalog conversion.
The bounded pending outbox flushes to
`.crab/http-server/v1/audit/membership/` and is retried after interruption.
There is no browser audit-history API yet.

An authenticated account without membership sees an empty catalog. Unauthorized
and absent repositories both return HTTP 404 after authentication. Catalog
membership changes do not invalidate the user's shared session. Every authenticated
repository request resolves the current durable catalog grant before repository
access, independently of routing refresh. Global repository lists resolve grants
from one catalog snapshot; body-scoped Git-token issuance resolves its target
explicitly. Failed authority reads fail closed. Decoded route names select a
repository, but the admitted grant and Git token bind its immutable UUID. The
provider issuer must also match; display names and public handles grant nothing.
Git publication and LFS upload refresh grants at their existing late checkpoints.
These reads do not make catalog changes and repository publications one atomic
transaction: cross-authority fencing remains unfinished. Admission adds one
bounded catalog object read per authenticated repository request; handlers with
late permission checks perform additional reads. Repository listing reads the
catalog once and indexes grants by UUID. There is no permission cache that waits
for the routing refresh interval. Explicit local-operator mode bypasses these
member lookups.

## Assign a repository to an organization

Create or adopt the repository and bootstrap the owning organization. An
operator binds the existing repository through private management. Use
`repository list` for the catalog `version` and repository `id`, and use the
organization UUID returned by bootstrap.

```sh
crab-server --config server.toml repository set-organization \
  --owner team --name project --input-file access.json
```

```json
{
  "repository_id": "10000000-0000-4000-8000-000000000001",
  "expected_revision": 42,
  "organization": {
    "id": "10000000-0000-4000-8000-000000000002",
    "teams": [{"team":"10000000-0000-4000-8000-000000000003","access":"write"}]
  }
}
```

Use an empty `teams` array to bind ownership before granting access. The binding
preserves the repository UUID, path, and existing individual and signed-group
grants. Organization owners get repository Admin access. Team grants accept
Read, Triage, Moderate, Write, Maintain, or Admin for up to 100 distinct live
team UUIDs in the owning organization. Update all serving peers before
assigning Moderate or Maintain or editing repository descriptions and topics.
Earlier servers reject the new catalog fields and role values. The operator
can replace grants for the existing owner using the same command.
Transfer to another organization requires a separate operation.

Organization owners can open **Settings → Team access** on the bound repository
to find teams by name, add grants, change roles, and remove grants. **Save team
access** applies the draft. When another administrator saves first, reload the
grants and review the current list before retrying. Remove unavailable teams
from the draft before saving. Their grants cease contributing access when the
team is deleted.

The browser reads `GET /api/repos/{owner}/{name}/team-access` and replaces the
grant list with `PUT` and `{expected_revision, teams}`. Both responses include
`team_names` keyed by the current team UUIDs. The mutation requires the session
CSRF token and repository UUID header. A stale change returns 409. Grant changes
use the catalog audit outbox. Direct member and team changes share the same
revision. Organization owners control the team grant list. Team-derived Admin
authorizes repository settings and direct collaborator management. A downgrade
removes those permissions on the next
request unless another grant provides Admin. Forks inherit access from their
source. Authenticated catalog responses include `organization_id` for visible
organization-owned repositories.

Each protected request resolves current organization and team membership.
Effective access is the highest valid grant, subject to the Git token's ceiling.
Removal from a team revokes its contribution on the next request, including
requests with existing Git and LFS credentials. A separate individual, SSO
group, or team grant can still confer access. Publication retains its late
checks. Ordering a removal atomically with an in-flight publication remains a
separate cross-authority guarantee.

Upgrade all serving peers before binding repositories. Unbound catalog rows
retain their existing serialization. Old peers reject the new catalog field
and cannot run the organization authorization read.

## Inspect an organization member’s repository access

Open the organization’s **People** page and select **View repository access**
for a current member. Organization owners can see the member's highest
configured role from direct grants, active teams, and organization ownership.
Fork rows identify the source of the grants. The view shows separately when
sign-in and user Git credentials are blocked, and when the identity provider
manages the account. Where a signed SSO claim could add access,
the row shows the highest configured SSO role. Git credentials can have a
lower scope than the account's role.

`GET /api/organizations/{id}/members/{actor}/repository-access` returns
`{account, managed, items, next}`. Pass its opaque `next` as `after` to continue.
`limit` accepts 1–50 and defaults to 30. The continuation binds the requesting
owner, inspected member, catalog revision, current teams and account
suspension version. Reload from the first page after a change. The response
omits private provider identities and group names. Upgrade Organization Cell
peers together so every owner supports the new read.

## Find outside collaborators

Organization owners can open **People → Outside collaborators** to find
people who have direct repository grants and lack an active membership in
the organization. Search by name, public username, or repository name. Expand a person's
repository list to see the role granted on each repository. **Manage access**
opens that repository's access settings to change or remove the grant.
For collaborators with a public profile, **Invite to organization** opens
the standard invitation with the person selected.

Select one or more people and choose **Remove from all repositories** to
revoke their direct grants in one change. This covers grants inherited by
private forks and grants stored in deleted repository records. Independent
grants from the identity provider can still apply. The organization audit log
records the removal and the number of people, repositories, and grants affected.

`GET /api/organizations/{id}/outside-collaborators` returns a paginated
list of people, with an opaque key and direct repository count for each.
`GET /api/organizations/{id}/outside-collaborators/{key}/repositories`
lists that person's direct grants. The listings combine the catalog and
current Organization Cell membership and expose public profiles and directly
held roles on source repositories.
An `after` token is tied to the owner, organization, search, and current
catalog and organization revisions. Restart from the first page after a
grant or membership changes. Upgrade Organization Cell peers together to
enable the member checks for this view.

`POST /api/organizations/{id}/outside-collaborators/removal-preview` accepts
up to 50 opaque `collaborators` keys from the listing. Review the returned
impact and submit its signed `plan` to
`POST /api/organizations/{id}/outside-collaborators/removals`. The owner and
targets are checked under the organization policy lease shared by membership
changes and invitation acceptance. Request a fresh preview if membership or
the catalog changes. Resubmit the same plan after a lost reply to recover
the committed result. Upgrade serving replicas together before using bulk
removal so every replica can read its audit event.

From **People → Members**, organization owners can select members and choose
**Convert to outside collaborators**. Existing direct roles and the highest current team grant
on each source repository become direct access. Organization ownership, team
membership, and baseline access end. The organization must retain an owner.
Private forks follow their source repository grants.

`POST /api/organizations/{id}/members/conversion` accepts a `members` array
of up to 50 distinct `{actor, version}` entries and returns the count in
`converted` after completion. Crab validates the whole selection before
committing the retained grants and durable conversion record in one catalog
write. The Organization Cell removes the selected memberships in one
transaction. The catalog refresh worker can resume an interrupted batch.
Membership and team changes serialize with the grant snapshot.
Upgrade serving peers together before using conversion.

## Configure protected branches

A repository can define at most 100 exact branch rules:

```toml
protected_branches = [
  { branch = "main", required_approvals = 1, require_up_to_date = true, required_checks = ["ci/test"] },
]
```

Each rule accepts 0 to 20 approvals and up to 50 unique case-insensitive check contexts. Each context contains 1 to 100 characters.

Select **Require branches to be up to date before merging** with at least one
required check or GitHub Actions workflow. The head must contain the current
base commit, and the required checks must pass on that head. If the PR falls
behind, choose **Update branch** and run the checks on the new commit. Crab
checks this policy again with both refs leased at merge publication.
[GitHub strict required checks](https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/managing-rulesets/available-rules-for-rulesets#require-status-checks-to-pass-before-merging)

After a repository has a branch, native Git cannot create, update, or delete a protected name. The first branch can initialize an empty or tag-only repository. Fast-forward or two-parent pull-request merge is the supported protected-branch publication path.

## Understand session security

The sign-in callback verifies state, PKCE, nonce, signature, issuer, audience,
authorized party, expiry, issuance time, and an access-token hash when supplied.
It reloads provider keys after signature failure to handle rotation. Login flow
consumption uses object-store compare-and-swap, so a callback can land on any
replica and only one replay can exchange the code.

Identity requests reject redirects, time out after 10 seconds, and cap responses
at 1 MiB. Login transactions expire after 10 minutes. Each process admits eight
simultaneous callbacks. Sessions and Git-token records use the shared storage
root rather than pod memory.

Session cookies use `HttpOnly` and `SameSite=Lax`. HTTPS deployments also use `Secure` and the `__Host-` prefix. OIDC sessions expire at the earlier of ID-token expiry or eight hours; GitHub sessions expire after eight hours. The server does not retain refresh tokens or GitHub access tokens.

Concurrent session checks may share a batch whose durable reads begin after
every participant joins. Requests arriving after dispatch start fresh checks.
The bounded pending registry releases unfinished work when its last caller leaves.

Restarting or replacing a replica preserves sessions and current-format Git
tokens. Git-token format 2 requires the immutable repository UUID. Older tokens
are rejected and must be revoked/reissued; there is no name-only reader or
conversion. Upgrade all serving replicas together so an older replica cannot
continue accepting retired credentials. Browser sessions retain their existing
format. Revoking all Git tokens remains available even when an old token cannot
be decoded. Logout
requires the canonical `Origin` and the session's cross-site request forgery
(CSRF) token. It removes the durable session, invalidating subsequent browser
and Git-token authentication on every replica, but does not sign the account
out of the identity provider. Scope the one-day object-store lifecycle rules
to the short-lived paths in the [operations runbook](../deploy/operations.md#manage-membership-and-sessions).
The broader `.crab/http-server/v1/auth/` prefix also contains the persistent
SCIM user and group directory.
Logout Token replay records under `.crab/http-server/v1/logout-replays/` live
outside that lifecycle prefix. Retain them through their signed expiry and clean
them with an expiry-aware operator job. Identity-index markers and stored session
fields are mandatory; unindexed or older session records require sign-in again.

Register the provider's Back-Channel Logout URI as
`https://git.example.com/auth/backchannel-logout` with
`backchannel_logout_session_required=false`. The endpoint accepts a form-encoded
signed Logout Token, rediscovering provider metadata and keys so normal signing
key rotation needs no restart. It returns `200` after a valid first delivery or
safe replay and `400 {"error":"invalid_request"}` for malformed, invalid, or
conflicting tokens. It validates issuer, audience, expiry, issuance time, `jti`,
the back-channel event, and a non-empty `sub`; it rejects `nonce` and
`sid`-only tokens. The raw token is never logged or stored.

Valid delivery revokes every durable browser session and derived Git token for
the exact `(issuer, subject)` across replicas. Revocation visits only the hashed
identity-session index. Sessions without a matching marker are rejected and must
sign in again. Verify delivery by
checking that both a browser request and a Git credential fail on their next
request. Without a delivered Logout Token, arbitrary provider-side revocation
still does not invalidate an issued Crab session before expiry.

The back-channel endpoint is enabled only for `provider = "oidc"`. GitHub's
OAuth flow does not issue signed OIDC Logout Tokens, so a GitHub provider-side
revocation does not immediately terminate a Crab session; use Crab logout or
wait for the eight-hour session limit.

If GitHub sign-in must retain signed back-channel logout, configure GitHub in
an OIDC broker and point Crab at the broker with `provider = "oidc"`; the UI and
membership subjects then remain provider-neutral.

Private operators can also suspend or reactivate a subject for the configured
issuer using `accounts status`, `accounts suspend`, and `accounts reactivate`.
Verification reads the current account state alongside the durable session and
its marker. Sessions and derived Git tokens issued before a change in account
revision stay invalid after reactivation. See [the operations runbook](../deploy/operations.md#manage-membership-and-sessions).

`GET /api/session` returns the current account and CSRF token to the same-origin frontend. Anonymous repository APIs return HTTP 401. No cloud credential reaches the browser.

## Provision users with SCIM

Crab can require SCIM provisioning for the configured OIDC issuer. Upgrade
all serving replicas and verify that lifecycle rules preserve the SCIM directory
before enabling it. Mount the same operator-owned bearer token file on each
replica and configure it under `[auth]`. Kubernetes deployments can set
`secrets.scimTokenKey` in the [Helm chart](../deploy/helm/crab-server/README.md#enable-scim-provisioning).

```toml
scim_token_file = "/run/secrets/crab-scim-token"
```

Use a dedicated, randomly generated token of 32–512 visible ASCII characters.
Enter the HTTPS server URL ending in `/scim/v2` and the token in the identity
provider. Map SCIM `externalId` to the exact, case-sensitive `sub` the provider
signs for this OIDC application. `userName`, email, and display name are
profile fields. Obtain the mapping from the provider before enabling the
integration. Provision the operator or organization owner before their next
sign-in. Enabling this setting blocks sign-in and use of session-bound Git
tokens for unprovisioned identities. Restart the serving replicas to change
the token. Protect the token as a server-wide account lifecycle credential.

Crab supports User creation, retrieval, replacement, patch, deletion, and
paged discovery with `userName eq` and `externalId eq` filters. The
case-insensitive username is unique among current User resources.
Changes can send the last returned ETag in `If-Match`. Use
`PATCH active=false` to disable a user while keeping the resource visible to
the provider. `DELETE` hides the User and retains its identity binding so a
later create for the same subject can reuse its ID. The last profile remains
in operator-owned storage. The directory holds up to 4,096 subjects and
8 MiB, including deleted users.
Deployment operators should qualify their IdP’s attribute mappings and
operations before enrolling production users.

A successful deactivation applies to the next browser or user Git
authorization. Reactivation requires a fresh sign-in and a new Git token.
Independent operator holds remain in effect after SCIM reactivation.
Disabling the SCIM endpoint preserves previously recorded provider holds. A
transient failure can happen after the change is recorded. The next User
request reconciles any such change before answering. After an uncertain
create, look up the exact `externalId` before retrying. After an uncertain
update, read the User and use its current ETag. For the protocol contract see
[SCIM Protocol (RFC 7644)](https://www.rfc-editor.org/rfc/rfc7644.html).

The RustFS CI qualification runs two independent serving processes with a
shared storage root and a fixture OIDC issuer. It uses the same browser
session and stock Git token on both replicas, deactivates the user through
one replica, and verifies both replicas reject the existing credentials
immediately and after restarting one replica. Reactivation accepts fresh
credentials. The original credentials remain invalid, and the other
managed account retains access throughout.

## Sync an organization team from SCIM

Provision a group through the existing SCIM bearer credential. The
`/scim/v2/Groups` endpoint supports create, read, replace, patch, and delete.
List groups with `startIndex` and `count`, and filter by `displayName eq` or
`externalId eq`. Membership payloads use provisioned SCIM User IDs. Group
patch accepts roster replacement, additions, and removal by
`members[value eq "USER_ID"]`. The directory supports up to 4,096 groups
within 8 MiB, 1,000 users per group, and 32 teams linked to a group. Direct
user members are supported. [SCIM Group schema](https://www.rfc-editor.org/rfc/rfc7643.html#section-4.2)

In **Organization → Teams → Settings → Identity provider group**, an
organization owner can enter the SCIM Group ID and link it. Linking replaces
the team's direct roster with the group's users who already belong to the
organization. Synced users receive the team Member role and the team's
existing repository grants. Manual roster edits are disabled while a group
owns the team. Use **Clear roster and unlink** to remove the synced grants
and resume manual management.

A successful group update or deletion commits the roster changes on each
linked team before returning. The next repository access check uses the new
roster, including for previously issued user Git tokens. If an update is
interrupted, the next group request resumes the saved projection. Deleting a
group empties its synced rosters and retains the link until the organization
owner unlinks it. An organization invitation is still required for a new
member. After accepting an invitation, resync the group to grant team access.
Unlink managed teams before moving the deployment to a different OIDC issuer.
Live provider qualification and automatic organization invitations remain
open. [GitHub team sync](https://docs.github.com/en/enterprise-cloud@latest/admin/managing-iam/provisioning-user-accounts-with-scim/managing-team-memberships-with-identity-provider-groups)

## SSO and repository access

Browser login supports a generic OpenID Connect provider. Configure a dedicated
client with a tenant/realm-specific issuer, Crab's external root URL and
`https://YOUR_CRAB_HOST/auth/callback` as the exact redirect URI. For example:

```toml
[auth]
provider = "oidc"
issuer = "https://sso.example.test/realms/company"
client_id = "crab"
public_url = "https://crab.example.test/"
client_secret_file = "/run/secrets/crab/oidc-client-secret"
state_key_file = "/run/secrets/crab/state-key"
```

IdP configuration belongs to the deployment's server TOML, rather than a
repository settings page. Restart the server after changing it. For local
browser login, use the [Keycloak development fixture](../deploy/oidc/README.md),
which imports a public PKCE client, sample users and signed group claims.

Keep secrets outside the repository. The existing OIDC flow verifies the signing
key, issuer, audience/authorized party, expiry, nonce and PKCE exchange. Identity
is the provider's stable subject, qualified by the issuer; an email, display name
or group label never becomes a user identity.

In **Settings → Members**, keep explicit individual grants and add **SSO group
access** grants. Map the provider's group IDs or full paths to the signed ID
token's `groups` array. Matching is exact and case-sensitive. Individual and
group grants combine using the highest of Read, Triage, Write and Admin. These
repository grants do not confer organization ownership or team administration.
The administration UI remains unavailable to repository Git credentials.

Read permits browsing/cloning and normal member discussion participation. Triage
adds discussion metadata/state management; Write adds code publication and
writer review/merge actions; Admin adds repository settings and access management.
Existing branch protections and archive policy still restrict these actions.
A Git token is limited by both its requested scope and current repository access.

Crab requests `groups` only when discovery advertises that scope, and requests
its optional ID-token claim. Configure the provider to actually include the claim:

- **Keycloak:** add a Group Membership mapper to the client's effective scopes,
  name the claim `groups`, and enable **Add to ID token**. Use full group paths
  when names could collide. See the [provider administration guide](https://www.keycloak.org/docs/latest/server_admin/).
- **Okta:** configure the application's/custom authorization server's ID-token
  group claim and an appropriate group filter. See [Okta's group-claim guide](https://developer.okta.com/docs/guides/customize-tokens-groups-claim/).
- **Microsoft Entra ID:** use the specific tenant's v2 issuer and configure
  application-relevant group object IDs in the ID token. Entra omits the group
  list above its token limit; restrict emitted groups to those relevant to Crab.
  See [Microsoft's claim reference](https://learn.microsoft.com/en-us/entra/identity-platform/id-token-claims-reference).

Missing groups grant no group access. Malformed or oversized membership lists
fail sign-in; distributed or overage claims grant no group access, and Crab never follows their
supplied URLs. No automatic member, organization or native-team provisioning is
performed. Assignee/reviewer candidate lists still use the explicit individual
repository roster. The deployment currently has one configured identity issuer.

ACL edits apply at the next authorization check, including existing Git tokens.
IdP membership in an established session is a signed snapshot: sessions carrying
groups last at most **15 minutes**, bounded further by ID-token expiry. A new
login refreshes the groups; the existing subject-based back-channel logout can
revoke sessions and their Git tokens sooner. This does not claim instantaneous
IdP synchronization or atomic cancellation of already-admitted Cell mutations.
Keep at least one individual administrator; a group administrator cannot remove
the last one.

The revision-checked `PUT /api/repos/{owner}/{name}/members` replaces the complete
access list: `{expected_revision, members, groups}`. Each group is
`{group, access}`. Omitting `groups` is rejected, preventing an older client from
silently erasing new grants. The response includes current groups, `can_admin`
and `groups_supported`. Access changes and their audit outbox commit together.
The private `repository set-members` command deliberately preserves group grants.
