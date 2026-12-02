# Enterprise server continuation

December2 implementation update: PR800 rebased onto `origin/crab-v2` at
`fb2e4d546f80a0a320dac1ec2d3f554d9eb9e13d`. Managed SCIM continuation and
owner consent/recovery UI are implemented. One issuer snapshot owns captured
work, account fences, fair target cursors and bounded preparation. Permanent
nonce outcomes and the existing Catalog journal fence late source writes and
human edits; no second authority journal. Explicit enrollment, generation-bound
unlink, saved drafts, uncertain-write recovery and source inspection share the
existing UI owners.

Verification:72 affected server checks; strict all-targets server Clippy;
8 focused UI units,9 browser checks, generated types/typecheck and production
UI build; fresh RustFS auth/catalog/issuer component1/1. The latter uses native
TestRuntime, so it does not qualify production process restart or Kubernetes.
Release9d0dc2e then passed actual two-process SCIM revocation/restart (17.52s)
and protected review/check/merge with peer recovery (28.86s), all against fresh
RustFS. Stock Git LFS64MiB push, exact range resume/If-Range and restart
clone/fsck passed. Native preview runs on8843 with a separate fresh bucket;
human OIDC login remains manual. Kubernetes/restore/capacity stay open.
Normal CI remains queued; no remote-green claim. Follow the user's lighter
verification direction: focused regressions, normal CI and concise PR notes;
no new per-file evidence machinery. Logs use the existing checkout target.

004A now implements native applied state/time independent of desired source
availability, owner-scoped diagnostics and exact-target server/UI retry.5 new
HTTP cases,16 affected projection/journal cases, fresh RustFS component1/1,
strict server Clippy, contracts,10 UI units,8 browser cases, typecheck/build pass.
Native status also remains readable in local-trust mode; denied retry is inert.
Next:004B source-coupled
security audit/export,008 remaining UI writes,005 failure/restore/upgrade/capacity
qualification,006 versioned server/UI image and chart. OIDC discovery still runs
at startup: an unavailable IdP blocks process restart despite durable worker
continuation. Full process/Kubernetes/OIDC qualification remains open. Preserve
the original failed import reservation; no retirement was authorized.

The header issue modal shares the canonical discussion recovery owner;20
focused browser and202 UI unit cases passed at that earlier delivery. Current
shallow-push tools also passed fresh RustFS full clone/fsck, literal byte checks
and rejection with unchanged refs. Earlier runtime details below are historical.

Rebuilt CLI/SDK tools from clean `44870adc933` passed a fresh, isolated RustFS
publish/clone/readback:10034 paths share the authenticated native blob OID,
and `qualification/xet-duplicate.bin` hydrated to67108864 bytes with the same
SHA256 as its input. This qualifies that producer/readback path only; it does
not qualify the updated server, range resume, Kubernetes or enterprise release.

The old RustFS and IdP HTTP endpoints and three archived-UID-matching Kind
nodes remain alive despite missing Colima control files. The VM's backing
disks are open but unlinked: do not stop it. A private preservation copy holds
96799 objects/5822616350 bytes, all body hashes reread, matching before/after
inventories, returned conditional HEAD properties and eight external controls;
zero remote writes. This is not an atomic snapshot or qualified restore;
tags, ACLs, version history and bucket configuration were not captured.
The old preview was down; the current9d0 preview above replaces it on a fresh
bucket. Preserve the original failed import reservation.

December1 resume: PR800 rebased onto `origin/crab-v2`
`c79c740a2680192fadf1a77b7f7577235e09de91`; introduced verification regressions
are being corrected before003C. The original source is retained in backup branch
`codex/backup-pr800-09b93b1-20261201`. Read the December1 continuation checkpoint
in `003-schema-api-checkpoint.md` for the accepted single-issuer owner, permanent
Team-ledger consent receipts and Catalog capture/barrier ordering.

External cleanup removed the active checkout's final-artifact target and part of
its per-checkout build directory during verification. This removed the retained
server binary, final-target component logs/receipts and CLI test executable,
interrupting new CI-fix proof. Some test executables survive in the shared build
directory and require individual identity checks. The user confirmed cleanup
finished and authorized rebuilding the same target. Old hashes below identify
historical runs; missing artifacts must not be reported as retained or as proof
of rebuilt bytes. The original RustFS import receipt and provider/configuration
references survived. The old Colima profile directory/socket later became
unavailable too; previous container/node checks are historical. Do not stop an
orphan VM to reclaim memory or claim its data recovered. Port8843 was already
down when this turn began; restore needs a rebuilt verified runtime and a fresh
isolated provider environment.
Fresh build/evidence recovery starts in
`$CARGO_TARGET_DIR/rebuild-after-cleanup/`. Source and HEAD survived unchanged.

The following records the November30 delivery and its original evidence:

Closeout requested November30,2026. PR: https://github.com/crabbuild/crab/pull/800,
base `crab-v2`, remote head `codex/crab-v2-verification-b26f`. Continue the
existing `crab-import-recovery/Crab` checkout and PR; do not create another one.
The current delivery commit follows `28da0926ce6d32e9ca016b8918753c0e754b5744`,
rebased onto `origin/crab-v2` at `4cdc4618d6cf2457a7ab4b61106770037e205ede`.
Read the current PR head with Git rather than interpreting a runtime receipt
from an earlier commit as qualification of the delivery head.

## Completed in this delivery

- Plans001/002/007/009 already have their recorded local acceptance: literal
  pointer-shaped Git content, discussion drafts/uncertain submissions,
  Team/Project/fork recovery, and pinned import/unpublished-reservation recovery.
- Plan003 slicesA/B add native manual/managed membership provenance, persistent
  human-removal holds, bounded source projection and explicit preparation.
  Existing active memberships prepare as manual; old group bindings stay
  synchronization-only. No automatic enrollment-consent upgrade.
- Human and managed transitions share the organization policy/recovery owner
  and existing Catalog journal. Final managed-only departures revoke current
  direct grants and retire personal forks; manual/Owner/other-source membership
  survives. Managed re-enrollment does not restore archived access.
- Permanent native frame receipts prevent completed replay from editing newer
  grants. Provisioning has typed audit/tombstone attribution on the existing
  chain; immutable human payloads retain their wire shape.
- Private membership status/preparation distinguishes native Ready from overall
  admission. Existing frozen human Departure/Rejoin journals recover after
  authority-neutral preparation, including lost native acknowledgements.

**Plan003 remains incomplete.** Production SCIM projection still explicitly uses
`ExistingMembers`; public managed enrollment, durable issuer continuation and
the corresponding owner UI have not been delivered. Automatic provisioning
audit rows also need the remaining UI attribution work. No complete identity,
enterprise-release or new-source RustFS/Kubernetes qualification claim.

## Verification and runtime identity

Final A/B source proof:52 Rust/SQL source/test files plus the intentional old
module deletion, including the format-upgrade lint-only correction. Manifest
`$CARGO_TARGET_DIR/003-B-final-lint-source.json`, SHA256
`f17bdef3b9c7bedfd9473e561f1f80aa8620dbd1f2affce25e60a71c2bd5fff2`.
Final libtest executable SHA256
`2f7bbd5cbd84bf52ab4d503d6907d5b8c48195a53637cad9a9c4cc72d8e4bcf3`.
The compile check passed. Affected regression runs passed51 tests,0 failed;
4 explicit browser cases were ignored. Independent reviewer reran all29 native/source,
preparation, managed journal, protocol and audit cases against final source, with
unchanged source/executable hashes. Reviewer receipt
`003-final-root-component-receipt.json`, SHA256
`24c1d56551854f1fbacb5f362fa679acb685ad2e78d1d1e76dc0e896d8a06732`.
Final executor receipt `003-final-executor-receipt.json`, SHA256
`15baf5aa8dad087c4fe244b8447fc14ad8c103f9e47c383a1da72608fa3e2d61`.
The focused format-upgrade regressions also passed2/2 after the lint correction.
Workspace format and diff checks passed. Sanitized source/runtime/test bindings
are in `evidence/003-membership-components.json`; earlier receipts remain retained.
These are component/integration proofs. The protocol test proves API/Git200
before NativeFinalize,404 after it while Catalog Pending remains, then exact
recovery. Its provider is the isolated HTTP fixture, not RustFS/Kind.

Strict Clippy remains open: current toolchain reports `double_must_use`,
`large_enum_variant` and `needless_borrows_for_generic_args` in the documented
baseline surfaces. Diagnostic Clippy passes with only those three classes allowed;
that is not a strict pass. Five new membership lints and the earlier PR's obsolete
format-upgrade expectation were fixed in source. The latter was not an upstream
baseline. No dependency or lint-threshold changes, source suppressions or expected
baseline edits were used. Check current CI on the delivery head; earlier queued
runs do not prove it.

Retain failed attempts honestly: an initial zero-test filter is not proof;
historical cancellation/audit assertions were corrected at their real owner
boundaries; a one-off external inventory guard expected4 audit cases while the
actual executable contains3 (2 passed/1 explicitly ignored). Individual Rust
runs and the independent receipt passed; do not label that guard exit as a
product failure or silently rewrite a baseline inventory.

The native preview on `http://127.0.0.1:8843` remains the qualified009 build:
source `28da0926ce6d32e9ca016b8918753c0e754b5744`, binary SHA256
`42b59ddd723f69ff5e9232a558d91a3b8f98ff718b29cf0e2e5da4f23724be63`,
embedded UI manifest SHA256
`2eafc2b5d29d44fe727f6640a89cd5ab5034af3893591bd164d22cd15fe9a378`.
It was not replaced with the new A/B source. Single-run009 RustFS receipt
`c569a245468942d3859a007541ba4e9a` and native restore receipt
`617b796b2ba7413d94eb4958ee44b047` remain local under the existing qualification
artifact root. Earlier full workflow/large-file and three-replica evidence uses
older63e8 source; it does not qualify this delivery.

The original failed import reservation remains unchanged. Its pure inspection
receipt is `79301dc023c748bb9643447a29e207df`; permanent retirement still awaits
explicit user approval and fresh quiesced proof. Do not restore a retired UUID,
repin an old job or discard original evidence. The old inspector helper expects
a clean qualified source: do not bypass that guard because this checkout has
moved forward. Review immutable-artifact provenance or qualify the next clean
candidate before running it again.

## Next priorities, in order

1. **Finish003C: managed SCIM continuation.** Read
   `003-managed-enrollment.md` and `003-schema-api-checkpoint.md` first. The
   reviewed architecture direction is one canonical strict issuer snapshot/CAS,
   preserving8MiB per User/Group section and16MiB aggregate including reserved
   progress. This is a design revision only, not implemented wire. Remove the
   two recursive persistence paths; preserve original bytes through explicit
   preparation. Review exact migration/legacy manual-review disposition,
   revocation capacity and permanent native owner-request receipts before edits.
   Original Owner incarnation/account revision cannot be recaptured on retry.
   A captured-before-CAS group update must not regrant after User deactivation
   success. Complete old work and required newer projections in order; account
   fencing remains prompt even when a target is blocked. Prove1000 people in
   <=50-person frames, fairness and restart continuation without another IdP
   mutation. Use the existing journal; no second authority ledger.
2. **Finish003D: owner UI/contracts/docs and real acceptance.** Add explicit
   enrollment consent, source/hold/manual-retention status, pending outcomes and
   exact account/org/team/request-bound identity-group recovery. Extend the
   existing journal; persist no token and perform no automatic replay. Generate
   Rust-owned contracts. Fix provisioning audit attribution in the UI. Qualify
   actual owner/SCIM actions, every credential family's next-request denial,
   lost replies/reloads/access loss/restarts and1000-person projections against
   the isolated local RustFS plus three Kubernetes replicas. Only then mark003
   DONE.
3. **004: administration and security audit.** Reconcile its plan against the
   final003 owner. Status reads must remain available independently of failed
   settlement; retry one exact target/revision. Commit bounded audit outboxes
   with source authority, use permanent sink ID/digest deduplication and recorded
   sequence export. Reserve session-terminal, Git-batch and independent account
   revocation capacity; audit outage cannot block revoke. Preserve unknown old
   holds without fabricated identity/history, and preserve every valid new
   provider-logout replay fence even with zero sessions. Install verified private
   mTLS fingerprint attribution. Remove automatic expiry that can erase pending
   evidence. Unordered source discovery needs retained exhaustive streams and
   honest successful-complete-pass liveness, not last-key pagination.
4. **008: remaining UI write recovery.** Release/file/binary commands,
   administrative editors and one-time credential issuance remain open. Follow
   their actual permanent receipt/CAS contracts. Do not persist secrets or infer
   successful attribution from current-state equality. Exact binary reselection
   and frozen file-publication identity require native proof, not UI storage
   alone.
5. **005: operations qualification.** Use one final candidate for partition/
   fencing/crash, complete-root plus external-key restore, coordinated upgrade/
   rollback and unchanged capacity gates. Resolve the SDK held-work seam and
   declare crash/fence/restore engineering objectives before measurement. Local
   Kind nodes share one physical VM; no multi-zone or capacity-ready claim.
6. **006: release candidate.** Bind one versioned server/UI image and chart to
   exact clean source, embedded UI, runtime, provider, rendered deployment and
   passing receipts. Strict Clippy, CI and every required qualification gate
   must pass before release readiness. No merge/tag/stable publication was
   authorized by this closeout.

## Resume/build safety

Read root, crates and server `AGENTS.md` plus relevant scoped guides. Reuse the
current checkout; preserve the parent checkout's independent dirty plans.
Coordinate every source/UI/build window; no edits during Cargo.

```sh
CARGO_TARGET_DIR=$HOME/Workspace/crabbuild-target/crab-import-recovery \
TMPDIR=$HOME/Workspace/crabbuild-target/crab-import-recovery/tmp \
RUST_MIN_STACK=8388608 cargo check -p crab-server --locked -j2
```

Use default Rust, the prescribed sccache wrapper, per-checkout volume-backed
intermediates and final target, incremental disabled. Stop if the workspace
volume is absent. Build the UI before server Cargo and freeze it; inspect any
script that invokes Cargo to avoid a second hidden build. No RUSTFLAGS,
dependency overrides, shared target, cache cleaning or manual binary copies.
An actual qualified build must set existing `GIT_SHA` to its clean source commit;
the runtime command does not discover Git automatically.

Shared RustFS/IdP, existing Kind cluster and human preview are retained. Use
isolated synthetic accounts/bucket/namespace for proof; never automate the
human login or reset shared providers. Read retained private configuration
references locally without printing secrets. Check current capacity before a
new image/restore. Stage and commit only intended source/docs; keep runtime
receipts and private harness/configuration outside Git.
