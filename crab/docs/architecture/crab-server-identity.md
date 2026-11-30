# Crab server authentication and authorization design

Status: design with staged implementation; runtime and provider qualification remain open.
Design date: 2026-11-29. Source baseline: `origin/crab-v2` at
`e72221ba78aaf07b940817321bcc16788fa73cac`.

This document defines one identity and authorization model for enterprise
self-hosting and CrabBuild-managed multi-tenant hosting. The
[implementation plan](crab-server-identity-plan.md) supplies dependencies,
execution packets and release gates. Existing behavior remains governed by the
[server reference](../../../crates/crab-server/REFERENCE.md) and
[native runtime contract](../../../crates/crab-server/CELLAR.md).
Later tenant policies and public administration routes below remain proposed.
The staged platform runtime is described in the
[operator preparation procedure](crab-server-identity-preparation.md#platform-connection-runtime-cutover-staged).
It has no completed compilation/runtime or live-provider qualification claim.

## 1. Outcomes and scope

An enterprise can deploy Crab with its own infrastructure and identity provider,
without depending on a CrabBuild-operated identity service. CrabBuild can run the
same product for independent customers, each controlling its SSO, provisioning,
credentials and membership without authority over another customer.

Required user journeys:

1. An operator deploys a private server, enrolls its first administrator and
   verifies Okta login, repository access and deprovisioning.
2. A user signs into managed Crab with GitHub, then completes a customer's Okta
   SSO before accessing that customer's protected resources.
3. A user belongs to two customers. One customer's SCIM deactivation removes
   only that customer's access, including access through existing credentials.
4. A customer provisions users and groups, maps groups to Crab teams, and sees
   durable synchronization status and audit events.
5. CI accesses selected repositories through a customer-controlled automation
   identity whose lifecycle is independent of a human browser session.

Initial scope: GitHub OAuth, generic OIDC with live Okta qualification, SCIM 2.0
Users/Groups, tenant policy, account linking, existing HTTP/Git/LFS/S3 credential
families, administration, explicit preparation and recovery. SAML enters through
an OIDC broker first. Direct SAML, LDAP/password authentication, Git SSH hosting,
custom roles, a general OAuth authorization server, billing and a marketplace
installation framework are outside this delivery track.

This application boundary does not replace cloud IAM. Direct object-store
credentials can bypass application authorization; operators must restrict bucket
access separately. The CLI's cloud-credential providers and protected-push
service are distinct from `crab-server` browser identity. Do not merge their
policies merely because they share the word auth.

## 2. Baseline, staged implementation and evidence

Fully qualified paths are repository-root-relative; `src/` shorthand refers to
`crates/crab-server/src/`. Read callers and sibling surfaces again when executing
a phase; the baseline is evidence, not a guarantee that a later branch retains
these contracts. The following table describes the original design baseline,
not the staged end state. Phase 1 replaces live resource ownership with canonical
account/local/service authority; Phase 2 replaces configured-provider dispatch
with tested native **platform-owned** connections. Neither source packet alone
establishes supported tenant SSO or deployment readiness.

| Surface | Baseline behavior and owner | Existing evidence |
| --- | --- | --- |
| Configuration | `crates/crab-server/src/config/mod.rs`: one optional `OidcConfig`, one issuer/client and either OIDC or GitHub; production URL/listener validation | `src/config/tests.rs`, `src/cli/tests.rs` under the server crate |
| Login | `crates/crab-server/src/auth/http/mod.rs`: authorization code, PKCE, browser-bound state, OIDC verification and GitHub user lookup | `src/auth/http/tests.rs`: replay, invalid claims, CSRF, rotated keys and GitHub stable subject |
| Sessions | `crates/crab-server/src/auth/state.rs`: durable session, identity marker and account revision; no positive permission cache | `src/auth/tests/mod.rs`, `src/auth/tests/session_reads.rs`: replicas, cancellation, revocation and races |
| Account identity | `crates/crab-server/src/cells/directory/accounts/`: random actor UUID bound to one issuer/subject; optional public profile | Directory account and profile tests |
| Resource grants | `crates/crab-server/src/app.rs`, `src/auth/principal/` and `src/repository/access.rs`: fresh catalog and Organization grants, role union, token ceiling, UUID scope | `src/api/members/tests/authorization.rs`, `src/auth/principal/tests.rs` |
| Provisioning | `crates/crab-server/src/auth/scim/`: one bearer credential, issuer-scoped Users/Groups, durable pending reconciliation; Users require `externalId` equal to login subject | `src/auth/scim/tests.rs`, `src/auth/scim/groups/store_tests.rs` |
| Team sync | `crates/crab-server/src/cells/organization/teams/sync.rs`: generation/revision-fenced roster replacement for existing organization members | SCIM group and organization team tests |
| Credentials | `crates/crab-server/src/auth/`: session-derived Git, PAT, S3, deploy and organization automation credentials | Git-token, deploy-token, GitHub and S3 owner tests |
| Transport | `crates/crab-server/src/server/http/`: common boundary; GitHub API delegates to native routes. `src/s3/mod.rs` calls current membership separately | HTTP, GitHub, Git/LFS and S3 suites |
| Operations | Private mTLS management; mounted secrets; `team-preflight` checks Directory/private readiness/storage | `src/peer/tls/`, `src/cli/mod.rs`, deployment qualifications |

Repository roles are Read, Triage, Moderate, Write, Maintain and Admin.
Organization Owner and team Maintainer are different authority families.
At the design baseline, direct catalog members stored a bare subject, with the
global issuer supplied by request policy. Roster and reviewer paths also assumed
that issuer.
Changing only the provider configuration cannot support multiple issuers safely.
The implemented replacement keeps `[auth]` as canonical application origin, persistent
key/SCIM references and exact original-client migration metadata. Native drafts
select no runtime authority until an actual purpose-bound provider test and
revision-bound activation. Connections use distinct UUID callback paths; sessions
and human Git/PAT/S3 credentials pin current connection and binding authority.
Equal issuer/subject or email never links accounts. Independent platform logins
cannot consume the retained original SCIM/group namespace. Tenant-owned runtime
activation, tenant SSO approvals, scoped provisioning and worker source reapproval
remain later-phase work.

OIDC sessions last no longer than ID-token expiry or eight hours; sessions
carrying groups have a fifteen-minute ceiling. GitHub sessions last up to eight
hours. Provider refresh tokens are not retained. Back-channel logout revokes
matching browser sessions and their derived Git tokens; PAT/S3 lifecycle checks
are separate. Original-client SCIM revision changes retire credentials carrying that source;
UUID-global operator suspension remains independent.

SCIM currently bounds each User/Group directory to 4,096 resources and 8 MiB;
groups hold up to 1,000 direct users. Group sync does not enroll organization
members. The shared catalog is also bounded: 10,000 live/deleted repositories
and 8 MiB. These are current implementation limits, not managed-service scale
targets. Existing protocol fixtures and recorded RustFS runs do not establish
live Okta compatibility or atomic cancellation of in-flight publication.

## 3. Decisions and boundaries

### 3.1 Tenant ownership

Introduce a first-class Tenant as the customer security-policy boundary. A tenant
may own several organizations; an organization belongs to exactly one tenant.
Self-hosting bootstraps one tenant by default and uses the same records and
checks. Do not make deployment mode select a second authorization algorithm.

```mermaid
flowchart LR
    GitHub[GitHub OAuth] --> Verify[Connection verification]
    Okta[Okta OIDC] --> Verify
    SAML[SAML IdP] --> Broker[OIDC broker]
    Broker --> Verify
    Verify --> Account[Directory account]
    Account --> Evidence[Session and tenant SSO evidence]
    Evidence --> Decision[Current authorization]
    Tenant[Tenant eligibility and policy] --> Decision
    Grants[Organization and catalog grants] --> Decision
    Decision --> Effects[Native API, Git, LFS and S3 effects]
```

Repository authority remains bound to immutable repository UUID and ownership
epoch. The catalog binds an organization-owned repository to its organization;
the organization's immutable tenant binding determines customer policy. Personal
repositories retain an explicit account owner and platform policy. A URL owner,
bucket name, storage prefix, Host header or caller-supplied tenant ID is never
ownership proof. Forks and transfers resolve each participating authority.

Moving an organization between tenants is excluded initially. Repository moves
between tenants require destination acceptance, policy revalidation, credential
invalidation and audit; do not preserve source-customer grant authority by
default. Unsupported moves fail before effects.

### 3.2 Preserve existing owners

| Owner | Target responsibility |
| --- | --- |
| Directory Cell | Stable accounts, external-identity bindings, public profiles and narrow discovery indexes |
| Proposed Tenant Cell | Customer administrators, connection metadata, tenant account eligibility, SSO/credential policy, revocation revisions and security audit |
| Organization Cell | Organization membership, invitations, teams and managed roster projection |
| Catalog | Repository identity, ownership, direct/team/group grants and audited conditional publication |
| `auth/` | Protocol verification, durable browser/credential lifecycle and verified authentication evidence |
| `app::membership` and native domain owners | Tenant eligibility plus current resource/action authorization, including late checks |
| Cellar | Native routing, transactions, leases, replay and durability; no enterprise policy |

The Tenant Cell earns its boundary by atomically updating security policy,
membership revocation and their audit. It must not duplicate repository grants.
Cross-owner effects use durable intents and reconciliation, not an assumed
cross-Cell transaction. Implement inside `crab-server`; extract a shared crate
only when a second production consumer needs the same contract.

### 3.3 Administrative authority

Tenant administrators manage customer connections, enrollment, security policy
and tenant audit. Organization owners continue managing their organizations.
Repository Admin does not imply tenant administration. A tenant administrator
does not automatically receive repository content access; any ownership or
content grant is explicit and audited.

Platform operators manage infrastructure and platform holds through private
management. Customer administrators never receive peer certificates or private
management access. Support access requires a time-bounded, attributed grant;
there is no public global-superuser credential or silent impersonation.

## 4. Account and connection contracts

These are conceptual records, not a frozen SQL or wire schema.

| Record | Minimum facts and invariants |
| --- | --- |
| Tenant | Customer UUID, lifecycle/revision, administrator accounts and immutable organization bindings; disabling it denies its protected human and service operations |
| Account | Stable actor UUID and platform lifecycle revision; existing UUIDs and authorship survive cutover |
| Connection | UUID, owning tenant or platform, protocol, exact issuer/endpoints/client, secret reference, configuration revision, enabled state and qualification status |
| External identity | Connection UUID, exact issuer/subject, linked account UUID, binding revision and provenance; unique within its connection |
| Tenant account | Tenant/account UUIDs, active/blocked/pending status, membership incarnation, provisioning source and local hold |
| Tenant policy | Revision, allowed connections, enrollment rule, SSO/assurance requirements, credential restrictions and explicit exceptions |
| Browser session | Account, authenticating connection, platform/tenant trust scope, session revision and expiry; identity alone cannot widen its scope |
| SSO authorization | Account, tenant, browser session, connection and binding revisions, authentication time/assurance, expiry and revocation revision |
| Credential authorization | Credential ID/family, tenant/account or service identity, allowed resources/actions, expiry and relevant issuance revisions |

Platform GitHub sign-in is a platform-owned connection; an enterprise OIDC
connection is customer-owned. A customer cannot edit or impersonate another
connection. Multiple registrations at the same issuer remain distinguishable.
OIDC identity remains the verified issuer/subject pair; the connection adds
trust and enrollment context rather than weakening issuer validation.

For self-hosting, the deployment operator owns its GitHub registration too; no
shared CrabBuild OAuth client secret is distributed to customer installations.
Managed hosting uses a CrabBuild-owned GitHub registration and customer-owned
enterprise connections.

A tenant-controlled IdP is trusted to authenticate within that tenant. Even when
its identity is linked to an existing global account, it cannot independently
mint platform-wide account authority, manage that account's other identity links,
read personal private repositories or reuse another tenant's SSO evidence.
The authenticating connection's trust scope remains part of every principal.
Platform account actions require fresh proof from a platform-approved login.
In self-hosting, the private operator may designate its own enterprise OIDC
connection as the installation's account-login authority; this does not let
managed customers promote their connections into platform authority.

Account linking requires fresh authentication through an active,
platform-authorized OIDC binding already owned by the initiating account, plus
a successful flow through the identity being added. Require the signed OIDC
`auth_time` to be within five minutes; request reauthentication and validate the
returned evidence. The same initiating browser session, account and captured
revocation revisions must remain valid through both flows and commit. This
proof authorizes only the link action; it does not upgrade the session's trust
scope or establish MFA. A fresh GitHub OAuth round trip proves possession of
the target GitHub identity, but supplies neither authentication time nor MFA
assurance. GitHub-only accounts use audited operator recovery until an approved
OIDC binding exists. Tenant-managed identities additionally obey tenant
enrollment policy. A SCIM-created reservation may wait for verified
binding; it cannot claim an existing account by email. Automatic email-based
merging, reassignment of an existing binding and public account merge are
excluded. Unlinking cannot remove the last usable login method or bypass a
managed-identity hold. Recovery uses an explicit audited operator workflow.

Public profile edits remain account-owned. SCIM display names and email addresses
are tenant directory attributes; one customer cannot rewrite a person's global
profile. OIDC pairwise subjects may change across client/sector migrations, so
provider changes require explicit identity mapping, not a guessed alias.

## 5. Authentication and tenant SSO

### 5.1 Login flow

1. Resolve an approved connection from a tenant's published login entry or the
   platform sign-in page. Domain routing is a discovery hint only.
2. Store a one-use flow bound to browser state, connection/configuration revision,
   issuer, client, redirect URI, intended tenant, nonce, PKCE and safe return path.
3. Redirect to the configured provider. Callback dispatch comes from that stored
   flow, never from an untrusted callback provider selector.
4. Verify the code exchange and identity, then resolve the external identity and
   account. Reject disabled/replaced connections and stale binding revisions.
   A tenant SSO callback must match the initiating session's account; another
   account cannot silently replace it or inherit its pending action.
5. Apply enrollment and tenant eligibility. Issue an opaque Crab session and,
   when satisfied, a separate tenant SSO authorization.
6. Return to the original resource. Its normal authorization runs again; login
   success alone grants no repository access.

Keep canonical-origin, secure-cookie, CSRF, response-size, timeout and redirect
constraints. Multi-provider flows also need OAuth mix-up defenses: issuer
identification in the authorization response where supported, or distinct
registered callbacks with verification. State binding alone is insufficient.
See [OAuth Security BCP](https://www.rfc-editor.org/rfc/rfc9700.html#section-4.4).

### 5.2 Protocol adapters

| Adapter | Contract |
| --- | --- |
| GitHub OAuth | Code + PKCE, confidential client, exact approved endpoints, `/user` lookup on every login, stable numeric ID; no repository scope for sign-in |
| Generic OIDC | Exact discovery issuer, signature/JWKS, audience, authorized party, nonce, token time and PKCE checks; bounded configured claims |
| Brokered OIDC | Same OIDC checks plus a trusted signed upstream-connection/organization assertion mapped to an approved tenant connection |

GitHub login does not prove GitHub organization membership, GitHub enterprise
SSO, or access to a Crab tenant. GitHub App installations for Actions/imports
remain separate from user sign-in. Qualify GitHub Enterprise Server endpoints
and versions separately from github.com.

For Okta, use an assigned OIDC web application and its exact authorization-server
issuer. An org authorization server can serve OIDC sign-in; do not require a
custom authorization server merely to authenticate users. Crab issues its own
application credentials rather than accepting arbitrary Okta access tokens as
API authority. If signed group grants are used, configure the intended ID-token
claim and test its actual contents. See
[Okta authorization servers](https://developer.okta.com/docs/concepts/auth-servers/)
and [group claims](https://developer.okta.com/docs/guides/customize-tokens-groups-claim/main/).

SAML-only and LDAP-backed enterprises can federate through a customer-operated
OIDC broker. Keycloak is one candidate with GitHub/OIDC/SAML brokering; choosing
it does not qualify Crab's integration. A shared broker issuer must provide
verifiable tenant/upstream provenance. An arbitrary broker login must not satisfy
another customer's SSO. See
[Keycloak brokering](https://www.keycloak.org/docs/latest/server_admin/index.html#_identity_broker).

### 5.3 Sessions and authentication assurance

A session identifies an account within its authentication trust scope. Tenant
SSO authorization records which approved connection authenticated it, when,
under which binding/policy revisions and with what validated assurance. Browser
evidence is bound to the initiating session, not merely looked up by account UUID.
A newly forged/compromised tenant session cannot inherit another session's
authorizations. Browser workspace selection is not evidence.

A platform-authenticated browser can hold independent authorizations for several
tenants. Completing a tenant SSO step adds evidence without replacing its base
platform authentication. Direct tenant login creates tenant-scoped authority;
accessing platform account actions requires a separate platform login. Rotate
session identifiers on authentication changes and explicitly transfer only
evidence whose initiating-session and proof bindings remain valid.

Retain opaque, server-managed sessions. Do not introduce stateless role-bearing
JWTs that survive membership revocation. Interactive reauthentication refreshes
tenant SSO evidence; persistent provider refresh tokens are deferred. Use the
current lifetime ceilings as the initial maximums, with tenant policy permitted
to shorten them. Define inactivity handling explicitly before offering it.

MFA/step-up relies on configured, validated provider assurance and authentication
time, not a UI checkbox, token issuance time or an unverified `amr` string. Request
the required assurance/freshness and verify the returned evidence. Missing or
insufficient evidence denies the protected action. Freeze Okta claim semantics
in qualification. See [OIDC Core](https://openid.net/specs/openid-connect-core-1_0.html).

Local logout ends the Crab session and derived credentials. Provider logout,
tenant SSO revocation, account suspension and credential revocation remain
distinct operations. Back-channel logout is connection-qualified; revoking one
tenant's evidence must not terminate unrelated tenant access. Providers without
qualified logout delivery rely on explicit revocation or bounded expiry.

## 6. Canonical authorization

For each protected operation, gather and normalize:

- Verified actor, credential family and explicit resource/action ceiling.
- Authenticating connection's trust scope, including platform account actions.
- Platform account state and target resource's authoritative customer binding.
- Current tenant account eligibility and SSO/credential policy.
- Current direct, team, organization and connection-qualified group grants.
- Resource policy, archive status, ownership epoch and operation preconditions.

Permit only when every applicable restriction passes. Resource roles retain the
existing maximum-of-valid-grants calculation; credential scope and tenant policy
cap the result. A direct Admin grant cannot override tenant deactivation, required
SSO or a platform hold. Membership in a tenant is necessary where policy requires
it but does not itself grant access to every organization or repository.

Public repositories remain explicitly public under their governing policy.
Do not accidentally make anonymous public reads require SSO; private data and
authenticated participation use their own action policy. Outside collaborators
need tenant eligibility too, with a deliberate SSO exception or approved
connection. Tenant deactivation cannot be bypassed by returning as a collaborator.

| Surface | Required integration |
| --- | --- |
| Browser API | Tenant gate before domain effects; retain CSRF, immutable repository headers and late checks |
| Account/profile/identity APIs | Enforce platform-account authority separately from tenant-scoped sign-in; a linked account UUID alone grants no global account control |
| GitHub REST/GraphQL | Authenticate native credentials, dispatch through the same native policy; preserve compatibility behavior |
| Git HTTP and LFS | Tenant and token checks at admission and existing publication checkpoints; locks/upload/download use the same actor |
| Catalog-backed S3 | Run the same tenant/resource decision through the S3 owner; do not depend on browser middleware |
| Search, attachments, archives and notifications | Resolve each source's tenant and current grant; filter before disclosure, bind continuations to authorization revisions |
| Forks, transfers and cross-repository links | Check source and destination independently; no grant inheritance across a customer move |
| Auto-merge, import and queued work | Persist actor/resource intent, then reauthorize at execution/publication without requiring the scheduling session to remain alive |
| Private management | Platform authority; never expose tenant management through fleet credentials |

The separately hosted standalone S3 gateway has its own catalog and credentials;
it is not silently brought into the repository application's tenant model.
Document that deployment boundary rather than suggesting browser SSO secures it.

### 6.1 Credential policy

| Family | Target behavior |
| --- | --- |
| Browser session | Account identity plus separate tenant SSO authorizations; checked against current revisions |
| Session-derived Git token | Existing repository UUID/action ceiling and parent-session lifecycle, plus tenant policy |
| PAT | Current account grants plus explicit tenant authorization, expiration and permitted actions; no copied group claims |
| S3 key | Same tenant authorization rules as PAT, enforced through SigV4 admission and current membership |
| Deploy token | Read-only repository identity, expiry/revocation and tenant permission to issue/use |
| Organization automation | Independent service identity, current tenant/organization/repository grants and ownership epoch; no human ruleset bypass |

Native issuance should select a tenant and repository set when useful. Existing
GitHub-compatible scope strings remain transport vocabulary, not the internal
policy model. A personal token may have separately approved tenant authorizations;
revoking one removes only that customer's access. Issuing authority must be
interactive or explicitly delegated, and credentials cannot mint broader ones.
Tenant-scoped login can issue only tenant-scoped credentials when policy permits;
cross-tenant personal credentials require platform-account authentication plus
each applicable tenant approval. Existing approvals from other browser sessions
cannot be imported merely by authenticating the same account through a tenant IdP.

Tenant SSO authorization for a PAT/key is a durable approval with its own policy
expiry, not a requirement that the issuing browser cookie remain active. Store
tenant membership incarnation and credential-authorization revisions so disable,
removal or reactivation cannot revive an old approval. Services use explicit
grants instead of repeated human SSO. Workload-token exchange can follow later;
it is not a prerequisite for the existing automation-token path.

## 7. SCIM provisioning and team synchronization

### 7.1 Isolation and identity binding

Use a distinct SCIM credential per tenant/directory connection, with its scope
stored server-side. An endpoint identifies a connection, but a matching URL alone
confers no authority. Bind credential, connection and owning tenant on every
request. Rotation supports explicitly tracked overlapping credentials for a
bounded operator-selected transition; revoked credentials fail on every replica.
Store only verifiers and issuance metadata, never recoverable bearer secrets.

SCIM resource `id`, provisioning `externalId`, OIDC `sub`, username and email are
different fields. The current `externalId == sub` rule is a mapping assumption
that must be replaced with an explicit, qualified connection binding. Provisioning
may reserve a pending identity; only a verified immutable mapping can activate
its account link. Missing/ambiguous mappings remain pending with a diagnostic.
Never search for a matching email and grant access.

SCIM defines `externalId` within the provisioning client's domain; it does not
guarantee equality with an OIDC subject. See
[RFC 7643](https://www.rfc-editor.org/rfc/rfc7643.html#section-3.1).
Document and live-test the supported Okta mapping, including any application
attribute/subject configuration. Unsupported configurations fail visibly.

### 7.2 User lifecycle

1. Validate the connection credential, payload, identity mapping and resource
   revision. Commit the desired directory state and durable change intent.
2. Establish or update the tenant account. Enrollment is invitation-only unless
   the tenant explicitly enables managed assignment into selected organizations.
3. On deactivation, publish the tenant account revocation revision first. It
   suppresses all tenant grants and credential authorizations immediately for
   subsequent admissions, including direct collaborator grants.
4. Reconcile organization membership/managed teams and audit through idempotent,
   revision-fenced commands. Retain progress through crashes and lost replies.
5. Report success only under the defined acknowledgement contract. During
   incomplete reconciliation return a retryable SCIM error with durable status;
   reads/retries resume progress instead of reporting a fictitious rollback.

Reactivation creates fresh eligibility and requires new SSO/credential approval;
old approvals stay invalid. An existing multi-tenant PAT/key can receive a new
explicit approval after reauthentication without changing its other customers'
authorizations; reactivation alone never restores access. Preserve platform holds
and independent tenant-local holds. Deleting a SCIM User retires its binding without
erasing account attribution or access to unrelated customers. Recreating a
resource cannot inherit a removed membership incarnation's permissions.

Self-hosted last-admin safety differs from deprovisioning authority: do not ignore
a valid IdP deactivation to keep an administrator active. Detect lockout risk
before enforcement and retain a private audited recovery workflow.

### 7.3 Groups

Prefer SCIM-managed native teams for durable enterprise access, including PAT and
S3 clients. A link binds tenant, connection, group resource UUID, team UUID,
generation and source revision. Check the target organization's tenant before
linking. Direct roster edits remain disabled while a group owns the team.

Replacement/add/remove/delete operations are idempotent and fenced against older
group revisions and link generations. Managed enrollment must be explicit;
otherwise synchronization waits for accepted organization membership. A later
enrollment triggers pending group reconciliation automatically. Show unmapped,
pending and failed members to authorized administrators. Unlink clears managed
contributions; it does not preserve a hidden manual copy of the old roster.

Retain signed OIDC groups as a separate session-only grant source when customers
choose it. Qualify grants by connection, compare exact identifiers, bound payloads
and lifetime, and never promote arbitrary group claims to Tenant Administrator
or Organization Owner. Missing/overage groups provide no group-derived authority.

### 7.4 SCIM protocol boundary

Okta qualification must distinguish AIW custom integrations (User updates via
PUT) from OIN integrations (PUT plus PATCH for selected lifecycle operations).
Exercise `userName` filters, resource-ID recovery and both deactivation forms.
Okta stores the server's returned `id` in its app-user `externalId`; that is not
proof that an outbound SCIM `externalId` equals an OIDC subject. Okta suspension
does not emit a SCIM deprovisioning event. Crab's revocation guarantee begins
when it receives a supported lifecycle action; denying a later login alone does
not retire existing sessions. See the
[Okta SCIM reference](https://developer.okta.com/docs/api/openapi/okta-scim/guides/scim-20/).

Support Users/Groups CRUD and the qualified PATCH/filter/paging subset, discovery
schemas, resource ETags and useful SCIM errors. Discovery advertises only
implemented features. Reject unsupported filters instead of returning an
unfiltered directory. Credentials cannot list another connection's resources.
Do not implement password handling simply because a provisioning payload contains
an ignored password attribute. Match Okta's actual request/response behavior in
provider qualification: [Okta SCIM reference](https://developer.okta.com/docs/api/openapi/okta-scim/guides/scim-20/).

## 8. Persistence, configuration and deployment

### 8.1 Durable state

Use native Tenant records for transactional policy/lifecycle/audit and retain
the Directory as account/identity owner. Decide the SCIM directory's physical
placement during Phase 0 from measured contention and cardinality. Partition by
tenant/connection from the start; do not grow a deployment-global JSON array or
introduce two permanent authoritative directories.

Identity indexes are discovery candidates, not permission caches. Permission
decisions read current durable authority; storage/owner failures deny protected
operations. Pending work is durable, bounded and reconciled by an owned worker
with startup/retry recovery, not solely by future provider traffic.

Long-lived state and secrets must survive full-root restore. Temporary-flow
lifecycle rules must never delete SCIM resources, credential authorizations,
tenant policy or audit. Define key IDs and separate secret purposes so rotation
does not unexpectedly invalidate unrelated encrypted integration state. Retired
keys remain only for named encrypted-data lifetimes and explicit re-encryption.

### 8.2 Self-hosted profile

The operator initializes one tenant, its first administrator, canonical origin,
OIDC/GitHub connection and mounted secrets through private management. The
first managed administrator is provisioned/mapped before requiring SCIM.
Subsequent administration may use the tenant UI under the same native owner.
No automatic public first-user-admin claim is allowed.

Keep configuration narrow: infrastructure, origin and secret references belong
in server TOML/mounts; customer security policy has one durable owner. An
operator apply command validates and writes those same records with expected
revisions. It is not a second TOML-versus-UI precedence system. Freeze exact
configuration keys in implementation after removing the single-provider shape.

Preflight verifies configuration, prepared schemas, origin/callback, provider
reachability, secret availability and an administrator recovery path. Then a
real login/access/deactivation smoke qualifies the deployment; existing
`team-preflight` alone checks no such end-to-end identity journey.
Local unauthenticated operator mode remains isolated development only; it can
never be a fallback for a deployed tenant when IdP/configuration/state fails.

### 8.3 Managed profile

Tenant creation and initial administrator assignment occur through the
authenticated managed control plane. Tenant administrators configure only their
connections. Changes use draft, test, activate, disable and replace operations
with expected revisions. Provider outage must affect that connection's new
logins, not startup/readiness for unrelated customers. Disabling a connection
invalidates its pending flows and tenant authorizations.

Use the canonical shared application origin initially. Custom domains require
separate ownership verification, exact callback/Host allowlists and cookie
isolation qualification; they are not a prerequisite for tenant isolation.
Do not trust forwarded Host or an email domain as a tenant selector with authority.

Default storage/fleet isolation is logical with scoped product authorization;
it does not prevent a compromised fleet operator from reading its storage.
Dedicated fleet/root/KMS arrangements can be offered only with separate restore
and isolation qualification. Auth design alone makes no residency or compliance
claim. Per-tenant admission, resource limits and reconciliation fairness must
prevent one customer's login/directory load from exhausting shared capacity.

## 9. Administration and API shape

The following are proposed resource families. Freeze request/response contracts,
permission rules and generated types before implementation.

| Family | Operations and boundary |
| --- | --- |
| Tenant connections | List redacted metadata, create draft, test, activate, rotate secret reference, disable; Tenant Administrator with recent assurance |
| Tenant security policy | Read effective policy and save at expected revision; preview lockout/credential impact before enabling required SSO |
| Account identity links | List own links, begin verified linking, unlink under recovery constraints; interactive account session |
| Tenant directory and sync | Inspect mapping/enrollment/reconciliation status, retry a durable change, manage team links; customer-scoped authority |
| Tenant credential approvals | Inspect/revoke approvals and service grants; users manage their own, administrators apply tenant restrictions |
| SCIM connection endpoint | Users/Groups/discovery authenticated only by the matching machine credential |
| Tenant security audit | Bounded filter/page/export under tenant authority; redact provider secrets and unrelated identity links |

Proposed route shapes:

| Route | Purpose |
| --- | --- |
| `GET /auth/connections/{connection}/login` and `GET /auth/connections/{connection}/callback` | Connection-bound login; callback also verifies stored flow/issuer binding |
| `/api/tenants/{tenant}/connections` | Redacted connection administration; `/{connection}/test` beneath this collection performs bounded draft testing |
| `/api/tenants/{tenant}/security` | Versioned effective security policy and enforcement changes |
| `/api/account/identities` | Current account's verified link/unlink workflows |
| `/api/tenants/{tenant}/directory` | Customer-scoped provisioning and reconciliation status |
| `/api/tenants/{tenant}/credential-authorizations` | Customer-scoped credential lifecycle administration |
| `/scim/v2/connections/{connection}/Users` | Machine-only User resources; Groups and discovery use the same connection root |

These names are not compatibility aliases for existing endpoints. Browser
administration requires an interactive session and CSRF. Sensitive connection,
linking and policy changes additionally require recent validated assurance;
PATs cannot use these routes to mint authority. Mutations bind expected revision
and submission identity, validate authority before replay, and recover an
ambiguous outcome through the same intent. Connection tests create no grants.

Browser sessions expose account and usable tenant authorization summaries, never
raw ID tokens, groups, secrets or private directory claims. Login pages show
only published connections. Protected pages can request SSO/step-up without
revealing absent private repositories. Preserve Git credential challenges and
S3 protocol error shapes. Audit detailed denial reasons server-side; public
responses retain existing resource-hiding behavior.

Use `src/api/contracts.rs` and the existing Serde/`ts-rs` generation owner for
shared UI contracts. Do not hand-edit generated declarations. UI actions retain
original account, tenant UUID, resource UUID, expected revision and submission
identity through uncertain writes; switching workspace never retargets a retry.

## 10. Revocation and failure semantics

The initial release guarantee is admission-based: after a deactivation or
revocation is durably acknowledged, new protected admissions on every replica
read that state and deny. Existing publication checkpoints also recheck. A
previously admitted mutation or open stream may complete; do not claim atomic
cancellation, zero post-revocation bytes or cross-Cell serializability.

Record revocation acknowledgement and every operation's admission/publication
timestamps in qualification. A stronger guarantee requires a fence validated at
each actual commit/publication owner, including stale-owner/lease-expiry cases.
A distributed lease or an epoch carried in a request alone is not proof. Offer
that guarantee only after a dedicated design and race qualification.

| Failure/attack | Required result |
| --- | --- |
| Provider down or discovery invalid | New flow fails closed for that connection; unrelated tenants remain usable |
| Same subject/group in two customers | No shared grants, provisioning changes or SSO evidence |
| Customer IdP impersonates its own linked user | Its tenant trust does not authorize global account controls, personal private data or another customer's resources/evidence |
| Stale/disabled connection callback | Reject; never exchange against a replacement configuration |
| Malicious customer issuer/JWKS URL | Reject internal, loopback, link-local, metadata-service and disallowed destinations at connection test and network use, including DNS rebinding/redirects |
| Trusted self-hosted private IdP | Operator-approved network policy scoped to that connection; never a public tenant-controlled bypass |
| Tenant authority unreadable | Fail protected admission closed; no cached-role fallback |
| SCIM crash/lost reply | Durable intent resumes; replay cannot apply an older state or duplicate grants |
| Removal followed by rejoin | New membership incarnation; retired SSO/token approvals remain unusable |
| Replayed logout or revoked SCIM credential | Logout replay controls and current machine-credential state prevent new effects |
| Restored old backup | Contain traffic; reconcile provider state, invalidate exposed/rolled-back credential epochs and prove revocation recovery before reopening |

Provider transport preserves current no-redirect, timeout and body-size limits.
JWKS caching is bounded by connection revision, issuer and supported rotation
policy. Refresh on unknown keys with concurrency/rate bounds; never accept an
unverified token because discovery is unavailable. Raw codes, provider tokens,
SCIM bearer credentials and callback queries do not enter logs or telemetry.

## 11. Audit, limits and operations

Commit security events with their authoritative changes or a durable outbox:
connection activation/disable/rotation, linking/recovery, policy enforcement,
SSO authorization/revocation, SCIM lifecycle, team mapping, credential approval
and service grants. Include tenant, actor/service, resource, action, revision,
outcome, request/submission ID and time. Record denied sensitive administration
without exposing secrets. Retention/export permissions are customer-scoped;
platform diagnostics remain separately authorized.

Measure authentication outcomes, provider latency, authority-read failure,
deprovision acknowledgement, projection backlog age, retry counts and admission
rejection. Avoid unbounded tenant/subject metric labels. Capacity qualification
freezes limits for tenant count, connections, users/groups, roster size, concurrent
login/SCIM requests and retained audit. A bounded directory rejection is visible,
never a partial membership success or silent truncation.

## 12. Preparation and rollout

First inventory release-tag-reachable configuration, data and API contracts.
Neither branch presence nor existing tests prove a shipped compatibility promise.
Use explicit preparation for persisted state that must be retained; disposable
unreleased state may require reinitialization. Delete obsolete runtime readers
after cutover; no automatic email merge, subject alias or dual grant authority.

Preparation must preserve account/repository/organization UUIDs, historical
authorship and provenance. Map bare catalog subjects using the exact old issuer
and account directory; register missing identities explicitly or report a
blocking diagnostic. Map signed groups to their old connection. Existing
historical issuer/subject attribution remains provenance, not a live grant.

Include historical authors who never enrolled a profile. Tagged pull creation
with no assignees could proceed without registering the author in Directory;
catalog and existing-account inventories alone cannot prove completeness.
Resolve/register those trusted source identities before freezing registration.
Keep service attribution separate: arbitrary recorded issuer/subject strings
must not create human accounts or acquire ownership. Convert author-based edit,
review and worker permissions as well as repository ACLs before enabling new
connections.

Inventory sessions, PATs, S3 keys, deploy tokens, automation identities, queued
jobs, roster/reviewer identities and ownership bindings. Explicitly reissue
credentials lacking enough tenant/identity evidence. Never silently widen a
credential during conversion. Preparation checkpoints are bounded, restartable,
versioned and auditable; live traffic does not install schema or run migration.

For affected deployments: back up complete authority and keys; drain writers;
prepare offline/private; validate identity/grant counts and representative access;
deploy a uniform fleet and UI; reauthenticate/reissue as required; then reopen.
Mixed-version access to new authority is denied unless separately proven. Rollback
after new-format writes requires a matching restore or qualified reverse
migration, not an old binary pointed at new state.

## 13. Alternatives and unresolved gates

Rejected as the core design: more provider enum variants without an account
boundary; broker-only authentication treated as customer authorization;
deployment-global SCIM credentials; email linking; roles copied into long-lived
JWTs; browser-only SSO enforcement; new shared auth crates without consumers;
and a mandatory CrabBuild cloud identity dependency for self-hosting.

Decisions requiring Phase 0 evidence before code:

- Final native Tenant/Directory operation contracts and SCIM storage placement.
- Exact Okta subject/provisioning mapping and supported assurance claims.
- Supported provider/topology matrix, capacity profile and credential lifetimes.
- Release-tag contract inventory and explicit state/credential cutover policy.
- Broker choice and provenance mapping for the first SAML qualification.

The tenant parent, account-based authority, separate SSO evidence, scoped SCIM
and admission-based revocation are the proposed design defaults. Changing one
requires updating this document and its acceptance cases before implementation.

## 14. Verification and primary references

No implementation or live-provider qualification is claimed by this document.
Existing tests were inspected during investigation; they were not rerun to
produce this design. The phased plan defines new proof and retained receipts.

- [GitHub OAuth flow](https://docs.github.com/en/apps/oauth-apps/building-oauth-apps/authorizing-oauth-apps).
- [OIDC Core](https://openid.net/specs/openid-connect-core-1_0.html) and
  [Back-Channel Logout](https://openid.net/specs/openid-connect-backchannel-1_0.html).
- [OAuth Security BCP](https://www.rfc-editor.org/rfc/rfc9700.html).
- [SCIM schema](https://www.rfc-editor.org/rfc/rfc7643.html) and
  [protocol](https://www.rfc-editor.org/rfc/rfc7644.html).
- [Okta authorization servers](https://developer.okta.com/docs/concepts/auth-servers/),
  [group claims](https://developer.okta.com/docs/guides/customize-tokens-groups-claim/main/)
  and [SCIM behavior](https://developer.okta.com/docs/api/openapi/okta-scim/guides/scim-20/).

Primary provider/protocol references were consulted on 2026-11-28. Record the
actual provider configuration and supported version with each release receipt;
documentation support is not a substitute for a live user journey.
