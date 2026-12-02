# Enterprise hardening implementation

Planned November 30, 2026, against ea56146fd17864f0303d2829d71c2fc6fbd2b0ea. Existing plans/ owns unrelated release and GC roadmaps.

| Plan | Scope | Dependencies | Status |
| --- | --- | --- | --- |
| 001 | Preserve ordinary pointer-shaped Git content during import and reads | none | DONE at63e8004; fresh public Crab import/native workflow accepted; three-replica Linux Kubernetes basic smoke passed |
| 002 | Persist issue/PR drafts and exact uncertain submissions | none | DONE at70fce87; native RustFS reload/access-loss/restart accepted |
| 007 | Global Team/Project draft recovery and durable fork commands | 002 | DONE at c9601d0; native RustFS access-loss/export, lost-reply/restart and fresh-nonce accepted |
| 009 | Pinned import snapshots and unpublished stale-import recovery | 001 | DONE at28da092; fresh single-run RustFS cached/missing-pack recovery, public Crab import, offline retirement/replay and real UI accepted; original failed import inspected read-only; native8843 restored. Original reservation retirement awaits user approval. |
| 003 | Managed organization enrollment and membership provenance | 001, 002, 007, 009 | PARTIAL; native source authority, durable SCIM continuation and owner recovery UI implemented.72 affected server checks,8 UI units,9 focused browser checks and fresh RustFS provider component pass. Two-process SCIM/restart and protected merge pass on9d0dc2e; Kubernetes acceptance remains open; offline-IdP startup is implemented with fresh-verification safeguards and awaits process acceptance. |
| 004 | Provisioning diagnostics and credential/security audit | 003 | PARTIAL;004A native/desired diagnostics and exact-target server/UI retry implemented and focused checks pass;004B1 account CAS outbox/private native export implemented; session/Git/provider authority and audit implemented locally with focused checks; PAT/S3/Flow/deploy producers remain open |
| 008 | Remaining editor/release/administrative UI recovery | 003, 004, 007 | PARTIAL; sign-in lifetime guards and release-create draft/exact-submission recovery implemented;226 UI units and12 focused browser checks pass. Real RustFS restart proof, release edits/assets, file and uncertain-issuance recovery remain open |
| 005 | Exact-candidate Kubernetes failure, restore, upgrade and capacity qualification | 001–004, 007, 008 | PARTIAL; typed native-domain liveness, Object provider-outage and independent external-material restore harness implemented;5 helper tests pass. Actual Kind, identity DR, upgrade and capacity gates remain open |
| 006 | Versioned server/UI image and chart, bound qualification receipts | 005 | SPECIFIED; dependencies open |

Implementation and focused verification precede local RustFS/Kubernetes acceptance. An existing test or prior runtime receipt does not qualify a different source tree.

December2: rebased onto `fb2e4d546f8`, including the header issue modal.
Strict server and SDK Clippy, architecture rules, packaging, and focused UI
checks pass. Shallow literal push/clone/refusal also passed fresh RustFS.
Managed enrollment now uses one durable issuer snapshot, permanent scoped
consent outcomes, fair bounded continuation and the existing Catalog journal.
Native human edits share that journal so late source writes cannot bypass them.
The owner UI retains consent drafts and exact uncertain requests.

Use focused tests, normal CI and concise PR notes; no new per-file evidence
framework. GitHub checks remain queued, so remote green is not established.
Release9d0dc2e passed actual two-process SCIM revocation/restart and protected
review/check/merge against fresh RustFS. Stock Git LFS64MiB push, HTTP range
resume, UI content If-Range and restart clone/fsck also passed. These focused
process checks do not qualify Kubernetes, capacity or full-root restore.
The native Mac preview is running on8843 against a separate fresh bucket; human
OIDC login remains manual.
004A passes5 new HTTP cases,16 affected projection/journal cases, a fresh RustFS
component, strict all-targets Clippy, generated contracts,10 UI units,8 browser
cases, typecheck and production UI build. No broad-suite repetition.
004B1 adds source-CAS account events, reserved independent negative capacity,
explicit bounded preparation and private native JSON/CSV export. New native/HTTP
cases3/3, account/source cases6/6, affected SCIM reactivation2/2, credential
siblings8/8 and fresh RustFS provider1/1 pass; strict all-targets Clippy and
format pass. Native mTLS certificate attribution, JSON/CSV, exact delivery replay and
restart persistence pass; actual two-process SCIM/restart passes17.28s. This is partial audit
coverage; source bytes and permanent event receipts are product persistence,
not a new verification framework.
Local004B2 adds immutable session/Git records, one marker authority, captured provider generation fences, resumable preparation and source-CAS event delivery. Focused authority tests and generated-contract freshness pass. Native acceptance follows the exact committed release build; current preview is still004B1.
Next:004B remaining PAT/S3/Flow/deploy producers,008 remaining UI writes,005 operations
and006 versioned image/chart. OIDC construction is now network-free; bounded login metadata discovery remains separate from fresh callback/logout verification. Combined source and real-process acceptance remain pending.
The old provider/IdP/Kind controls and preservation limits remain in HANDOFF.md.

Implementation resumed December 1 after PR800 developed merge conflicts. The
checkout rebased onto `origin/crab-v2` at `c79c740a2680192fadf1a77b7f7577235e09de91`;
the UI startup resolution preserves upstream theme/highlighting and account-bound
draft/request recovery. Introduced CI corrections have focused component proof
in [the rebase evidence](evidence/pr800-rebase-components.json); paired runtime
build and fresh RustFS acceptance still precede push. The previous component
receipts remain historical; rebasing does not qualify a new source tree.
External cleanup removed the old native binary and later the Colima profile.
The user authorized rebuilding. Port8843 was already down at resume; local
runtime/Kubernetes qualification requires a rebuilt isolated environment.

The previous iteration closed at the user's request. Resume from [HANDOFF.md](HANDOFF.md)
and the [sanitized component evidence](evidence/003-membership-components.json).
The next implementation is003C, followed by003D and provider acceptance; keep003
PARTIAL until those gates pass. Strict Clippy/CI and enterprise release gates remain
open. The recorded009 runtime identity is historical; no native8843 serving
claim follows from this source update.

009 acceptance: source `28da0926ce6d32e9ca016b8918753c0e754b5744`, native binary SHA256 `42b59ddd723f69ff5e9232a558d91a3b8f98ff718b29cf0e2e5da4f23724be63`, UI manifest SHA256 `2eafc2b5d29d44fe727f6640a89cd5ab5034af3893591bd164d22cd15fe9a378`, Cellar0.1.2. Single-run receipt `c569a245468942d3859a007541ba4e9a` SHA256 `67918739b9750830a4857da2f81b085502f6b32a078159ebf8700d3dfc7f6a9b`; original-import pure inspection `79301dc023c748bb9643447a29e207df` SHA256 `980f9e3d2dd653f7718000fe7cb7ae6190fec1d7e32ce11b9d37fe96d9cd15df`; native preview restore `617b796b2ba7413d94eb4958ee44b047` SHA256 `e3c9a964648f3c5e4782ca7e98f3d6a23610b14b499824ff4bb75fc9503bbc8b`. Provider-backed evidence remains local qualification; strict Clippy and queued CI remain open, as do enterprise/Kubernetes fault, restore, capacity and release gates.

Current follow-up adds retained Git-principal invalidation and late-loader/capacity protection. The original failing security assertion is preserved; repeated positive LFS issuance now explicitly delivers its preceding audit event. Already-admitted cross-replica work is not atomically cancelled. Typed liveness observes permanent SDK domain closure separately from readiness and graceful drain. The Object outage harness preserves workload/pins and rejects SIGKILL/OOM as ordinary fencing proof. External root restoration recreates config/key resources from protected captured material; OIDC/SCIM is explicitly not exercised by that harness.
