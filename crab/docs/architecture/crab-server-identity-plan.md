# Crab server identity implementation plan

Status: account authority, platform multi-provider login and the Tenant SSO /
personal-credential cohort locally qualified; enterprise delivery remains open.
Date: 2026-11-30. See the [delivery evidence](crab-server-identity-progress.md).
Design baseline: `origin/crab-v2` at `e72221ba78aaf07b940817321bcc16788fa73cac`.
Native05 runtime candidate: `85d86bab1a8846d47c1168b16b1e362b2459a35f`.
Mechanical LFS successor: `1ddabcd0d1fcc5cff5e95c60ae86d000bfcf3748`.
Contract: [authentication and authorization design](crab-server-identity.md).

This plan delivers self-hosted enterprise identity and managed multi-tenant
identity through one product path. Native Tenant administration, stable
account/resource authority, explicit retained preparation and platform
GitHub/OIDC connection login/linking are implemented. Tenant OIDC adds approved
runtime policy, parent-bound SSO proof, source logout and explicit confirmation
UI. The current closeout adds immutable OIDC application ownership and explicit
PAT/S3 approvals enforced at resource admission and late checks; finite local
native, browser and product qualification has passed. Required browser SSO, Tenant-origin Platform
login, service/worker Tenant policy, scoped SCIM and managed service delivery
remain later work. See the latest closeout in the delivery evidence before using
historical counts below.

Latest closeout integrates `crab-v2` at `4cdc4618d6cf`. Source `a5cf75377bac`
passed 180 native cases, three CLI parsers and four embedded-browser journeys;
normal combined server/CLI/LFS compilation passed in 256.240s. The merged UI
passed typecheck/format/build and 30 units; its 158/159 browser run's stale
navigation expectation was corrected, then the exact journey and four Security
settings cases passed. Full Clippy still fails on four unchanged baseline
findings, with zero related findings. See the
[closeout receipts](crab-server-identity-progress.md#personal-credential-enforcement-closeout)
for failed attempts, precise source scopes and open live/enterprise gates.

Earlier merge checkpoint incorporates `crab-v2` at `3add2824d122`: 71 UI browser
cases and 25 units passed with full UI typecheck/format/build; 244 selected native
cases and the tenant CLI parser passed; seven embedded journeys passed across
the merged candidate and its three-test-only browser-driver successor. The normal
server/CLI/LFS build passed in 267.609s. Failed initial selector receipts remain
recorded. See the [merged qualification](crab-server-identity-progress.md#merged-crab-v2-qualification)
for source/binary scopes; this does not close the baseline lint or enterprise
gates. The following Native05/LFS counts are historical, not current coverage.

Historical Native05 passed **925 cases with zero failures and 60 ignored across 985 unique
selections**, including all seven actual embedded-browser journeys: member
editor, private issue views, fresh-OIDC/GitHub linking and same-account write,
organization invitation/consent/removal, Project conflict/exact retry/history,
team Admin/Write/revocation, and cross-account repository transfer. Fresh canonical
Rust export reproduced the browser contracts. The normal combined server/CLI/LFS
build passed in **256.691s**, then both normal binary help commands passed.
All **6,134 source and embedded inputs** stayed unchanged. This is finite local
proof using controlled providers and real native state, not live GitHub/Okta or
enterprise deployment qualification.

The separate integrated UI receipt passed full typecheck, formatting, **25 units**,
production build and **58 mocked-HTTP Playwright cases**; its **896 source/bundle
inputs** matched that historical native candidate. Server Clippy06 completed in
**170.006s**, exit **101**, with zero related source-located findings; its full
gate **failed** on four unchanged baseline findings (five emissions). Two
unlocated `rust-objcopy` SIGABRT strip warnings are reported separately. The CLI
existing CI correctness/suspicious lint gate passed in **149.794s**.

The subsequent two-file LFS cleanup preserves immutable models, codecs,
interfaces and behavior. Strict all-target LFS lint passed in **2.614s**; fresh
combined library executables passed **106 affected tests with zero failures or
ignored cases**. These scoped tests qualify the cleanup at `1ddabcd0d1f`; the
925-case/seven-browser/product proof remains at `85d86bab1a8`. Do not sum the
counts or describe them as one changed-binary run. Auth/UI/schema/config did not
change. Keep the PR draft for review of the baseline lint failure. Exhaustive
interruption testing, Phases 3–7 and self-hosted/managed release matrices remain
open; these results do not close every Phase 1/2 criterion. Historical failures
and all receipts remain in the [delivery evidence](crab-server-identity-progress.md).

## Execution rules

- Read root/scoped `AGENTS.md`, the current owner modules, callers, sibling
  transports, tests and dependency contracts before each packet. Rebuild the
  evidence map when the source has drifted from this baseline.
- Each packet produces a reviewable change, documentation and behavior proof.
  Keep one owner for each invariant; remove the replaced path at cutover.
- Do not add speculative configuration, arbitrary role frameworks, provider
  fallback stacks, compatibility aliases or deployment-specific authorization.
- Public API, config and durable format changes require the release-tag contract
  inventory. Use explicit preparation/refusal for retained state. Never reset
  customer data because a branch implementation was called unreleased.
- A phase is delivered only after user action, durable effect and visible result
  are proved. Mocks/type generation/compilation alone are insufficient.
- Run narrow checks locally. Use CI/dedicated environments for broad suites,
  real providers, multiple processes, failure injection and release qualification.

## Dependency and release map

| Phase | Outcome | Depends on | Release boundary |
| --- | --- | --- | --- |
| 0 | Contract inventory and executable qualification baseline | None | Design ready; no support claim |
| 1 | Stable account authority and prepared tenant ownership | 0 | Internal substrate; no public multi-provider claim |
| 2 | Platform GitHub/generic OIDC connections and verified linking through one login path | 1 | Controlled platform identity preview; required Tenant SSO remains gated |
| 3 | Tenant SSO and credential restrictions on every affected surface | 2 | Controlled tenant-enforcement preview |
| 4 | Scoped SCIM lifecycle, enrollment and managed teams | 3 | Enterprise provisioning preview |
| 5 | Qualified self-hosted GitHub/Okta deployment | 4 | Self-hosted support gate |
| 6 | Managed tenant administration, isolation and operational limits | 5 | Managed private preview |
| 7 | Production qualification and supported release | 6 | Managed GA; expanded provider support only with proof |

Implement dependencies sequentially. Separate packets can become independent
issues only after their shared contracts are fixed. Do not publish calendar
estimates before Phase 0 sizes migrations, native authority reads and provider
qualification. A failed gate keeps its phase open.

## Phase 0: freeze contracts and qualification inputs

### Work packets

1. Inventory existing authority from `config/`, `auth/`, Directory, Organization,
   catalog, `app.rs`, `repository/access.rs`, publication, S3, GitHub dispatch,
   worker and private management owners. Search all issuer/subject consumers,
   not only authentication code. Include UI account-bound pending actions.
2. Identify release tags containing every touched configuration, data shape,
   endpoint and credential family. Classify retained state, disposable fixtures,
   migration/reissuance requirements and unsupported rollback explicitly.
3. Freeze Tenant/Directory record and operation contracts, account linking,
   tenant-admin bootstrap, organization binding and public/personal resources.
   Resolve SCIM physical storage using bounded cardinality/contention probes.
4. Provision isolated test inputs for github.com OAuth and a real Okta OIDC/SCIM
   integration. Record exact issuer, application type, attribute/subject mapping,
   group behavior and assurance evidence without recording secrets.
5. Establish a process-level fixture with two independent serving replicas,
   shared durable storage, two existing organization authorities and an unrelated
   account control. Phase 1 extends it with native Tenant records once those
   exist. Existing deterministic OIDC fixtures remain useful for negative cases.

### Acceptance

- A source/consumer/test map names each issuer assumption and every credential
  path. The tag inventory justifies each migration or explicit refusal.
- Okta's actual OIDC subject and provisioning identifier are captured privately
  and a supported immutable mapping is demonstrated. A mismatch is a blocker,
  not a reason to introduce email matching.
- Existing login, browser write, Git/LFS and S3 actions have a retained clean
  baseline on the exact source/image. Failures are classified before refactor.
- Capacity profile, admission-based revocation contract, provider matrix and
  upgrade window are written into the qualification manifest.

No live IdP credentials means provider qualification stays open. Continue source
and protocol work, but do not mark the associated support gate complete.

## Phase 1: account authority and tenant ownership

The source implements the work below, including canonical resource actors,
private preparation and aggregate admission. Native05 passed the finite combined
gate; broader enterprise acceptance remains open. Native actor preparation includes real runtime
restart and lost-reply recovery; seeded interruption cases in other owners do
not establish an exhaustive process-kill matrix at every durable boundary.

### Work packets

1. Separate Directory account UUID from external identity bindings while
   preserving existing UUIDs and public profiles. Add connection-qualified
   identity uniqueness and explicit linking operations with proof requirements.
2. Add the native Tenant owner, private first-admin bootstrap, immutable
   organization-to-tenant binding and current account eligibility reads. Keep
   tenant policy/audit transactional; organization and repository grants retain
   their existing owners. Preparation registers the original configured identity
   client as the initial connection; multi-provider runtime selection follows in
   Phase 2.
3. Replace live bare-subject resource grants/roster resolution with stable
   account references. Include author/edit/review ownership, reviewers, fork
   creators, service attribution and stored workers; historical provider keys
   remain provenance.
4. Implement explicit bounded preparation/status commands, conflict/refusal
   diagnostics and restart checkpoints. Bind old subjects/groups to the exact
   original issuer/connection. Before freezing source registration, preflight the
   full catalog and repository author/worker authorities, including transfer
   parties, restorable deleted records and archived grants. Authors who never
   enrolled a profile may need explicit registration too. Replace old readers
   after preparation; a catalog-only report is not a complete cutover gate.

### Affected owners

`crates/crab-server/src/cells/directory/`, `src/cells/organization/`,
`src/cells/tenant/`, `src/catalog/`, `src/config/`, `src/app.rs`,
`src/repository/access.rs`, `src/api/members/`, `src/server/management/`,
`src/cli/` and affected native attribution/roster consumers.

### Acceptance

- Existing accounts, organizations and repositories retain their UUIDs and
  representative authorship. Counts and grants compare before/after preparation.
- Matching subjects under unrelated connections do not share accounts/grants.
  Matching email never links identities. A verified link preserves one account.
- Removing an identity binding cannot retarget a queued action or credential.
  Rejoining cannot revive a removed membership incarnation.
- Kill/restart preparation at each durable boundary; rerun safely. Unknown or
  ambiguous source identities block cutover with actionable diagnostics.
- A fresh single-tenant installation and a prepared retained installation both
  reach a real authorized repository read/write through the new canonical path.

### Repository actor conversion and retained qualification

The conversion is implemented and must be qualified before additional login
connections are supported. The released `v2.0.0-alpha.1` author and ownership
helpers used issuer/subject. Current `RepositoryAuthor` retains those fields and
the recorded name as immutable attribution; `RepositoryActor` carries typed
account/local/service authority. Ownership helpers compare that authority, and
live records require their canonical companion rather than resolving authority
from provider claims. The table names current owners and their required proof.

| Boundary | Current source | Required cutover proof |
| --- | --- | --- |
| Actor construction | `src/app.rs::repository_actor`, `src/auth/principal/mod.rs::actor_authority`; `app::attribution` and `From<&Identity>` remain provenance-only | The authenticated human account UUID reaches native commands; display names and provider provenance cannot supply authority |
| Durable authors and self-service ownership | `src/cells/repository/models.rs`, issue/comment SQL readers, pull storage, review-thread storage/validation, `collaboration/target.rs`, `collaboration/edit_history.rs`, `collaboration/attachments.rs` | The same linked account retains edit/redact/upload ownership through another approved login; a distinct account with colliding subject/name cannot acquire it |
| Review and queue identity | Pull reviews/decisions, reviewers, review requests/routing, pending/viewed review keys, merge/priority digests and search people/reviewer projections | Linking cannot enable self-approval, count one account twice, split its workload or retarget a queued submission; current tenant restrictions still apply |
| Public attribution | `src/api/profiles/attribution/mod.rs` and roster/code-owner author construction | Account-based public links preserve recorded historical names; missing public profiles never trigger enrollment or email matching |
| Explicit non-human authority | `src/auth/automation.rs`, `src/cells/repository/integrations.rs`, import principals and explicit local mode | Preserve the owning organization/integration/repository and independent service lifecycle; synthetic machine issuer/subjects are not imported as human Directory accounts |
| Catalog membership audit | `src/catalog/audit/`, membership/team/visibility/departure/transfer/deletion writers and organization audit read/filter/export | Capture authority with the catalog effect; publish an immutable source-bound companion before advancing audit heads. Preserve shipped raw objects and require bounded explicit mapping/certification for retained history. Read profiles and actor filters by captured UUID, never a current provider lookup. |
| Retained preparation | `src/cells/repository/actors/preparation/`, `worker_accounts/`, watch/email/lock preparation and the private resource aggregate | Bounded explicit mappings preserve original SQL/document/event bytes, existing UUIDs and opaque submission reservations; ambiguity or incomplete coverage refuses serving and checkpoints resume after interruption |

Paths in this table are relative to `crates/crab-server/`. This is a bounded
owner map, not a claim that every future feature has been inventoried. The current
private inspector decodes retained shapes independently of mandatory live
ownership. Preparation alone handles those old shapes; serving has no second
provider-key authorization reader. Derived reviewer/search identities rebuild
through their existing preparation owners. Recheck caller and source coverage
when introducing another durable owner.

Catalog audit preparation includes every raw immutable object, orphan owner evidence,
global-only history, organization heads and deleted repository history. A raw
pending audit must first be drained by its original build; the current decoder
accepts only captured authority. Tagged private-operator Local events can be
explicitly qualified even when OIDC was configured, without inventing a historical
Local Directory enrollment. Unmapped or ambiguous records block certification.
Current-source companions remain canonical when raw provider strings collide.
The resource inventory uses a new format/key and requires this audit certificate;
older inventory bytes remain preserved and cannot enable serving. Same-source
restart is required; portable cross-root/transport restore stays closed until
Phase 5 supplies canonical-owner-preserving migration across all affected domains.

Qualification must include existing-UUID preparation, verified-link ownership
continuity, cross-account denial, self-review refusal, attachment/edit-history
ownership, interrupted preparation and exact submission replay. These cases and
the current finite runner are authored across native/private HTTP/browser owners.
Native05 passed its selected combined scope; broader acceptance remains separate.
The runner includes retained catalog
conversion, account author/reviewer search and release-asset reservation cases,
not only catalog/import happy paths.

Repository Project retry ownership is implemented and included in the successful
Native05 finite qualification. HTTP supplies `RepositoryActor`; the native submission digest
preserves the account-v2 `AccountAuthority` representation for its account UUID
or local authority and immutable command. Provider issuer/subject/name remain
attribution and cannot claim a different account's submission.
Organization Project submissions already use their native actor UUID.

The repository submission key and saved decision shape remain unchanged. An
older opaque provider-bound digest cannot be safely assigned to an account from
its digest alone: it remains reserved and conflicts under the new domain. Never
change to an empty namespace or mint a fresh request ID automatically to recover
an uncertain older submission. Retain original browser bytes; reconcile its
visible result during the drained upgrade and require an explicit reviewed new
intent if necessary. This reservation boundary does not adopt unknown historical
author/mutation receipts or establish completion of the wider cutover. Verified
identity linking has its separate proof/recovery owner and passed Native05's
finite protocol, native and browser qualification. Live-provider and release
acceptance remain open.

### Shared LFS lock ownership packet

Treat this as a cross-product retained-data boundary. In `v2.0.0-alpha.1`, both
`crates/crab-lfs/src/lock.rs::LockRecord` and `crab/src/lfs/lock.rs::LockRecord`
serialized a plain `owner` string under the same
`{prefix}/lfs/locks/{blake3(path)}` key. Those server create/verify/unlock and
publication paths compared the authenticated subject; the direct-storage CLI
derived its label from Git email/name through its separate lock manager. Neither
retained record identifies which writer produced that string. Current code uses
one shared typed lock codec and explicit retirement/certification across server
and CLI consumers. Native05 and the fresh affected-consumer successor exercised
the implemented contract below; deployment qualification remains separate:

- Bind hosted human lock ownership and publication checks to the stable account
  authority, with explicit local/service cases; display labels cannot supply it.
  Change create, verify, unlock and every publication caller together.
- Define one shared durable ownership contract across both managers and their
  consumers. Direct-storage Git email/name remains an advisory storage-client
  label, not proof of a Crab account or tenant authorization.
- Prepare retained records through an explicit bounded operator path. A string
  that also matches an original IdP subject is insufficient to distinguish a
  hosted lock from a CLI lock. Report ambiguous ownership and require explicit
  source-bound recovery evidence; never match email, enroll an account or guess
  a writer. Preserve path, lock ID, timestamps, expiry and released tombstones.
  An explicit release and reissue during the drained maintenance window is a
  valid recovery for an ambiguous advisory lock; prefer that existing operator
  workflow over adding speculative ownership aliases or automatic claims.
- Drain both HTTP and direct-storage writers during cutover and include the
  complete lock inventory in admission certification. Preserve owner/ID/CAS
  replacement protection and exact HTTP unlock retries. Keep existing force
  authority explicit; an owner-format migration must not silently change it.

Proof includes frozen tagged-format inputs, ambiguity refusal with unchanged
bytes, interrupted preparation, cross-account/cross-provider denial, linked
account ownership continuity, CLI interoperability, stale unlock protection and
stock Git LFS push behavior. Run shared-manager, CLI-manager, HTTP lock and
publication suites together. The existing local-mode LFS smoke is useful but
does not prove managed account or tenant isolation.

## Phase 2: platform GitHub/OIDC login and verified linking

Implemented scope: one native platform runtime for OIDC/GitHub, private
`draft → actual browser test → activate/disable`, a redacted chooser, strict
connection-aware flows/credentials and exact original lifecycle-source
qualification. The configured-provider exchange path is removed. Public linking
requires fresh signed authentication through an existing same-account platform
OIDC binding, target-provider verification and exact parent/session/native proof;
GitHub-only accounts require audited operator recovery. Its durable uncertain
commit preserves the captured intent instead of exchanging a code twice or
retargeting a retry. No email or equal-issuer inference links accounts.

See the [operator sequence](crab-server-identity-preparation.md#platform-connection-runtime-cutover-staged).
These are implemented source contracts, not completed Phase 2 acceptance.
Tenant-origin Platform login remains unavailable. Phase 3 now has a separate
Tenant-purpose runtime approval and proof path, pending qualification and full
effect enforcement; live Okta/GitHub and release-image/chart qualification remain
open. An Okta registration can be tested as platform OIDC without claiming tenant SSO support.

### Work packets

1. Replace the single `OidcConfig` runtime owner with connection resolution and
   protocol-specific verified results. Keep canonical application-origin policy
   separate from provider settings. Do not retain two authorization paths.
2. Add revision-bound connection creation/test/activation/disable through private
   management first. Mount secret references; do not return provider secrets.
3. Qualify implemented durable platform flows bound to connection, issuer, client,
   callback, configuration generation, purpose and initiating session. Preserve
   mix-up defenses, one-use state/PKCE and safe returns.
4. Qualify platform GitHub OAuth and generic OIDC through the same session/account
   path, including the implemented fresh-OIDC linking and recovery protocol.
   Preserve GitHub numeric IDs and minimal scopes; provider tokens never become
   Crab API credentials. Keep Tenant-origin Platform login and required enforcement
   closed until Phase 3 proves the effect boundaries; linking must never widen scope.
5. Update login/account UI and generated contracts. Publish only allowed login
   connections; show disabled/provider-failed outcomes without claiming success.

### Runtime cutover sequence

The implemented cutover replaces configured platform login with its explicitly
prepared native connection. Additional platform connections use the same actual
test/activate protocol. Tenant-owned OIDC drafts can earn explicit Tenant-purpose
runtime approval and policy-bound proof; they never select a Platform login client.
Required-SSO activation remains closed until every affected effect owner enforces it.
Stable canonical origin and persistent shared state key are required across
replicas; even loopback authentication requires the configured key file.

| Owner | Required implementation and proof |
| --- | --- |
| `auth/mod.rs`, `auth/http/mod.rs`, `auth/state/` | Separate application origin/key/session storage from provider resolution. Replace global provider dispatch and callback exchange together. Strict flows bind connection/config revision, issuer/client/callback, owner, purpose and initiating session; sessions retain binding revision/incarnation, authentication time and trust scope. Disabled/replaced connections refuse before code exchange and on subsequent session use. |
| Directory platform connection lifecycle; Tenant draft owner | Platform test/activate/disable and audit are implemented; proof pins registration, exact UUID callback, secret version, token authentication method, capabilities and endpoints. Tenant drafts can earn private OIDC qualification receipts through a real browser exchange; explicit approval selects a separate Tenant-purpose runtime, never Platform login. Their captured administrator/owner/draft revisions are rechecked before exchange and receipt replay. Qualify their separate policy, parent-bound proof and effect gates before required enforcement; startup performs no provider discovery loop. |
| Directory identity owner and `auth/identity_links/` | Implemented login uses qualified bindings after complete initial-source preparation, without runtime raw-origin fallback. Public linking requires fresh signed OIDC proof from an existing same-account binding plus target verification, pinned parent/source fences and immutable native result. Qualify refusal, restart and uncertain replay; email never merges accounts. |
| Account lifecycle, groups and credentials | Only the prepared original connection can cite retained original-client SCIM/group evidence. Equal issuer/subject under another connection cannot inherit it. PAT/S3/Git issuance and validation need qualified provenance or explicit retained-state refusal; UUID suspension stays independent. |
| Repository/organization and account admission | Before required-SSO activation or Tenant-origin Platform login, enforce the authenticating scope on repository, organization and fork paths. Deny personal/private-other-tenant access and unrestricted credential issuance from tenant sessions. Profile, identity-link and platform-account changes require platform authority. Linking never widens session trust. |
| Login/account UI | Publish only redacted allowed choices, with disabled/provider-failure outcomes and safe returns. Browser input cannot choose issuer, endpoints or owner. Preserve captured account-owned Project work across sign-in changes. |

OIDC library verification covers signatures, issuer, audience, expiry and nonce;
caller policy still owns authorized-party, authentication time and assurance.
Preserve these checks during refactoring. Mix-up protection needs the expected
authorization-response issuer or distinct registered callback URIs verified
against the saved flow; state alone is insufficient. Provider discovery and all
resolved endpoint addresses must satisfy installation outbound policy before
activation. See [OIDC ID-token validation](https://openid.net/specs/openid-connect-core-1_0.html#IDTokenValidation),
[OAuth mix-up defenses](https://www.rfc-editor.org/rfc/rfc9700.html#section-4.4.2)
and [GitHub OAuth flow](https://docs.github.com/en/apps/oauth-apps/building-oauth-apps/authorizing-oauth-apps).

Use controlled OIDC/GitHub HTTP servers and real native Cells for local acceptance:
callback-once races across replicas, restart, disable/revise before callback with
zero token exchanges, invalid claims/PKCE/returns, same subject on unrelated
connections, lifecycle/group isolation, and actual repository effects. Live
GitHub/Okta deployment evidence remains a separate qualification gate.

### Acceptance

- GitHub login creates a durable Crab session/account; a fresh Okta login can be
  explicitly linked to that account. Another user cannot claim it by email.
- Concurrent flows and callbacks on different replicas consume state once and
  cannot swap connection, issuer, client, callback or intended tenant.
- Disable/replace the connection between login and callback: reject safely.
  Wrong signatures, audience, nonce, PKCE, claims and return paths remain denied.
- Qualify fresh callback discovery and signing-key rotation. The current driver
  verifies once; rotation during exchange may fail closed and require a fresh
  login. Never re-exchange a consumed code. Provider outage must not select a
  fallback connection or block unrelated platform readiness.
- UI reload/restart retains sessions; the browser never receives provider tokens.
- Keep Tenant-origin Platform login and required-SSO activation unavailable.
  Qualify the separate Phase 3 parent-bound proof without changing its Platform
  scope; it cannot modify links/profile, grant personal/private resources or
  inherit another session's Tenant approval.

## Phase 3: enforce tenant policy across credentials and transports

### Implemented Tenant SSO proof cohort

Native Tenant policy now pins explicit positive `max_auth_age_secs` (1–28,800),
exact approved connection/test receipts and either signed authentication alone or
literal signed ACR equality. OIDC requests use that same positive `max_age=N`
and optional single `acr_values`; no Tenant fresh-only/engine setting, implicit
MFA, linking-300-second fallback or email-based ownership is introduced. Signed
`auth_time` and accepted age are rechecked at callback and use. Platform linking
remains `max_age=0` with its distinct fresh-OIDC 300-second source proof; GitHub-only
account recovery stays audited/private.

The private sequence is actual OIDC `test-connection`, `approve-sso-connection`,
then `set-sso-policy`, with `sso-policy` for inspection. Existing Directory
accounts receive explicit audited fixed Tenant bindings; the proof path never
enrolls an account. A current Platform parent initiates the redacted-choice public
challenge and remains pinned through callback and uncertain commit. The separate
Tenant authorization neither changes its base Platform session nor grants a role.

Canonical APIs distinguish own historical `recorded` facts from a fresh
`/sso/session` authorization check. An own different current Platform parent may
inspect history and revoke its predecessor's proof, but cannot resume its write.
Durable committing intent retains exact provider evidence and all owner pins;
only an expired 60-second transport envelope can renew. Driver and native checks
precede retry/replay; no code re-exchange, proof extension or adoption of newer
session authority occurs. No atomic cross-owner cancellation guarantee is claimed.

Tenant signed back-channel logout uses the current exp-required specification,
subject/SID intersection, pre-exchange subject fences and permanent unseen-SID
tombstones. Keyed SID scope includes Tenant, connection and tested issuer/client
ID. The key-only provider verifier does not read OAuth secret material. Typed
source audit is separate from human operator audit; no human UUID is fabricated.
The [operator guide](crab-server-identity-preparation.md#tenant-sso-proof-cohort-qualification-pending)
describes exact commands, payloads, protocol limits and recovery.

Uniform writer drain is required for OAuth flow format 6→7. In-flight flows
restart; existing format-4 session/Git/PAT/S3 records retain their contract. No old
flow reader, implicit preparation or namespace fallback is added. This cohort's
finite controlled-provider/native proof is recorded in the
[delivery evidence](crab-server-identity-progress.md#tenant-sso-policy-and-parent-bound-proof-packet):
private test→approve→policy→proof→native result/current-session/removal, wrong-parent
and cross-Tenant refusals, real transport-expiry recovery, logout/replay/SID fencing
and outage cases. These receipts do not qualify a live enterprise deployment.
Also qualify
the implemented immutable OIDC app-audience ownership contract before
required/managed isolation claims. The shared Directory reserves each exact
issuer/client ID for one connection; Platform activation is atomic with that
reservation, while trusted Tenant approval reserves after its earned test and
current administrator checks. Ordinary reads never create it. Current/late proof
and logout checks verify the exact owner. Selected original metadata is protected
even during incomplete preparation; existing active Platform state requires an
explicit same-UUID/current-receipt activation command. Reservations survive edits
and cannot transfer to a new UUID. Qualify conflicting-app refusal, retained
missing-row closure and explicit preparation, concurrent ownership, distinct-app
signed logout isolation and exact replay effects. No stored SSO/flow/session shape
change or shared-app exception is introduced. Signed multi-audience logout
explicitly targets every named app; uniqueness does not provide cryptographic
separation from a trusted OP's deliberate multi-app event. Qualify the actual
issuer/signing authority and audience issuance contract. Record controlled-provider proof
separately from live Okta, multiple replicas and release installation evidence.

Required-SSO activation, Tenant-origin Platform login, automatic enrollment and
Tenant SCIM remain outside this cohort. Separate source packets implement explicit
PAT/S3 approval and request-scoped use on Tenant-bound resources, without deriving
a browser required mode from policy presence. Personal-family admission requires
both an existing resource grant and current explicit approval; exact selected
references survive related/delegated calls, and late checks cannot adopt a newer
approval. Org reads remain independent from repository access. These additions
have controlled native Git/SigV4 execution receipts in the closeout above. Personal
approval account UI and live provider/release proof remain open. Service and
queued work below must gain their own policy before required enforcement can be enabled.

### Work packets

1. Qualify implemented Tenant SSO authorizations separate from Platform sessions.
   Preserve exact approved connection, freshness, assurance, parent and current
   binding/policy/source revisions across callback, use and durable recovery.
   Bind browser evidence to the initiating session and preserve its base trust
   scope through SSO/session rotation. Global account and credential actions
   require platform-account authority.
2. Compose tenant eligibility with current resource grants and credential ceilings
   in the shared request/native policy owners. Keep public-resource rules explicit.
3. Add tenant authorization/revocation records for PATs and S3 keys; retain narrow
   session-derived Git credentials. Apply tenant restrictions to deploy/service
   issuance and use without making CI depend on a live human browser cookie.
4. Reauthorize background actions at their real execution/publication checkpoints.
   Cover auto-merge, imports, forks, transfers, downloads, search and notifications.
5. Add policy preview, required-SSO activation and a private audited recovery
   path. Update API errors and account/tenant-bound UI pending work together.

### Acceptance

- A GitHub-only session cannot enter an Okta-required private tenant. Completing
  that tenant's Okta flow enables only currently granted resources.
- A direct Admin grant, outside-collaborator edge, public workspace selector or
  old PAT cannot override a tenant block or required SSO.
- Browser, GitHub API, stock Git fetch/push, LFS, SigV4 S3 and queued operations
  use the same restriction. Check reads, writes and credential issuance.
- Revoke tenant A's approval; the same account/credential's separately authorized
  tenant B access remains usable. Reactivation does not revive A's approval.
- Let tenant A's IdP impersonate its own linked member after that member has
  authorized B in another session: A's new session cannot reuse B's evidence or
  mint a cross-tenant personal credential. A legitimate platform session still
  completes explicit SSO for both tenants.
- Missing/unreadable authority fails closed. Test policy changes across replicas
  before routing refresh and during an uncertain mutation retry.
- Measure admitted work racing revocation and retain the actual outcome; no
  atomic-cancellation claim is inferred from late grant checks.

## Phase 4: tenant-scoped SCIM and managed enrollment

### Work packets

1. Bind each SCIM endpoint and revocable credential to one tenant/directory
   connection. Implement rotation and current credential verification on replicas.
2. Separate SCIM resource/external IDs from OIDC subject/account binding. Add
   visible pending mapping and supported immutable mapping activation.
3. Commit desired User lifecycle and durable intents. Deactivation publishes the
   tenant eligibility fence before organization/team cleanup. Add restartable
   reconciliation with bounded work and inspectable failure state.
4. Support explicit managed enrollment into configured organizations, alongside
   invitation-only enrollment. Group projection cannot invent an owner/admin.
5. Scope group links to tenant/connection and native team UUID; retain revision
   and link-generation fencing. Enrollment resumes pending group projection.
6. Qualify discovery, filters/pagination, ETags and Okta PUT/PATCH/Group Push behavior;
   advertise only the implemented subset. Remove the replaced global directory
   and credential path through explicit preparation.

### Acceptance

- Actual Okta assignment creates or reserves the right tenant identity; login
  binds it, enrollment/team mapping grants the selected repository role, and the
  UI shows the durable result after restart.
- Actual Okta deactivation denies subsequent browser, Git, PAT and S3 admissions
  on both replicas; a restarted replica also denies. An unrelated tenant/user
  remains usable. Reactivation requires new SSO/credential authorization.
- Tenant A's SCIM credential cannot read/change B's Users, Groups or team links,
  even with guessed UUIDs, colliding external IDs and modified endpoint paths.
- User/group retries after lost replies or crashes produce one current result;
  delayed add/refresh cannot reverse a newer removal or unlink generation.
- Test Group Push replacement, add/remove, delete, late enrollment and partial
  failure. Pending state is visible and a worker resumes it without IdP traffic.
- Valid last-admin deactivation removes access; lockout is visible and private
  recovery remains available and audited. Platform/local holds survive provider
  reactivation. Distinguish Okta suspension from received SCIM deactivation.

## Phase 5: self-hosted enterprise delivery

### Work packets

1. Ship one-tenant bootstrap/apply/status/recovery commands and narrow server
   configuration. Operator apply and browser administration use the same records.
2. Update container/Helm secrets, network policy and operator docs for direct Okta,
   GitHub and customer-operated OIDC broker deployments. Never embed live config.
3. Extend preflight to schema, connection, callback/origin, administrator mapping
   and lockout readiness; document which steps still require real user action.
4. Add complete-root backup/restore and upgrade runbooks covering authority,
   identity mappings, revocation revisions, secrets, credentials and reconciliation.

### Acceptance

- A clean documented install completes first-admin bootstrap, real Okta login,
  group-provisioned access, stock Git write and deactivation. GitHub sign-in is
  separately exercised under the configured tenant policy.
- A retained installation completes explicit preparation and credential reissue
  without losing stable resource/actor identity or recovering obsolete grants.
- No CrabBuild-operated identity endpoint is required. Private IdP connectivity
  is operator-approved and cannot become an arbitrary customer URL bypass.
- Loss of IdP/state never enables local operator mode. Origin/Host mismatch,
  CSRF rejection, private management isolation and secret redaction are checked.
- Restore starts contained; provider state and revocations are reconciled before
  reopening. Old credentials that policy retired do not return after recovery.

Self-hosted support is limited to the tested provider, storage, version and
topology matrix. Keep unsupported options explicit rather than implying parity.

## Phase 6: managed customer administration and isolation

### Work packets

1. Add authenticated control-plane tenant creation and administrator assignment.
   Enforce organization ownership and tenant lifecycle on every management path.
2. Ship customer-admin connection/policy/directory/credential/audit UI with draft,
   test, activate, disable and revision-conflict handling. Keep platform support
   and fleet operations in the private operator boundary.
3. Enforce per-tenant bounded authentication/provisioning/admission and fair
   reconciliation; qualify catalog/Directory/Tenant contention before expanding
   capacity. No deployment-global directory or unlimited tenant metric labels.
4. Retain canonical shared origin. If a later release adds custom domains or
   dedicated customer roots, give each a separate design and qualification gate.

### Acceptance

- Two live tenants with separate Okta connections and one shared GitHub account
  complete onboarding, SSO, provisioning and revocation independently.
- A customer administrator cannot manage another customer's connection, secret,
  policy, SCIM resource, audit or credential approval. Platform diagnostics reveal
  no provider token or private cross-customer account links.
- A tenant admin without a repository grant cannot read its contents. Repository
  Admin/Organization Owner cannot become Tenant Administrator implicitly.
- Cross-tenant search/cursors, profiles, notifications, attachments, forks,
  transfers, retries and worker jobs obey their actual source authority.
- One tenant's failed/slow IdP or provisioning storm does not exhaust the frozen
  admission/resource envelope for the other tenant's ordinary authorized work.

## Phase 7: release and production qualification

Run the exact release image/chart on the frozen managed topology and provider
matrix. Record source SHA, artifact digests, dependency/runtime versions, redacted
provider setup, test inputs, expected/observed results and failed cases. Retain
independent oracles rather than relying on the UI's optimistic presentation.

Required receipts:

- Full affected Rust/UI suites, contract freshness, formatting/lint/build and
  cross-platform checks appropriate to the published surfaces.
- Live github.com OAuth and Okta OIDC/SCIM: enrollment, SSO enforcement,
  assurance, groups, deactivation/reactivation and credential retirement.
- Multi-process revocation, owner handoff/restart, authority outage, secret/key
  rotation, interrupted reconciliation and complete-root restore.
- Adversarial tenant/account/connection/resource substitution across all
  supported transports; preserve private-resource hiding and public reads.
- Frozen capacity/load measurements, fairness, projection backlog recovery,
  audit retention/export and supported operational limits.
- Brokered SAML user journey with verified upstream provenance if SAML support is
  advertised. Entra, Keycloak and GitHub Enterprise Server each need their own
  live supported-configuration receipt; generic OIDC fixtures do not suffice.

Release notes state the admission-based revocation guarantee and in-flight work
limits. Stronger publication fencing needs a separate commit-owner design and
fault proof; do not rename existing late checks into that guarantee.

## Verification commands and evidence discipline

For implementation work, build the embedded UI before server compilation.
Verify the mounted Workspace volume and a writable unique target directory;
set `CARGO_TARGET_DIR` on every compiling invocation. For this worktree:

```sh
npm ci --prefix packages/ui
npm run build --prefix packages/ui
CARGO_TARGET_DIR="$HOME/Workspace/crabbuild-target/crab-8d3b" \
  cargo test -p crab-server --locked --lib auth::http::tests
CARGO_TARGET_DIR="$HOME/Workspace/crabbuild-target/crab-8d3b" \
  cargo test -p crab-server --locked --lib auth::principal::tests
CARGO_TARGET_DIR="$HOME/Workspace/crabbuild-target/crab-8d3b" \
  cargo test -p crab-server --locked --lib auth::scim
CARGO_TARGET_DIR="$HOME/Workspace/crabbuild-target/crab-8d3b" \
  cargo test -p crab-server --locked --lib api::members::tests
CARGO_TARGET_DIR="$HOME/Workspace/crabbuild-target/crab-8d3b" \
  RUST_MIN_STACK=8388608 cargo test -p crab-server --locked --lib \
  api::members::tests::team_access_browser::account_member_browser_changes_commit_and_control_another_users_native_writes \
  -- --ignored --exact
```

Replace the target suffix for another checkout. These are starting suites, not
complete proof; add the new Tenant, Directory, credential, worker and sibling
transport suites according to the actual change. Regenerate shared UI types only
from their Rust owner and run `contracts:check`. Broad/live qualification belongs
in CI or a dedicated environment, not a long local workspace build by default.
The architecture workflow explicitly runs the member-editor browser case and
retains its controlled-provider/native evidence. It rejects a zero-test result;
ordinary library suites skip this ignored case. This gate does not replace live
provider or release-image qualification.

For each packet, retain: changed surface, entry point, owner, caller/callee,
sibling paths, existing versus new tests, old behavior, target behavior and
dependency contract. Review whether the change is the best bounded fix, whether
it removes the replaced path, and whether the claimed proof matches production
wiring. Mark incomplete or blocked evidence explicitly.

## Completion checklist

- [ ] Both deployments use one canonical authorization path.
- [ ] Stable accounts and resource UUIDs survive the approved cutover.
- [ ] GitHub identity cannot bypass customer SSO or deprovisioning.
- [ ] Live Okta OIDC identity and SCIM mapping are qualified.
- [ ] SCIM credentials, directories, enrollment and groups are tenant-scoped.
- [ ] Browser/Git/LFS/PAT/S3/deploy/automation and workers enforce policy.
- [ ] Multi-replica revocation and reactivation match the published guarantee.
- [ ] Tenant A cannot affect tenant B's authority or discover private state.
- [ ] Upgrade, secret rotation, recovery and restore receipts pass.
- [ ] Audit, capacity limits and operator/customer documentation match delivery.
- [ ] Supported providers/topologies and remaining gaps are recorded honestly.
