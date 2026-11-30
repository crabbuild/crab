# Server identity delivery evidence

Status: implementation in progress. Updated: 2026-11-29.
Design baseline: `e72221ba78aaf07b940817321bcc16788fa73cac` on `crab-v2`.
Contract: [identity design](crab-server-identity.md).
Execution: [phased plan](crab-server-identity-plan.md).

Current working tree: **implementation in progress; not deployable or qualified
for enterprise support**.

After resolving `crab-v2` through `6e979d2aa35`, the combined server/CLI/LFS
library test build passed in 378.827s at merge `78828227478`. Its finite selected
run recorded **453 passed, 19 failed and 30 ignored**. The actual native member
editor browser journey passed in 15.996s; CLI/LFS, local replica tests, credential
retirement, retained import, notification/email/watch and Project cases passed.
The executable SHA-256 is
`ce99a1a97a0e4a848e2833a97392ae6328a3bc1c0170d3c860d0ea959d3c01b4`.
These are exact-snapshot receipts, not current-source qualification.

Applied successors keep a separate real-login administrator while tested actors
remain readers/writers; use the supported search query; inspect raw JSON so a
null reservation tombstone survives the RPC boundary; reserve queue publication
intent before testing order fences; preserve the resource certificate's saved
operator reason; and use account UUIDs in the download fixture. A tenant Git
fixture now uses the nonempty storage root required by both deployed validators.
The wrong-client flow test checks actual durable bytes/ETag without trying to
qualify a second provider over the original source. The fresh quarantine path now runs its existing empty resource initializer
after capsule ownership and before Git publication. New native regressions cover
its exact interrupted first pass and retained-lock refusal without rewriting
source. Session and identity-marker readers/CAS writers now share 128KiB/32KiB
serialized budgets; both initial records are checked before any durable write.
Codec regressions cover accepted UTF8/escaped groups, Git-token cleanup and
oversized-write refusal without orphan records. These corrections require a
rebuilt run. A normal product
binary build and remaining ignored deployment qualification remain open.
 Canonical catalog grants, ownership, import authority
and retained-state preparation are implemented. Serving refuses unprepared
retained identities rather than copying them during login.

The combined server, CLI and LFS library test build passed in 150m12s. Its
frozen source/embedded-input manifest SHA-256 is
`4a10b048b37310c265bbb4f5d7d2a5955ab518a0f776f5504eb4f78f60091d2d`;
server test executable SHA-256 is
`0d3461bddb12e219f3cf8a3f3bcef1194bbff6f28b6b4e3aab16f42712cddf07`.
The selected execution recorded **186 passing, 261 failing and 24 ignored**
tests. All failures occurred in shared fixture initialization or native test
inspection: lock certificates preceded the capsule root in two shared helpers,
and one probe exceeded the native page limit. The real browser case failed
before launching its user journey. Seven supplemental cases produced two passes
and five failures at the same fixture initialization boundary.

Source successors initialize the capsule owner before lock certificates and use
complete bounded probe pagination. The credential issuance fence and a shared
credential byte bound are also applied. These changes require a new combined
build and execution; earlier passing tests do not qualify this new snapshot.
Retained email-job owner coverage and retirement of older incomplete preparation
certificates are also applied; their new native regressions await execution.
The successor combined `cargo check -p crab-server -p crab-lfs -p crab
--locked --tests` passed in 829.799s with all 3,548 captured inputs unchanged
and no compiler errors. This is compilation evidence; the corrected fixtures
and new credential/email regressions still require native execution.
A normal product-binary build remains required. Connection lifecycle and
login-context work is staged separately and does not yet enable multi-provider
login in this checkout. Earlier receipts below belong to their named snapshots.

An earlier frozen source snapshot passed `cargo check -p crab-server --locked
--tests` (17m25s) and native library test construction (30m21s). Its exact
workspace/embedded input manifest SHA-256 is
`0423c5ca3ca9f5fdf97aa25cdeb80d9e6889e2f23ae048f4024ddaff56a7c26b`;
archive SHA-256 is
`e9919974db1ef1ed91ab17ebafbbafb4b1dc604bef376aaae16d3b7de110eaa3`;
executable SHA-256 is
`b394004cdf61a0702d2e2f32141f3e18cb8bb59671a142d7c4d3b5987de3bec2`.
That snapshot produced **77 passing, three failing and one ignored** unique
selected tests. Passing proof includes the real controlled-OIDC member editor:
add Bob's UUID, save/reload the native grant, observe his actual label write and
read, remove him, and observe revocation. Two native mTLS handoff cases also
passed, including Tenant bootstrap receipt recovery and restored native reads.
These use isolated local dependencies; they do not qualify live GitHub/Okta,
external object storage or the release image.

The three failures were reproduced against that same executable. Two tenant
fixtures supplied the wrong repository UUID or expected a permission error
where the current public-read boundary returns not-found. The retained import
fixture used an empty root forbidden by deployed storage configuration and
failed before preparation during its actual Git push. Source fixes retain the
wrong-UUID negative case, use the correct UUID for the other tenant's durable
write, preserve the public-route ceiling, and use a valid nonempty import root.
They await execution against a new build; those failures are not passing proof.

Subsequent implementation is outside that frozen snapshot:

- Account-wide UUID suspension and independent provider/client provisioning
  revisions now fence sessions, PATs and S3 keys. Explicit retained-state
  preparation preserves operator holds and the existing SCIM roster; admission
  requires certification. Older credential issuance is retired, without a
  serving fallback.
- Tenant availability has audited private stop/resume, revision checks,
  permanent exact-intent recovery, strict retained-state preparation, and
  human/machine/import admission checks. Already admitted work does not gain
  atomic cross-Cell cancellation; re-enable does not reapprove old credentials.
- Session responses expose the native account UUID. Browser Project drafts and
  pending commands use strict account/local namespaces and preserve older
  envelopes without replay. Eight storage tests and ten scoped browser tests
  passed with mocked transport. UI typecheck, changed-file formatting and the
  production build passed. Canonical full Rust contract verification remains
  part of the next combined native build.
- New repository Project submission receipts bind their digest to explicit
  account/local authority plus command, keeping provider fields as attribution.
  The existing receipt key remains reserved: opaque older digests conflict,
  preventing an unknown old decision from being treated as a fresh submission.
  Native and HTTP account/provenance regressions await the combined build.

The combined current-source `cargo check -p crab-server --locked --tests`
passed after 13m20s, following four provisioning accessor corrections and a
borrow correction in the new retained-Tenant test. Its 2,409 unchanged
workspace/embedded inputs have manifest SHA-256
`43ee7528c0c01f7124b960399c21ae44ea79cd5098c65cb6f6bc7cae5726fb81`.
Native test construction completed after 25m09s. The scoped native/HTTP/browser
run reported **101 passed, two failed and four ignored**. The exact source and
native executable are retained together in
`identity-account-lifecycle-native-snapshot.tar`, SHA-256
`719241fd0944c455ca8398bc3db88d57e9131be2acbb4e5fad006235549a0d87`.
The passing cases include lifecycle preparation, Tenant availability, Project
account retries, retained Git-import recovery, generated browser contracts and
the actual member editor with another account's durable writes.

One failure exposed a production admission bug: after fresh membership refused a
Tenant-bound request, the HTTP boundary could forward the original pre-granted
deploy/local principal. The corrected boundary terminates a current refusal
unless an authorized rename redirect is available. The other failure expected an
explicit false browse capability, although the browse DTO intentionally omits
false values; its exact-lookup sibling includes them. The assertion now checks
that actual wire contract. A new native/HTTP regression also binds a formerly
unbound local repository to a Tenant and checks Git and label refusal while an
independent repository remains writable. These corrections are undergoing a
fresh frozen-source build and the combined behavior run; they are not yet
passing runtime proof.

The next Phase 1 actor, notification and shared-lock patches remain outside the
frozen checkout. They add canonical resource owners, reviewer decision
high-water marks, private-state locators, watch and original-client email consent
preparation, shared typed lock ownership and operator commands. None is included
in the preceding runtime receipt. Active provider selection, verified linking,
Tenant SSO policy, scoped SCIM, deployment recovery and external GitHub/Okta
qualification remain open. No isolated live provider deployment has been
supplied; local implementation continues.

The subsequent frozen admission build completed after 44m50s. Its 25 checks
selected **109 passing, four failing and seven ignored** unique tests, including a
passing real member-editor browser case. Source/executable/log archive SHA-256:
`8438fa676d1efb553d031a5c4c272b2cbca6514e53c65edd4c927a9553a00a63`;
2,409-input manifest SHA-256:
`73f4d6729d34bab3b888219cddf00239f8cc7dd975e21505446ab146a8be5e7d`;
native executable SHA-256:
`93675c0841c30420d4e2a8bdb59760fa06d001df4e6e72fa765df03caf3cd1d1`.
Three failures exposed the same boundary regression: an anonymous private Git
request received not-found before Git could obtain its Basic-authentication
challenge. The refusal now terminates authenticated stale grants while anonymous
Git discovery reaches the existing challenge. A focused HTTP regression exercises
both Git URL layouts before and after supplying current credentials. The fourth
failure used one owner namespace for both the newly bound organization and its
independent local control; the fixture now gives the control a separate namespace
and gives the organization the actual primary namespace. The corrected source
awaits the combined Phase 1 build; these four failures are not passing proof.

The complete-source assembly also includes signed publication snapshots and
bounded retained-plan certification. The signature binds account/local authority,
repository, operation, request UUID and captured tips; caller-selected branch
options remain bound by the publication intent. Unsigned historical requests
require a fresh preview rather than being rehashed under new authority. Existing
queued attempts need their own explicit plan pin or inert retained disposition;
that native integration remains in progress. Passing parse/format checks on these
packets do not establish runtime qualification or active multi-provider login.

The existing `cell-runtime-rustfs` architecture job now explicitly selects the
otherwise ignored account-member browser regression after its native suites.
It retains the source commit, browser version, test log and a structured receipt
with the actual test executable's SHA-256. The receipt requires one compiler
artifact, a successful command and exactly one passing test, so missing/ambiguous
artifacts, command failures and moved tests cannot silently turn the gate green. UI
changes now trigger this workflow. The job uses Node 24, satisfying the published
engine requirement of pinned `agent-browser@0.37.1`, the version used locally;
its documented browser/dependency installer runs before qualification. Local
`actionlint@v1.7.11` and diff whitespace checks pass. Five local receipt-gate unit
cases pass: one test, zero tests, command failure, missing artifact and ambiguous
artifact; mixed non-object JSON from child output is also accepted safely.
Those checks validate evidence collection only. This workflow change has
not run in CI. The selected browser fixture uses a controlled IdP and isolated
native Cells; running within the RustFS job does not make that fixture a live
GitHub/Okta, multi-replica or release-image receipt.
The installed browser driver passed a local isolated-session launch, exact
`about:blank` URL readback and owned-session close. This checks the execution
dependency only; the product browser journey still awaits the native executable.

A local RustFS qualification preflight found Docker and the exact CI ARM64 image
available, but container startup refused the Workspace bind path: the existing
Colima VM exports only the home directory. No RustFS container was left behind,
and the generated fixture credential file was removed. No provider test ran.
Local object-store qualification needs the Workspace volume exposed to its test
VM or the existing dedicated CI environment; the native build and controlled-IdP
cases continue independently. This does not change the missing live IdP gate.

The captured library test build completed after 225m54s. Its nine scoped filters
reported **44 passed, 6 failed, 3 ignored**. Principal tests (11), member HTTP/native
tests (16, plus 2 ignored), repository account access (2), transfer (3, plus 1
ignored), visibility (1), deletion (2) and real-listener S3 preparation (1) passed.
Catalog identity model tests passed 6 and failed 4; private catalog HTTP tests
passed 2 and failed 2. These receipts qualify only the archived inputs, before
the later import/tenant/composite-gate packets.

The model failures reject `application: "CellReady"` in the manually frozen
fixture. Both `v2.0.0-alpha.1` and the `crab-v2` design baseline mark
`RepositoryApplicationState` with `serde(rename_all = "snake_case")`; its actual
retained wire value is `cell_ready`. The private conversion case uses the same
invalid fixture. The separate maintenance case fails during SCIM-enabled login:
`AuthState::effective` denies unknown/unprovisioned subjects when SCIM is enabled,
and sibling SCIM tests provision Alice before signing in. Correct those fixture
preconditions against their original contracts; do not add a production alias
or bypass provisioning to accommodate them. Both fixture corrections are now
applied in source, with Alice provisioned through the real SCIM handler before
login. Catalog preflight now validates the unchanged application-state spelling
before offering identity conversion; a negative regression preserves source bytes
and refuses CamelCase, unknown and null states. The conversion test also compares
the preserved application field. A compiler/Serde probe using the exact tagged
and baseline enum definitions and archived server dependency artifacts confirms
`cell_ready` serialization and CamelCase rejection. These source corrections
pass the current compilation check; native execution remains pending. The probe
is dependency contract evidence rather than a server-runtime receipt.

The module-layout audit normalized fourteen task-introduced parent modules to
`<component>/mod.rs`, preserving their exact contents and logical Rust module
paths. Child-module resolution and scoped formatting pass; documentation references
were updated. The queued contract guard now resolves the archived paths through
the verified move map. Only its waiting helper was superseded for that update;
the tracked Cargo/rustc build and native-test runner continue unchanged. No Rust
behavior qualification follows from this layout check.

A later private catalog packet adds explicit original-owner claims for unbound
personal namespaces whose owners are absent from the retained member list. A
claim must reproduce the preserved namespace under the exact original issuer,
name one retained unbound repository and resolve through existing Directory
origins. It cannot override an explicit owner or create a member grant. Claims
are canonicalized and bound into the preflight digest and committed receipt;
changed/omitted claims refuse replay. Catalog request/CLI input is bounded to
8 MiB; other identity commands retain 32 KiB. The namespace recipe was checked
against the `crab-v2` baseline and an independent `b3sum` golden. It is absent from
the alpha tag, so this is a retained development-data recovery boundary, not a
claim that that tag shipped derived personal namespaces. Model and private/native
HTTP tests pass the current compilation check but remain unexecuted. The archived binary
does not qualify this new receipt shape or recovery path.

A later source packet replaces personal import-job provider-key scopes with
account UUIDs and explicit local authority; organization scopes retain their
organization UUID. Version-2 job documents bind the scope and persist the
actual destination repository UUID. Resume reads that saved UUID rather than
recomputing it from the new scope. Scope mismatch and invalid destination state
fail closed. Current source uses one version-2 serving path; no legacy lookup or
read-time copy is present. Private `inspect-imports`, `prepare-imports` and
`import-preparation` now implement explicit frames of at most eight version-1
jobs in source. They resolve existing origins/creator UUIDs, refuse active leases,
pin source bytes and configuration, preserve the old destination recipe, and
retain original objects. A durable intent precedes copying; the new reader and
worker verify frame completion before using a copied job. Exact retry recovers
the receipt. Catalog and worker preparation now share configured-source
fingerprinting with this path, preserving their existing derivation domains.

Import discovery now has private HTTP and CLI source wiring. Each request scans
the entire unordered original prefix and retains the lexicographically smallest
eight entries after a validated cursor, plus one lookahead. It reports opaque
account hashes without guessing their owners and refuses invalid keys, listing
errors or cancellation. Tests cover reversed listing order across nineteen jobs,
a late provider error, cancellation, key refusal and the private/public boundary.
The later coverage packet streams the existing strict preparation receipts and
checks each selected source's bytes/configuration and current copied target. It
reports unprepared, pending, source changed/mismatched, target missing or prepared.
Completed copies require the same original key and current target
scope/destination/frame; later legitimate worker updates remain valid. Two
completed owners conflict, while an interrupted competing intent cannot hide a
completed copy. No extra identity database or read-time enrollment is introduced.
Tests add missing/changed/foreign-source refusal, post-preparation target progress,
competing intent/owner cases and real private-router coverage after preparation.
These source additions pass the current compilation check; native execution is pending.

**Complete authority coverage and upgrade qualification remain open.** Discovery is not a
consistent snapshot while original writers run. A later import certificate
source packet now persists bounded CAS checkpoints for two complete ordered
passes through the old job namespace. Each selected key binds its original byte
digest, strict preparation frame and preserved destination. Count drift or a
different second-pass digest refuses completion. Calls require explicit drained
writer acknowledgement and a currently registered operator; acknowledgement is
an operational condition, not an automatic fence against an old binary.
`certify-import-inventory` and `import-inventory-certificate` expose this private
workflow. A repeated revision recovers one durable transition rather than
advancing twice. Unit regressions cover nineteen jobs across both passes,
concurrent/lost replies, changed counts/bindings, missing coverage, cancellation
and drain refusal. A private/native HTTP case covers status, replay, completion,
public-route isolation and no enrollment. All are authored and unrun. The import
certificate now feeds a composite catalog/import admission owner in later source,
as detailed below. Other retained identity authorities still need their
complete-source proof.

`server/identity_preparation/` now owns one readiness signal with independent
catalog/import bits. Startup refreshes the import check inside the supervised
recovery future, keeping shutdown/private management available. Catalog
installation refreshes import state even when its version is unchanged; its
successful catalog bit cannot clear an import fence. A later valid equal-version
catalog read can recover that bit after a transient read failure. Catalog refresh
closes its bit on unreadable/outdated authority. HTTP, both S3 admission stages,
private readiness and background application startup use the same composite
signal. Fresh namespaces need no migration write; any retained legacy key needs
the matching complete certificate. Pending, corrupt and wrong-source certificates
refuse admission. Original-client fingerprinting moved unchanged to
`server/identity_source.rs`, shared by runtime and private preparation.

The import owner serializes probes and certification with a per-process async
lock, so a pre-write observation cannot replace a newer maintenance fence.
Certificate replay checks operator registration after acquiring that lock. Other
replicas discover durable state through refresh; no atomic fleet/in-flight fence
is claimed. Native HTTP regressions cover real catalog advancement while imports
remain pending, both completion orders, a fresh readiness observer, corrupt
certificate refusal, liveness/private diagnostics and a real label write after
release. A deterministic lock regression covers stale-probe exclusion. The real
SigV4 listener case now prepares and certifies a retained import before actual
S3 write/readback. The retained publication test now writes original Git content
before introducing its frozen source job, completes certification before public
resume and checks the same UUID and bytes through stock Git clone. These tests
pass the current compilation check; native execution is pending. The archived
executable predates this readiness owner and cannot qualify it.
The worker missing-account fixture also now uses
an independent unenrolled identity because the canonical member harness registers
Bob. Do not open this tree for retained traffic. The running catalog snapshot
predates these packets and does not qualify them.

## Current boundary

Phase 0 source/release inventory and Phase 1 native Tenant authority are in
progress. Tenant bootstrap/account administration is private management work.
A later source packet now uses active Tenant accounts in shared repository
admission and discovery, as detailed below. It passes the current compilation
check but remains unqualified at runtime and
does not complete tenant authorization across every action or credential.
Directory format-3 preparation separates account UUID storage from retained
qualified provenance. Private immutable organization binding is wired through
tenant administration and native organization ownership. Tenant/platform connection
drafts and immutable connection UUID ownership have private administration.
Connection-qualified account bindings have an explicit operator preparation/recovery
path and bounded retained-origin copy with an explicit maintenance fence.
Verified browser linking,
account-based grant conversion, connection-aware login, tenant SSO, scoped
provisioning and credential enforcement remain implementation work.
No self-hosted enterprise or managed multi-tenant support claim follows
from this first substrate change.

The native admission audit led to `tenant::GetEligibility` (read operation 5),
which returns only the supplied credential account's active boolean.
`tenant::GetAccount` remains administrator-only. `auth::tenant_access` reads the
immutable Organization binding and that narrow eligibility result; shared
membership and independent catalog listing both cap human grants with it.
Private fork snapshots check their source and distinct destination organizations;
public fork snapshots already carry their own governing organization. Missing
authority refuses rather than inventing an unbound tenant. The HTTP boundary no
longer skips membership for local trust. Public-only projection removes identity
and grants while preserving repository scope and the original public-read
ceiling, including across a later refresh. Import role/property/publication
checkpoints also validate their captured account and current eligibility.

New native tests cover ordinary eligibility versus protected admin reads,
unknown-account no-enrollment and independent tenant revocation. Principal tests
cover public projection and Git-token scope refusal. Real private/native HTTP
tests create two tenants/repositories and check direct Admin denial, enrollment,
native writes, old Git credential denial, hidden discovery and continued writes
in the other tenant. A public-repository case checks anonymous reads, removal of
the ineligible admin's mutation authority and hidden member settings. All are
authored and pass the compilation check, but remain unexecuted; they are not
runtime qualification receipts.

A subsequent dispatch audit found the initial eligibility ID collided with the
existing Tenant connection-draft read. Eligibility now has distinct read ID 5;
draft reads retain ID 4 and their admin check. Tenant dispatch denies unreachable
patterns at compilation so a later ID collision cannot silently select another
authorization boundary. The native regression now writes a real draft, checks
ordinary eligibility while refusing the non-admin's draft read, and verifies the
administrator still reads the exact draft. An isolated compiler probe extracted
the current Tenant IDs and dispatch arms: the distinct IDs compile and dispatch
separately; restoring the collision fails compilation under the new lint. The
probe preserves the source's type visibility and is static compiler evidence,
not a native-runtime receipt. A source inventory of literal operation IDs found
no other production candidates sharing a read or mutation ID within the four
native owners; it does not cover nonliteral IDs or replace runtime tests.
The complete crate fix and extended regression pass the compilation check but remain unexecuted;
the archived build predates the eligibility operation.

The next source packet applies that eligibility cap to UUID-addressed repository
visibility, deletion and transfer authority. Transfer consent checks the source
tenant and any organization recipient's tenant; incoming offers and the pending
badge apply the same checks after recipient authority. Shared lifecycle policy
now lives in `api/repository_transfer/authorization.rs`. Native HTTP regressions
are authored for an ineligible Organization Owner/direct repository Admin and a
deactivated personal transfer recipient. These changes pass the compilation check
but remain unexecuted; the archived test build does not qualify them.

Organization HTTP authority now requires the governing organization UUID and
checks current tenant eligibility without supplying a role. Its callers include
profile/member/invitation administration, teams, projects, properties, policy,
automation administration, audit, creation and review-team lookups. The project
viewer rechecks the captured account before either member or guest authority;
discovery filters native member/invitation landings before returning associations.
Local installation trust cannot acquire bound-tenant authority through its
registered operator profile. Selected queued policy/team/member/creation writes
also repeat the check after acquiring their lease. This is admission and late
checkpoint enforcement, not atomic cancellation across native Cells.

The two-tenant native HTTP test now first creates a real team as an eligible
Organization Owner and confirms eighteen organization surfaces return 200. After
tenant deactivation, those same paths, handle lookup, an exact team submission
replay and a profile edit must refuse. Alice's independent eligible session reads
unchanged durable organization/team state, while Bob still writes in the other
tenant. The transfer regression also hands off tenant administration and checks
that the original requester loses historical offer access after deactivation.
All these additions pass the compilation check; execution still requires the
current-source native executable being built.

Notification delivery, tenant SSO/credential approvals and scoped SCIM remain
incomplete. Independent machine grants retain their
existing lifecycle pending tenant service policy. Reactivation does not yet
require fresh tenant credential approvals. The entire working tree remains
unqualified; the running archived binary predates this packet.

Current source also carries account UUIDs in human sessions and Git/PAT/S3
credentials, with UUID-owned PAT/S3 indexes. Its earlier snapshot passed scoped
authentication qualification. The later grant/preference packet passed its
affected suites, and UUID-native profile writes passed their scoped checks.
Saved inbox filters follow the same UUID authority and passed their scoped
qualification. The subsequent direct catalog grant conversion is in progress;
lifecycle revisions still retain provider-key dependencies.

There is no isolated live GitHub/Okta test deployment available for this goal.
Local implementation and protocol/native qualification continue; live provider
and production release gates remain open.

## Remaining priorities and completion criteria

The order below follows the dependencies in the eight-phase plan. Passing one
row does not close later rows or establish enterprise support.

| Priority | Remaining work | Completion evidence |
| --- | --- | --- |
| 1: qualify the current source | Archived build/tests and canonical browser contracts/UI checks are recorded above. Complete the stable current-source check, correct any remaining failures, then run the later native and real browser cases | Exact source/artifact receipts; native catalog/member/lifecycle/transfer/import tests; real member-editor save, durable reload and another user's native write/denial |
| 2: complete account authority and cutover | Convert remaining author/reviewer/edit/queue, notification/email/watch, LFS lock and browser-draft authority; separate lifecycle/logout from provider keys. Finish the aggregate retained-source certificate and serving admission gate | Fresh and retained installs preserve account/resource UUIDs and historical attribution; interrupted preparation resumes; incomplete or ambiguous inventory keeps serving closed |
| 3: activate connection-aware authentication | One runtime login path for platform GitHub OAuth and tenant Okta/generic OIDC, revision-bound flows, explicit verified linking, connection activation/disable and session trust scope | Controlled-provider protocol tests plus real GitHub/Okta callbacks, key rotation and restart; colliding subjects/email and callback substitutions cannot merge or swap authority |
| 4: finish tenant policy on every path | Required SSO and freshness, organization administration, discovery and delivery, PAT/S3 tenant approvals, narrow Git credentials, deploy/automation policy and execution-time worker checks | Browser, GitHub API, Git/LFS, SigV4 S3 and delayed workers obey the same tenant restriction; A's revocation leaves B usable; reactivation cannot revive retired approvals |
| 5: replace global provisioning with scoped SCIM | Tenant/connection-bound credentials, explicit OIDC/provisioning mapping, enrollment and managed teams, durable deactivation fences and resumable reconciliation | Okta assignment, PUT/PATCH, Group Push, deactivation/reactivation and retry after crash; guessed IDs/paths and colliding external IDs cannot cross tenants |
| 6: deliver self-hosted operation | Bootstrap/apply/status, provider/callback preflight, documented container/chart secrets, private audited recovery, complete-root upgrade/backup/restore | A clean install completes login, provisioned access and stock Git write; a retained install upgrades safely; restore stays contained until revocations reconcile |
| 7: deliver managed administration | Customer-admin connection/policy/directory/credential/audit UI, platform/customer separation, bounded admission and fair reconciliation | Two tenants with separate IdPs and a shared account remain isolated; one tenant's failed IdP or provisioning load does not prevent the other's authorized work |
| 8: qualify the release artifact | Run the exact image/chart across the frozen provider, storage and replica matrix; collect CI, fault, capacity, security and recovery receipts | Live GitHub and Okta OIDC/SCIM journeys; multi-replica revocation/restart, authority outage, secret rotation and restore; recorded artifact digests and supported limits |

The critical end-to-end journey is: bootstrap or upgrade, GitHub login, explicit
Okta link/tenant SSO, SCIM enrollment and team projection, browser and stock Git
write, PAT/S3 access where allowed, deactivation, denial on every replica and
transport, continued access in another tenant, then reactivation requiring fresh
authorization. It must exercise real durable state and survive restart. The
self-hosted and managed deployments need separate receipts for that journey.

No live test deployment is currently available. That prevents closing the live
provider and deployment gates; it does not prevent the local implementation and
controlled-provider/native qualification above. Optional provider claims such
as brokered SAML need their own live proof before advertisement.

## Release contract inventory

The local release inventory contains `v1.0.1` through `v1.2.4` and
`v2.0.0-alpha.1` (20 tags total). Checking tracked server paths across those tags
found these surfaces under `v2.0.0-alpha.1`:

| Tagged surface | Cutover obligation |
| --- | --- |
| `crates/crab-server/src/config/mod.rs` | Explicit configuration conversion/refusal before replacing the single identity client |
| `crates/crab-server/src/auth/mod.rs`, `src/auth/state.rs`, `src/auth/git_tokens/` | Account for session/Git state and credential reissuance; do not silently widen authority |
| `crates/crab-server/src/cells/directory/accounts/schema.sql` | Preserve account UUIDs and qualified identity provenance through explicit preparation |
| `crates/crab-server/src/cells/directory/migration/` | Preserve the existing format-1-to-format-2 upgrade boundary when introducing another retained format |
| `crates/crab-server/src/catalog/mod.rs` (catalog schema 3), `src/config/mod.rs` (`RepositoryMember`, `RepositoryGroup`) | Explicitly convert subject grants and provider-key ownership; preserve catalog repository UUIDs and retained grants before account-based serving |

No matching SCIM, PAT, S3-key or organization-automation source path was present
in those tags. A content search of the tagged server source for `scim`,
`personal.token`, `crab_pat_` and `crab_automation_` also found no matches in
`v2.0.0-alpha.1`. This scopes the inventory; it does not justify deleting
retained deployment data or assuming every similarly named external service is
unshipped. Recheck renamed paths, public wire formats and new tags at cutover.

Reproduce the inventory with `git tag --list --sort=version:refname`,
`git ls-tree -r TAG -- crates/crab-server/` and bounded `git grep` against each
relevant tag. Review the real serialized owner and callers before changing a
contract; filename presence is not a complete compatibility proof.

## Owner and consumer map

| Authority | Entry/caller | Callee/sibling surfaces | Proof required |
| --- | --- | --- | --- |
| Identity connection | `auth/http/`, `auth/transport.rs`, server config | Durable flows, back-channel logout, session mode/UI | Two issuers, connection replacement, key rotation and mix-up rejection |
| Directory account | Registration/profile APIs and private bootstrap | Directory lookup/search, organization membership, reviewers and attribution | Stable UUIDs, explicit linking and bounded retained-state preparation |
| Tenant | Private management/CLI, native Tenant class | Typed Cell client, runtime registry, transactional receipt and audit | Native restart, cross-tenant denial, last-admin concurrency and replay after removal |
| Repository grant | `app::membership`, HTTP boundary | Catalog, Organization teams, Git/LFS, S3 and GitHub delegation | Current grants plus tenant restrictions on every transport |
| SCIM lifecycle | Bearer machine routes | Accounts, durable User/Group intents, native team sync | Connection-scoped revocation and recovery without unrelated tenant effects |
| User credentials | Git token/PAT/S3 issuance and authentication | Current account revision, target UUID, tenant approvals | No scope widening, no reactivation of retired approvals |
| Service/worker authority | Deploy/automation, import and auto-merge | Current owning organization/repository and late publication | Independent service lifecycle and execution-time reauthorization |

Reproduce the remaining consumer search with `rg -n 'auth\.issuer\(\)|\.issuer\(\)'
crates/crab-server/src` and separately search identity/subject field consumers.
The latter includes historical provenance and tests, so raw file counts do not
establish which live authorization paths have been converted.

| Remaining coupled surface | Current dependency to replace together |
| --- | --- |
| `config/mod.rs`, `catalog/mod.rs`, `catalog/read.rs`, `catalog/membership_changes.rs` | Account UUID grants and explicit owner authority are implemented but unqualified; group grants still require connection qualification. Catalog schema-3 preparation and test/frontend cutover remain open |
| `catalog/transfer.rs`, `catalog/deletion.rs` | Account requester/recipient authority and deletion retry authority are implemented; retained restoration/replay proof remains open. Historical deletion attribution is preserved separately |
| `auth/principal/mod.rs`, `app.rs` | Direct/organization grants now use the credential UUID in source; groups and lifecycle retain the original-provider boundary. Fresh native account presence and credential ceilings remain required |
| `repository/access.rs` | Organization/fork-creator targets and personal namespaces now use account authority; retained review-routing/history projections still use provider keys |
| `api/members/roster.rs`, `api/organizations/collaborators.rs`, `api/pulls/reviewers/` | Rosters and collaborator removal now retain account UUIDs without read-time enrollment. The retained reviewer/request author projection still needs its UUID conversion |
| `cells/repository/models.rs`, `api/pulls/`, `api/edit_history/`, check/review ownership | Recorded authors retain issuer/subject; author-based edit, review, queue and retry decisions still compare those values. Convert authority to account references while preserving historical provenance and submissions |
| `git_import/authority.rs`, `git_import/jobs/mod.rs`, `api/pulls/auto_merge/worker.rs` | Current import reservations pin account authority and preserve the original member creator UUID; personal import-job UUID/local scopes and pinned destinations are implemented later in source but unqualified; bounded retained-job preparation is implemented later in source but unqualified; full inventory/admission coverage remains open. Auto-merge/cleanup UUID workers still need tenant execution restrictions |
| `auth/state.rs`, `auth/accounts.rs`, `auth/account_credentials.rs` | Human credential ownership/indexes now carry account UUIDs in current source; lifecycle revision and logout lookup remain provider-key scoped. Connection trust, account authority and tenant approvals still need distinct owners |
| `auth/scim/store.rs`, `auth/scim/groups/store.rs`, `cells/organization/teams/sync.rs` | Provisioning currently shares the server issuer/global account revision; scope User/Group identity and revocation to the immutable tenant connection before tenant lifecycle enforcement |
| `api/notifications/`, `cells/directory/notifications*`, repository collaboration watches | Saved filters now use credential UUIDs; inbox recipients/triage, subscriptions, email verification and author filters still retain provider-key authority. Convert their persisted routing and retry identities together |
| `git/lfs/locking.rs` and receive lock checks | Retained lock owners are still provider subject strings. Convert ownership and prepare retained lock records before enabling multiple identity providers |
| `packages/ui/src/app/index.tsx`, project `journal.ts` and `draft-storage.ts` | Browser account keys still combine issuer/subject. The alpha tag persisted project drafts and submissions under those keys; UUID/session-trust cutover needs explicit recovery before replacing them |

Read callers, persisted shapes and sibling publication paths before each cutover;
authentication-only edits would leave these live assumptions behind. This map
records outstanding work, not proof that the current runtime supports it.

## Retained LFS authority boundary

The alpha tag stores an opaque `LockRecord.owner` string at
`{prefix}/lfs/locks/{blake3(path)}`. Server lock creation supplies the provider
subject; verification, ordinary unlock, and the final receive lock check compare
that same string. The shared store preserves the lock ID and tombstone on retry
and checks both owner and ID before releasing. These are retained ownership and
recovery contracts, not display fields.

The independent Crab CLI also reads/writes this namespace using its own lock
manager and Git identity. Changing only the HTTP adapter to write UUID strings
would leave receive, CLI, and retained locks with incompatible authority. A
UUID-looking old subject cannot establish a new account owner. Preparation must
bind the original source, resolve each owner explicitly, preserve path/ID/time,
expiry and released tombstones, and retain the publication lease/CAS ordering.
Mixed old writers must be drained before conversion. The shared lock mechanics
should retain ownership of atomic release and stale-ID rejection; a server
migration must not copy those mechanics into a second lock store.

Evidence: `crates/crab-server/src/git/lfs/locking.rs` create/verify/unlock,
`crates/crab-server/src/git/receive/publish.rs` final lock check, `crates/crab-lfs/src/lock.rs` persisted record and CAS release,
and `crab/src/lfs/lock.rs` / `crab/src/cmd/lfs/locks.rs` direct-storage caller.
The alpha tag contains the server and shared persisted shapes. This boundary
remains unconverted and prevents a multi-provider support claim.

## Native Tenant contract in this slice

Each `Tenant` Cell has a distinct UUID/native namespace, explicit private
initialization, registered first administrator, versioned account eligibility
and membership incarnations. An account reactivation advances its incarnation.
Administrative changes retain at least one active administrator; later SCIM
deactivation must use its separately governed lifecycle path rather than this
manual-administration guard.

Current administrator authority is checked before transport receipt replay.
Account changes, revision advancement and audit events commit in the same native
transaction. A cross-tenant actor UUID alone cannot grant administration.
Native class/name checks and target-bound receipts apply to the new class too.
Directory format 3 explicitly prepares retained formats 1 and 2 in bounded
transactions. Accounts, optional profiles, immutable issuer/subject provenance
and enrollment reservations preserve their UUIDs. The tagged in-progress
format-2 migrator owns its partially renamed source tables: finish it with the
previous binary before upgrading. Serving operations fail closed until format 3
is ready. Native tests cover both source formats, restart/replay, maximum-width
identities, invalid-source rollback and pending-upgrade refusal. The format-3
snapshot suite passed; the later preparation index still needs current-source proof.

An Organization's canonical tenant binding is one immutable KV document, written
with its audit event in the Organization transaction. Private management first
admits the actor as a current Tenant administrator; native Organization authority
then requires current ownership before receipt replay. Rebinding to a different
tenant conflicts. No Organization/catalog SQL conversion is required for this
additive private preparation operation. Runtime admission still does not consume
the binding. Tenant enumeration/projection and tenant security audit of the
cross-Cell preparation remain work; do not infer a cross-Cell atomic transaction.

Dependency proof: Cellar 0.1.2's `application/storage/transaction.rs`
`Storage::transaction_sync` commits the callback atomically and rolls errors back;
`application/mod.rs` `Registry::cell` rejects duplicate native classes. Crab's
`cells/application.rs` retains that transaction and the SDK output durability
gate, authorizes Tenant calls before receipt replay, and dispatches by the target
class. This does not supply cross-Cell transaction or publication fencing.

## Qualification ledger

### Connection configuration preparation

`auth/connections/` owns validated OIDC/GitHub client configuration for the new
connection path. Private Tenant draft writes reserve the UUID's immutable owner
through `cells/directory/connections/mod.rs`, then save versioned configuration and
audit in the Tenant transaction. The reservation is retryable by its tenant and
cannot be transferred. These are separate commands: an interrupted creation can
leave a reserved ID without a draft. Reading checks the Directory owner as well
as current Tenant administration. Existing tagged Directory SQL formats need no
additional conversion for this new KV namespace; ordinary readiness gates still
require Directory format 3. Ownership is explicitly `Platform` or a named Tenant;
binding records retain that scope. Platform drafts live in Directory, where their
ownership reservation, configuration and audit commit atomically. Tenant drafts
remain in Tenant. Both use the same configuration/draft contract in `auth/connections/`.

Private platform administration includes an explicit import from the running
tagged client's configuration. It copies issuer/client/protocol/endpoints and
mounted secret references, not credentials, canonical origin, state keys or SCIM
bearers. Relative legacy references retain process-working-directory semantics
as absolute paths. Importing a draft does not choose a primary connection, migrate
identities/grants, change provider registration or activate login.

The new Tenant/connection/binding paths are absent from `v2.0.0-alpha.1`; this
unreleased change replaces its earlier tenant-only locator with one explicit owner
record. There is no compatibility reader for that intermediate development shape.

Drafts contain mounted secret-file references, never secret values. Only private
operators use this API. There is no customer-facing filesystem-path input. Draft
validation checks protocol shape, bounded URLs/client IDs and absolute references;
it does not read secrets, discover an IdP or provide outbound network isolation.
Activation and actual connection resolution are not implemented. The tagged
single-client configuration remains the current login owner pending explicit
conversion and replacement, rather than becoming an automatic draft fallback.

Native/HTTP tests cover persistent UUID ownership, revision conflicts, updates
with audit, cross-tenant conflict, invalid configuration before reservation,
restart, receipt recovery and denial after administrator removal. Execution is
pending. Initial-client runtime/configuration conversion, binding conversion,
verified linking and account-based grants remain Phase 1 work. Additional native
tests cover platform atomic rollback and restart; HTTP tests cover OIDC/GitHub
imports, retained secret references, ownership conflict and separate bindings for
matching platform/customer claims. Import/activation is not a provider qualification.

### Qualified account binding preparation

`cells/directory/identities/` owns immutable `(connection, issuer, subject)` account
bindings, active/version/incarnation state, canonical records, lookup/account
indexes and transactional operator audit. Indexes contain binding UUIDs and read
the canonical record; history retains snapshots. Retirement preserves the account
reservation. Rejoining increments the incarnation, rather than reusing a retired
approval's identity version. No email field participates in this mapping.

Private `identities` CLI/management operations require an explicit existing
account UUID, registered operator attribution, observed draft version, exact draft
issuer and operator reason. Tenant-owned connections additionally require current
Tenant administration. Platform configuration remains private operator authority.
The Directory transaction checks account/connection
existence and binding CAS; Tenant configuration admission is a separate read,
not cross-Cell atomic revocation. Audit captures the asserted operator actor,
reason and observed connection version. This privileged operator path is not a
public verified-account-linking API and does not provide fresh login proof.

Private `identities lookup` now exposes the existing exact qualified lookup to
operator recovery/preparation. A retired binding remains visible as a reserved
mapping; lookup makes no writes and does not create, reactivate or authorize an
account. HTTP tests cover absence, exact match, a different connection with the
same issuer/subject, and the retired reservation. These tests passed in the
earlier account-runtime snapshot; current-source native regression is pending.

Prepared bindings do not yet participate in runtime sign-in/grants/credentials.
Retiring a prepared binding does not revoke the legacy client's sessions.
Fresh-proof linking, enrollment, initial-client runtime conversion,
last-usable-login protection for user unlink and runtime trust-scope enforcement
remain required. Operator recovery and user unlink must retain distinct authority.

Native tests cover equal issuer/subject under distinct connections, immutable
account ownership after retirement, reactivation incarnation, restart/receipts,
bounded account pages and unrelated-account isolation. HTTP tests cover visible
write/read/list/audit, connection-version mismatch and retarget refusal. Execution
is pending against the latest source.

### Retained initial-client preparation

The private `identities inspect-catalog` path now reads bounded raw schema-3
JSON. Ordinary serving accepts only schema 4. The inventory covers direct grants,
explicit personal/fork owners and creators, transfer requesters/recipients,
explicit deletion requesters and archived grants. Retirement attribution remains
historical; it is not treated as a human grant. Bare grant subjects use the exact
original configured issuer. Immutable Directory origins must already exist;
missing/foreign origins and archived-account conflicts stop conversion.

Pages contain at most 50 requirements. Their digest binds the complete original
bytes and original-client fingerprint, including protocol, issuer, client,
endpoints and mounted secret references. The operator must verify the historical
source before starting; a fingerprint alone is not historical proof. Pending
membership changes and audit must finish with the original binary first.

The new `identities prepare-catalog` command takes `expected_catalog`,
`expected_source`, a registered operator UUID and a reason. It resolves all
requirements through native reads in batches of 100, validates the complete
schema-4 result and verifies ready native repositories before the sole catalog
CAS. The 8 MiB catalog limit stays in force. The atomic write advances the catalog
version and saves a private receipt containing source/catalog/mapping digests,
operator, reason, version, time and binding count. It preserves resource UUIDs,
addresses, prefixes, grants, provenance and historical audit objects. Exact retry
recovers the receipt; a changed request conflicts. `identities catalog-preparation`
reads status/receipt. No account registration, email linking or serving fallback
is part of this operation.

Retained derived personal addresses are preserved. Preparation alone verifies the
old namespace recipe against an original member identity and stores its explicit
account owner; runtime no longer infers ownership from an address. An unbound
namespace without that evidence currently refuses preparation. The separate
operator recovery path for that case still needs implementation and proof.
Original local mode has explicit local authority; it cannot substitute for a
missing enterprise account.

Schema-3 startup selects public maintenance while retaining native/private
management access. Public APIs, Git, OAuth callbacks, SCIM and the catalog S3
listener are gated; liveness and logout remain available. Application background
workers wait for native verification/materialization of the converted catalog.
The standalone S3 gateway keeps its independent lifecycle/policy. Coordinating
all replicas, source inventory and complete-root backup/restore remain release
gates. Raw fixtures and private/native HTTP tests pass the current compilation
check; native execution is pending. This is not a deployment procedure or a
qualified upgrade yet.

That report is not a complete source-registration inventory. In
`v2.0.0-alpha.1`, login stored the provider identity without Directory enrollment;
pull creation with empty assignee selection reached Repository `CreatePull`
without registering its author. A former contributor can therefore remain in
historical author/worker authority while absent from current catalog grants and
Directory. The next cutover must inventory and explicitly resolve those trusted
source keys before fencing registration. Service attribution must remain
non-human. The current private copy does not perform that repository inventory
or implement recovery from an incomplete pre-fence inventory; that gate is open.

The explicit private `identities prepare-configured-client` command requires
an imported Platform draft matching the exact running client. Directory pins one
immutable source and original operator attribution. A covering issuer/account
index bounds a batch to 50 retained origins plus one continuation row. Existing
matching bindings are preserved; an inactive or differently owned binding refuses
the whole batch. New bindings, audit, revisions and checkpoint commit together.
Restart/status/retry retain the cursor, UUIDs and source configuration.

Beginning this maintenance operation fences new account origins for the source
issuer. Existing lookups remain available; other issuers are unaffected. The fence
and source-client immutability remain after copy completion until the eventual
canonical authority cutover removes the old origin creator. No per-request legacy
fallback or automatic binding import is added. Drain public writers and back up
authority first; this is preparation code under development, not a completed
upgrade procedure. Catalog grants, missing-source registration diagnostics,
credential/state reissuance and runtime cutover remain open.

Native tests cover a 51-account restart/replay, UUID preservation, unrelated
issuer isolation, new-origin/configuration fencing and all-or-nothing conflict
rollback. OIDC/GitHub private HTTP fixtures exercise source matching, visible
status and the preserved target account. The preparation snapshot's 24 Directory
tests passed. Its private HTTP suite passed four tests and failed the stale-source
case: native `Invalid` reached the product's generic RPC-error boundary as HTTP
502. Preparation now returns typed source/binding decisions so expected operator
conflicts map to 400/404/409 while native RPC errors retain their existing policy.
The test's expected 400 response is unchanged; current-source execution is pending.

### Account-bound runtime credentials

Verified OIDC/GitHub callbacks now register the exact provider key through the
native Directory before session creation, after checking the current lifecycle
hold. Directory must be prepared already. Sessions retain the returned account
UUID, and session/marker validation checks their agreement on every durable read.
Both records use format 2 in new account-session namespaces. Cached validation
rejects a mismatch between parent and marker account UUIDs. The current configured client is still
the only runtime provider; this registration does not activate a connection draft.

Git credential format 3 pins its issuing account as well as its repository UUID
and parent session. Parent attachment/revocation checks account equality. PAT/S3
format 2 stores the account UUID, indexes credentials by UUID, and uses UUID
ownership for limits, list and revoke. Provider identity stays as attribution and
the existing lifecycle revision key, pending its separate replacement. Human
credential principals expose that stable account internally; service principals
do not gain a human account from their attribution strings.

The tagged `v2.0.0-alpha.1` Session/StoredSession contains no account UUID or record
format. The new session namespaces have no reader for those unbound credentials.
They require fresh sign-in; Git credentials and retained PAT/S3 state require
reissuance. Uniform serving peers and backed-up authority are required. Older
cookies do not block new session creation, and no credential silently receives
new authority during conversion. This is source work under qualification, not a
completed retained-deployment upgrade or mixed-version support claim.

Tests cover current OIDC/GitHub login → native account registration → stable UUID
on relogin; session/Git reload and mismatched account refusal; retained-session
reissue; PAT/S3 UUID-owned list/revoke and unrelated-account denial. Fixtures now
prepare Directory before ordinary login. The explicit unprepared test verifies
sign-in refusal before preparation, replacing the old assumption that a session
could be issued without any Directory account. Runtime account-bound tests and
the catalog preflight passed in the account-runtime snapshot: 64 auth tests,
24 native Directory tests, three catalog model tests and one private catalog
HTTP test. Three auth tests requiring manual/external fixtures were ignored.
The five private Tenant tests also passed, including the unchanged stale-source
HTTP 400 expectation after the typed preparation fix. Later source packets still
require a fresh build.

### Account grants and preferences

Current source resolves organization grants, organization management callers,
GitHub viewer identity and named-user review dismissal from the credential's
account UUID. A native Directory existence read fails closed; matching provider
provenance cannot substitute another account's grants. Local operator mode reads
its explicitly registered origin and does not allocate an account during a read.
Direct catalog members, personal/fork ownership and historical target lookup
still retain provider keys. These remaining paths must convert together before
connection activation; this packet does not enable linked-provider access.

A later packet adds the same current-account requirement before common repository
grant composition and catalog discovery, including direct and group ACL paths.
The shared PAT/S3 management owner now checks current Directory presence before
listing, issuing or revoking credentials. This closes a retained-credential gap:
a valid session/marker and matching provider claims could otherwise retain
subject-based authority after its UUID disappeared from the Directory.
The worker-only existence check moves into the shared repository boundary;
worker lifecycle and credential ceilings retain their owners.

Its controlled HTTP regression retains valid durable session/Git records for a
missing UUID with an administrator's provider provenance. It checks browser and
Git denial, catalog disclosure, both credential management families, no Directory
enrollment, and continued use by the unrelated registered session. After the
missing-account refusal received its own `401 account_unavailable` response,
that snapshot passed 97 distinct tests: auth 68, S3 9, GitHub compatibility 7,
auto-merge 7, catalog creation 3 and local peer 3. Eleven external/manual/browser
fixtures remained ignored. The fresh build took 5m42s; the isolated regression
also passed before the broader filters.

The later UUID-management packet uses the same guard for transfer, visibility,
deletion/restoration and incoming-offer discovery, including lease-protected
publication rechecks. Its regression creates a real personal repository and
requires that a missing-account session cannot publish it as public or change the
catalog. That later source is under qualification. Its first execution exposed
an unpublished fixture seed disappearing during a correct routing refresh; the
fixture now explicitly publishes its already initialized seed before creation.
Persisted catalog owner/direct-grant conversion and actual complete-root restore
remain separate work.

Auto-merge principals retain an account UUID without becoming interactive
account credentials. Live publication attribution preserves it through related
work. The worker packet below now pins UUIDs in auto-merge jobs and authenticated
branch-cleanup plans. Explicit retained-job preparation, tenant authority and
connection/account lifecycle conversion remain open.

Avatar, review availability and saved-reply native operations now accept the
account UUID, require its existence and retain their existing UUID-addressed
data, versions and deletion tombstones. The HTTP callers use the session's UUID;
own-profile reads and session avatars use it too. No preference operation creates
an account implicitly. Local preferences require an already registered operator
account. The profile-write conversion below follows this packet. No release tag contains the replaced
preference operation names; no intermediate provider-key request reader is kept.

New native tests reject unknown/nil preference owners without advancing Directory
state. A controlled HTTP session with distinct login provenance and the same
account reads the existing profile and writes the same preferences; this isolates
UUID ownership, not verified linking. The tagged-session refusal fixture now
contains both the alpha parent and its required v1 marker. The frozen
grant/preference source passed 67 authentication tests, 25 native Directory tests,
six profile tests and the affected organization, review, GitHub-client and worker
checks below. Three authentication fixtures require external/manual qualification.

The existing organization-creation regression reproduced an unintended 200
instead of 400: automatic private account registration at login had satisfied
the old indirect profile gate. Creation now explicitly requires a public profile
read by the credential's UUID before reserving a handle/discovery entry. The test
and its expected 400 remain unchanged. All 64 runnable organization tests passed
after the source fix; 29 browser fixtures were ignored.

Sibling snapshot checks passed six profile tests, seven GitHub-client tests
(one external fixture ignored), three review-permission tests (two browser
fixtures ignored) and six auto-merge tests (two browser fixtures ignored).
Organization tests passed 63 cases, failed the reproduced profile gate and
ignored 29 browser fixtures. These snapshots precede the current UUID consumers
and preference operations. The newer frozen-source run also passed seven
GitHub-client tests, three review-permission tests and six auto-merge tests, plus
the branch-cleanup and organization-import recovery cases. Browser contracts
matched the Rust owner. These receipts precede the next profile-write packet.

### UUID-owned profile writes

Native profile creation/editing now require an existing account UUID. They never
register an identity, and permanent submission replay checks the stored account
owner as well as the payload digest. HTTP selects that UUID from the current
credential. Explicit local-mode profile submission registers the local operator
because there is no verified provider callback; ordinary reads still allocate
nothing. Public profile request/response shapes and the existing SQL tables are
unchanged. Peers must still upgrade uniformly.

The tagged alpha profile-submission digest includes its immutable account origin.
The new command retains that payload for accounts with an origin, preserving
permanent retry decisions even after a rename. Accounts without a retained origin
use their UUID in the digest. Both presence and absence of an origin are immutable
for an existing UUID; linking cannot change the selected replay recipe. This is
retained idempotency data, never credential resolution or a second login path.

Profile namespace checks also start from the credential UUID. For an occupied
catalog address they resolve that account's retained origin, rather than choosing
an owner from the current login subject. Unused addresses remain available;
missing ownership evidence cannot claim an occupied address. This does not convert
the catalog's own stored grants/owners or authorize repository access.

Retained migration fixtures now own an independent original request DTO, rather
than reusing the current profile command. Native tests cover replay after a UUID
edit for both retained SQL formats and refusal of unknown/nil account owners.
A local HTTP test covers read-without-enrollment, explicit profile submission,
retry and visible readback. The controlled alternate-provenance session test now
edits the same profile and reclaims its retained personal namespace. Native mTLS
fixtures explicitly enroll the account before profile creation. The 17m35s build
passed 27 native Directory tests, followed by nine auth HTTP tests (one manual
fixture ignored), seven profile tests, three catalog tests and 64 organization
tests (29 browser fixtures ignored). Both basic object/fleet native mTLS tests
passed. After the fixture correction below, the broader peer filter passed all
three local tests; four external deployment fixtures remain ignored.

### Replica account-authority fixture

The existing cross-replica browser/Git/LFS revocation test failed with HTTP 404
on organization invitation, including an isolated serial rerun. It prepared
organization account UUIDs in the remote native Directory, but issued cookies
through the harness's unrelated Directory. Provider-key re-resolution had hidden
that mismatch; the current UUID authority correctly denies it.

The fixture now completes login through each real serving replica and reads CSRF
state from that replica. It asserts the credential UUIDs equal the remote owner
and member. A cookie from the foreign Directory with the same provider identity
must still receive 404. Existing grant, Git/LFS, removal and service-token denial
assertions are unchanged. No production grant logic or provider-key fallback was
added. The shared fixture's default login still uses the same protocol path.
The two-file wiring correction passed the isolated regression after a fresh
2m00s build (2.72s execution). The broader peer filter then passed three tests in
3.91s, including both native mTLS durability modes. Four external deployment
fixtures remain ignored. Auth HTTP (nine tests, one manual fixture ignored),
profiles (seven tests), and the canonical browser contract also passed against
this corrected source. Its CLI snapshot passed all 13 parser tests after a
14m34s build. Dependency-inclusive Clippy stopped in unchanged shared crates as
described below.

### UUID-owned saved inbox filters

The next source packet changes saved notification filter ownership from the
current login's provider key to the credential's registered account UUID. The
profile preference guard now lives once in `app::registered_account`; avatar,
review availability, saved replies, profile editing and saved filters share its
browser/local credential check and fresh Directory existence read. Native filter
reads/writes require the UUID and cannot implicitly enroll an account. Public
JSON, stored `notifications/v1/filters/<UUID>` documents, revisions, exact-value
retries and collection limits are unchanged. The native filter operation is not
present in the alpha release tag, so no tagged transport reader is retained.
Inbox delivery, subscriptions, triage, author selection and verified email
binding remain separate provider-key consumers; this is not their conversion.

The existing controlled alternate-provenance HTTP test now saves a filter through
the original session, reads it through the same UUID with another login subject,
deletes it there and checks the original session's readback. The native unknown
account test includes filter reads/writes and verifies no Directory advancement.
Fresh qualification passed after a 2m16s build: 67 authentication tests (three
manual/external fixtures ignored), 27 native Directory tests, three filter HTTP
tests (one browser fixture ignored), seven profile tests and three local peer
tests (four deployment fixtures ignored). Server-only Clippy completed with the
three reports listed below.
The CLI process already compiling when this packet was applied qualifies the
preceding profile/replica snapshot.

### Pinned worker account authority

Auto-merge jobs now capture the scheduling credential's account UUID. HTTP
submission recovery compares that UUID while retaining the original provider
attribution in the saved job. The worker uses the saved UUID directly; it no
longer resolves a new execution principal from issuer/subject. Native queue
submission rejects nil account IDs and a replay cannot replace the saved owner.

Automatic branch cleanup captures either an authenticated account UUID or an
explicit local-mode authority. Its current write check and later ref deletion
use that captured authority. Local cleanup still requires an unconfigured local
server and the exact local actor; an account record cannot fall back to it.
`app::membership` now requires every non-interactive human principal's UUID to
exist in Directory before checking current lifecycle and resource grants. This
also covers live push attribution and final publication, rather than checking
only the initial worker sweep. Proven Git receipt completion still precedes
worker eligibility checks, preserving recovery after grant revocation.

Tests add a registered/unknown-account contrast with the same write-capable
provider provenance, native queue owner replacement refusal, explicit local
authority checks, and UUID assertions in the existing real HTTP auto-merge and
branch-cleanup workflows. The worker snapshot passed after a 16m08s build:
auto-merge API 7, native queue 4, queue-index backfill 1, local cleanup 1,
branch restoration/cleanup 5, stacked cleanup 1, auth 67, Directory 27, Tenant 4,
and local peer 3 (120 passing tests; 11 browser/manual/deployment fixtures
ignored). Its source includes the symmetric draft lint fixes below. The
completed server-only Clippy invocation parsed the preceding filter snapshot.

The alpha release contains neither worker feature (path and feature-content
searches agree). The new UUID/authority fields are mandatory: unbound development
records fail decoding rather than choosing an account from provider provenance.
Bounded preparation for existing active, stopped, prepared and pending records
is now wired as described below; its fresh qualification is pending. Preserve
Git publication receipts and original attribution. Draining only active jobs is
insufficient: stopped records also contain the old job shape.
Repository author permissions, queue author removal/priority ownership, catalog
grants, import jobs and provider-key lifecycle revisions remain separate cutovers.
This packet does not add tenant authorization or qualify provider linking.

### Retained worker preparation

`cells/repository/worker_accounts/mod.rs` owns eight-record preparation frames for
active/stopped auto-merge and prepared/pending cleanup records. It adds only the
mandatory UUID/authority field, validates the complete current record, and keeps
the original values for publication IDs, ref transactions, queue state, messages
and provenance. Frames bind the repository UUID, kind, exclusive cursor and full
source page content. Source-configuration fingerprints are immutable once copying
begins. Account mappings, progress and operator audit commit in the same native
transaction; stale frames, changed sources and partial mappings refuse safely.
These operations are available before derived queue-index/assignment preparation,
so old unbound jobs cannot deadlock index backfill.

Private management and `identities inspect-workers` / `prepare-workers` use the
repository UUID directly, including restorable Cells absent from the live catalog
index. The operator must verify the original configured client before the first
frame; a fingerprint is configuration binding, not historical provider proof.
Lookup uses only existing immutable Directory origins for that issuer. Missing
accounts, foreign issuers and missing bound UUIDs block preparation without
enrollment, email matching or reassignment. Local cleanup maps only the exact
local actor while local mode is configured. Operator UUIDs are attribution under
the existing private management boundary, not administrative grants.

Independent retained JSON fixtures cover all four record families, restart after
the first frame, rescan after a lost reply, complete-value preservation, audit,
partial-frame rollback, stale/cross-repository refusal and source pinning. Private
router/native tests cover missing origins, explicit registration, source mismatch,
public-listener refusal and local authority. After a 16m16s build, both native
tests and all three private router/native tests passed, followed by native queue
4, queue-index backfill 1, auto-merge API 7, cleanup/restoration 5 and peer 3.
All 13 CLI tests also passed after a separate 13m30s build.

The later test packet reuses one shared private-router request helper and extends
the actual scheduled-merge workflow: a real job becomes an unbound retained
record, the private API prepares it without changing the saved job, then current
Write revocation stops the worker. The extended workflow passed against the later
source after a 1m31s build and 13.81s execution; the same snapshot passed all five
private management tests, three private worker tests and two native preparation
tests. These checks use the existing executable/CI 8 MiB stack setting.
Actual historical Git receipt recovery and complete repository-author/import-job
preparation remain separate upgrade qualification gates.

### Directory readiness during preparation

Authenticated readiness now reads the native Directory preparation state before
reporting ready. Missing, outdated or migrating state refuses readiness without
enrollment or provider traffic. Private management remains available for explicit
initialization and migration. Local mode keeps its existing Directory-independent
readiness contract. This is a routing/readiness check, not the catalog-schema
startup containment needed for the future account-grant cutover.

The private HTTP/native test proves a missing Directory stays absent after a
failed probe, private initialization succeeds, readiness becomes 200 and a real
controlled-provider login then creates a usable session. The fixture models a
verified native node with an empty materialized repository set; it does not prove
an external deployment or provider setup.

### Publication stack qualification

The account-runtime snapshot compiled, but the auth suite aborted with a default
worker stack in the existing deploy-token Git/LFS lifecycle test. The exact test
also failed alone and passed with an 8 MiB stack. A targeted abort backtrace and
function disassembly located the large inner `commit_authorized` future inside
the nested publication leases; they did not show recursive login calls.

Both the existing executable (`src/main.rs`) and CI already allocate 8 MiB worker
stacks. The default-stack invocation did not match that established runtime
envelope. An exploratory inner-future heap change was removed; publication and
runtime stack configuration remain unchanged. Intermediate builds were
stopped as superseded, not counted as evidence. The snapshot's 64 passing auth
tests used the existing `RUST_MIN_STACK=8388608` CI setting. Current qualification
uses it too. These results do not establish default-stack library embedding or
production qualification. Diagnostic artifacts remain outside the repository in
the worktree's marked debug directory; no product debug instrumentation was added.

### Login-state preparation

`auth/state.rs` now writes format-2 pending flows with a deterministic binding to
the current provider, exact issuer, client ID, canonical callback and effective
GitHub endpoints. Before consuming the one-use state or exchanging a code, the
receiving replica must match that configuration. Equivalent explicit/default
GitHub endpoints have the same binding. The short-lived tagged unbound format is
refused: retry sign-in after a coordinated fleet upgrade, rather than importing
its authority. This does not migrate existing sessions or other credentials.

Tests exercise mismatched issuer/client/origin/endpoints against a shared real
Store implementation, retained-flow refusal, and an HTTP flow sent to a different
configured replica before completing it on the original client. Both OIDC and
GitHub fixtures count token exchanges so denial must precede provider contact.
Snapshot execution passed: three shared-store tests and the new HTTP case within
seven passing auth HTTP tests. Current-source regression remains pending.
This is a prerequisite, not completed Phase 2: immutable
connection UUID/revision, purpose/session binding, connection-aware callbacks and
[multi-provider mix-up defenses](https://www.rfc-editor.org/rfc/rfc9700.html#section-4.4.2)
remain required.

### Executed and pending checks

| Check | Status |
| --- | --- |
| Current-source compilation including later Tenant/import/admission packets and fixture corrections | Passed `cargo check -p crab-server --locked --tests` after 17m25s with unchanged input hashes; native executable build and behavior execution pending |
| Locked frontend dependency install and embedded UI production build | Passed again after the organization audit action and canonical contract export; existing directive/sourcemap and bundle-size warnings |
| Organization tenant-binding audit action/browser contract | Canonical Rust export passed; updated UI production build passed |
| Initial Rust auth HTTP regression | Passed: 6 tests, 1 manual fixture ignored; 54m48s build, 5.61s run. This binary predates Directory format 3, organization binding, flow binding and connection drafts |
| Directory/flow/connection-draft snapshot compilation and canonical browser-contract export | Passed: 49m54s build; later platform/account-binding/preparation packets require a fresh rebuild |
| Shared-store flow binding and HTTP no-exchange regression | Snapshot passed: 3 flow tests and 7 auth HTTP tests; 1 manual browser fixture ignored. Current-source regression pending |
| Tenant native isolation/replay/concurrency/restart and private management smoke | Snapshot passed within 8 tenant-filtered tests; 1 AWS CLI test ignored. Current-source regression pending |
| Tenant native mTLS routing/receipt recovery after owner handoff | Snapshot passed for both object and fleet durability; one test each, 8.37s and 8.06s. Current-source regression pending |
| Directory retained-format migration/restart/rollback and optional-profile preservation | Newer preparation snapshot passed: 24 Directory tests, 24m46s build and 3.09s execution. Current-source regression pending |
| Directory format-1/2-to-3 DDL and foreign-key rehearsal | Passed with local SQLite; limited SQL proof, not native runtime qualification |
| Immutable organization binding, dual authority checks, restart/replay and audit | Snapshot passed within tenant-filtered tests; current-source regression pending |
| Tenant connection drafts and immutable global UUID ownership | Snapshot passed within tenant-filtered tests; current-source regression pending |
| Platform drafts, qualified bindings and retained-origin preparation | Account-runtime snapshot: 24 native Directory tests and 5 private Tenant HTTP tests passed; typed stale-source status fix passed |
| Exact operator binding lookup and catalog account preflight | Account-runtime snapshot: private lookup within 5 Tenant HTTP tests; 3 catalog model tests and 1 catalog HTTP test passed |
| Account-bound session/Git/PAT/S3 runtime ownership | Account-runtime snapshot: 64 auth tests passed, 3 external/manual fixtures ignored, 19.10s run with existing CI stack setting; later source needs rebuild |
| UUID grant consumers and account preferences | Frozen pre-profile-write source passed: auth 67; native Directory 25; profiles 6; organizations 64; private Tenant 5; catalog model/HTTP 4; reviews 3; GitHub clients 7; auto-merge 6; cleanup/import recovery 1 each; browser contract 1. Ignored manual/external/browser fixtures remain open |
| UUID-owned profile creation/editing, retained retries and local enrollment | Profile snapshot passed: Directory 27; auth HTTP 9; profiles 7; catalog 3; organizations 64. Corrected-fixture source also passed auth HTTP 9, profiles 7, canonical browser contract 1 and local peer 3; external/browser fixtures remain open |
| Cross-replica credential/account UUID authority | Passed after correcting the fixture's Directory: isolated regression 1 (2m00s fresh build, 2.72s run), then broader peer filter 3 (3.91s). Foreign-Directory cookie denial, real per-replica login and existing browser/Git/LFS revocation assertions passed; four deployment fixtures ignored |
| Publication stack envelope | Snapshot passed with the existing executable/CI 8 MiB envelope; default-stack invocation reproduced overflow. No publication/runtime configuration change retained |
| Scoped Rust formatting, native runtime architecture boundary and new documentation links/whitespace | Passed again after retained-origin preparation; local SQLite also confirms the covering cursor index |
| Current UI typecheck and formatting of changed/generated files | Passed after canonical contract generation |
| CLI parsing/build | Pre-filter profile/replica snapshot passed: 13 tests, 14m34s build |
| Saved inbox filter UUID ownership and shared account-action guard | Passed after 2m16s fresh build: auth 67, Directory 27, filter HTTP 3, profiles 7, local peer 3. Ignored manual/browser/deployment fixtures remain open |
| Pinned auto-merge/cleanup account authority and shared publication existence check | Worker snapshot passed 120 scoped tests after 16m08s build; 11 external/browser/manual fixtures ignored |
| Bounded worker account preparation and source pinning | Preparation snapshot passed after 16m16s build: native 2, private router/native 3, queue 4, queue index 1, auto-merge 7, cleanup 5, peer 3. All 13 CLI tests passed after 13m30s build |
| Real retained-job preparation/revocation and Directory readiness | Later snapshot passed after 1m31s build: real scheduled-merge workflow 1, private management 5, private worker API 3, native preparation 2; no ignored tests in these filters |
| Current credential-account presence before repository grants/discovery and PAT/S3 management | Passed after 5m42s build: auth 68, S3 9, GitHub 7, auto-merge 7, catalog 3, peer 3 (97 distinct tests; missing-account regression also run alone). Eleven external/browser/manual fixtures ignored |
| UUID-addressed transfer/visibility/deletion account-presence checks | Pre-canonical snapshot passed after 1m15s build: auth 68, transfer 3, visibility 1, deletion 2, S3 9, peer 3 (86 distinct tests; isolated regression also passed). Nine external/browser/manual fixtures ignored. Current schema-4 conversion requires fresh proof |
| Canonical catalog UUID authority, raw schema-3 preparation and startup maintenance | Production snapshot passed `cargo check --lib` after 23m14s. Archived libtest build completed after 225m54s: nine filters report 44 passed, 6 failed, 3 ignored. Passing principal/member/account-access/lifecycle/S3 receipts apply only to that archive. Four model failures and one private conversion failure use invalid CamelCase application-state fixtures; the maintenance failure lacks SCIM enrollment before login. Corrected fixtures and later source still need qualification |
| Account UUID member editor | Mocked browser interaction passed: member add/edit/remove/save/reload/conflict and SSO group preservation (2 tests, 38.9s); provider-subject rejection and open-dialog accessibility also passed (1 test, 16.5s). Canonical Rust contract export/check, UI typecheck, changed-file format and production build now pass. The real controlled-provider/native browser grant-write-revoke case remains unrun |
| Account/local/organization import-job scope and pinned destination | Later source packet and regressions pass the current `cargo check --tests`; fresh native behavior execution pending |
| Active tenant accounts in shared repository admission/discovery | Later source adds narrow native eligibility, scoped public projection, local-boundary checks, captured import-account checks, UUID lifecycle/consent and scoped organization HTTP authority. Native/principal and two-tenant/public HTTP regressions authored. Eligibility/draft operation-ID collision fixed with distinct ID 5 and compile-time dispatch checks; an isolated compiler probe passes and rejects the former collision. Complete crate/native/E2E proof, SSO, scoped SCIM, machine policy and credential reapproval remain open |
| Retained import-job preparation and completion gate | Source includes private/CLI inventory, inspect, prepare and status; frozen v1 fixture, independent legacy-recipe golden, reversed-list pagination, partial-copy/refusal/local tests and private/native HTTP isolation/replay/no-enrollment and published-destination resume/Git readback tests pass the current `cargo check --tests`. Native execution pending |
| Complete retained-import inventory certificate and admission | Later source adds private/CLI two-pass coverage certification with durable CAS checkpoints and explicit writer-drain confirmation. The composite catalog/import owner is wired through startup/refresh, HTTP, S3 and readiness. Seven certificate unit cases, two owner/native cases and private/native HTTP, SigV4 and retained Git extensions pass the current `cargo check --tests`; native execution pending. Complete proof of other retained authority domains and deployment qualification remain open |
| Clippy with dependency lints | Failed on six `double_must_use` reports generated by `async_trait` in unchanged `crab-coordination` and `crab-storage` files; identical to the fetched `crab-v2` design baseline. These paths are absent from fetched `origin/main`, so this is not a clean-main lint claim |
| Server-only Clippy | Filter snapshot failed on two related `collapsible_if` reports in the new platform/Tenant draft owners (both fixed symmetrically) and `large_enum_variant` in existing S3 writes. `Change`, its `Content` layout owners (`s3/content.rs`, local disk, `crab-remote`, `crab-storage`) and Cargo lock/manifest are unchanged from the `crab-v2` baseline. No lint suppressions/overrides added. New worker source needs another invocation |
| Live GitHub/Okta OIDC/SCIM | Open: no isolated provider registrations/deployment |
| Multi-replica tenant-enforcement and production release gates | Open: later phases |

Update receipts after execution; do not turn a source-level test addition or an
in-progress process into a passing qualification claim.

One newer Rust build was stopped after a concurrent UI rebuild replaced embedded
asset filenames it had captured. This was an invalid build input, not test proof.
The latest build starts after the UI build completed; do not rebuild `dist` while
Rust compiles its `include_bytes!` asset table.

The assembled Phase 1 source now includes actor ownership, native reviewer and
queue identity, notification/watch/email consumers, shared lock authority, and
explicit resource inventory preparation. UI production build passes. Scoped
format verification passes across all 348 changed/new Rust files in that
snapshot. Combined server/LFS/CLI compilation remains open: the first check
stopped at an unsupported `BucketIdentity` serialization, corrected by hashing
its canonical public fields at both preparation owners. The next unchanged-input
check stopped at a shared lock-conflict future that was not `Send` for CLI
pre-push; the staged correction constructs owned object paths before async reads.
These checks do not qualify the assembled source. Retained actor preparation
restart/refusal proof and combined native/HTTP/browser execution are still open.
The connection drafts remain inactive; runtime login still selects one configured
GitHub or OIDC client.

The latest local Project recovery recheck passes eight storage tests and ten
Playwright browser cases (44.8s), including account changes, uncertain replies,
stale tabs and retained provider-key envelopes. Browser HTTP transport is mocked;
this is separate from the pending native member-editor journey. The first lock
future adjustment still left a borrowed mapper; the compiler refused it again.
The revised stream now passes owned path strings to bounded asynchronous reads.
The original-client email consent constructor and private preparation boundary
also reject foreign-issuer consent, including already-copied companions during
verification. Newly authored retained actor tests exercise real lost responses,
Preserve shutdown/reopen, exact receipt replay, all source-family passes and raw
source preservation. Their runtime proof remains pending the combined build.

The combined CLI/LFS test compilation now gets past the shared lock-future seam.
Server compilation exposed additional unresolved owner conversions and fixture
constructors. The failed test check was stopped after its known diagnostics
(636s; 3,536 unchanged captured inputs) to apply those corrections; it is not a
complete check or runtime receipt. Handle resolution now reaches account UUIDs
directly, release-note filtering and contributor grouping use canonical actors,
and template defaults are signed against canonical authority. The local-mode
public profile display contract from `v2.0.0-alpha.1` is preserved through the
registered local UUID without enrolling accounts from historical provenance.
New private HTTP retained actor and notification/email/watch recovery tests,
plus lock cancellation/drain cases, are assembled for the next check. No native
execution or active multi-provider support is established by that source assembly.

The fourth combined test check completed after 646s with 3,538 unchanged captured
inputs and four unique compiler errors (six diagnostics across library/test
variants). Corrections retain the response actor after a native state command,
use the authority type's existing ordering for release contributor deduplication,
and keep fixture request URLs distinct from saved merge records. The next
assembly also fixes a test-only operation-ID collision, related unused imports,
and same-account cursor continuity with another account's refusal. Shared fixture
setup moved to its test-support owners. Full current-source formatting passes
across 385 changed/new Rust files before that assembly; whitespace checks pass.

The final source sweep found a catalog audit attribution gap: immutable events
kept provider provenance while reads resolved it to current accounts. New catalog
mutations now capture canonical authority in the grant CAS; an immutable companion
binds it to physical source, position and exact original bytes before audit heads
advance. Organization history/filter/export use captured UUIDs. Explicit bounded
preparation covers raw/owner/head inventories in two passes, verifies existing
canonical bindings, and qualifies only unbound originals against reviewed source
proof. Tagged CLI Local events are qualified explicitly without an invented Local
account enrollment. Resource inventory format2 uses a new key and requires audit
qualification; v1 bytes are untouched. Fresh fixture initialization runs the real
canonical audit protocol. Cross-source portable restore remains refused for the
later delivery phase. These source and regression packets are assembled for a
fresh combined check; compilation and native execution remain unqualified.

The fifth combined test check was interrupted after 1,949s under concurrent-build
memory pressure; all 3,547 captured inputs remained unchanged. It reported three
unique compiler errors at two source locations: an undeclared stream-trait import
and a display-only tombstone call receiving a canonical actor wrapper. Both are
corrected using the existing dependency and explicit attribution projection. This
interrupted run is not a complete compiler or runtime receipt.

The same assembly restores registered Local handles in author, commenter and
reviewer search. Only the existing Local operator UUID maps to Local index
authority; ordinary accounts and assignee UUIDs retain their own semantics.
Ordinary Local reviews also skip account-only invitation fulfillment. Actual
invitation creation and routing remain account-only. A new HTTP/native journey
covers profile rename, both review kinds, visible filtered results and unchanged
source records. The next combined test build uses one Cargo job to reduce local
memory contention; runtime qualification remains pending its result.
