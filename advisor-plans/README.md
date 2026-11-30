# Enterprise hardening implementation

Planned November 30, 2026, against ea56146fd17864f0303d2829d71c2fc6fbd2b0ea. Existing plans/ owns unrelated release and GC roadmaps.

| Plan | Scope | Dependencies | Status |
| --- | --- | --- | --- |
| 001 | Preserve ordinary pointer-shaped Git content during import and reads | none | DONE at63e8004; fresh public Crab import/native workflow accepted; three-replica Linux Kubernetes basic smoke passed |
| 002 | Persist issue/PR drafts and exact uncertain submissions | none | DONE at70fce87; native RustFS reload/access-loss/restart accepted |
| 007 | Global Team/Project draft recovery and durable fork commands | 002 | DONE at c9601d0; native RustFS access-loss/export, lost-reply/restart and fresh-nonce accepted |
| 009 | Pinned import snapshots and unpublished stale-import recovery | 001 | IN PROGRESS; implementation and UI checks complete; Rust regression and local runtime acceptance pending |
| 003 | Managed organization enrollment and membership provenance | 001, 002, 007, 009 | SPECIFIED; implementation waits on import recovery acceptance |
| 004 | Provisioning diagnostics and credential/security audit | 003 | SPECIFIED; implementation waits on003 |
| 008 | Remaining editor/release/administrative UI recovery | 003, 004, 007 | SPECIFIED; receipt/binary contracts require reconciliation |
| 005 | Exact-candidate Kubernetes failure, restore, upgrade and capacity qualification | 001–004, 007, 008 | SPECIFIED; dependencies open |
| 006 | Versioned server/UI image and chart, bound qualification receipts | 005 | SPECIFIED; dependencies open |

Implementation and focused verification precede local RustFS/Kubernetes acceptance. An existing test or prior runtime receipt does not qualify a different source tree.
