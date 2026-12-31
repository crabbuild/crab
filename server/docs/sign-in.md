# Team sign-in

Choose a provider, then [check sign-in](#check-the-configured-provider)
before granting [repository membership](#define-repository-membership).
Both providers use the authorization code flow with PKCE and S256.

```mermaid
sequenceDiagram
    participant B as Browser
    participant C as Crab Server
    participant P as Provider
    B->>C: Start sign-in
    C-->>B: Redirect with PKCE challenge
    B->>P: Authenticate
    P-->>B: Redirect with code
    B->>C: Open callback
    C->>P: Exchange code with verifier
    P-->>C: Provider response
    C-->>B: Set session cookie after verification
```

| Provider | How identity is verified |
| --- | --- |
| `oidc` (default) | Discover metadata and signing keys at login. |
| `github` | Exchange the code and look up the user on the server. |

Crab stores no passwords and never uses email as the authorization ID.
OIDC initialization makes no network calls during auth construction.
Concurrent logins share bounded initialization of redirect and capability
metadata. Cancellation or failure permits a later retry.

Startup and storage readiness are independent of provider availability. With
the same storage root and state key, a restart can retain valid durable sessions
and continue stored SCIM and audit work.

A new sign-in and a provider logout
token still require live, verified provider metadata and signing keys. The
browser offers registration only after verified metadata is available. A direct
registration request initializes it before checking support. Verify a normal
sign-in separately, including on first enrollment.

## Check the configured provider

After upgrading all replicas, open `/auth/qualify` in a browser and complete
the provider prompt. A successful callback returns JSON with the provider
name and `verified: true`. This exercises the configured OIDC or GitHub client,
redirect URI, code exchange and identity verification.

It consumes the one-time
login flow without enrolling an account or issuing or replacing a Crab session.
Start a fresh check after changing the client configuration. Starting a check
replaces any unfinished login in that browser.

This check does not test repository access, provider logout or user enrollment.
Complete a normal sign-in separately.

## Tenant SSO after primary sign-in

Tenant SSO requires an existing Crab sign-in. A trusted private operator can
link a tenant member to one secondary OIDC identity. Different accounts and
tenants may use different public OIDC clients. Configure each provider with the
same Crab callback URL, authorization code flow and S256 PKCE.

Do not use a
client that requires a secret. The original provider remains responsible for
the Crab account and its groups. The secondary identity only proves tenant
access. No email matching, account merging or secondary group import occurs.

Use `tenants set-sso --tenant UUID --input-file change.json` with the current
tenant revision. To provision a linked identity for an active member, supply
the exact verified issuer, provider subject and client ID.

```json
{
  "actor": "ADMIN_UUID",
  "expected_revision": 2,
  "operation": {
    "kind": "provision",
    "account": "MEMBER_UUID",
    "link": {
      "identity": {"issuer": "https://id.example.com", "subject": "EXACT_SUBJECT"},
      "client_id": "PUBLIC_CLIENT_ID"
    }
  },
  "reason": "Enroll member"
}
```

Use only trusted issuers. Each linked identity can belong to one account within
that tenant. To remove the link use the same operation with `link` set to null.
Review the private tenant audit after any uncertain write.

1. Upgrade all replicas. Sign in normally and open `/auth/tenants/UUID/sso`.
   A successful provider round trip returns the tenant UUID and expiry.
   Check each client before requiring SSO. The proof belongs to this Crab
   sign-in and lasts at most 15 minutes.
2. To require SSO for interactive access, use the same private command with
   the next revision and `"operation":{"kind":"require","enabled":true}`.
   A policy change invalidates previous proofs. Repeat the provider step.
3. Reconfigure or remove an incorrect link through private management.
   To recover from provider downtime, a trusted administrator can set
   `enabled` to false with a fresh revision and an audit reason.

Personal credentials use their own approval records. Service credentials use
tenant availability. A tenant proof cannot grant a repository permission.
Current coverage targets organization HTTP routes and repository membership.
Qualify downstream transports, background work and logout behavior before
requiring this policy in production.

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
a loopback test service; `api_url` must end with `/`.

The server sends the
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
are staged locally; removal requires an explicit confirmation.

A conflict keeps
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
or audit storage is `503` `membership_unavailable`.

The server does not return
the competing array on a conflict. Browser requests inherit the canonical Origin
and CSRF checks used by every other unsafe repository API.

Each changed CLI or browser replacement writes a catalog v3 membership audit
event in the same commit. Only version 3 catalogs and canonical relative audit
references are accepted; there is no automatic catalog conversion.

The bounded pending outbox seals each event in its Cellar shard. It retries
interrupted delivery and advances the audit heads after the event is durable.
There is no browser audit-history API yet.

An authenticated account without membership sees an empty catalog. Unauthorized
and absent repositories both return HTTP 404 after authentication. Catalog
membership changes do not invalidate the user's shared session. Every authenticated
repository request resolves the current durable catalog grant before repository
access, independently of routing refresh.

Global repository lists resolve grants
from one catalog snapshot; body-scoped Git-token issuance resolves its target
explicitly. Failed authority reads fail closed. Decoded route names select a
repository, but the admitted grant and Git token bind its immutable UUID. The
provider issuer must also match; display names and public handles grant nothing.

Git publication and LFS upload refresh grants at their existing late checkpoints.
These reads do not make catalog changes and repository publications one atomic
transaction. Admission checks the current Cellar catalog manifest before
reusing a snapshot. Handlers with late permission checks read it again.
Repository listing reads one snapshot and indexes grants by UUID. Explicit
local-operator mode bypasses these member lookups.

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
team UUIDs in the owning organization.

Update all serving peers before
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
use the catalog audit outbox.

Direct member and team changes share the same
revision. Organization owners control the team grant list. Team-derived Admin
authorizes repository settings and direct collaborator management. A downgrade
removes those permissions on the next
request unless another grant provides Admin. Forks inherit access from their
source. Authenticated catalog responses include `organization_id` for visible
organization-owned repositories.

Each protected request resolves current organization and team membership.
Effective access is the highest valid grant, subject to the Git token's ceiling.
Removal from a team revokes its contribution on the next request, including
requests with existing Git and LFS credentials.

A separate individual, SSO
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
Fork rows identify the source of the grants.

The view shows separately when
sign-in and user Git credentials are blocked, and when the identity provider
manages the account. Where a signed SSO claim could add access,
the row shows the highest configured SSO role. Git credentials can have a
lower scope than the account's role.

`GET /api/organizations/{id}/members/{actor}/repository-access` returns
`{account, managed, items, next}`. Pass its opaque `next` as `after` to continue.
`limit` accepts 1–50 and defaults to 30. The continuation binds the requesting
owner, inspected member, catalog revision, current teams and account
suspension version.

Reload from the first page after a change. The response
omits private provider identities and group names. Upgrade Organization Cell
peers together so every owner supports the new read.

## Find outside collaborators

Organization owners can open **People → Outside collaborators** to find
people who have direct repository grants and lack an active membership in
the organization. Search by name, public username, or repository name.

Expand a person's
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
changes and invitation acceptance.

Request a fresh preview if membership or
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
write.

The Organization Cell removes the selected memberships in one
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
required check or CI connection. The head must contain the current
base commit, and the required checks must pass on that head.

If the PR falls
behind, choose **Update branch** and run the checks on the new commit. Crab
checks this policy again with both refs leased at merge publication.
[GitHub strict required checks](https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/managing-rulesets/available-rules-for-rulesets#require-status-checks-to-pass-before-merging)

After a repository has a branch, native Git cannot create, update, or delete a protected name. The first branch can initialize an empty or tag-only repository. Fast-forward or two-parent pull-request merge is the supported protected-branch publication path.

## Understand session security

The sign-in callback verifies state, PKCE, nonce, signature, issuer, audience,
authorized party, expiry, issuance time, and an access-token hash when supplied.
It fetches fresh discovery metadata and signing keys on every callback, even
when login redirect metadata is initialized, so rotation needs no process restart.

Back-channel logout independently verifies fresh metadata/JWKS before any replay
or generation-fence effect. Neither path accepts stale signing keys. Login flow
consumption uses object-store compare-and-swap, so a callback can land on any
replica and only one replay can exchange the code.

Identity requests reject redirects, time out after 10 seconds, and cap responses
at 1 MiB. Login transactions expire after 10 minutes. Each process admits eight
simultaneous OIDC login/callback operations. Cold login metadata, including
waiting for another initializer, has a twenty-second total budget; failed or
cancelled work releases its admission. Sessions and Git-token records use the shared storage
root rather than pod memory.

Session cookies use `HttpOnly` and `SameSite=Lax`. HTTPS deployments also use `Secure` and the `__Host-` prefix. OIDC sessions expire at the earlier of ID-token expiry or eight hours; GitHub sessions expire after eight hours. The server does not retain refresh tokens or GitHub access tokens.

Concurrent session checks may share a batch whose durable reads begin after
every participant joins. Requests arriving after dispatch start fresh checks.
The bounded pending registry releases unfinished work when its last caller leaves.

Restarting against the same prepared root/configuration does not depend on the
IdP being reachable. Durable session/Git checks and SCIM offboarding continue
without provider requests; unavailable storage or mismatched authority still
denies credentials.

This is not offline new sign-in: new enrollment/callbacks
and unverified logout tokens require a live provider. Service/storage readiness
is separate from provider availability; verify a real sign-in before first
production enrollment or after changing provider configuration.

Registration capability is advertised only after verified login metadata is
initialized in this process; unknown means it is not currently offered. A direct
registration request performs initialization before checking the provider's
advertised create prompt. Session responses never perform provider discovery.

Restarting with the prepared root preserves valid sessions and Git tokens.
Serving expects static session format 2, identity marker format 2 and Git-token
format 3. Coordinate writer shutdown and use the explicit preparation below.
Log out with the canonical Origin and CSRF token.

Logout fences the browser
session and its derived Git credentials. Account credentials retain their own
revision and revocation policy. Retain session and Git-child audit sources
through exact acknowledgement and cleanup, following the
[operations runbook](../deploy/operations.md#manage-membership-and-sessions).

Register the provider's Back-Channel Logout URI as
`https://git.example.com/auth/backchannel-logout` with
`backchannel_logout_session_required=false`. The endpoint accepts a form-encoded
signed Logout Token, rediscovering provider metadata and keys so normal signing
key rotation needs no restart.

It returns `200` after a valid first delivery or
safe replay and `400 {"error":"invalid_request"}` for malformed, invalid, or
conflicting tokens. It validates issuer, audience, expiry, issuance time, `jti`,
the back-channel event, and a non-empty `sub`; it rejects `nonce` and
`sid`-only tokens. The raw token is never logged or stored.

Valid delivery revokes every durable browser session and derived Git token for
the exact `(issuer, subject)` across replicas. Revocation visits only the hashed
identity-session index. Sessions without a matching marker are rejected and must
sign in again.

Verify delivery by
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
Supply exactly one of `--subject SUBJECT` or `--account UUID`. UUID selection
requires an existing Directory entry for this issuer. Neither lookup creates an
account. Both selectors use the same revision checks and audit outbox.

Run `accounts members` on private management to inventory direct repository
subjects. Each page returns up to 100 unique subjects, the current issuer,
catalog revision, nullable account UUIDs and a nullable next offset. Check that
the issuer owns these subjects before running
`accounts members --expected-revision REV --prepare-for-issuer ISSUER`.

Repeat with `--offset NEXT` for each page, keeping the same revision. Restart
the inventory on conflict. Each prepared page preserves existing assignments,
registers missing qualified identities and checks reverse lookups. Retrying a
page is safe. Preparation does not sign in users or rewrite grants, history,
group membership or credentials.

Repository administrators can PUT a full replacement to
`/api/repos/{owner}/{name}/members` with `accounts` instead of `members`.
Each entry has `account` (Directory UUID), `name` and `access`. Include
`expected_revision`, `groups` and the usual repository and CSRF headers.
The server resolves UUIDs in the configured issuer before committing the
existing subject-based catalog format. Responses still use subjects.

Verification reads the current account state alongside the durable session and
its marker. Sessions and derived Git tokens issued before a change in account
revision stay invalid after reactivation. See [the operations runbook](../deploy/operations.md#manage-membership-and-sessions).

`GET /api/session` returns the current account, CSRF token and opaque `sign_in_id`
to the authenticated browser itself. Anonymous, local and credential-only
principals receive a null sign-in ID. Draft ownership remains account-bound. Anonymous repository APIs return HTTP 401. No cloud credential reaches the browser.

## Crab CLI browser approval

Configure browser sign-in, a canonical HTTPS public URL and a shared
`auth.state_key_file`. Prepare the account audit and credential authorities
as described below. All serving peers need the same keys and auth store.
Local mode does not offer device approval.

Run `crab auth login --hostname git.example.com --web` or use `--headless`
to open the link on a different device. At `/-/login/device`, sign in,
enter the code from your own terminal and check the account, server and
permissions. Choose **Approve sign-in** or **Deny**. Opening the page
or reviewing a code grants no access. Codes expire after ten minutes.

The public client `crab-cli` starts with `POST /login/device/code` and
polls `POST /login/oauth/access_token` every five seconds, increasing the
delay on `slow_down`. Neither endpoint authenticates with browser cookies.
Preview and decision require a browser session, matching Origin and CSRF
proof. Each peer admits up to 60 starts, 120 combined browser attempts
and 7,200 polls per minute. Expired records are reused on demand.

Only the terminal holding the device secret can claim an approved request.
The server rechecks the approving session and account revision before issuing
a one-day personal access token with `repo` and `read:org`. Settings lists
the token as **Crab CLI** followed by the request UUID.

After issuance,
browser logout and CLI logout leave the token valid until expiry or revocation.
If the final response is lost, inspect Settings for an outstanding request or
unused token and cancel or revoke it before restarting. Neither the browser
nor another poll can recover the secret.

## Exact PAT/S3 request recovery

`PersonalTokenCreateRequest` retains `name`, `scopes`, `expires_in_days` and adds
required `request_id` and `expected_sign_in_id`. `S3KeyCreateRequest` uses `scope`
(`read`/`write`) instead of `scopes`. Name trimming, default30-day lifetime and
normalized sorted PAT scopes bind the request digest. Altered canonical input
conflicts at the same opaque credential UUID. Existing PAT/S3 credential spelling
is unchanged; credential IDs and client request IDs are separate values.

Each family exposes `POST /api/FAMILY/requests/status` and `/requests/cancel`
with the exact original CreateRequest. They return
`{request_id,credential_id,state}` where state is `absent`, `pending`, `active`,
`revoked` or `cancelled`. Current browser/CSRF proof authenticates the caller; a
later sign-in of the same account may inspect/cancel the old body. It cannot
become its original issuer or retrieve a secret.

Only an absent first issuance
requires the frozen expected sign-in to equal the currently verified sign-in.
Creation returns `issued` with the ephemeral credential or `existing` with
non-secret request status. No route resumes Pending or reconstructs a lost secret.
Status POST validates material/index bindings and can permanently retire an
already-expired or account-fenced credential through the existing maintenance
CAS/outbox.

It returns the persisted outcome without waiting for sink delivery;
that old credential state does not invalidate the caller's current sign-in.
A missing/mismatched Active index membership is an integrity failure, not usable
Active status. Missing inventory is distinct from a complete `ready` inventory.

Read-only PAT inventory returns `{state:"ready",items,pending}`; S3 inventory
returns `{state:"ready",enabled,endpoint,region,keys,pending}` and remains readable
with the listener off. Pending summaries expose only the indexed credential ID,
name, scope, real admission time and expiry. Exact-ID DELETE lets a later sign-in
of the same account cancel or revoke a reservation after its request journal was
lost.

It never retrieves a secret or guarantees activation did not win first.
Status POST and bounded discovery also cancel irreversibly account-fenced or
expired Pending admissions. These never-issued terminals record the real denial
cause without inventing a browser actor or audit event; browser logout alone does
not retire them.

Permanent browser cancellation tombstones retain their exact
existing wire shape. Index/material cleanup may immediately release never-issued
terminals, while Active revocations still require exact event acknowledgements.
Listing itself makes no writes and cannot find a delayed request before index
admission; that request consumes no slot and cannot grant before reservation.

`GET/POST /internal/accounts/credentials` and private
`accounts credential-status` / `accounts prepare-credentials` own explicit
format2 conversion and readiness. The CID primary is sole lifecycle authority;
its immutable material is bounded8KiB, primary128KiB and index32KiB/50 IDs.
Issued and reserved future revoke deltas commit with source CASes, never after
the effect.

Only exact event-ID/digest/nonzero-sequence ACK permits removal.
Terminal primary/tombstones are permanent. Index generation and monotonic
revision fence recreation and empty-index ABA. Fresh requests check primary,
current index membership/generation and account revision. A replica checks the
material binding when it first sees a credential, then keeps the material for as
long as the primary names the same digest.
These fences do not cancel already-admitted work atomically.

## Private account security events

`POST /internal/security-audit` explicitly prepares the version1 Directory sink;
`GET` reports missing/ready and the highest recorded sequence. It does not change
the base Directory format or reconstruct earlier events.

`GET/POST /internal/accounts/security-audit` inspects/prepares AccountV3 plus
MarkerV2/static session2/Git token3, provider ReplayV2 and FlowV2.
Preparation is private, bounded and resumable after draining old writers. Only
preparation decodes the legacy shape; opaque legacy identities remain unbound
without an outbox until a future qualified CAS verifies the key and binds them.

The account CAS stores at most four compact deltas: one pending positive change
and reserved operator-suspension, managed-inactivity and identity-session fence
changes. The last uses a separate private session generation, preserving PAT/S3
account revision policy and AccountState equality.

Same-activity SCIM version advancement preserves the existing managed proof and
adds no lifecycle event. AccountState remains the credential authority projection;
audit metadata does not participate in equality or credential verification.
Operator attribution uses only the verified management client-certificate SHA256;
provisioning attribution refers to the event target's authenticated issuer.

The envelope's typed `source` is `account`, `identity_sessions`, `session`,
`personal_token`, `s3_key`, `flow`, `scim_user` or `deploy_token`.
Delta revisions belong respectively to account lifecycle, identity-session
generation, sign-in marker authority, individual credential authority, or Flow
claim transitions; each
is independent of the sink's recorded sequence.

JSON and CSV exports include this source. The sink permanently binds opaque event
UUID + canonical typed-body digest to a recorded sequence. Source removal requires exact UUID/digest acknowledgement in
an ETag CAS. Reply loss reuses the original sink sequence. Background reconciliation shares a 16-visit frame.

Account, Session and SCIM
receive up to three visits each, PAT, S3 and Flow up to two each, and one
Repository Cell receives one pending-event attempt. Failures advance the cursor.
Session markers and Git tokens share three visits. When the other sources
have finished, the worker can use remaining visits for Git tokens in the same
frame.

Both credential families share one preparation read per frame.
After a quiet single-frame sweep with at most two records, the next sweep
can list the immediate directories under the authentication prefix once
and skip absent directories. While the repository scan continues, intermediate
frames can share a fresh listing of up to 32 authentication objects.

Only complete listings supply metadata for new streams. An absent SCIM directory
avoids both issuer reads for that frame. Overflow or a failed shared listing
restores separate source scans for the remainder of the repository sweep. Authorization and provisioning still read their own authorities.

Background repository discovery can use a successful catalog refresh
once, within five seconds of starting that refresh. If an unused refresh
has expired, discovery waits up to 250 milliseconds for its replacement
before reading the catalog independently. This includes deleted
repositories. A newly created repository may first appear in the next sweep.
Manual discovery always reads the catalog when starting a repository scan.

The background worker waits one second between frames within a sweep. After
each full sweep with no acknowledgements or failures, it doubles the wait
before the next sweep, up to ten seconds. New events can wait through this
idle interval before discovery.

Delivery or failure restores the one-second
interval. Events remain in their source outboxes until acknowledged.
`POST /internal/accounts/security-audit/reconcile` attempts a bounded frame.
One frame does not certify that all events have been delivered.

`POST /internal/security-audit/export` accepts `{filter:{target:null|{issuer,subject}},
continuation:null|{filter,through,after}}`. Each continuation binds the exact filter
and captured upper sequence. A native page scans at most12 rows and512KiB; selective
filters may yield empty entries with an advancing continuation. CLI
`cells export-security-audit [--issuer ISSUER --subject SUBJECT] [--csv]` follows all
pages, streaming JSON or formula-protected CSV. Both routes remain private management;
organization owners receive no global-account audit access.

### Durable personal-token and S3-key preparation

After the account/session preparation below, stop old authentication writers,
back up the whole object root and external state key, then run
`accounts prepare-credentials` through private mTLS management. Inspect with
`accounts credential-status`.

The existing `auth.state_key_file` must be durable
and identical on every replica; preparation pins its derivation key. Key mismatch
blocks request-based credential operations rather than creating a new namespace.
Loopback browser sign-in without a state key remains available; durable PAT/S3
issuance requires the key and completed preparation.

Preparation preserves format1 credential IDs, PAT digests, S3 salts, scope,
expiry and account revision without historical issue events. Already expired or
account-fenced records retain an explicit denied baseline, with no invented
revoker/time/event. Ambiguous unindexed material or more than50 currently valid
legacy credentials stops with a private family/credential-ID diagnosis.

Review or revoke those exact legacy records explicitly; preparation never repairs a grant
from a missing index. Restart resumes admitted conversion. Rollback restores the
whole previous root, state key and binary together; serving has no legacy reader.

PAT/S3 issuance now requires a request UUID and original `expected_sign_in_id`.
Only the acknowledged first invocation can receive its in-memory secret.
Duplicates and exact status/cancel return non-secret state; a lost secret requires
explicit cancellation/revocation followed by a new request UUID. The account's
complete inventory has at most50 reserved credentials per family, enforced by one
CAS index.

Its read-only inventory separates issued credentials from indexed
Pending admissions, including their real request time, scope and expiry. A later
sign-in of the same account can cancel or revoke a listed credential by ID without
its lost request checkpoint. Activation can win that race, so this fences the
credential rather than promising it was never issued.

S3 inventory and negative
recovery remain available with its listener off; new S3 issuance remains disabled.
A missing index is reported as `missing`, not an empty complete list.
Permanent terminal request records fence delayed writes; they have no TTL.

Retain credential authorities/material/indexes until their exact audit ACK and
canonical cleanup permit release. Ordinary browser logout leaves already-issued
PAT/S3 credentials valid; account revision changes and explicit revoke deny them.
Status and discovery cancel Pending admissions only after actual credential expiry
or an irreversible account fence, without fabricated issue/revoke events or browser
attribution.

Such never-issued terminals may release reservations immediately;
Active revocations retain material/reservations until exact audit acknowledgement.
A Pending request not yet indexed consumes no inventory slot and cannot grant;
listing cannot cancel an unobserved delayed POST whose original request was lost.

### Account security audit preparation

Update all peers together and stop old authentication writers before this persistent-format upgrade. Remove
TTL rules for sessions, identity markers and Git children first; retain them until
exact audit acknowledgement and cleanup. Initialize/migrate
Directory, then run `cells prepare-security-audit` and
`accounts prepare-security-audit` through private mTLS management. The latter
converts legacy account objects in restartable eight-record frames, preserving
revision and independent operator/managed holds.

It creates no historical events
and cannot recover qualified identities from old hashed keys. Such records remain
unbound until a future qualified mutation binds the same object. Serving reads
accept only AccountV3, MarkerV2 and the new static session/Git formats; they do
not migrate legacy records.

New session/Git issuance and provider logout effects
require completed source preparation. The same command explicitly prepares sessions, Git
children, provider replay records and FlowV2 attempts in bounded resumable frames.
This upgrade retires outstanding legacy login attempts without historical events;
users start a fresh sign-in. Existing prepared sessions remain unchanged.

Remove bucket lifecycle expiry from `flows/` before enabling the new producer. Claimed
attempts discard their persisted nonce/verifier; terminal source/outbox records
remain until exact acknowledgement and canonical cleanup. No state key is added
to the existing loopback browser-login contract. Preparation
retains valid old parent/marker authority and does not reactivate orphan children.

Operator hold and managed lifecycle changes retain compact security events in the
same account CAS as the credential fence. Background reconciliation publishes them
to the explicitly prepared Directory sink. A negative change succeeds even during
an audit outage; a positive change waits while earlier events remain pending.

Private mutation replies distinguish committed `state` from `audit_delivery`.
Run `accounts security-audit-status`, `accounts reconcile-security-audit` (one
bounded frame), or `cells security-audit-status` to inspect preparation/delivery.
`cells export-security-audit` streams every page as JSON; `--csv` protects formula
cells, and paired `--issuer`/`--subject` flags filter an exact qualified target.

The export captures a recorded-sequence bound, so later outbox deliveries belong
to a subsequent export. The scope covers account changes, session activation/revocation, Git issuance and
batch fences, and identity-session fences from verified provider logout.

Git issuance records the exact repository UUID/access/close-issue scope, using
opaque credential/sign-in IDs. PAT/S3 issue and revoke events use their own
credential authority revisions. Admitted browser-bound login attempts record a
single known pre-admission rejection, with configured issuer, an opaque attempt ID
and fixed stage/outcome only.

Unknown/unbound/replayed callbacks have bounded
counter telemetry, never an invented claimed identity. Once session admission
begins, an interrupted result is not reported as rejection. Repository deploy-token
issue/revoke events commit with their native ledger and identify the repository
UUID and actual browser sign-in, without an account target.

Provider/process qualification of the
new credential formats is still required. For authenticated native/team/container
installs, run both commands before public ingress and run `team-preflight` to
verify sink/source readiness. Container entrypoint does not migrate authentication
state automatically; local-trust containers have no human credential preparation.

Deploy-token audit uses native ledger format2. Stop old writers and retain the
whole root before preparing each existing live or deleted Repository Cell:

```sh
crab-server --config server.toml cells deploy-audit-status --repository REPOSITORY_UUID
crab-server --config server.toml cells prepare-deploy-audit --repository REPOSITORY_UUID
```

Prepare the shared security-audit sink first. Conversion preserves token IDs,
digests, versions and expiry and creates no historical events. Ordinary serving
requires prepared state; a new Repository Cell initializes the empty format.

Issuance reserves one future revoke event/revision per grant within64 total
outbox-plus-grant slots and128KiB. Pending delivery can backpressure issuance;
revocation uses its reservation without waiting for the sink. Acknowledgement
removes only the exact event ID/digest after a nonzero native sequence reply.

The existing background/private reconciliation shares a16-visit frame:
Account, Session and SCIM each receive up to three visits; PAT, S3 and Flow each
receive up to two; one Repository Cell gets one pending-event attempt. Failures rotate too.

Repository delivery stays
active with authentication disabled and includes deleted/personal-fork tombstones;
restore-window expiry is not physical purge. Fleet sweep latency and capacity
remain unqualified. Focused RustFS process smoke passed. Fleet qualification remains open.
### SCIM desired User deletion audit

SCIM Snapshot format2 commits one deletion delta with the false-to-true desired
User tombstone, including an already-inactive User. Its qualified private target,
resource UUID and deleted resource version are attributed to provisioning; this
adds no account activity transition.

Stale If-Match and duplicate 404 behavior is
unchanged. Every undeleted User reserves a future deletion event and version, retaining
queued requirements and actor/proof checkpoint space until the admitted work
finishes; recreating the same resource UUID waits for the previous exact audit ACK.

Stop old provisioning writers and back up the whole root plus external keys,
then run `provisioning status` and `provisioning prepare` through private mTLS
management before enabling format-2 writers. `team-preflight` requires this issuer
readiness when `auth.scim_token_file` is configured; a fresh empty issuer is Ready
without creating source state.

Preparation alone reads format 1,
preserves captured work, consent, counters and evidence, and adds empty audit
slots without historical events. Unreservable source bytes or resource versions
require operator review; serving does not decode the old format.

Delivery is independent of projection settlement. Exact event-ID/digest/nonzero
sequence ACK clears only delivery metadata by Snapshot ETag CAS, without spending
provisioning or resource revisions. The ordinary Snapshot revision counter remains
finite; this change does not remove its existing exhaustion boundary. Focused RustFS process smoke passed. Coordinated provider acceptance remains open.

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
profile fields.

Obtain the mapping from the provider before enabling the
integration. Provision the operator or organization owner before their next
sign-in. Enabling this setting blocks sign-in and use of session-bound Git
tokens for unprovisioned identities. Restart the serving replicas to change
the token. Protect the token as a server-wide account lifecycle credential.

Crab supports User creation, retrieval, replacement, patch, deletion, and
paged discovery with `userName eq` and `externalId eq` filters. The
case-insensitive username is unique among current User resources.
Changes can send the last returned ETag in `If-Match`. Use
`PATCH active=false` to disable a user while keeping the resource visible to
the provider.

`DELETE` hides the User and retains its identity binding so a
later create for the same subject can reuse its ID. The last profile remains
in operator-owned storage. The directory holds up to 4,096 subjects and
8 MiB, including deleted users.
Deployment operators should qualify their IdP’s attribute mappings and
operations before enrolling production users.

A successful deactivation applies to the next browser or user Git
authorization. Reactivation requires a fresh sign-in and a new Git token.
Independent operator holds remain in effect after SCIM reactivation.
Disabling the SCIM endpoint preserves previously recorded provider holds. A
transient failure can happen after the change is recorded.

The persisted worker
continues captured work without another provider request. After an uncertain
create, look up the exact `externalId` before retrying. After an uncertain
update, read the User and use its current ETag. For the protocol contract see
[SCIM Protocol (RFC 7644)](https://www.rfc-editor.org/rfc/rfc7644.html).

The RustFS CI qualification runs two independent serving processes with a
shared storage root and a fixture OIDC issuer.

It uses the same browser
session and stock Git token on both replicas, deactivates the user through
one replica, and verifies both replicas reject the existing credentials
immediately and after restarting one replica. Reactivation accepts fresh
credentials. The original credentials remain invalid, and the other
managed account retains access throughout.

## Sync an organization team from SCIM

Provision a group through the existing SCIM bearer credential. The
`/scim/v2/Groups` endpoint supports create, read, replace, patch, and delete.
List groups with `startIndex` and `count`, and filter by `displayName eq` or
`externalId eq`. Membership payloads use provisioned SCIM User IDs.

Group patch accepts roster replacement, additions, and removal by
`members[value eq "USER_ID"]`. The directory supports up to 4,096 groups
within 8 MiB, 1,000 users per group, and 32 teams linked to a group. Direct
user members are supported. [SCIM Group schema](https://www.rfc-editor.org/rfc/rfc7643.html#section-4.2)

In **Organization → Teams → Settings → Identity provider group**, a current
organization owner chooses a SCIM Group ID and an explicit enrollment policy.
`existing_members` replaces the team's direct roster using current organization
members only.

`enroll_members` also admits eligible provider-managed users as
organization Members; it never grants Owner. Manual membership and removal holds
remain independent. Organizations and native teams are still created manually.
Manual roster edits are disabled while the group owns the team.

Link/unlink requests carry an immutable `request_id`, original team `version`,
and `change`. An unlink captures the exact current `generation`. The permanent
native request receipt binds the organization, actor and body; retries reuse the
original request even after current permissions or refs change.

A fresh consent
captures the owner's verified session account revision and native incarnation.
Generic errors retain uncertain input. Only an exact `applied` or `no_effect`
outcome completes that intent.

SCIM success acknowledges completion of the captured work, not merely a desired
Group ETag. Large or interrupted changes return pending/error until bounded
native frames and catalog Finish complete. A fair persisted worker resumes work
without another IdP request and continues even when the SCIM endpoint is disabled.

If the endpoint is disabled and both the directory and legacy groups are
absent, the worker waits ten seconds between probes. Configured endpoints,
stored work and read failures keep the one-second retry interval.
Deleting a group retires its exact linked generations; recreating a provider group
does not revive earlier consent.

Unlink managed teams before changing OIDC issuer.
Global user deactivation immediately fences credentials; managed-source retirement
can preserve membership supplied manually or by another source. Native Finalize
is the authority commit for membership removal.

### Membership source foundation

The native and catalog foundation now distinguishes manual membership, managed
generations, and explicit removal holds. It journals bounded projection frames,
recovers their exact native decisions, and attributes direct-grant/fork retirement
to the provisioning source.

Current explicit outside grants survive first enrollment;
manual members, owners and members with another source survive source retirement.
Human removal holds block automatic re-enrollment. Eligible managed re-enrollment
never restores archived prior-incarnation access.

Explicit owner enrollment, issuer preparation and durable continuation are
implemented in the current development path. The 72 affected native/HTTP checks
and isolated RustFS Auth/Catalog/issuer component check passed. UI typecheck,
8 unit tests, 9 focused browser tests and production build also passed.
Coordinated Kubernetes and external identity-provider outage qualification remain open.

Private source preparation is available through:

```sh
crab-server --config server.toml cells organization-membership-status \
  --organization ORGANIZATION_UUID --actor CURRENT_OWNER_ACTOR_UUID
crab-server --config server.toml cells prepare-organization-membership \
  --organization ORGANIZATION_UUID --actor CURRENT_OWNER_ACTOR_UUID
```

Prepare teams first and coordinate peers with all old writers stopped. The returned
`native` state describes backfill; `admitted` is true only after native Ready and
exact pending catalog recovery both finish. Existing frozen human departures and
accepted rejoin operations survive preparation.

Prepare the issuer separately with `crab-server --config server.toml provisioning
prepare`; `provisioning status` reports readiness and unresolved legacy review.
The private mTLS `/internal/provisioning` owner backs up exact old directory/group
bytes before conversion. Old peers must remain stopped throughout preparation.

Uncommitted legacy owner intents without an original incarnation remain explicit
review items; `provisioning seal` binds the exact group, organization, team,
generation and digest and records no execution. It never fabricates consent or
restores old grants. These commands alone do not qualify a release.
See [the native preparation contract](../CELLAR.md#membership-source-preparation).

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
token's `groups` array. Matching is exact and case-sensitive.

Individual and group grants combine using the highest of Read, Triage, Write and Admin. These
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
supplied URLs. Login group claims do not create organizations or teams. SCIM
enrollment requires separate owner consent. Assignee and reviewer candidates
continue to use the individual repository roster. A deployment has one issuer.

ACL edits apply at the next authorization check, including existing Git tokens.
IdP membership in an established session is a signed snapshot: sessions carrying
groups last at most **15 minutes**, bounded further by ID-token expiry.

A new login refreshes the groups; the existing subject-based back-channel logout can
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
