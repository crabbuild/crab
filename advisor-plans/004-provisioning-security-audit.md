# Expose scoped provisioning recovery and durable security export

Priority P1; effort L; risk HIGH. Planned at ea56146f, November 30, 2026. Depends on first-slice runtime acceptance and plan003 source authority. Reconcile drift against plan003 before dispatch. This is a subsequent implementation plan, not completed work.

## Current owner evidence

Under crates/crab-server/src/:

- api/organizations/teams/mod.rs:314 exposes applied binding/version/capability only.
- auth/scim/groups/store.rs:129 settles desired state before returning ordinary directory reads, so a projection failure can obstruct diagnostics.
- auth/scim/mod.rs:108 redacts persistence failures into transient unavailability but records no durable bounded failure category.
- auth/account_credentials.rs:219 writes index before PAT/S3 credential; :270 deletes credential then index. A later logging call can be permanently lost.
- auth/state.rs:135 publishes sessions after identity marker; :247 fences parent expiry before cleanup.
- auth/git_tokens/mod.rs:195 attaches child token to parent via CAS; revocation detaches inventory before child cleanup.
- auth/accounts.rs applies operator/managed lifecycle via account-revision CAS. Preserve independent operator holds and immediate credential fences.
- auth/backchannel_logout has durable replay fences; replay must not revoke a later session.
- cells/repository/deploy_tokens.rs commits credential lifecycle natively without audit; cells/organization/automation.rs already commits native audit, which must not be duplicated.
- api/organizations/audit/mod.rs:99 owner-admits/rechecks access and exports bounded JSON/CSV continuation with formula protection.
- server/mod.rs:448 serves management through verified mTLS. peer/tls/mod.rs:222 captures certificate fingerprint; :318 implements Axum Connected. Production currently does not install that connection information; tested TLS composition does.

Read whole owners, callers, siblings, tests, scoped docs and upstream contracts before implementation. The object_store listing contract does not guarantee order: no last-key cursor over unordered listing.

## Authority

Organization owners see only their approved binding diagnostics. Global security audit/export uses existing private mTLS management and CLI; no new browser-wide administrator role. Attribute operator requests to verified certificate fingerprint, not a header/name or assumed human. Account credential UI remains account-scoped; organization automation audit remains organization-scoped. Never expose provider tokens, private subjects, raw dependency errors, token/storage-key digests or signed claims through owner diagnostics.

## Stage A: Provisioning status and exact-target retry

1. Extend plan003's existing desired projection/binding owner with desired group/internal projection revisions, native applied revision, latest applied time, pending status and bounded allowlisted failure category/time. Preserve full source errors internally. Diagnostics-write failure never clears pending work; absent diagnostic metadata is not healthy proof.
2. Status reads applied native binding and raw desired diagnostics independently of global settlement. Admit current owner/binding, capture both, recheck current authority/generation, then return applied state plus explicit diagnostics availability. Do not hide applied state behind an unrelated failed reconciliation.
3. Retry captures organization/team, exact binding generation and desired projection revision. Resume only that approved target. No provider membership replacement, permission changes, stale generations, unrelated organizations, premature success or error clearing on request alone. Reuse pending projection and permanent team command receipts if needed, not another ledger.
4. UI shows desired/applied/time/pending/failure and truthful retry. Apply first-slice storage-before-effect and uncertain-result rules.

Red/green regressions: applied state readable while directory fails; failure survives restart; retry advances applied once; lost reply/reload no duplicate audit; old generation rejected; owner departure/access loss denied; organizationA cannot targetB; no secrets/private roster/raw errors in status or export.

## Stage B: Source-coupled security audit

Review exact persistence/preparation design before edits. A post-effect log append is insufficient.

1. Typed allowlisted events: session issue/explicit revoke, bounded sign-in rejection without unverified claimed identity, user/provider logout, operator suspend/reactivate, managed activation/deactivation/deletion, Git issue/batch revoke, PAT/S3 issue/revoke, deploy token issue/revoke. Keep credential commit distinct from HTTP reply delivery. Do not report failed-login cleanup as user logout.
2. Stable event/correlation IDs, occurred/recorded times, qualified private target/stable account, public opaque credential audit ID, account revision, repo/org UUID if applicable, outcome and trusted initiator. Never bearer/CSRF/code/state/nonce/verifier/JWT/token digest/S3 salt/raw request or error bodies. Session/Git export IDs must not be storage-key hashes.
3. Bound pending event(s) commit WITH actual authority mutation: session create/expiry CAS, Git attach/detach CAS, PAT/S3 primary create or revoked tombstone CAS, account lifecycle CAS, provider replay/fenced session changes, native deploy transaction. Existing automation audit remains canonical. Verification denies tombstones before cleanup. Do not erase source pending event until exact sink ID+payload digest acknowledged.
4. Explicitly prepare a private native Directory event sink: append atomically deduplicates ID, rejects digest conflict, allocates monotonic recorded sequence and stores event/receipt. This permits captured-upper-sequence export despite delayed outboxes; event-time object listing cannot. Bounded fair restart-safe source discovery must be durable or exhaustive without listing-order assumptions.
5. Reserve bounded revocation capacity: sink outage may backpressure new grants/reactivation but cannot prevent suspension/logout/revoke. Semantic no-ops add no events; finite revoked/tombstoned authorities cannot accumulate unbounded retry events. Review coalescing/queue capacity carefully: do not discard distinct committed transitions to claim boundedness.
6. Tagged alpha.1 StoredSession/IdentitySessionMarker/StoredGitToken/logout replay records deny unknown fields; outbox additions are persistent contract changes. Use explicit private bounded resumable preparation and coordinated fleet admission; retired decoders only in preparation, no serving migration/fallback. Preserve active authority/marker/expiry; do not fabricate historical login events. PAT/S3/group stores are absent from that tag, but preserve current development data through explicit preparation.
7. Lifecycle prerequisite: deploy/operations.md currently permits one-day expiry of sessions/markers/Git tokens. That can erase pending evidence. Retain authoritative records until acknowledged cleanup and update/preflight lifecycle rules before enabling lossless audit, or review another equally durable coupling. Audit is persistent, included in full-root restore, with documented retention/capacity and no silent receipt pruning.
8. Private bounded paginated management audit and CLI JSON/CSV export: cursors bind filters+captured upper recorded sequence, stream every continuation, neutralize CSV formula cells. Install PeerTlsIdentity ConnectInfo on verified private listener and expose only fingerprint accessor. Public HTTP/org-owner/PAT/Git/S3 credentials never gain global audit authority.

## Scope / boundaries

Existing SCIM, credential/session/account/deploy owners, private management/CLI, Directory native schema/preparation, relevant organization status UI/contracts and adjacent tests/docs/qualification. No unrelated identity policies, multi-IdP redesign, new browser admin role, lockfiles or provider overrides. Do not create a second credential authority or independent unfenced offboarding journal.

## Verification

Own target directory, --locked/default toolchain, RUST_MIN_STACK=8388608 for server lib tests, UI built/frozen before server compile. Focus new owner regressions plus existing auth detached-token cleanup/racing-attachment, backchannel logout, GitHub personal-token scopes/account state, S3 access-key revoke and TLS identity tests; broad auth suite in CI/dedicated environment. UI unit/typecheck/browser, Rust/changed-file format and generated-contract checks pass.

Real RustFS + three-replica Kubernetes OIDC/SCIM acceptance: every credential family emits exact event and denies next request after revoke on every replica; sink paused during revoke/process crash later drains once; lost append acknowledgement preserves sequence; duplicate provider logout preserves later session; reactivation fresh creds only; multi-page captured export with concurrent late outboxes no missing/duplicate sequences; full-root+external-key restore retains outboxes/events/receipts/fences; leak checks; org owner global/cross-org denial. Synthetic accounts only, human preview intact, dedicated K8s callback/client. Record exact source/UI/image/chart/provider/harness versions; no live-proof claim from mocks.

## STOP

Unreviewed source format/preparation or retention; cleanup outruns publication; audit outage blocks revocation; retry broadens authority; diagnostics leak private identities/errors; unbounded discovery/queues; unordered-list cursor; second independent journal; or verification fails twice. Parent reviews whether this is the best fix: source-coupled outboxes plus existing private authority, rather than handler-only logging or expanded owner privileges. No runtime-readiness verdict yet.

## December2 reviewed execution boundary

StageA implementation and focused checks pass:5 new HTTP regressions,16
affected projection/journal cases, fresh RustFS component1/1, strict all-targets
Clippy, actual Rust contract export/freshness,10 UI units,8 browser cases,
typecheck and production build. Exact-candidate Kubernetes qualification is open. Keep native applied state independent of
unavailable desired diagnostics; retry only the captured group/generation/revision.

StageB decisions: MarkerV2 alone owns Pending→Active→Revoked and Git inventory;
static session parents cannot remain a competing revocation owner. Revoking a
pending login fences activation without inventing an active-session logout.
Explicit preparation preserves opaque legacy account holds/revisions with no
pending event; a future qualified mutation verifies its key and binds its target
in the same CAS. No serving legacy decoder or fabricated Directory actor.
Keep desired SCIM resource deletion distinct from actual account deactivation;
record each at its actual source CAS without changing plan003 ManagedProof.
Durable sign-in rejection covers admitted Flow attempts only; unknown invalid
state uses bounded metrics, and interrupted flows cannot become invented failures.
Reserve negative capacity before grants. Cleanup/lifecycle must preserve source
outboxes until exact sink ID+digest acknowledgement. Include deleted repository
UUIDs in deploy-token discovery; restoration expiry is not physical purge proof.
Use verified private TLS identity, exhaustive unordered-source scans and bounded
round-robin source kinds. No new per-file evidence framework. StageB source edits
wait for StageA acceptance and the coordinated Cargo/UI freeze to end.

## Account slice implementation

004B1 implements account operator/managed source-CAS outboxes, three bounded
slots reserving both independent negative authorities, private explicit legacy
preparation, fair retained discovery, permanent native ID/digest receipts and
captured-sequence JSON/CSV export. Production management installs verified
PeerTlsIdentity; no new public global-audit authority. Focused source/native/HTTP
checks, credential siblings, fresh RustFS provider, strict Clippy and formatting
pass. Actual native mTLS certificate attribution, JSON/CSV formula protection,
duplicate reconciliation/restart persistence and two-process SCIM revocation
against fresh RustFS also pass. Session/Git/provider,
PAT/S3, Flow and deploy-token producers remain open; do not mark StageB complete.

## Admitted Flow rejection slice

Source implementation adds FlowV2 single-claim rejection authority and a fifth
bounded delivery source (three visits each, at most15 per frame). Original claim
CAS commits Admitting before email/session effects; interruption after that point
is uncertain, never a fabricated rejection. Anonymous events reuse the existing
BLOB sink with `target:null`; existing identity event bytes/digests remain exact.
Stopped-writer preparation retires legacy login attempts without historical
events, requiring fresh sign-in while preserving real existing sessions. Flow
lifecycle expiry must be disabled. Source tests are authored; compile/runtime
acceptance is pending. Native deploy-token and distinct desired-SCIM-resource
delete events remain outside this slice.


## SCIM desired User deletion execution slice

Snapshot format2 adds one pending provisioning-attributed deletion delta per User,
committed with its desired tombstone. Active and already-inactive deletion share
that owner; Account activity events stay unchanged. Every undeleted User reserves
canonical event/source bytes and one future resource version. Same-UUID recreation
backpressures until exact prior ACK; no mutation waits on sink delivery.
Authentication owns one raw bounded codec/ETag CAS used by provisioning,
preparation and delivery. Format1 is read only during stopped-writer preparation,
which preserves complete work/consent/evidence and creates no historical events.
ACK is metadata-only: exact UUID/digest/nonzero sink sequence clears the captured
slot without changing Snapshot/resource/Group revisions, proofs, work or scheduler.
Do not reserve global provisioning revision counts: worker continuation can save
indefinitely and retains its existing finite-counter Capacity boundary.

Auth lane quotas are Account3 +Session3 +PAT2 +S3Key2 +Flow2 +SCIM3 =15; one
Repository visit keeps the combined bound16. Failed targets rotate. New source,
capacity/migration/CAS regressions and an existing-fixture RustFS deletion/restart
smoke are authored; compiler, focused runtime, strict lint and live-provider gates
remain unrun until parent integration. This is no enterprise readiness claim.
