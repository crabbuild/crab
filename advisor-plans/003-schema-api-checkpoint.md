# Managed enrollment: implementation checkpoint

Priority P1; effort L; risk HIGH. Prepared against `63e8004dddd17ddc704f97ee539c985e73bf5f84`, November 30, 2026. Companion to `003-managed-enrollment.md`, whose full scope and STOP conditions apply. Execution began against accepted `28da0926ce6d32e9ca016b8918753c0e754b5744` after plan009's single-run RustFS acceptance, original-import read-only inspection and native8843 restore. Native source sliceA and canonical human/managed journal sliceB have focused component acceptance. C/D remain deferred at the user's closeout request; HANDOFF.md and the final sanitized component evidence are the resume entry. No complete implementation or runtime acceptance claim. Reviewer maintains the index. Execution checkout: existing `crab-import-recovery/Crab`, with its own target `$HOME/Workspace/crabbuild-target/crab-import-recovery`; no new worktree. Run child-target commands only from that checkout.

First command: `git diff --stat 63e8004dddd17ddc704f97ee539c985e73bf5f84..HEAD -- crates/crab-server/src/auth/scim crates/crab-server/src/cells/organization crates/crab-server/src/catalog crates/crab-server/src/api/organizations crates/crab-server/src/server packages/ui/src/features/organizations`. Reconcile accepted009 changes before editing. Read root, crates and server instructions, complete owners/callers/tests below. Do not restart another build while the parent/import executor has a build window.

## 1. Native authority and explicit preparation

Keep Organization class `SCHEMA_FORMAT=3` and all existing Cell UUIDs. `cells/organization/mod.rs::initialize` owns identity/class admission; it must not recreate old organizations. `commands::Bootstrap` initializes new feature state. Extend the established bounded feature-preparation pattern in `teams/preparation.rs`, not serving-path DDL. Proposed narrow owner: `cells/organization/membership/{mod.rs,schema.sql,preparation.rs,tests.rs}`. Existing team sync delegates source decisions to this owner; team roster SQL stays owned by teams.

Native relations need indices and bounded query pages/transition frames; there is no established global organization member/team-count cap. Persistent SQL rows, retired generations and receipts may grow over lifetime, as existing `organization_team_submissions` already do. Do not invent an admission cap/config or claim a total-storage bound. The concrete limits here are <=50 people per transition frame and existing issuer limits (4096 groups,32 links/group,1000-person roster), plus byte bounds on requests/results/documents; they do not bound lifetime SQL row counts. Never encode the whole lifetime inventory in one JSON document.

Execution refinement: frame selection merges bounded desired/current-source pages with the raw `(team,actor)` roster page, including NULL and dormant tombstones. First link must clear pre-existing manual roster edges; unlink must prevent dormant edges from returning through manual reinstatement. Each stored branch is limited before merge/sort; no full history scan or populated-table index build. No-op history frames advance durable cursors without inventing effective grant changes. Keep an enrolled generation active through each journaled unlink frame; retire it only after the last frame. An earlier generation may retire during the narrower sync-only-to-enrollment upgrade because it grants no organization membership. Native applied revision is optional until completion, never revision zero. Source-inspection cursors bind organization/member/revision; source-only changes must invalidate those cursors even when effective grant counts remain zero.

| Relation | Required authority |
| --- | --- |
| `organization_membership_control` | actor PK; nullable manual membership epoch; nullable exact explicitly removed member version. Hold survives source/generation turnover. |
| `organization_membership_bindings` | generation PK; team and provider group UUID; consent `existing_members` or `enroll_members`; active/retired state; last internal projection revision. A retired generation cannot become active again. |
| `organization_membership_sources` | generation+actor PK; desired bit; nullable granted membership epoch. Desired-but-held source has no effective epoch. |
| `organization_membership_projection_receipts` | generation+revision+frame PK; exact input digest and minimal terminal outcome. No mutable current-provider lookup during receipt recovery. |

Do not conflate `Member.version` and membership epoch: `teams::membership_changed` advances epoch only when active changes. Effective source requires active generation, desired=true and the current epoch. Role-only edits retain incarnation. Preparation backfills every currently active member as manual, preserves inactive tombstones/epochs, and registers old bindings as sync-only; never infers past managed provenance from the IdP. It must settle/block existing membership journals and binding edits during preparation. Fresh bootstrap starts Ready; existing feature status is Missing/Building/Ready with version-bound bounded frames, modeled on team preparation (8 records/frame). Preparation covers both member rows and binding inventory before Ready; no partially prepared source admission.

Proposed private operations (IDs110–113 are unused in the current Organization query/command owners; recheck after009):

```rust
// Shapes, not a new public service or external authorization token.
enum Enrollment { ExistingMembers, EnrollMembers }
enum ProjectionEdit {
    Link { actor: Uuid, team_version: u64, request_id: Uuid, enrollment: Enrollment },
    Refresh,
    Unlink { actor: Uuid, team_version: u64, request_id: Uuid },
}
struct ProjectionKey { organization: Uuid, group: Uuid, generation: Uuid, revision: u64, frame: u32 }
struct SourceChange { actor: Uuid, expected_member_version: Option<u64>, expected_epoch: Option<u64>, desired: bool }
struct ProjectionInput { key: ProjectionKey, team: Uuid, edit: ProjectionEdit, changes: Vec<SourceChange> }
// Existing private native request authorization, not deserializable public authority.
// Check returns the frozen source/roster/member decision plus exact departing incarnations.
PrepareMembership / MembershipPreparation: ID110 command/query
InspectMembershipSources: ID111 query
CheckManagedProjection: ID112 query
FinalizeManagedProjection: ID113 command
```

Use validated native decision types, not caller-built booleans for `final_source`/`owner`. Check verifies actual native manual/source/hold/Owner state; returns <=50 selected people, bound versions/epochs/generation/order and input digest. Finalize validates/replays this exact decision and atomically updates source, active membership, epochs and team roster. Retain minimal historical receipt after unlink/revocation; same key+different digest conflicts. Existing SyncGroup ID19 becomes the single delegate to this owner for sync-only and enrollment modes; do not leave its old independent roster writer. Query authorization limits source inspection to current owner or the member's own source summary. Trusted provisioning operations get only the existing private reconciler admission, never a public browser bypass.

SliceB refinement: `Member.version` is not the membership epoch because role-only changes advance the version. Exact before.version plus Finalize's full native recheck already fences changed incarnations: active flips advance that version. Do not add unused epoch metadata solely for representation. If Catalog orchestration actually consumes an epoch, capture its native value in the frozen decision rather than infer it from the version or the resulting source epoch, which is absent on retirement. Cleanup selects only actual active-to-inactive decisions, never all desired=false source changes. An already-applied native frame with no pending Catalog decision returns its saved progress without another Catalog prepare, grant edit or audit event.

Execution refinement: permanent native receipts bind both the exact projection input and the complete frozen decision, including organization, selected people, incarnations and continuation. Keep only digests/minimal outcomes, not another historical roster copy. Native Finalize may recover its exact decision after authority changed; a changed decision under the same input must conflict. Validate serialized input/decision/binding budgets before effects, including SQL blobs that bypass the KV document helper. Team version exhaustion must roll back the whole frame, preserving the prior checked-version contract. Owner consent/link and completed unlink retain truthful human attribution in the same native transaction; automatic membership projection keeps its typed source attribution.

Sibling native edits are required: bootstrap/invitation create manual provenance; owner promotion creates it; a version-checked same-role owner action explicitly retains membership manually. Explicit removal/self-removal/conversion records the hold. Explicit authorized reinstatement clears only its exact removed version. Invitation acceptance still rejects active members. Team delete rejects a subtree containing any active binding until unlink settles. A same-group consent upgrade is a new generation and real version-checked edit, not today's no-op. Synchronization-only remains an explicit supported consent, not a fallback reader.

Private preparation wiring: extend `server/management/organizations.rs` with GET/POST `/internal/organizations/{id}/membership`; add `CellsCommand::{OrganizationMembershipStatus,PrepareOrganizationMembership}` in `cli/mod.rs` and execution in existing `cli/teams.rs` organization-preparation transport owner. Both require qualified current owner. No new listener/config/environment option. Add strict issuer snapshot preparation to the same management/CLI boundary; old User/Group documents cannot silently convert during serving. All old peers stopped before admitting prepared authority; a marker alone is not a writer fence.

## 2. One policy/recovery composition and one catalog authority journal

Extract non-HTTP membership orchestration from `api/organizations/membership_changes.rs` and `api/organizations/mod.rs::with_org_policy` to one `server/organization_membership.rs` owner. Delete old composition aliases; HTTP becomes a thin caller. Update all policy users: organization member PUT, invitations, collaborator removal and teams save; SCIM projection and background recovery use that same owner. Preserve cancellation, ruleset lease ownership and exact callback behavior. Team cancellation remains its minimal native receipt path; do not invent cross-store cancellation.

Extend existing `catalog/membership_changes.rs::Pending` with `ManagedProjection(ManagedProjectionDecision)` and its existing validation/prepare/finish owner. The decision binds ProjectionKey, exact native decision/digest, actor identities, departing membership versions/epochs and source/roster changes. No source row is removed before durable catalog preparation. Even an add-only frame uses the same pending decision boundary so source writers cannot race a prepared removal. One current organization journal, <=50 people/frame; do not add a second source ledger.

Required transition:

1. Acquire existing organization policy lease; require prepared native membership authority and settle the current human/managed journal before new work.
2. Validate account fence, active binding/consent and captured desired roster. Record Directory discovery candidates before first native enrollment (`directory::organizations::RecordCandidate`, as human invitation/bootstrap already do); a candidate grants nothing.
3. Native Check captures current authoritative sources/member incarnations and exact retirement decision.
4. Existing catalog ETag CAS prepares direct-grant archival/removal, fork retirement and the frozen managed decision. Preserve newer grant/ownership-epoch protections and deleted-repository handling.
5. Native Finalize commits source/roster/member authority, new epoch when active flips, native event and exact receipt.
6. Catalog Finish clears only that exact decision. Resume after a lost reply uses frozen input, never current IdP roster. Only then consume matching target/frame progress; later desired revisions run afterward.

Preserve current human ACK boundary. Prepared but not natively finalized work may retain old read semantics; HTTP/background reports pending/error, never successful offboarding. NativeFinalize is the authority commit. After it, inactive membership/current epoch gates deny org-derived browser/API/Git/LFS/native access even if Finish stalls. Do not add a speculative global read-fence overlay. SCIM User disable separately applies the existing immediate global account revision fence before any slow membership projection.

Preparation exception, approved during execution: a frozen pre-feature human Departure/Rejoin cannot finalize while source authority is Missing, so recovering it before preparation would deadlock. Explicit preparation is authority-neutral: preserve active/version/epoch while backfilling current active members as manual and historical inactive versions as exact human-removal holds. It may retain only the existing human journal unchanged during bounded frames; block ordinary membership/source/binding writes before new catalog preparation. Hold the organization policy lease through the final native Ready frame, canonical human recovery, catalog Finish and confirmation that no pending decision remains. If recovery fails, native Ready alone is not overall admission; status/CLI must report unresolved work and ordinary writers must recover it before effects. Reject unexpected managed journals during this pre-feature preparation. Use one preparation-only server entry, no client-supplied bypass flag, alternate finalizer, Missing-state serving fallback or new recovery opcode. Private readiness Read114 `() -> ()` supplies trusted admission without inventing an owner identity; GetPreparation110 remains owner-only. Existing deleted-team bindings prepare into terminal retired generations without new sources; preparation never fabricates historical human consent.

Truthful attribution: retain human `MembershipActor {issuer,subject}` as identity, not a fake provisioning owner. Add a strict provisioning initiator `{issuer,group,generation,projection_revision}` to the new journal/audit variant on the existing AccessAudit chain. Existing immutable human audit encodings stay readable. Extend `catalog/deletion.rs` personal-fork retirement attribution at its owning tombstone boundary so provisioning never writes a counterfeit human subject. Native event actor=None plus typed source action records provenance. Plan004 consumes this same event later; no parallel audit ledger or general human identity migration.

Reviewed sliceB wire: `Pending::ManagedProjection(Box<ManagedProjectionDecision>)` carries the full native Decision, typed ProvisioningInitiator and a qualified Directory IdentityKey map whose keys exactly equal native active-to-inactive actors. Validate the outer organization map key against Decision.organization, and initiator group/generation/revision against its input. Preserve actual qualified identity bounds; filter exact configured issuer before subject-based grant matching. `prepare_managed_projection(organization, revision, decision, cancel)` journals every frame through the existing CAS, including no-catalog-effect frames; existing exact Finish clears it without managed archive restoration. Share actual grant-removal policy with human removal, keeping conversion and explicit human reinstatement contracts.

Add one strict ManagedAccessAudit variant to the existing chain: position/previous, organization/previous-organization, typed initiator, time, before/after ACL digests, direct-grant counts and sorted unique retired fork IDs. Personal forks are excluded from the existing organization ACL digest, so fork-only retirement can truthfully leave that digest unchanged. Validate actual matching provisioning-attributed tombstones and the existing512KiB audit-reader budget before CAS. Emit only for real catalog grant/fork effects; native events own source-only evidence. Keep the two existing immutable human payloads unchanged. A local strict untagged Human/Provisioning initiator at DeletedRepository.actor preserves the original serialized human `{issuer,subject}` value; ordinary deletion replay remains Human-only. Catalog audit Entry carries typed attribution into API presentation without a fake operator or private identity lookup. Do not add009 retired-import evidence to any grant/deletion/restoration iterator. Preserve its exact rows and UUID/prefix refusal tests across prepare/Finish/replay.

## 3. Durable User/Group handoff and fair restart continuation

Reviewed architecture revision: replace the two independently mutable issuer documents with one strict canonical issuer snapshot owned inside `auth/scim/`. User and Group HTTP handlers become callers of that owner; delete their separate persistence/recursive settlement paths. Use the existing `.../scim/{issuer_hash}/directory` as the canonical key; `/groups` is preparation-only historical input/evidence. Preserve4096 User/Group bounds,32 links/group,1000-person roster and8 CAS attempts. Preserve8MiB encoded bounds for each User/Group section, including its work reservations, with a16MiB aggregate encoded bound (the previous two-document aggregate maximum). Validate the whole envelope and reserved growth before effects; near-full historical states may fail preparation non-destructively. No new runtime knob or count cap. Exact strict wire, migration phases and permanent Owner-request interface still require review before sliceC source edits.

This revision follows the actual owner contracts: old User/Group stores both live under the same issuer/auth store and each has one pending operation. One CAS can bind desired activity, captured roster/targets, pending work and User handoff completion. Keeping them separate would introduce another distributed admission/reservation protocol. Moving all provisioning into the global native Directory Cell would add its availability dependency to existing-user deactivation and broaden migration beyond the source owner. The tagged alpha1 tree has no SCIM store contract. Preserve current development data through explicit preparation: capture both original byte identities/digests and retain immutable original bytes before publishing the new authority. Retire old Group serving input explicitly; no new-server fallback reader. Verify old writers stopped; an issuer marker does not fence old native Organization writers.

Legacy pending refinement, verified against28da092: old SyncGroup Link returns Applied for an exact current group+generation before checking Owner/team version; old Unlink returns Applied for an absent binding, and missing teams return Missing. Explicit preparation may resolve only these observed no-new-effect outcomes by completing captured issuer bookkeeping. A matching old Link remains synchronization-only; do not replay through the new CheckLink, which correctly rejects reused generations, or fabricate a native receipt/event. Preserve a different current binding. An old operation that still needs a native mutation lacks the original Owner version/epoch/account revision: Directory UUIDs are stable across removal/rejoin, and current authority cannot reconstruct original consent. Retain its exact body/generation as manual-review-required. Review the explicit disposition/new-consent wire before implementing this case; no automatic new UUID, latest-Owner capture or dropped intent.

Capacity refinement: reserve worst remaining encoded progress/cursor/bounded-error growth before the initial work CAS and every effect, and require every subsequent writer to preserve that reservation. Grant/link/reactivation admission must reserve the future revocation work it creates. Pending unrelated work must not exhaust revocation capacity. Near-full legacy preparation fails without partial authority changes. Keep account-fence CAS independent: known-subject deactivation must not wait for an unavailable Organization target or unnecessary native account registration. Its exact pending fence version remains durable; HTTP success still waits for required registration/handoff/projection completion.

Proposed owner shape: one `Snapshot { format, users, groups, pending_users, pending_groups, cursor }`. UserWork binds exact user version, account-fence-applied version and required handoff progress. ProjectionWork captures internal revision, exact actor roster/activity evidence and target generations with individual frame progress/error. Capture desired change and immutable work in the same CAS; stage work until its required account fence is proved applied. Keep one captured roster per work, not copies per target. New input cannot overwrite unresolved captured work: retain ordered successors or return503. Older admitted work may complete behind the account fence; User success requires all required newer projections settled. Clear matching User work only through the same snapshot transition that proves its exact handoff/terminal progress. No automatic latest-input substitution or in-memory-only continuation.

Cross-document admission proof is required: pause a Group/link worker after capturing active User version1 but before its Group-work CAS; complete User version2 deactivation/handoff, then release the old CAS. No older work may regrant membership after User success. Discovery must include captured current-work people and pending link targets, not only latest Group.members/completed links. A captured roster and global account fence alone do not prove membership settlement. Revalidate durable target intent/activity at the actual organization-lease admission boundary; an old closure must not execute after another peer terminally superseded it. Any no-effect supersession needs monotonic source-version/no-admitted-effect proof and retained exact outcome, never a generic Stale assertion. Review the concrete ordering before implementation.

Consent guard boundary: issuer intent persistence alone does not admit authority. Pin original Owner incarnation and account revision and validate them before the first native Check/CatalogPrepare. Once canonical Catalog Pending commits the checked frozen decision, exact recovery is already-admitted work and must not be stranded by a later independent account-fence change. Ordinary organization writers settle that journal before effects; account deactivation still denies credentials immediately. Do not promise forced cancellation of admitted work, recapture a later Owner as original consent, or create a second finalizer.

The canonical snapshot supplies non-settling identity/activity/fence capture; remove Directory-to-Groups-to-Directory recursion. Persist exact User intent, apply the existing Managed fence promptly, complete required registration and exact user-version handoff, reconcile, then clear only matching work. Group internal projection revision advances for activity changes independently of provider Group ETag. Inactive/deleted users remain identifiable for retirement but cannot supply desired effective sources. Link generation survives provider Group UUID reuse; deleted/recreated group must never revive retired generations/holds.

Permanent owner-request proof is a separate native Organization responsibility. The fixed-size issuer snapshot cannot retain unlimited completed request history, and generic native transport receipts expire after24hours. Review a minimal permanent request UUID/body digest/qualified Owner incarnation/admitted-or-terminal outcome at the existing membership/Team authority boundary, committed with actual native consent/finalization. Exact replay after unlink or later revisions must return historical proof without another grant. Retain pending captured work in the issuer until that proof exists. No second source ledger, fabricated receipt for legacy work, or duplicate historical rosters.

Expose a bounded `auth::scim::reconcile_pending(&Arc<Server>, cursor)` entry to the existing `server/background.rs` task lifecycle; wire in `server/mod.rs`. Each sweep advances a bounded number of User/Group/target frames and persists exact completion. Fair rotation continues past one failed target; no error can reset discovery to the same first target indefinitely. Reuse existing cancellation, retry scheduling and task supervision. One request need not reconcile1000 people synchronously: bounded progress may return existing SCIM503+Retry-After while work remains durable. 200/201/204 only after that request's required fence/handoff/projection is complete; GET desired-resource ETag is not a projection-completion claim. Restart must complete with **no further IdP request**. No local-clock permission expiry, recursive settlement or new reconciliation-deadline product promise.

### December 1 continuation checkpoint

The resumed execution first repairs PR800's rebase and introduced verification
regressions. C remains unimplemented until the source owner below replaces both
old serving stores. These are implementation constraints, not runtime evidence.

Reuse `organization_team_submissions(request_id,actor,digest,outcome)` for
permanent identity-group Owner requests. Ordinary Team request digests stay
unchanged; the identity-group family uses a separate hash domain and the exact
typed request plus organization/team/actor scope. Check actor and digest before
decoding an outcome. Cross-family UUID reuse conflicts; ordinary Team cancellation
cannot alter an identity-group receipt. No new table or ALTER: locked SQLite
quick-checks populated STRICT tables after ADD COLUMN.

The existing identity-group PUT accepts
`{request_id,version,change:link{group,enrollment}|unlink{generation}}`. Link
generation may equal its request UUID. The native projection input requires
`Automatic{issuer}` or `Owner{issuer,consent}`. December2 refinement:
Automatic permits Refresh or Retire of an exact existing generation, never Link.
Retire handles provider Group deletion through the same Check/Finalize/Catalog
journal, marks the generation retired only after its final frame, and records
provisioning attribution without fabricating an Owner action. Terminal retirement
still requires matching Catalog Finish or a fenced no-effect decision before ACK.
Consent pins the original request UUID, actor, qualified identity, member version,
actual membership epoch and verified session account revision. Preserve that
stamp through every frame. Extend private `VerifiedSession` with the revision it
already checked and expose a narrow fresh verification hook; do not borrow a
new account revision for an older session or add a public authority token.

First Finalize writes the minimal admitted request receipt atomically with native
consent/binding and the existing frame receipt. Later frames advance only that
exact request; the final frame is terminal. Read known terminal proof before
mutable Owner/binding checks, including in the HTTP handler: current group_status
must not reject the original actor before historical receipt lookup. A different
actor/body sees only SubmissionConflict, never another actor's saved detail.
Proposed unused IDs: Read115 for request recovery,
Read116 for Owner-incarnation capture, Mutation115 for an exact no-effect terminal
decision under the organization policy lease after Catalog recovery. Recheck
dispatch before allocation. A no-effect terminal must prove no admitted frame
is being discarded; bare Stale or source-intent persistence is insufficient.
Keep the128KiB encoded native bound and lifetime PK receipts, without roster
copies or expiring transport receipts as recovery authority.

The strict issuer envelope contains format/issuer/revision/phase, Users, Groups,
fair scheduler cursors, immutable preparation evidence references and any exact
legacy review disposition. Each User row retains its resource, optional known
actor, typed fence proof, current work and a reserved inactive successor. Work
binds exact version/activity and affected Group-to-internal-revision requirements.
Each Group row retains its resource, separate internal/applied projection
revisions, current/pending links, one immutable captured ProjectionWork and a
reserved negative Demand interval. Capture one roster per work. A target holds
its frozen binding/origin, frame cursor, terminal proof and bounded diagnostic.
Serialize composite target keys as sorted unique records, not JSON object keys:
organization/team/generation tuples are not JSON map keys, and generation UUID
alone is not a global cross-organization key. Keep32 logical link targets,
including pending reservations; retirement retains exact captured generations.

A User mutation CAS records its exact work, all affected Group requirements and
their negative demands together. Discovery includes desired rosters, captured
old rosters, current bindings and pending link generations. Include pending
consent requests owned by that exact qualified identity even when the Owner is
not a member of the projected provider group. Unadmitted consent must not escape
offboarding just because its Owner is absent from the desired roster. Already
committed consent remains binding authority and drains as admitted work; do not
unlink a previously consented team merely because its former Owner is disabled.
First admission checks the original qualified account, not a same-subject record
under the source issuer. A staged matching SCIM inactive state cannot admit new
consent while its account-fence application is still pending. Later unadmitted
automatic negative demands may combine an explicit revision-coverage interval
and sticky target union. Never combine Owner requests or account transitions,
invent native execution receipts for skipped revisions, or drop old target scope.
Positive changes/link/reactivation wait behind conflicting captured work; an
already reserved inactive successor still fences a known subject promptly.

Account fencing precedes slow Directory/Organization work. `apply_managed()`
returning Ok does not prove an exact fence: it currently also returns Ok for a
higher stored version. Extend the accounts owner with a narrow typed proof of
the exact managed id/version/activity, or explicit higher-inactive coverage.
SCIM must not decode AccountRecord independently. Persist that proof only with
a CAS still matching the exact UserWork. Divergent restored versions stay
pending/conflict. User success additionally requires registration and every
required Group coverage frontier, including native terminal proof and matching
Catalog Finish for every retained target. Desired Group ETag is not completion.

Before first Check/CatalogPrepare, the organization-lease callback recovers
Pending, captures Catalog version V, then freshly reads the exact current
source-work/target key and captured activity/account fence. Native Check and
identity gathering follow. Prepare must retain V: its existing owner reloads
the document but rejects a version other than V. Never recapture a newer V
around an old decision; a conflict restarts at capture plus fresh admission.
An old CAS loses against User deactivation; work admitted first is included in
the newer User's required retirement and drains behind its credential fence.
A superseded closure cannot start after the newer target has completed. Define
the exact native/monotonic no-effect proof before clearing unadmitted work; keep
the captured intent until that proof exists. Already-admitted frozen recovery
must continue without recapturing a later Owner or account revision.

Terminal unadmitted NoEffect also needs a Catalog CAS barrier under the policy
lease, advancing the existing document.version while Pending is absent. A
lease-loss cancellation cannot revoke an already-issued provider CAS. If old
Prepare commits first, the barrier conflicts: recover that journal and complete
the required newer retirement plus Finish before ACK. If the barrier wins, the
old V cannot prepare. Capture-before-admission is essential: otherwise an old
worker could validate source v1, pause, then load a fresh Catalog ETag after the
successor's barrier and acknowledge stale authority. No extra epoch registry,
source journal or latest-account check in frozen Finalize. Test both pause
locations, provider commit versus response loss, both CAS orderings, restart
and absence of late journal/grant after terminal ACK.

Native human edits that invalidate captured consent use a typed NativeAuthority
entry in this same Catalog journal before the native request. Member/Team
commands recover permanent exact nonce outcomes; no-archive invitation accepts
recover the exact versioned invitation. Existing archived Rejoin keeps its
restoration contract and now prepares against the captured Catalog revision.
Finish advances the same revision. A bare pre-native barrier is insufficient:
a lease-lost native request could otherwise commit after a newer source check.
No second journal or lease-epoch registry. Verify these races with focused
owner tests and normal CI; no additional per-file evidence manifests.

Every writer checks a conservative encoded future-state bound before effects:
8MiB per User/Group section including work/reservations,16MiB for the complete
envelope. Reserve actual affected-group references for active Users' inactive
successors, target retirement demands, frozen unlink intent, maximum numeric/
cursor growth and fixed allowlisted diagnostics. Negative work consumes its
reservation; grant/link/reactivation/profile growth cannot steal it. No extra
count cap or runtime option. Near-full old states may refuse preparation safely.

Persist rotating User/Group/target cursors; attempt eight bounded units per
sweep and move past failures. A unit is a fence/registration/handoff step or
one native50-person target frame. No recursively settling read or in-memory-only
queue. Prepare explicitly from verified immutable original bytes/identities,
bounded Preparing frames and a final Ready CAS. Old `/groups` is historical
input only. Drain old Pending/partial native projections with their matching
runtime before the required-origin cutover; do not default absent consent.
Unproved legacy intent retains its exact body/generation/digest/evidence for
manual review. A disposition names that exact evidence and preserves history;
replacement consent is a separate explicit action/UUID, never an automatic
replay or a fabricated historical receipt.

## 4. Current grants versus archived incarnations

First enrollment preserves current explicit outside repository ACL rows, matching human first invitation join. Those rows do not establish manual organization membership. Final managed-only departure uses the normal current direct-grant/fork removal journal. Managed rejoin never calls `prepare_rejoin`, archive restoration or `teams::restore_memberships`: new epoch, no old direct grants/forks/manual edges. Current newer direct grants cannot be replaced with archived ones. Explicit human invitation consent retains its existing exact-invitation restoration contract.

Independent OIDC group ACLs remain independently configured authority (`auth/principal/mod.rs` unions those with native org grants). Do not delete a shared group ACL to simulate offboarding. User disable globally denies the subject's old credentials; source removal alone revokes the source-derived org/direct authority. Existing admitted streams may finish. These limits belong in UI/docs and real proof, not hidden in an absolute access-revocation claim.

## 5. Exact source edit groups and proof gates

Paths below are relative to `crates/crab-server/src/` unless prefixed otherwise. This is an execution list, not permission to refactor adjacent owners.

| Slice | Required edits | Gate before next slice |
| --- | --- | --- |
| A native preparation/source authority | `cells/organization/{mod.rs,commands.rs,invitations.rs}`, new `membership/` owner, `teams/{sync.rs,commands.rs,preparation.rs}` and adjacent tests; `server/management/organizations.rs`, `cli/{mod.rs,teams.rs}` | Native source combinations, holds, epochs, generation retirement, same-group upgrade, last Owner and bounded/atomic preparation regressions. Existing human/team prep tests still pass. |
| B canonical transition/audit | `server/{mod.rs,organization_membership.rs}`; `api/organizations/{mod.rs,membership_changes.rs,invitations.rs,collaborators/removal.rs,teams/mod.rs}`; `api/mod.rs` recovery export only; `catalog/{membership_changes.rs,mod.rs,audit.rs,deletion.rs}` plus adjacent membership/fork tests | Lost reply/crash at prepare/Finalize/Finish; exact replay; no forged human; all competing writers settle same journal. Pause after Finalize and prove protocol denial before Finish; pause before Finalize and prove truthful non-success. |
| C SCIM continuation | `auth/scim/{mod.rs,store.rs,tests.rs,groups/mod.rs,groups/store.rs,groups/store_tests.rs}` consolidated into one standard issuer-owner subtree; strict preparation there; native membership permanent request proof; `server/{background.rs,mod.rs}` | Real SCIM fixture consented outsider enrolls;1000-person/50-person-frame roster; failed target does not starve others; User/Group/link work resumes after restart without IdP reads; immediate User fence even blocked target; captured-before-CAS race and exact permanent request replay. |
| D owner UI/contracts/docs/live proof | `api/contracts.rs`; Rust-owned API types; `packages/ui/src/features/organizations/{people.tsx,member-actions.tsx,teams/identity-group.tsx,teams/commands.tsx}`; generated `packages/ui/src/lib/contracts.ts`; affected organization browser fixtures; `README.md`, `REFERENCE.md`, `CELLAR.md` | Exact account/org/team UUID+requestUUID+consent retry/export after reload/access loss, manual retention UI, truthful source summary and pending state; contracts/unit/typecheck/focused browser; parent RustFS+3-replica OIDC/SCIM action→effect→visible-result. |

Extend the existing account-bound Team command journal with an explicit identity-group intent for the existing PUT route. Required input: `{request_id,version,change}`; `change` is typed link `{group,enrollment}` or unlink `{generation}`. A same-group consent upgrade receives a new requestUUID/generation; uncertain retry preserves exact original bytes/UUID. Do not persist tokens or offer cancel unless canonical backend cancellation is proved. Do not stuff cross-store work into the ordinary native TeamCommand atomic transaction. Generate status/source/consent contracts from Rust instead of keeping today's local GroupStatus declaration.

Do not alter plan009 `retired_imports`, retirement receipts/initiator, job snapshots or `require_unretired` guards. Its `CatalogDocument` composition now reserves retired UUIDs/prefixes in every reservation path.003 must preserve those fields on each catalog CAS and cannot adopt/restore them through membership/fork code. Child009 has no MembershipActor change; do not assume it solves provisioning attribution. Reconcile that accepted source first, then use the full catalog owner in sliceB review.

Focused commands, only after coordinated source/build release (all must exit0 and name real tests, never zero-test matches):

```sh
CARGO_TARGET_DIR=$HOME/Workspace/crabbuild-target/crab-import-recovery cargo check -p crab-server --locked
CARGO_TARGET_DIR=$HOME/Workspace/crabbuild-target/crab-import-recovery RUST_MIN_STACK=8388608 cargo test -p crab-server --locked --lib cells::organization
CARGO_TARGET_DIR=$HOME/Workspace/crabbuild-target/crab-import-recovery RUST_MIN_STACK=8388608 cargo test -p crab-server --locked --lib auth::scim
CARGO_TARGET_DIR=$HOME/Workspace/crabbuild-target/crab-import-recovery RUST_MIN_STACK=8388608 cargo test -p crab-server --locked --lib api::organizations::tests::offboarding
CARGO_TARGET_DIR=$HOME/Workspace/crabbuild-target/crab-import-recovery RUST_MIN_STACK=8388608 cargo test -p crab-server --locked --lib api::organizations::tests::repository_access
CARGO_TARGET_DIR=$HOME/Workspace/crabbuild-target/crab-import-recovery cargo fmt --all -- --check
```

Before native codegen freeze UI/Rust and build embedded UI, coordinated by parent. `packages/ui/scripts/contracts.mjs` invokes Cargo tests: use the same CARGO_TARGET_DIR for `npm run contracts:generate --prefix packages/ui` and `contracts:check`; inspect exact generated output scope before staging. Run UI unit/typecheck and affected browser fixtures workers1; no broad unrelated reruns or expected-failure edits. Broad/dedicated and Kubernetes gates remain parent-owned. Check non-test LOC; new membership owner and source tables pay for canonical authority/recovery, not aliases or a second orchestration stack.

## Evidence map / best-fix check

Historical pre-implementation base reconciliation (read-only, November30): child execution checkout rebased to `3f89121ff7b0a5fbbc5b071d2847b6e0705462eb` / tree `43e653bf19737f05b122d6b4f8a89c255294b043`, atop origin/crab-v2 `4cdc4618d6cf2457a7ab4b61106770037e205ede`, with009 restored but still uncommitted/unqualified. Upstream changed17 issue-view/markdown/merge-queue/UI dependency files; no003 organization UI/native owner changes. The complete scoped diff from63e8 is empty for SCIM, accounts, native Organization, human membership journal/audit/deletion, organization HTTP, background and organization preparation owners. Thus source entry remains sliceA's explicit native membership preparation and red source/hold/incarnation tests; native schema3, private SyncGroup19 and human Check/Finalize contracts remain unchanged. Those IDs were unused at that pre-implementation check; A now allocates110–114 to preparation, source inspection, Check/Finalize and readiness. Recheck the actual dispatch before allocating C operations. Do not execute until009 runtime acceptance and the final drift check.

009 interface reconciliation: `CatalogDocument.retired_imports` remains a separate strict, permanent namespace/UUID reservation; its `RetiredImport` captures the original CatalogRecord/job/proof and truthful `OfflineOperator`, not `DeletedRepository` restoration authority or a fake human. `require_unretired`, initialization and `publish_cell` reject its UUID/prefix;003 must preserve this in all full-document CAS operations. `CatalogError::FormatUpgrade` now boxes its CheckpointError with source preservation; retain that shape/conversion. `catalog/read.rs::load_snapshot` revalidates cached data with a fresh provider HEAD before reusing exact ETag/version/size; do not regress this freshness boundary when adding managed journal readers. New `git_import/jobs/` modules retain bounded144KiB job documents, full-snapshot ownership and typed abandonment/legacy recovery status;003 has no reason to mutate them or infer membership authority from a job. Active job readiness edits were deliberately excluded from this review and remain009's acceptance gate. Stable before/after SHA256: catalog/mod.rs `18daa8e94f194e6f03ec23882433df228726a5c0d1e41b07aed8779608eb5974`; catalog/read.rs `8e0aeaaea1e9ecbe6d2ba2b2b3c0b2a9aab1d34db3e11c4b20cf3fd9396f315f`; catalog/import_recovery.rs `44f2cb6efe378d1cd9261f88d762b5cb5794220ee828d7b72c90f35c53145c3d`; jobs/mod.rs `a0e2b1ff5788a12297acf06b2a7583b2e0ef9d381f6e98cd3cdd670f0aaadcf5`. These historical009 fingerprints identify the earlier reviewed interfaces, not current A/B source or runtime proof; use the final52-file manifest in HANDOFF.md for this delivery.

Entry/callers: SCIM User/Group HTTP awaits `settled`; identity-group PUT confirms current owner; background currently recovers only catalog membership journals. Owners: native membership/epoch and existing strict issuer snapshots; catalog is cross-store recovery authority. Callees: accounts Managed revision, Directory RecordCandidate/LookupAccounts, native Check/Finalize, catalog prepare/finish and fork retirement. Siblings inspected: first invitation/reinstatement, conversion/self-removal, manual TeamChange/cancel, project epoch access, Git/LFS/PAT/S3 credential reads. Tests: SCIM existing-member sync/revocation, account disable, organization offboarding/conversion/removal/reinstatement and bounded team preparation. Current63e8 vs origin/crab-v2 native003 owners unchanged. Tagged alpha1 source7e8aa458cc5356c1f9040e50b4feb075bbd33130 has Organization schema1 and no SCIM group owner; origin/maincc2e4e25f46eeaee3cfd30025d257397c17a6049 lacks these new source/journal surfaces. Preserve tagged organization migration through explicit feature preparation, not a fallback SCIM format.

Cellar0.1.2 `application/storage/transaction.rs::transaction_sync` finishes on success and its Guard rolls back on error; native application wraps operations in it. Native request/result/document bounds are4MiB/2MiB/128KiB: do not pack a1000-person unbounded decision into one Cell document. See original003 for inspected protocol/dependency sources and runtime matrix.

SliceA component proof, November30: native Organization suite45 passed,0 failed/ignored. Reviewer independently ran13 managed/source properties plus2 server preparation/restart cases against test executable SHA256 `26b50592a03bd7d2cf688b69d1d7dca5fbfcfd446195f47da3914445dad6fb54`;36 source files and the executable were unchanged before/after. Receipt `003-A-root-component-receipt.json`, SHA256 `2b04f584cb1ff74903f6f719ae8fca949a3876de30facd38077280fb191804f8`, lives in the child volume-backed target directory. Tests cover authority-neutral preparation alongside pending/already-finalized human departures and pending/already-accepted rejoins, preserving exact Catalog recovery through native shutdown/reopen. The Catalog fixture remains in-memory: this is Level2 wiring, not RustFS/crash qualification. The rejoin fixture initializes and publishes its Repository Cell through canonical owners before expecting direct grants in the departure archive; an EmptyCellPending repository correctly has no such archive. Remaining HTTP/SCIM/CLI regressions, managed journal/continuation/UI and real local qualification still gate003 completion.

SliceA final affected gates: HTTP offboarding2 passed; repository-access9 passed/2 browser cases ignored; SCIM4 passed/1 browser case ignored; server preparation2 passed; default-toolchain `cargo check -p crab-server --bin crab-server --locked -j2` passed. The earlier zero-test filter is not evidence; original failures remain retained. Recovery tests now seed an actual historical native cancellation and separately prove new HTTP cancellation settles saved acceptance then returns409. Audit tests assert the new14 events by exact generation/revision/source counts and truthful automatic versus human consent, preserving Git denial, replay and export equality. Reviewer independently reran both corrected cases against final executable SHA256 `6fdf6af7dd7e1ee71789b466c1d467dde6747d37be3fa8947d36da0895f37e1b`;37 source files and executable unchanged. Final manifest `003-A-final-source.json` SHA256 `0aaa9ce85f3bfa0327e469d574998c6cdfdc284eef1de5e98e185c1eac42e9da`; reviewer receipt `003-A-root-final-semantic-receipt.json` SHA256 `9d0e71e56f4369be46147a694b373c7a8d47c4c5bb27f460e98a903ddaebe2ad`; executor receipt `003-A-executor-final-receipt.json` SHA256 `4ec84069effb7e452c995208bad49b052ae40b684691ce61b6e7b95779bfae38`. Artifacts live in the child target. Automatic-event UI attribution and ignored browser/live tests remain open for sliceD; no003 runtime or enterprise-readiness verdict. The source changes remain uncommitted during sliceB development.

Is this the best fix rather than merely plausible? Native source/epoch ownership plus the existing policy+journal is the accepted direction: auto-invites lose source provenance; catalog-only membership diverges from native read gates; synchronous recursive SCIM settlement cannot provide fair restart recovery. The bounded delta above keeps one source authority, one existing cross-store journal and one existing issuer desired-state owner. A/B source and focused component gates are now implemented and reviewed; final52-file evidence and the29-case independent proof are recorded in HANDOFF.md. C/D wire and all provider-backed003 gates remain open. STOP on a newly required authority/format owner not listed, destructive preparation, scope drift or repeated targeted verification failure; report the first concrete contract instead of adding a parallel path. All four slices and real runtime proof are required before plan003 can be complete.

Final A/B closeout:51 focused server cases passed,4 browser cases explicitly ignored;2 format-upgrade cases passed. Reviewer independently passed29 core cases on unchanged final52-file source and executable. Native test SHA256 `2f7bbd5cbd84bf52ab4d503d6907d5b8c48195a53637cad9a9c4cc72d8e4bcf3`; manifest SHA256 `f17bdef3b9c7bedfd9473e561f1f80aa8620dbd1f2affce25e60a71c2bd5fff2`. Strict Clippy remains open; the three-class diagnostic, workspace format and diff checks pass. No C/D implementation or updated-source RustFS/Kubernetes qualification was performed.
