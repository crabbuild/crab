# Repository identity preparation

Status: implementation under qualification. This procedure describes the Phase 1
and connection cutover contracts; it does not establish enterprise support,
live GitHub/Okta qualification, scoped SCIM, or release-image qualification.
The new Tenant SSO proof path below is implemented source pending qualification.
Follow the [delivery evidence](crab-server-identity-progress.md) for executed proof
and the [identity plan](crab-server-identity-plan.md) for the remaining gates.

Preparation preserves existing accounts, original attribution, submission
reservations and historical Git outcomes. Public serving does not resolve
resource ownership from provider claims. A missing or conflicting owner keeps the
resource closed until an operator supplies verifiable original evidence.

## Operator boundary

Use the existing private management listener and its client certificate through
`crab-server --config server.toml identities`. No public browser role grants
private management access. Register the operator's existing Directory account
before supplying its UUID as audit attribution. An operator UUID in a request is
not an authorization credential.

Stop and drain original serving replicas and direct-storage publishers before
copying retained state. A closed HTTP gate cannot revoke cloud IAM permission or
cancel every already-admitted operation across Cells. Keep private recovery
available. Preserve a contained backup and the original registration metadata;
never put credentials or live configuration in preparation reports.

Resolve the original identity roster before the source-account fence. Opaque
reviewer/watch keys require their exact original identity hash preimage. Bind a
human to the already registered account under the exact original configured
client. Do not enroll a replacement account, match email addresses, or choose a
current organization for a historical service after a transfer. Previously bound
canonical UUIDs remain authoritative; a missing bound UUID requires Directory
recovery.

## Ordered cutover

First complete the existing catalog, Directory, account lifecycle and retained
import/worker preparation. Finish required feature-schema preparation before
copying its owner facts. Resource preparation adds a separate aggregate gate.

Read the current aggregate certificate and source with:

```sh
crab-server --config server.toml identities resources certificate
crab-server --config server.toml identities resources inventory --input-file page.json
```

The inventory query is `{"after":null}` for its first page. Follow the returned
exclusive repository UUID cursor. Pages contain at most eight live or restorable
deleted repository Cells. Pending, unpublished storage can also be inspected
through its UUID-specific private commands; it is not a public repository.

Restart an existing aggregate certificate before changing any certified child:

```sh
crab-server --config server.toml identities resources certify --input-file restart.json
```

The input has `expected_source`, `expected_revision`, registered operator `actor`,
`reason`, `writers_drained:true` and `action:"restart"`. Restart durably stores a
closed checkpoint before probing dependencies. It may use a newly registered
operator or a changed source; the superseded certificate is retained. Ordinary
advances use `action:"advance"` and the same source/operator/reason. Repeat an
uncertain request exactly, or read durable status before constructing another.

Prepare children in this order:

| Owner | Private commands under `identities resources` | Contract |
| --- | --- | --- |
| Resource actors | `actor-preparation`, `inspect-actors`, `prepare-actors`, `certify-actors` | Every source family and reverse owner relation must be covered. Copy the inspected address exactly; bind only reviewed existing authority. Opaque decisions remain reservations. |
| Watches and notices | `watch-preparation`, `inspect-watches`, `prepare-watches` | Preserve preferences, queues, chronology and reciprocal pending-follow/outbox relationships. Capture and verification follow the persisted partition/cursor. |
| Email consent | `email-consent-preparation`, `inspect-email-consent`, `prepare-email-consent` | Preserve opt-in and preference versions. Active delivery requires verified consent from the exact original client and identity; preparation never opts anyone in. |
| LFS/native locks | `lock-preparation`, `inspect-locks`, `retire-locks`, `certify-locks` | Select `--namespace lfs` or `native`. String-owned originals are retired with immutable evidence before CAS; a display name never becomes account ownership. |
| Publication plans | `publication-preparation`, `inspect-publications`, `certify-publications` | Inspect historical commitment without marker/receipt repair. Unresolved attempted plans block certification; settle the exact original outcome through its publication owner. |
| Discussion search | `discussion-index`, `rebuild-discussion-index` | Rebuild derived account keys after actor and watch preparation, including retained deleted Cells. |

Repository commands take `--repository REPOSITORY_UUID`; framed mutations and
inspections take `--input-file`. Use the returned typed query, digest, revision
and continuation rather than inventing a cursor or replaying the latest UI state.
Source reports are private and may contain original identity claims. Resource
input files are bounded to 1 MiB; native transport retains its own byte limit.

An unbound service requires its exact original constructor witness and actual
native metadata. Integration scope includes the repository UUID and recorded
connection. Automation without a bound owner requires an unambiguous original
organization: an initial ownership epoch and a native identity in that same
organization. Current ownership after transfer/restoration does not establish
historical scope. Unknown or deleted metadata is a recovery case.

After child certification, advance the aggregate inventory. It captures and then
rechecks the complete ordered inventory, child certificates, catalog scope and
email consent state. Both passes must agree. Missing children, source changes or
invalid data leave admission closed. The status endpoint is the authority after
success, conflict or response loss. These resource-domain preparation routes refuse
changes while the aggregate certificate is complete; explicitly restart first.

Fresh unpublished repositories use real preparation protocols before catalog
publication. Empty lock namespaces capture and verify their inventory; unexpected
retained locks refuse automatic initialization. Publication initialization also
handles already committed import plans, using their durable outcomes. Interrupted
initializers resume their own checkpoints rather than writing ready markers.

## Pending commands and ownership

Account/local authority owns contribution edits, review decisions, reviewer keys,
private drafts, watched resources and lock operations. Provider/name fields remain
captured attribution. Linked aliases count as one reviewer; dismissal retains a
decision high-water mark so an older alias cannot restore approval. Service actors
retain explicit organization/repository scope and never acquire human roles from
synthetic issuer strings.

Repository Project receipts retain their existing account-v2 digest and keys.
Opaque older digests remain occupied. Project history retains its exact stored
events and reads a mandatory canonical owner companion for public enrichment.

Publication previews carry a signed snapshot bound to repository, operation,
request UUID, account/local authority and captured tips/version. Branch choices
remain authenticated caller input bound into the publication intent. Keep the
entire captured submission for retries. Unsigned historical requests require a
fresh preview; they are never rehashed under a new account domain. Already
committed historical plans remain readable through their exact durable proof.
Retained queued attempts require an explicit canonical plan binding or an inert
preparation disposition before another candidate publication.

Authenticated deployments derive preview signing from the existing auth state
key owner. Replicas need the same persistent configured key. Local development
uses the existing node private-key source and supports same-node restart;
node-specific local keys do not establish cross-replica preview verification.

## Direct-storage locks

The product CLI shares the same strict lock codec and publication lease:

```sh
crab doctor locks status --namespace lfs --json
crab doctor locks inspect --namespace native --json
crab doctor locks retire --namespace lfs --input reviewed.json --reason REASON --writers-drained --json
crab doctor locks certify --namespace native --input reviewed.json --reason REASON --writers-drained --json
```

These commands resolve the current worktree's direct-storage repository. Managed
repository URLs use private server administration. Retirement input contains only
`source`, `after` and `expected_frame`; certification input contains `source`,
`expected_revision` and `action`. Both files are bounded to 64 KiB. The CLI derives
its advisory operator from the actual Git identity; caller-supplied account or
operator authority is rejected. Original lock bytes and retirement evidence stay
in storage. Old local lock caches require explicit archival/removal and rebuild
after cloud certification, rather than serving-time adoption.

Direct-storage identity is advisory cloud authority. Its publication path does
not supply the hosted server's final lock/ref atomicity guarantee. Hosted Git
and lock mutations share the publication resource lease through their final
checks and effects.

## Platform connection runtime cutover (staged)

Finish and verify Phase 1 preparation first. Executed platform-runtime receipts
are recorded in the delivery evidence; they do not qualify the new Tenant SSO
cohort or live GitHub/Okta. The development fixture, container image and chart
still need Phase 5/7 callback, bootstrap and upgrade qualification. This guide
describes source behavior, not permission to deploy an unqualified packet.

Keep one canonical root `auth.public_url`, forwarded `Host`, durable storage,
Directory authority and persistent `auth.state_key_file` across replicas. The
existing key option is mandatory even for authenticated loopback development;
there is no random-key authentication fallback. Mounted OAuth secret references
must identify the same material on every serving replica. Secret contents never
belong in JSON reports. `[auth]` identifies the original client for migration and
retained SCIM; editing it does not select the live login provider. Startup does
not discover OAuth endpoints or read the OAuth client secret.

Use the private mTLS operator boundary above. Choose a nonzero connection UUID
and register exactly these URLs with that registration, replacing `CONNECTION_UUID`:

```text
https://git.example.com/auth/connections/CONNECTION_UUID/callback
https://git.example.com/auth/connections/CONNECTION_UUID/backchannel-logout
```

The second route accepts OIDC signed logout only. The sign-in chooser reads
`GET /auth/connections`; its entries contain only UUID, name, protocol and tested
sign-up capability. Login is `GET /auth/connections/CONNECTION_UUID/login`.
There is no serving alias for the previous global login/callback/back-channel
endpoints. Browser `POST /auth/logout` remains separate.

1. Store a draft without enabling it. `identities import-configured-client
   --connection CONNECTION_UUID --input-file draft.json` copies only configured
   original metadata and mounted references. Its body is:

   ```json
   {"actor":"REGISTERED_OPERATOR_UUID","expected_version":0,"name":"Company sign-in","reason":"Prepare the reviewed original registration"}
   ```

   `expected_version` is the current draft revision, or zero for a new draft.
   `identities set-platform-connection` uses the same fields plus `client`. An
   OIDC `client` is `{"protocol":"oidc","issuer":"https://id.example/realm","client_id":"crab","client_secret_file":"/run/secrets/oidc"}`;
   public OIDC clients use `null` for the secret reference. A GitHub client uses
   `protocol:"github"`, issuer, client ID, a mandatory mounted secret reference,
   and its approved `endpoints:{authorize_url,token_url,api_url}`. Private trusted
   installation authority approves endpoint reachability; this is not a policy
   for accepting untrusted tenant URLs. Read back `identities platform-connection
   --connection CONNECTION_UUID` and retain its exact version.
   Protocol is immutable for both platform and tenant connection UUIDs. Changing
   OIDC to GitHub or the reverse requires a new UUID and its new callback
   registration. Existing bindings are not copied or reinterpreted; preserve an
   account only through explicit verified linking or operator binding. Test and
   activate the new platform connection before disabling the old one, keeping
   recovery access available. The original retained SCIM association remains fixed.
2. For the original connection, run `identities prepare-configured-client
   --input-file prepare.json`. The body has `actor`, `connection`,
   `connection_version` (the exact draft version) and `reason`. Read
   `identities preparation` and advance bounded batches until `complete:true`.
   Preserve original account UUIDs and finish existing account lifecycle
   certification; do not register replacements by email or provider claim.
3. Read `identities original-lifecycle-source`. Qualify the physical lifecycle/
   SCIM namespace with `identities qualify-original-lifecycle-source --input-file
   source.json`. Its fields are `expected_source`,
   `expected_preparation_digest`, `connection`, `actor`, `reason` and
   `writers_drained:true`. Copy source and digest exactly from inspection; the
   digest is a JSON array of 32 bytes, not a hex string. Stop on an existing
   foreign/mismatched receipt; never overwrite it or generate a fresh association
   over copied authority. Exact retries return the original recorded actor,
   reason and time. This step needs neither active login nor a user binding.
   The current unshipped source commitment also binds the physical
   `.crab/http-server/v1/logout-replays` authority namespace. Fresh qualification
   must use the full current inspection value. A retained earlier four-prefix
   certificate is preserved and refused, including by another qualification
   PUT; it is not silently re-certified or retargeted. Investigate such a
   mismatch under an explicit reviewed migration rather than overwriting proof.
4. Read `identities platform-connection-lifecycle --connection CONNECTION_UUID`.
   Start `identities test-platform-connection --connection CONNECTION_UUID
   --input-file test.json` with:

   ```json
   {"actor":"REGISTERED_OPERATOR_UUID","expected_version":0,"expected_draft_version":1,"reason":"Verify the reviewed provider registration"}
   ```

   Replace both revisions with actual status: `expected_version` is lifecycle
   state, while `expected_draft_version` is draft configuration. Open the returned
   one-use `authorization_url` in the operator's browser. It first binds the
   private test intent to a cookie on the canonical public origin, then performs
   actual provider authorization, code exchange and ID-token or `/user`
   verification. The test callback records evidence only: it never enrolls an
   account, links identities or issues a browser session. A test is not complete
   merely because discovery/JWKS endpoints respond. Read lifecycle status and
   `platform-connection-lifecycle-audit`; require the returned test UUID to be
   recorded before activation.
5. Activate with `identities activate-platform-connection --connection
   CONNECTION_UUID --input-file activate.json`. The body has `actor`,
   `expected_version` (latest lifecycle revision), `test` (exact recorded UUID)
   and `reason`. Activation rereads the mounted secret version and tested
   endpoint/capability contract, then performs native revision CAS. Changed
   material needs a new real test; stale or conflicting input stays inactive.
   Verify the chooser, perform a new ordinary login and observe a real authorized
   repository read/write before treating the path as working.
6. Stop with `identities disable-platform-connection --connection CONNECTION_UUID
   --input-file disable.json`, whose body is `actor`, current lifecycle
   `expected_version` and `reason`. Disable advances the generation, fencing
   captured flows and existing connection-bound credentials on their next check.
   Re-enabling requires explicit current test/revision authority and fresh
   credentials; it never revives an old generation. A draft edit also invalidates
   tested/active state. Inspect lifecycle and both draft/lifecycle audit commands
   after uncertain responses; do not replay a command with guessed revisions.

All commands above are beneath `crab-server --config server.toml identities`.
The private routes mirror them under
`/internal/directory/platform-connections/{UUID}` (`/import`, `/test`,
`/activate`, `/disable`, `/lifecycle`, `/audit`, `/lifecycle/audit`). Original-source
qualification is `GET/PUT /internal/accounts/original-source`; Directory source
preparation is `GET/POST /internal/directory/identity-preparation`.

Upgrade the complete serving fleet together. The Phase 2 connection-qualified
browser/Git/PAT/S3 formats retire their earlier credential namespaces; those old
records stay inert and are not read, copied or silently upgraded. Reissue those
older human credentials. The Tenant SSO cohort advances OAuth flows from format 6
to 7: restart in-flight login, test, linking and SSO flows after cutover. Existing
format-4 sessions, Git records, PATs and S3 keys keep their format; this flow-only
change does not require their blanket reissue. PAT/S3 retain their own requested
lifetime, not the browser's eight-hour/fifteen-minute ceiling. Issuance pins the exact current browser parent
and lifecycle revisions; every use checks current connection, binding, UUID hold
and qualified provisioning state. Account linking requires an explicit proved
binding; equal issuer/subject under another connection, email and display names
never merge accounts.

Shipped logout replay records are a deliberate exception to login/credential
retirement. The positively prepared original connection alone keeps alpha.1's
exact v1 replay key/hash/three-field format; pending delivery finishes current
qualified cleanup, while completed duplicate delivery cannot retire fresh sessions
or action proof. New independent connections keep their UUID-qualified replay
namespace even when issuer and JTI match. There is no try-both reader, copy-on-read
or missing-source default. Preserve all unknown retained replay/proof objects.

Retained `/scim/v2` remains one original-client connector with its existing bearer
and stored protocol. It proves the immutable original physical-source association
before reading or reconciling state. Provisioning/deactivation works before first
login and while login is disabled; it must not depend on an active Runtime.
Independent platform connections positively exclude that SCIM/group namespace;
UUID-global operator holds still apply. Tenant-purpose SSO approval and a
parent-bound proof path are described below. Required-SSO activation, credential
approvals, source-qualified worker effect enforcement and per-tenant SCIM remain
Phases 3/4. External IdP deployment, multiple real replicas, failure recovery and
the supported release remain open.

## Tenant SSO proof cohort (qualification pending)

This cohort adds OIDC proof for an existing Tenant member's existing Platform
browser session. It does not enable a Tenant provider in the Platform sign-in
chooser, create or enroll an account, add a resource grant, activate required SSO,
issue PAT/S3 approvals, or replace retained SCIM. Those enforcement and enrollment
packets must be qualified before claiming self-hosted or managed Tenant SSO support.

Use the private mTLS boundary and a current Tenant administrator. A connection
UUID has one immutable Directory owner; reserve a separate Tenant-owned UUID.
Configure its registered callback and back-channel URL using the same qualified
paths shown above. Tenant qualification is OIDC-only. Its outbound transport pins
validated public DNS addresses and refuses private/reserved addresses, redirects
and proxies. The development exception allows only loopback endpoints when the
canonical public origin is itself validated HTTP loopback; it is not an enterprise
private-network exception. Platform trusted endpoint policy is unchanged.

Each exact OIDC `(issuer, client_id)` has one immutable connection owner in the
shared deployment Directory. A Logout Token has no Crab connection UUID; separate
paths alone cannot distinguish a reused app audience. Platform activation reserves
its earned app in the same native transaction. Tenant approval reserves only after
actual test/current-administrator/provider checks, before its separate native CAS.
A later failed CAS keeps the reservation for that UUID's retry. Missing or conflicting
ownership refuses serving; no ordinary read initializes it. GitHub is unaffected.

Drain all serving writers before this registry cutover. For an already-active
Platform registration without its new reservation, inspect its lifecycle/test
receipt and explicitly rerun `identities activate-platform-connection` with the
same current connection, earned test and lifecycle revision. A fresh operator
command prepares that reviewed app without advancing its active generation; an
old transport receipt alone cannot perform a new preparation write. Any selected
original definition, including an incomplete copy, protects its pair for its
original Platform UUID. Initial source preparation also refuses a known foreign
app before fencing/copying accounts. Unknown or malformed authority is a recovery
case, not permission to choose another owner.

Reservations retain their original actor/reason/time and survive client edits,
disable and secret rotation. To reuse an old app, use its original connection UUID;
to use a different UUID, register a different IdP client ID. There is no deletion,
retarget, shared-app exception or fallback reader. Resolve conflicting retained
registrations under a drained reviewed recovery; do not rewrite reservations.
Current/late SSO admission and logout freshly verify Directory ownership using
the exact stored app key. This adds a namespace/admission requirement, without
changing stored SSO proofs, OAuth flow format 7 or session/credential format 4.
The registry and distinct-app controlled-provider cases have finite local
execution receipts in the [delivery evidence](crab-server-identity-progress.md#personal-credential-enforcement-closeout).
Live deployment qualification remains required before managed isolation claims. A valid signed
logout token with several audiences explicitly targets each named RP app; it is
accepted at each named app. Uniqueness prevents accidental same-app aliases, not
arbitrary multi-target statements by an issuer trusted for those apps. Qualify
issuer/signing authority and app audience issuance; native Tenant stop/revocation
remains scoped separately from an IdP's deliberate sign-out-all-apps event.

### Operator sequence

All commands here use `crab-server --config server.toml tenants`:

1. Save `set-connection --tenant TENANT_UUID --connection CONNECTION_UUID
   --input-file draft.json`. Read `connection` and `connection-status` with the
   same IDs and `--actor ADMIN_UUID`. The draft input is `actor`, current draft
   `expected_version`, `name` and the reviewed OIDC `client`; it grants no runtime.
2. Run `test-connection --tenant TENANT_UUID --connection CONNECTION_UUID
   --input-file test.json`. Its fields are `actor`, current qualification
   `expected_version`, `expected_draft_version` and `reason`. Open the returned
   public `authorization_url`; complete the actual provider exchange. Read
   `connection-status` and `connection-test --test TEST_UUID`. Only the earned
   receipt qualifies the tested client, callback, capabilities and mounted secret
   version. Neither discovery nor a successful test earns user assurance or login.
3. Read `sso-connection` with `--tenant`, `--connection` and `--actor`. Run
   `approve-sso-connection --tenant TENANT_UUID --connection CONNECTION_UUID
   --input-file approve.json`. Approval fields are `actor`, `connection`, current
   lifecycle `expected_version`, `expected_draft_version`, current administrator
   `expected_operator_version` and `expected_operator_incarnation`, exact `test`
   and `reason`. Approval rechecks the provider and mounted material before native
   CAS. Retesting alone preserves the previously approved runtime; only explicit
   approval selects a new receipt. `disable-sso-connection` uses the same operator
   pins, connection, lifecycle version and reason, without draft version or test.
   Disable and actual client changes fence the generation; reapproval cannot
   revive an old authorization.
4. Read `sso-policy --tenant TENANT_UUID --actor ADMIN_UUID`. Run
   `set-sso-policy --tenant TENANT_UUID --input-file policy.json` with `actor`,
   current policy `expected_version` (zero if absent), both administrator pins,
   `reason`, explicit `max_auth_age_secs` and `connections`. Each rule contains
   `connection`, its exact approved `test` and a `requirement`, either
   `{"kind":"signed_authentication"}` or
   `{"kind":"exact_acr","value":"APPROVED_LITERAL"}`. At most 50 unique
   connections are allowed. An empty list denies new candidates; no policy
   default or required-mode switch is inferred.
5. Prepare reviewed bindings for existing accounts through
   `identities set --input-file binding.json`, not new account registration.
   Fields are registered operator `actor`, exact draft `connection_version`,
   existing `account`, `identity:{connection,identity:{issuer,subject}}`, current
   binding `expected_version`, `active:true` and `reason`. The private owner checks
   the exact configured issuer and Tenant administration. This is an audited
   operator assertion, not browser linking or enrollment. Read `identities get`,
   `lookup` and `audit` to verify the fixed binding. Even retired bindings reserve
   their original account; never retarget them by email or equal provider claims.
6. Use a real Platform browser login for that account, then complete the challenge
   below. Preserve the same initiating browser session throughout. Inspect the
   recorded result and the fresh current-session endpoint separately. Before
   support qualification, prove the actual policy and revocation effects on every
   affected transport and worker; issuing a proof alone does not enforce them.

The explicit age window `N` is 1–28,800 seconds. The request sends `max_age=N`;
signed `auth_time` must remain within that window at callback and each use. The
proof's expiry cannot extend token or parent expiry. A recent authentication
before this request may qualify; there is no fresh-only Tenant mode or implicit
300-second default. Exact ACR uses one `acr_values` literal and requires the signed
returned value to match. Ignored, absent or different ACR refuses the proof.
`verified_at`, AMR and provider branding never imply MFA. See
[OIDC authentication requests](https://openid.net/specs/openid-connect-core-1_0.html#AuthRequest).
Okta application/engine behavior and the selected ACR's meaning require separate
live qualification; there is no engine-specific compatibility fallback.

Platform account linking keeps its separate, stricter policy: an already-linked
Platform OIDC method requests `max_age=0` and must return fresh signed `auth_time`
within the captured request floor and 300-second proof lifetime. GitHub-only
accounts require audited operator recovery. A Tenant proof cannot replace that
account-control proof or upgrade its Platform parent.

### Browser/API contract and recovery

`GET /api/tenants/TENANT_UUID/sso/connections?after=BINDING_UUID` returns redacted
own approved choices: binding `id`, `connection`, `name` and `protocol`. Follow
`next` even after an empty filtered page. Issuer, subject, secrets and assurance
facts are not browser selectors. These endpoints require current interactive
Platform browser authority; mutations also require the existing Origin/CSRF checks.

Post `{"request_id":"REQUEST_UUID","binding":"BINDING_UUID"}` to
`/api/tenants/TENANT_UUID/sso/requests`, then navigate the returned
`authorization_url`. Callback validates the exact current parent, browser flow
cookie, connection, policy and binding before consuming state. The subsequent
provider proof must pass before the committing payload can be stored. Another login for the same account cannot consume or resume that
parent's flow. Repeating an unconsumed start returns its original handoff; it does
not refresh captured clocks, authorization UUIDs or owner pins.

Read or resume `/api/tenants/TENANT_UUID/sso/requests/REQUEST_UUID` with GET/POST.
The saved committing payload precedes native mutation. After uncertain response,
retry that exact request under its original still-valid parent; no second code
exchange occurs. The 60-second transport mutation envelope may renew by durable
CAS, while its domain request, accepted proof, timestamps and owner pins remain
unchanged. The driver rechecks them after renewal and the native owner rechecks
current authority before receipt replay. Renewal cannot extend assurance expiry;
an already-admitted call may still complete across independent owners.

A `recorded` response describes history, including pointer `current` and revocation
facts. It does not prove usable access. `GET /api/tenants/TENANT_UUID/sso/session`
selects one reference and checks that exact authorization against the current
parent and owners; it returns `authorization:null` when unusable rather than
adopting a newer proof. Another current Platform parent of the same account can
inspect committed history, but cannot resume its predecessor's write. Self-removal
posts `request_id`, exact `revocation_revision` and `reason` to
`/api/tenants/TENANT_UUID/sso/authorizations/AUTHORIZATION_UUID/revoke`; it can remove
an own prior parent's proof, not another account's, even for a Tenant administrator.

### Tenant source logout

The qualified back-channel route selects immutable Tenant ownership; the Platform
parser remains separate. The Tenant parser follows
[Back-Channel Logout errata set 1, §§2.4–2.6](https://openid.net/specs/openid-connect-backchannel-1_0.html#LogoutToken):
signed issuer/audience, `iat`, `exp`, `jti` and event are required; `sub` or `sid`
must be present. `nonce` is forbidden, including null. Present invalid/null target
claims refuse. Delivery is bounded to 600 seconds from `iat`, with 60-second future
clock tolerance and no acceptance beyond signed expiry; no older optional-exp reader.

Subject-only delivery advances the source epoch. SID-only delivery never broadens
to subject logout; both claims select their intersection. Permanent tombstones
also retire unseen SIDs, fencing a pending exchange. The keyed SID namespace binds
Tenant, connection, tested issuer/client ID and exact SID; rotating secret material
cannot revive it, while a different OIDC application cannot inherit it. Provider
verification uses a key-only capability without reading the OAuth client secret.
Exact replay preserves one native outcome. No subject-to-account enrollment or
Platform-wide suspension is performed.

Inspect `tenants sso-source-audit --tenant TENANT_UUID --actor ADMIN_UUID` with
`--after REVISION` for bounded redacted pages. Its typed source audit records
connection/target scope and time, not a fabricated human actor. Preserve original
proof, replay and tombstone objects. Stop/drain all writers for the format-6→7
cutover; do not mix serving versions, copy old flow authority or add fallback readers.
