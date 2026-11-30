# Server identity delivery evidence

Status: implementation in progress. Updated: 2026-11-30.
Design baseline: `e72221ba78aaf07b940817321bcc16788fa73cac` on `crab-v2`.
Contract: [identity design](crab-server-identity.md).
Execution: [phased plan](crab-server-identity-plan.md).

Current checkpoint: **finite local qualification passed; enterprise delivery
and support qualification remain in progress**.

## Personal credential enforcement closeout

The current source adds immutable Directory ownership of each exact OIDC issuer
and client ID. Platform activation and earned Tenant approval reserve that owner;
current proof and logout checks verify it. Existing active state without a row
requires explicit same-UUID/current-receipt preparation. Original selected
metadata remains protected, reservations cannot transfer, and deliberately signed
multi-audience events retain their explicit trusted-issuer meaning.

Tenant-bound PAT and S3 admission now requires explicit personal approval in
addition to the existing resource grant. Approval pins the exact credential
record, current enrollment, approved runtime, policy and authorization revisions.
Request-local selection survives related/delegated calls; late checks validate
that exact selection without adopting a replacement. Repository role ceilings
and independent organization-read permission apply at shared admission and
organization consumers. Missing approval closes authenticated participation.
Existing public-read rules remain explicit. Private policy, inspection/history
and administrator revocation are exposed through HTTP and CLI.

Deploy and automation credentials retain their native record proof through late
checks. S3 no longer caches an access-key-to-principal handoff across requests:
access verifies the current derived secret against the signature-verified request
secret before constructing its principal. Multipart state now uses account UUID
ownership in format/namespace 2; unreleased v1 temporary uploads must restart,
without reading, adopting or deleting their old state.

Account settings now supports an explicitly selected Tenant's own connection
choices, parent-bound SSO confirmation, exact retry, current status and removal.
Current-session inspection atomically projects request and revocation metadata
without changing the stored authorization reference or existing session formats.

The branch integrates `crab-v2` at `4cdc4618d6cf2457a7ab4b61106770037e205ede`.
Both conflicting private-view tests are retained. The qualified successor source
is `a5cf75377bac5fdc562a78924dac3dceec83b756`; the following update changes only
the evidence, plan and operator guide.

Source-pinned final receipts:

- Combined library/CLI test compilation passed in **270.035s** with all **6,228
  inputs** unchanged. The successor passed **180 selected native cases**, zero
  failures, plus **all three Tenant CLI parsers**. This includes every prior
  failure, canonical browser contracts, exact multi-tenant approval/revocation,
  Git/SigV4 use, independent organization-read ceilings, real transport-expiry
  recovery and receive fault/restart proof. Thirty-nine external/manual/browser
  cases were explicitly ignored by this finite selection.
- Four separately executed embedded-browser journeys passed on the same binary:
  Tenant SSO confirmation/current-proof reload/exact removal (**11.747s**), fresh
  OIDC→GitHub linking and native write (**12.272s**), private view persistence
  (**14.935s**) and member grant/write/revocation (**9.207s**). These use controlled
  providers and real native state. They do not execute every ignored journey.
- The merged UI passed typecheck, formatting, **30 units** and production build.
  Its expanded **159-case** mocked-HTTP browser run passed **158**; one obsolete
  expectation still named the retired top-level Security tab. After correcting
  that test, the exact journey and all four existing Security settings cases
  passed in **12.739s**, plus **57 route-contract units** and changed-file format.
  Only that test file differs from the broad run; production source and all
  **410 embedded assets** are unchanged. The broad run froze **492 UI source
  inputs**. This is not one all-green 159-case run. The earlier 86-case/25-unit
  pre-merge receipt remains a separate historical cohort.
- Normal combined server/CLI/LFS build passed in **256.240s** with all **6,228
  inputs** unchanged. Both binary help paths, Tenant qualification/SSO commands
  and all five personal-credential administration help paths passed. Service
  metadata is bound to the qualified source revision.
- Server-only all-target Clippy completed in **215.339s**, exit **101**: zero
  related findings, four unchanged baseline findings/five emissions. Exact
  diagnostic owner regions match `4cdc4618d6cf`. Full lint remains failed; no
  suppression, dependency override or baseline file change was introduced.
  Existing unlocated `rust-objcopy` debug-stripping warnings remain recorded.

Receipt owners: `phase3-auth-closeout-build-05`,
`phase3-auth-closeout-native-02`, `phase3-auth-closeout-browser-02`,
`phase3-auth-closeout-ui-01`, `phase3-auth-closeout-ui-followup-01`,
`phase3-auth-closeout-product-01` and
`phase3-auth-closeout-clippy-02/classification.json`.
Test executable:
`e0273f68ee718fb6a73310d81fcf773a70b7be4d13dc20527767d8c72b24c9ff`.
Normal server:
`540808de869faebe0bf77097b0d958dcbeb64ead3f8056e0a2c1ef380d475c76`.
Normal CLI:
`681c8e30554ea6a52201420dcf5ef4213a2b9f1b4b7a470ea711ea8419cc69a0`.
Canonical contract export and the final native contract check agree on
`c4b8a5889c28c81d4f7ecbeb6bd1224872187b20d18ae329bc6d5357c818fcc7`.

Failed attempts remain part of the record. The first assembled native preflight
passed **365/369**; its four fixture corrections retain audience, no-exchange,
projection and distinct-app isolation assertions. Initial closeout builds found
an owned-server closure capture and a missing test import; both are corrected.
The merged build was stopped after read-only review found a branch-only View
literal missing the upstream icon. That interruption is not compiler proof.

The subsequent **600.788s** build on `837bdcd5917` passed with **6,228 unchanged
inputs**. Its **552-case** native selection passed **544**, failed **8**, and all
three CLI parsers passed. Corrections preserve the original assertions: raw Git
advertisements require protocol v2; view fixtures explicitly include the upstream
bookmark icon; organization fixture handles use the whole UUID rather than
colliding UUIDv7 timestamp prefixes and assert successful Directory claims; the
fault transport forwards the exact already-prepared origin target/bucket. It
neither invents an LFS certificate nor weakens that source boundary. Four
test-only lint emissions were corrected. The new Tenant SSO browser driver
initially stopped before login because its session label exceeded the tool's
Unix socket limit; only the label was shortened. Three sibling journeys passed
on that earlier executable. The successor changes thirteen test/evidence paths;
product Rust/UI source and embedded assets are unchanged. Counts from these
cohorts are not summed as one current-binary run.

Failed receipt owners: `phase3-app-personal-backend-preflight-01`,
`phase3-auth-closeout-build-01` through `-03`,
`phase3-auth-closeout-native-01`, `phase3-auth-closeout-browser-01` and
`phase3-auth-closeout-clippy-01`. The pre-merge UI/export owners remain
`phase3-tenant-sso-ui-qualification-01` and
`phase3-app-personal-contract-export-01`.

Required browser SSO, Tenant-origin Platform login, personal approval account UI,
service/worker Tenant policy, scoped SCIM, complete retained-state interruption
proof and self-hosted/managed release qualification remain open. No isolated
live GitHub/Okta deployment has been supplied. This checkpoint is not an
enterprise support claim.

## Tenant SSO policy and parent-bound proof packet

Historical source cohort; the closeout above supersedes its pending-feature statements.

The source cohort adds private Tenant assurance policy, earned-connection approval
and disable, a public existing-member OIDC challenge, own request/result/recovery
and removal, current-session inspection and source-qualified logout. It leaves
Required SSO, Tenant-origin Platform login, personal/service credential approvals,
worker enforcement and scoped SCIM closed or in later packets.

A fixed active Directory binding must already belong to the initiating Platform
account and Tenant. No callback creates an account, replaces its parent session,
changes its profile or enrolls it in a team/repository. Policy requires explicit
positive-N signed authentication age and optional exact ACR; linking keeps its
separate fresh Platform OIDC requirement. Native policy/member/availability/
runtime/source/pointer fences retire old proofs rather than reviving them.

The callback checks the exact parent browser key before consuming state. It stores
the accepted proof and exact native input before mutation. Recovery retains that
input and all pins; only an expired transport lease can renew after fresh checks.
Historical recorded facts do not prove current authority. Current inspection
selects once with native19 and checks that exact reference with14. Self-removal
resolves an own-account request before invoking native admin-capable removal.

The current Tenant logout parser requires signed issuer/audience/iat/exp/jti/event,
sub or SID and no nonce. SID-only and subject+SID preserve their exact scope;
unseen SID tombstones prevent an old in-flight exchange from reviving authority.
The SID namespace includes Tenant, connection, issuer and client ID; secret
rotation does not retire the tombstone. Source audit has its own typed producer.

App-audience qualification remains open: separate local connection namespaces
cannot distinguish an intentionally reused signed issuer/client audience. Current
controlled fixtures deliberately share that registration and are not app-isolation
proof. A separate ownership/preflight implementation precedes Required/managed
qualification. Correctly signed multi-audience logout explicitly targets each
named app under the trusted issuer; it is not an app-A-only token.

Finite proof before the private-error successor: combined library/CLI test build
480.296s, 296 library cases and both tenant CLI parsers passed, zero failures,
nine explicitly ignored browser cases. All 6,185 inputs unchanged. The separately
executed native fresh OIDC→GitHub linking/sign-in/write/reload browser passed in
17.772s on executable c1553412ddab066bcee4a7dc1211cda7959d1b6e6cc5b40a0b3146a4cf08d0da.

The first new protocol-only preflight passed 51/52 cases including actual 68.798s
transport-expiry recovery. Its failed private-policy case incorrectly parsed
Axum's mandatory-field plain-text 422 through a JSON-only helper. The corrected
test checks the actual 422 and unchanged native policy; all 296 later combined
cases passed. Original failed receipts remain retained.

Canonical Rust export added nine public declarations. Full UI typecheck/format,
25 units and production build passed; all 490 source/411 assets remained byte
identical during that UI run. The prior 71 mocked browser cases were not rerun
for declarations-only changes and remain a separate historical scope.

First server-only Clippy reported four new large-error findings plus four known
baseline findings. The private HTTP successor introduces one small typed error
preserving application/authentication sources and status projection. Clippy 02
reported zero new findings, four baseline findings/five emissions, exit 101 in
207.357s; their owner regions are byte-identical to crab-v2 at 3add2824d122.
Full lint is still not green. No suppression or dependency override was added.

The private-error and actor-test successor rebuilt in **576.208s** and passed
**38 selected cases, zero failures**, including canonical browser contracts.
The fresh embedded OIDC→GitHub linking/sign-in/write/reload journey passed again
in **11.179s**. All **6,186 inputs** stayed unchanged. Its executable is
`4ca309e63ea92b37009cce01f0c5132c0a5852a8dc5315ddcdb0abe2b71257e5`.
This successor changes four private HTTP error projections and two actor-test
files relative to the 296-case run; the counts are separate scopes.

Final server-only all-target Clippy completed in **226.044s**, exit **101**,
with zero related findings and the same four baseline findings/five emissions.
Diagnostic owner regions and diagnostics match the previous classified baseline;
full lint remains open. No suppression or dependency change was introduced.
The actor recovery case passed in **3.209s**. One real child persists the lost
Prepare result and original source snapshot under SDK object durability; the
parent kills and reaps that process with SIGKILL. A second process reopens the
same complete node/WAL, replays the exact command twice without recopy/audit
advancement, completes bounded capture/certification and checks visible original
account ownership plus unrelated-account refusal. It preserves original source
records and shuts down through Preserve. This native fixture models reviewed
account assignments; it does not prove HTTP enrollment, every retained domain,
cloud/fleet recovery or deployment-scale inventories.
Receipt owners: `phase3-sso-combined-qualification-03`,
`phase3-sso-browser-qualification-01`, `phase3-sso-ui-contract-qualification-01`,
`phase3-sso-private-recovery-qualification-04` and
`phase3-sso-clippy-03/classification.json`.

Normal combined server/CLI/LFS compilation passed in **437.714s** on source
`d6a1d79377c9c4824e56bc5bc416446340a42926`; all **6,186 inputs** stayed
unchanged. Both binary help commands, tenant command help, the three qualification
commands and all six new SSO command help paths passed. Receipt owner:
`phase3-sso-product-build-01`. Normal server executable:
`a06cc0591a20d2d43739993c7a0542d8ca6324cb2accd99691a70ec1c866b00b`;
CLI executable:
`6281b4c5fc1815cab4cb91fd68a59738bc12f3de50a941c7951affb9e646acfe`.
This follow-up changes only this evidence document.

Flow envelopes advance 6→7 with uniform drained writers; restart in-flight auth
attempts. Existing format 4 sessions/Git/PAT/S3/native histories are unchanged.
These finite local receipts are not live Okta/GitHub/SCIM, fleet, chart/image,
capacity or enterprise support qualification. Other process-kill domains remain
open; this packet cannot close every Phase 1/2 or Phase3 criterion.

## Merged crab-v2 qualification

Integrated `origin/crab-v2` at `3add2824d122f106ff98cbefb37187cd95989f7a`.
The merge preserves the updated Views/comment/notification UI and all private
account-scoped request loaders. The merged candidate is `7b3e6bdd10c`, followed
by three browser-driver corrections confined to `cfg(test)` modules. No product
Rust, provider, UI, dependency or generated-contract behavior changed in those
corrections; all original authorization/privacy/native-state assertions remain.

Source-pinned results:

- UI: **71 browser cases, zero failures/skips/flaky cases**, **25 unit cases**,
  full typecheck/format and production build. All **490 source and 411 embedded
  asset inputs** stayed unchanged.
- Native: combined library/CLI test build **433.903s**, then **244 library cases,
  zero failures**, plus the tenant CLI parser. Nine browser cases were explicitly
  ignored by this finite selection. All **6,148 inputs** stayed unchanged.
- Seven separately selected embedded-browser journeys: four passed on the merged
  binary (private Views, both edit-history cases, fresh OIDC → GitHub linking and
  same-account native write). Three initially failed stale browser-driver
  selectors/readiness. The successor rebuilt the test binary in **231.956s**;
  comment moderation (**8.418s**), saved notification filters (**24.269s**) and
  notification triage (**7.618s**) all passed. Canonical browser contracts passed
  again. The initial failures remain recorded; counts are not one changed-binary
  run and the other ignored journeys were not executed by this packet.
- Normal combined server/CLI/LFS build: **267.609s**, then both binary help commands
  and tenant qualification command help passed. Production source/assets match
  the native candidate; the successor differs only in the three test modules.

Receipt owners: `phase3-base-ui-qualification-02`,
`phase3-base-native-qualification-01`, `phase3-base-browser-qualification-01`,
`phase3-base-selector-qualification-02`, `phase3-base-product-build-01`.
Merged library executable:
`7c72ad99d1b75131834e2aa3107457bf9e32e3e25fc81b29bab36f3bed39f352`;
test-only successor:
`bd2f8725f21c5861d9aacfa084a87a2b7c9bee9dcf870e3da20d59a9d3315b77`.
Normal server:
`1f03bfbe0a3bf3df28405630fee9b79a6b187c88f9449e66a394901134ff899f`;
CLI:
`737e79b88a38fa32000d87ebdfc9ef5e10c7c140341e7ff3e7e291bca08d9317`.

The server-wide baseline lint failure below remains open; this merge packet does
not claim a fresh lint pass. Required tenant SSO, credential/worker enforcement,
scoped SCIM and enterprise release qualification remain separate work.

## Tenant-owned connection qualification packet

The source-pinned combined successor passed: **236 library cases, zero failed**,
plus the server CLI parser regression. The library/CLI test build passed in
**406.904s**. All **6,143 source/configuration/embedded inputs** stayed unchanged.
Four browser cases were explicitly ignored by that finite selection; one was
then run separately and passed: fresh OIDC → GitHub linking → same-account GitHub
sign-in → visible native label write/reload (**11.469s**). The other three were
not executed by this packet. Canonical browser declarations matched the Rust
exporter without editing generated files.

The initial corrected compiler snapshot completed 226 passing cases, two failed
preexisting fixture preconditions and four ignored cases. Both failures are
preserved in their receipts; the successor corrects the preconditions and passes
both with all authorization assertions retained or strengthened.

Receipt owners: `phase3-combined-qualification-03/receipt.json` and
`phase3-browser-qualification-01/receipt.json`. The library test executable is
`f72fcbd151db27df020075c6abab938d407b54eb1e3783992f1d429b1273d0ee`;
CLI test executable:
`f990a40da1a4baf38dcfb34ad427bcbdde9bd8474e3604b9360da0a097abce01`.
These results are distinct from the historical Phase 1/2 baseline below; their
case counts must not be summed as unique coverage.

Server-scoped all-target Clippy completed in **201.951s**, exit **101**. It
reported zero new source findings and the same four baseline findings in S3
writes, a large-download test and shutdown/runtime code. Their diagnostic owner
regions match `crab-v2`; relevant build/content contracts are unchanged. The
initial dependency-inclusive lint attempt also failed on unchanged shared
storage `double_must_use` attributes before reaching server lint. Both failures
are retained; no suppression or dependency override was added. Two unlocated
`rust-objcopy` debug-stripping SIGABRT warnings remain separately reported.
The full lint gate is **not green**. Classification:
`phase3-server-clippy-02/classification.json`.

Tenant-owned OIDC drafts can earn an immutable native
qualification receipt through the private test API and a real browser callback.
This packet does not enable tenant runtime login, tenant activation, required SSO,
credential approval or tenant-scoped SCIM.

The Tenant owns the qualification revision, captured administrator version and
incarnation, immutable earned receipt and audit event. Configuration changes
invalidate the current test; name-only changes preserve client qualification but
fence a pending test's captured draft revision. Exact historical test retries do
not restore the current pointer. Current administrator authority is checked before
native transport receipt replay, so removal and reapproval cannot revive an old
captured capability. Directory retains the immutable connection UUID owner.

The provider test capability returns only bounded configuration evidence. Normal
login and linking provider resolution remain Platform-only. Tenant discovery,
authorization, token and JWKS URLs must resolve to public HTTPS unicast; server requests
pin the qualified DNS answers, disable proxies and redirects, and enforce existing
request/response budgets. Validated HTTP-loopback installations permit only
loopback development provider endpoints. Platform-managed private HTTPS provider
registrations retain their existing installation-trusted behavior.

Private mTLS management commands:

- `crab-server tenants test-connection`: tenant, connection and bounded input file with
  `actor`, `expected_version`, `expected_draft_version`, `reason`; returns the
  one-use public browser begin URL and test UUID.
- `crab-server tenants connection-status`: current administrator plus exact tenant and
  connection; returns redacted qualification status.
- `crab-server tenants connection-test`: current administrator, exact tenant,
  connection and test; returns the earned revision and audit facts, without
  subjects, secret paths or verification witnesses.

HTTP equivalents are POST
`/internal/tenants/{tenant}/connections/{connection}/test`, GET the sibling
`/qualification?actor={account}` and GET
`/tests/{test}?actor={account}`. The shared public test-begin/callback routes
capture purpose and exact owner in durable state; they cannot create accounts,
identity bindings, sessions, organization memberships or repository grants.

After an interrupted callback completion, inspect the exact test UUID receipt and
current qualification status. Native receipt replay preserves committed results;
an uncommitted post-exchange write is not durably resumable by this HTTP flow.
Begin a new test when necessary; never replay a consumed OAuth code. Concurrent
old and new attempts still compete through the same native qualification CAS.

Flow envelopes advance from format 5 to 6. Drain in-flight authentication attempts
and deploy a uniform writer cohort; users restart sign-in/link/test attempts.
Older flow objects are refused without rewriting or deleting them. Session, PAT,
S3 credential and native runtime formats are unchanged. This is an authentication
attempt boundary, not a migration of established accounts or grants.

The fixture corrections preserve product behavior: Git discovery supplies the
required protocol-v2 header before and after connection retirement; the operator
case proves durable member removal through a cold catalog read, accepts the
intentional exclusion of an unpublished repository, and verifies actual native
test-receipt attribution to the seeded operator. No authorization expectation or
production readiness rule is relaxed.

The same successor retains each verified PAT/S3 key's already-validated record
UUID through `PersonalCredential` and `Principal`. Human classification consumes
that typed family/UUID accessor while preserving the previous active checks.
Per-tenant approval can distinguish keys belonging to the same account; this
packet does not grant that approval. Stored credential formats, lifetime ceilings,
account authorship and reconstructed worker authority are unchanged. Tests cover
independent credentials/revocation, derived reads and malformed record IDs.

## Phase 1/2 qualification baseline

**Native05 finite local qualification passed** on
`85d86bab1a8846d47c1168b16b1e362b2459a35f`: **925 passed, zero failed and
60 ignored across 985 unique selections**. All seven required embedded browser
journeys passed. The normal combined `crab-server`, `crab-lfs` and `crab` product
build passed in **256.691s**, followed by both normal binary help checks. All
**6,134** captured source/configuration/embedded inputs stayed unchanged. This
qualifies this finite local candidate, not a supported enterprise deployment or
completion of every phased acceptance requirement. The subsequent two-file
mechanically equivalent LFS cleanup at `1ddabcd0d1f` passed strict LFS lint and
106 fresh affected tests; its separate scope is recorded below. The full server
lint gate remains failed on documented baseline findings, with tool warnings
reported separately.

The implemented boundary is stable Directory account ownership plus one native
platform GitHub/OIDC connection runtime: private actual test/activate/disable,
revision-bound callbacks, qualified sessions/credentials/logout, explicit verified
linking and source-qualified retained preparation. Linking requires freshly
signed OIDC authentication through an existing usable same-account method before
target identity possession. GitHub-only accounts require audited operator
recovery; equal email, issuer or subject never links accounts. Tenant-owned
runtime activation remains gated.

The seven browser journeys use the built embedded application, controlled local
providers and real native state:

| Journey | Actual durable and visible result |
| --- | --- |
| Account member editor | Grant/write/revoke controls another account's native repository writes |
| Private issue views | Saved views persist privately; concurrent edits and another account's access are refused |
| Fresh OIDC → GitHub | Link with fresh signed OIDC proof, sign in through GitHub to the same UUID/profile/grant, then write and reload a native repository label |
| Organization consent | Create an invitation, accept visibly, verify native membership, remove it and refuse private organization metadata while retaining closed-offer history |
| Projects | Concurrent edits preserve account drafts, conflict handling, exact retry and native history |
| Team access | Save Admin, downgrade to Write and revoke; preserve the existing writer Security view while denying administration and proving actual native write/denial |
| Repository transfer | Another account accepts the transfer through the browser and the native ownership result is verified |

The Team/organization navigation and accessible-control corrections are fixture
changes, not wider authorization policy. The own-identity list also passed its
qualified original-SCIM deactivation/reactivation regression: unusable methods
are not offered as source proof, existing bindings remain fixed and an independent
parent session is not retired by another connection's provisioning change.

Fresh combined library test construction passed in **273.023s**; the server CLI
test build passed in **1.295s**. The newly pinned server test executable ran the
exact canonical Rust exporter in **0.031s** and reproduced browser declarations
byte for byte. No declarations were hand edited. Artifact SHA-256 values:

| Artifact | SHA-256 |
| --- | --- |
| Server library test executable | `a6c7411cce717afd946cdf59bb110f040550d65454900a719a92152080c5623e` |
| Canonical browser contracts | `fd6fa914224f0683691a6c43ff7e215b8a42c47cd4e319278db5689a8c36302b` |
| Normal server executable | `ad423c644d8d2f454d990e3fa751939bc482edeec86798e2c3618c294c991a31` |
| Normal CLI executable | `66befc1a66acf2cc0e635c485cfb1a0d27e7806914ea7bafe5575810a6e10a7c` |

Receipt owner: `phase2-final-native-qualification-05/receipt.json`, with per-case
logs, fresh canonical export, executable hashes and normal product/help results.
The canonical exporter is a prerequisite outside the 985 selected-case count;
the 60 ignored selections do not count as executed qualification.

The separate actual-checkout UI receipt passed full typecheck, formatting,
**25 focused units**, a production build in **15.951s**, and **58/58 isolated
mocked-HTTP Playwright cases** in **118.131s**. Its **488 source/config/contract/SVG
inputs and 408 final assets** still match the native candidate. Those 896 inputs
are unchanged; the seven embedded native journeys provide separate real
provider-fixture/storage wiring proof. Session/read generation resets reject
old authorized responses while preserving account-bound Project/Team recovery.
The bootstrap executable was not used for these end-to-end journeys.

### Lint and the mechanical LFS successor

Server Clippy06 at `85d86bab1a8846d47c1168b16b1e362b2459a35f` completed in
**170.006s**, exit **101**, with all 6,134 inputs unchanged. It reported **zero
related source-located diagnostics** and five emissions for four unchanged
baseline findings: the S3 write enum size, a download-test path borrow, shutdown
test-item ordering and the shutdown `double_must_use` expansion. Exact source and
build-configuration comparison is recorded in
`phase2-server-clippy-06/classification.json`. The full server gate **failed**.

Two additional unlocated compiler warnings reported `rust-objcopy` debug-info
stripping aborted with SIGABRT, one each for `crab-s3-gateway` and `crab-server`.
Both remain in the raw receipt and are reported separately from source findings.
No new dependency override or lint suppression was added. The existing CLI CI
correctness/suspicious lint gate **passed in 149.794s**.

The initial strict LFS run emitted 12 related mechanical diagnostics. The
successor `1ddabcd0d1fcc5cff5e95c60ae86d000bfcf3748` changes only
`crates/crab-lfs/src/lock/mod.rs` and `lock/preparation/mod.rs`: remove redundant
borrows, remove reflexive `Bytes::from(Bytes)` conversions and express the same
short-circuit certificate retry condition as a let-chain. Immutable models,
codecs, interfaces, storage keys, CAS ordering and behavior are unchanged.
Strict all-target LFS Clippy **passed in 2.614s** on those exact after hashes.

The fresh combined library test build passed in **311.036s**; its executables
then passed **106 affected cases, zero
failed and zero ignored**, with all 6,134 successor inputs unchanged: shared LFS
18, CLI lock/publication/push 34, direct CLI cache/adapter 20 and server 34.
The successor server test executable SHA-256 is
`c97203087cff6bdab6583d97920daf11f357c937cf729529b8e52310a2242762`.
Receipt: `phase2-lfs-successor-qualification-01/receipt.json`; equivalence proof:
`phase2-lfs-clippy-cleanup-staging/evidence.json`.

The **925 cases, seven browsers and normal product/help proof remain tied to
Native05 at `85d86bab1a8846d47c1168b16b1e362b2459a35f`**. The 106-case fresh
successor scope qualifies the exact two-file cleanup; it is not a full rerun and
its count must not be added to 925 as unique coverage. Auth, UI, schema and
configuration did not change. Keep the PR draft for review of the documented
failed baseline server lint gate and remaining enterprise acceptance gates.

These finite tests and real restart/lost-reply cases do not establish an
exhaustive process-kill-at-every-durable-boundary matrix. No live GitHub/Okta
deployment has been supplied. Tenant-required SSO/assurance and credential
approvals, tenant-scoped SCIM enrollment/team lifecycle, self-hosted operation,
managed administration/isolation and release-artifact qualification remain open
in Phases 3–7. Original-source SCIM handling is not scoped SCIM delivery.
Current subject-wide OIDC backchannel logout remains a documented `sub`/`exp`
subset; SID-selective and actual Okta delivery need separate qualification.

## Historical snapshot receipts

### Phase 2 bootstrap and Native01–04 (superseded snapshots)

The integrated base is `crab-v2` at `298bf8907a5`. The connection-aware
implementation checkpoint is `e82aadeb3fa`. It includes native platform
GitHub/OIDC test/activate/disable, revision-bound callbacks, qualified
session/credential/logout authority, fresh-OIDC identity linking, exact uncertain
commit recovery and the login/account UI. GitHub-only accounts require audited
operator recovery. Email and issuer equality never link accounts. Tenant-owned
runtime login and tenant trust/credential policy remain later work.

The combined server/CLI/LFS library test build passed in **317.673s**, with all
**6,131** captured source and embedded inputs unchanged. Its server test
executable SHA-256 is
`1d60ff4885722bbaa32d0c35d2a401994b15b48b75ed1310d862b33951aa5654`.
That bootstrap executable embeds the preceding UI and is used only for canonical
contract export; it does not qualify the new embedded browser experience.
The exact Rust `api::contracts::export_browser_contracts` test passed and produced
the checked-in TypeScript declarations. No declarations were edited by hand.

With those canonical contracts, full UI typecheck, **16 focused request and
login-navigation units**, production build and formatting passed. The production
build took 14.891s. **23 focused mocked-HTTP browser cases passed**, with no
failures, skips or flaky retries, in 18.847s against this checkout's new login,
account-link and private-account readers. The first browser invocation stopped
before tests because another process claimed the default port; the isolated
rerun used its own Vite process and ephemeral port without reusing that server.
The complete source and final embedded bundle remained unchanged during that
rerun. This is UI proof; actual provider/native browser qualification is separate.

The successor all-target server Clippy run completed in 192.326s with all inputs
unchanged and **no remaining diagnostics from these changes**. Its full gate still
fails on four distinct pre-existing server findings: the S3 content enum's size,
a download-test path borrow, shutdown-test item ordering and `async_trait`
shutdown expansion. The dependency-inclusive invocation also reports four
`double_must_use` diagnostics from unchanged `crab-storage` trait expansions on
Rust 1.99.1. Exact offending source regions/types and locked macro dependencies
match the integrated base. No dependency override or lint suppression was added.
Formatting and diff whitespace checks pass.

The first final-artifact run at `acd4aaee835` rebuilt all three library test
targets in 330.977s and the server executable test target in 189.622s. It recorded
**906 passed, 13 failed and 64 ignored** across 983 unique selected cases, with
all source and embedded inputs unchanged. The server test executable SHA-256 is
`f895a1273d35f6dba20530ea2791e5c7f9ae17becf45b58a1fa40e58fcc1972a`.
The member-editor and private issue-view embedded browser journeys passed. The
linking browser completed fresh OIDC proof, GitHub linking/sign-in and its actual
native label write; its final assertion incorrectly assumed no seeded labels.
The normal product build was not run because the selected tests had failures.

The successor restores safe browser redirects for suspended accounts while
retaining API denials and native guards. Fixture corrections use actual scoped
source proof, immutable connection protocol, private preparation, reserved merge
intent, explicit profile names, Local authority and seeded label baselines.
A separate controlled UI review reproduced old repository, issue, organization
and work responses crossing accepted account/session changes. The correction
accepts the session snapshot and read generation together, cancels shared reads
before exposing changed scope and resets read state; Project/Team command owners
retain their exact account-bound recovery. Its isolated source-copy proof passed
58 browser cases, 25 units, full typecheck, formatting and production build.
Integrated checkout validation also passed: 58/58 focused mocked-HTTP browser
cases in 118.131s, 25 units, full typecheck, formatting and a production UI build
in 15.951s. All 488 UI source/config/contract/SVG inputs stayed unchanged; the
408 rebuilt asset files remained unchanged after the build. Canonical contracts
still have SHA-256
`fd6fa914224f0683691a6c43ff7e215b8a42c47cd4e319278db5689a8c36302b`.
The new embedding and native execution remain required; these UI results do not
qualify live providers.

The second final-artifact run froze `4a15d5a5b77` and all **6,134** source and
embedded inputs. Combined library test construction passed in **288.734s** and
the server executable test build in **191.318s**. It recorded **919 passed,
three failed and 62 ignored** across **984 unique selected cases**. The server
test executable SHA-256 is
`b6dea170fe60dbb8e9f8dec2f0ba40797d865c84abb10057b6ac0ee8971258ea`.
Canonical contract matching and the lifecycle, tenant, retained actor/import,
review/queue/search, notification/email/watch, shared LFS and CLI lanes passed.
Four native browser journeys passed: member grant/write/revoke, private issue
views, fresh-OIDC-to-GitHub linking/sign-in with the same account/profile/grant
and a real native write, and Project conflict/account isolation/exact retry and
history. The linking case took 9.807s; the Project case took 6.866s.

The remaining assertions concern the bare account catalog's existing 401,
the removed global `managed` response field, and an organization browser fixture
that opens the overview but expects the People page. Source corrections retain
the catalog denial and separate qualified SCIM lifecycle from the UUID-wide
operator hold. The browser fixture must navigate the actual People interface;
its invitation, native membership and removed-member privacy assertions remain
required. The normal product build was correctly skipped while these cases
failed.

A separate source review found that the account identity list could advertise
an original-client method as available after SCIM deactivation. Actual login and
link requests already denied it. The correction reuses the existing qualified
provisioning check for listing, performs no provider request, and propagates
authority/storage failures. Its new HTTP/native regression covers deactivation,
reactivation, the independent parent session, unchanged bindings and corrupt
policy refusal. This regression passed in the third artifact run.

The third run froze `ddb0d2d468d` and the same 6,134 source/bundle inputs.
Combined library test construction passed in **273.664s** and the server CLI
test build in **162.985s**. Its fresh exact Rust exporter passed and reproduced
the canonical contracts byte for byte. The server test executable SHA-256 is
`81c063fdddce7dfa0101ce9c5fdec97b30f0108d7092050d77ed8c56c9a4d933`.
All **918 executed ordinary cases passed**, including **180 auth cases**;
the required browser phase then recorded five passes and two failures. The
combined result was **923 passed, two failed and 60 ignored** across **985
unique selections**. Source and embedded inputs remained unchanged.

The passing browsers include member grant/write/revoke, private issue views,
fresh-OIDC/GitHub linking/sign-in/native write, Project conflict/exact retry and
cross-account repository transfer. Organization consent still clicked People
before the post-callback session check completed. Team grant/revocation reached
the saved Admin role but its fixture treated the current Radix combobox as an
HTML select. The successors wait for the actual navigation/form state and use
the existing accessible select helper. Consent/privacy and the Admin grant,
Write downgrade and revocation effects remain required; no authorization rule
changes. The normal
product build was skipped while these browser fixtures failed.

The fourth artifact run at `7bedc29cde6` passed combined test construction in
**290.278s**, the server CLI test build in **1.256s**, and a fresh canonical
export in **0.029s**. Its browser-first preflight recorded **six passed and one
failed** across seven executed cases; the planned 985-case ordinary/combined
matrix and product build did not run. Organization consent/removal/privacy now
passed. The remaining Team assertion expected no Settings link for a writer,
but both current source and the integrated base intentionally expose the
Security view. The successor preserves that allowed view and instead proves
administrator navigation and direct Members access are denied, an old session
can still perform a real Write operation, and a valid self-admin mutation cannot
change the catalog. Team revocation and removed-user privacy remain required.
No production policy changes are part of this fixture correction.

The next combined gate rebuilds the current artifact, runs its canonical Rust
exporter and repeats all selected native owners. Seven sequential embedded
browser journeys run before the ordinary matrix so fixture failures stop that
attempt early. They include team grant/revocation and cross-account repository
transfer. Independent ordinary test processes use isolated storage,
temporary roots and ephemeral listeners; builds and browsers remain sequential.
The persistent CI browser gate requires all seven exact tests and retains
per-case log/binary hashes. Current-source execution and the final normal
server/CLI/LFS build remain pending. Earlier binaries do not qualify this
successor. Seeded durable interruption cases and the actor suite's real
restart/lost-reply proof do not establish an exhaustive process-kill matrix at
every durable boundary.

Tenant SSO/assurance, tenant credential approvals, scoped SCIM, self-hosted
operational delivery, managed administration/isolation and release qualification
remain open. Current subject-wide OIDC backchannel logout is a documented
`sub`/`exp` subset; SID-selective logout and the actual Okta logout protocol and
delivery require separate qualification. No live GitHub/Okta deployment has been
supplied. Keep the PR draft; these local receipts do not establish enterprise or
managed-service support.


### Native04 and pre-bootstrap snapshot


The latest integrated base is `crab-v2` at `298bf8907a5`. Native04 froze
`fed8c93b54affc05087742ebadf4829ce34c57db` and its embedded UI. The combined
server/CLI/LFS library test build passed in 487.448s; the server executable test
build passed in 281.644s. Its finite main run recorded **510 passed, zero failed,
34 ignored**, including the actual native member-editor grant/write/revoke
browser journey in 9.571s. The normal combined product build passed in 968.518s;
both normal `crab` and `crab-server` help commands passed. The server test
executable SHA-256 is
`bd6a1876786dc9423164269b04b31c95d5332f53e4151d89de67a1c7c5722ce6`;
the normal server executable SHA-256 is
`c5312c794d978c066b03867fc88e9730e30e2b4928dcad185dbf9e4eb77afbd4`.

Supplemental native-owner execution on that same binary recorded **104 passed,
one failed, zero ignored**. It covers Directory preferences/preparation, account
binding/migration, Organization authority, catalog and Git/logout consumers. The
failure exposed a real upgrade bug: the new session namespace moved the shipped
logout replay fence. The correction preserves the released v1 key/hash/payload
independently of sessions. New pending/completed/conflicting-token and reopen
regressions are authored; this correction still requires combined execution.

The latest private issue-view implementation uses UUID ownership without origin
lookup or read-time enrollment. Its new native/HTTP cases pass Native04. Browser
regressions separately reproduced delayed responses crossing an account switch
in views, saved replies, filters and inbox. The correction gives verified
account-private readers independent abortable transports while retaining one
shared fetch/error/header/timing implementation and public read coalescing.
Twenty-eight focused mocked-HTTP browser cases, eight request unit tests, full
UI typecheck and formatting passed; the corrected UI production build passed.
These are browser-source checks, not new embedded-native qualification.

Connection-aware platform GitHub/OIDC login, native test/activate/disable,
revision-bound callbacks, source-qualified sessions/credentials/logout, strict
fresh-OIDC identity linking and exact uncertain-commit recovery are implemented
in the next combined source. GitHub-only accounts require audited operator
recovery. The prepared original source retains the tagged logout reservation;
independent connections use qualified reservations. The combined current-source `cargo check -p crab-server -p crab-lfs -p crab
--locked --tests` passed in 283.906s with all 6,131 captured inputs unchanged.
Canonical Rust contract export and actual protocol/native/browser execution are
still pending. The composed UI additionally passed 29 mocked-HTTP browser cases
and nine request units; full typecheck remains blocked by the unexported new
Rust declarations and must pass after canonical generation. Earlier binaries
do not qualify this implementation.

The server all-target Clippy gate found implementation diagnostics, now
corrected in source; its successor run remains required. Existing server
diagnostics also remain in unchanged S3 content layout, native runtime
shutdown-test layout/macro expansion and a download-test path borrow. The dependency-inclusive
gate also reports four `double_must_use` diagnostics from `async_trait` expansion
in unchanged `crab-storage` traits on Rust 1.99.1. Those source files and the
locked macro dependencies match the integrated `origin/crab-v2` base. No
dependency override or lint suppression has been added.

Tenant SSO/assurance, tenant credential approvals, scoped SCIM, self-hosted
operational delivery, managed administration/isolation and release qualification
remain open. No live GitHub/Okta deployment has been supplied. Keep the PR draft;
these local receipts do not establish enterprise or managed-service support.

### Earlier snapshots


The following receipts belong to their named older snapshots. Statements that
work was pending describe those snapshots; the current boundary is above.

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

The offline Phase 2 assembly now contains native platform connection lifecycle,
actual provider-test callbacks, redacted login choices and the canonical
`/auth/connections/{UUID}/login`, `/callback` and `/backchannel-logout` paths.
`[auth]` supplies original-client metadata and application origin/key references;
a persistent `state_key_file` is mandatory even on loopback. Flows and human
credentials use new connection-qualified formats with explicit reissuance,
positive original/independent source proof and UUID-global lifecycle checks.
Retained SCIM remains original-client-only; new SCIM accounts use qualified native
bindings without raw-origin enrollment. Email/issuer equality never links users.

This assembly is staged/source-only. The current Phase 1 build reached code
generation but has no completion receipt; it is not proof for Phase 2. Executed
Phase 1 receipts below remain limited to their named snapshots. The
[operator sequence](crab-server-identity-preparation.md#platform-connection-runtime-cutover-staged)
documents the staged API, not a deployment recommendation. Tenant SSO/credential
policy and captured worker source reapproval (Phase 3), tenant-scoped SCIM
(Phase 4), live isolated GitHub/Okta deployment (Phase 5), managed isolation and
release/image/chart qualification (Phases 6/7) remain release gates.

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

## Implemented authority boundary

Directory UUIDs own human grants, authors, self edits, review/queue identities,
preferences, notification recipients and shared hosted LFS locks. Provider claims
remain attribution. Explicit retained preparation preserves source objects and
immutable receipts, refuses ambiguity and fences serving until certification.
Private Tenant bootstrap, organization binding, availability and current account
eligibility cap repository/organization admission; they do not supply required
SSO or machine approvals.

Platform runtime connections replace configured-single-client sign-in. Native
revision/generation and fixed qualified bindings fence callbacks, sessions and
derived credentials. Public linking verifies an existing same-account OIDC
method with signed fresh authentication time before target identity possession;
it cannot enroll by email, retarget a reservation or upgrade the parent session's
assurance. Durable recovery retains its original input and native transport
identity; current own-account reads can recover committed facts after expiry.

Original-source qualification binds client/preparation and each retained
authority namespace to its physical storage target. Original-only SCIM/group
reconciliation remains separate from future tenant-scoped provisioning. The
private Tenant connection drafts do not yet enable tenant-specific login policy.
No live provider or deployment support claim follows from source review.

## Remaining priorities and completion criteria

The order below follows the dependencies in the eight-phase plan. Passing one
row does not close later rows or establish enterprise support.

| Priority | Remaining work | Completion evidence |
| --- | --- | --- |
| 1: finish current-source review gates | Native05 finite tests, fresh canonical export, seven embedded browsers and normal product/help checks passed. Record and review current-source Clippy06 and persistent CI results | Exact source/artifact receipts; no related lint failures or unreviewed regressions; CI executes the same required browser identities |
| 2: broaden retained cutover fault proof | Native05 covers account-owned resources, notifications/watch, shared locks, drafts, private-read isolation and retained preparation. Complete the exhaustive process-kill/recovery acceptance matrix and deployment-scale inventory qualification | Fresh and retained installs preserve account/resource UUIDs and historical attribution; every required interruption resumes; incomplete or ambiguous inventory keeps serving closed |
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
