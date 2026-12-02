# Enterprise hardening implementation

Planned November 30, 2026, against ea56146fd17864f0303d2829d71c2fc6fbd2b0ea. Existing plans/ owns unrelated release and GC roadmaps.

| Plan | Scope | Dependencies | Status |
| --- | --- | --- | --- |
| 001 | Preserve ordinary pointer-shaped Git content during import and reads | none | DONE at63e8004; fresh public Crab import/native workflow accepted; three-replica Linux Kubernetes basic smoke passed |
| 002 | Persist issue/PR drafts and exact uncertain submissions | none | DONE at70fce87; native RustFS reload/access-loss/restart accepted |
| 007 | Global Team/Project draft recovery and durable fork commands | 002 | DONE at c9601d0; native RustFS access-loss/export, lost-reply/restart and fresh-nonce accepted |
| 009 | Pinned import snapshots and unpublished stale-import recovery | 001 | DONE at28da092; fresh single-run RustFS cached/missing-pack recovery, public Crab import, offline retirement/replay and real UI accepted; original failed import inspected read-only; native8843 restored. Original reservation retirement awaits user approval. |
| 003 | Managed organization enrollment and membership provenance | 001, 002, 007, 009 | PARTIAL; native source authority and canonical human/managed journal slicesA/B implemented,51 focused tests pass/4 browser cases ignored. SCIM continuation, owner UI and updated-source RustFS/Kubernetes acceptance remain open. |
| 004 | Provisioning diagnostics and credential/security audit | 003 | SPECIFIED; implementation waits on003 |
| 008 | Remaining editor/release/administrative UI recovery | 003, 004, 007 | SPECIFIED; receipt/binary contracts require reconciliation |
| 005 | Exact-candidate Kubernetes failure, restore, upgrade and capacity qualification | 001–004, 007, 008 | SPECIFIED; dependencies open |
| 006 | Versioned server/UI image and chart, bound qualification receipts | 005 | SPECIFIED; dependencies open |

Implementation and focused verification precede local RustFS/Kubernetes acceptance. An existing test or prior runtime receipt does not qualify a different source tree.

December2: rebased onto `fb2e4d546f8`, including the new header issue modal.
Its draft and uncertain-write recovery uses the canonical discussion owner;
20 focused browser cases,202 UI unit cases and typecheck pass. Clean44870
CLI/SDK tools passed fresh RustFS publication/clone and64MiB byte-identical
hydration.003C implementation is in progress separately, not yet delivered.
Use focused tests, normal CI and concise PR notes going forward, as requested.
The old provider endpoints and Kind API survive missing Colima controls;
verified object preservation does not establish a qualified restore. See the
new checkpoint at the top of HANDOFF.md; older runtime statements below are
historical.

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
