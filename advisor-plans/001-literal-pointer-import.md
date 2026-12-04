# Preserve ordinary pointer-shaped Git content during import and reads

Priority P1; effort L; risk HIGH; category bug. Depends on none. Planned at ea56146fd17864f0303d2829d71c2fc6fbd2b0ea, November 30, 2026.

## Drift check

`git diff --stat ea56146fd17864f0303d2829d71c2fc6fbd2b0ea..HEAD -- crates/crab-git crates/crab-metadata crates/crab-read crates/crab-remote crates/crab-remote-git crates/crab-write crates/crab-server crab/src/git crab/tests`

Expected empty before starting. Read root AGENTS.md, crates/AGENTS.md, applicable scoped guides, server README/CELLAR.md before changes.

## Why

Importing public https://github.com/crabbuild/crab.git currently fails because a historical benchmark report is syntactically a native Crab pointer but was committed as ordinary Git content. Its rejected blob is c060cbc032c1410ab6a47cbf2d4ae57a3bcd2a3c; branch codex/vfs-hardening contains it. No hardcoded repository/path/blob exceptions are permitted. Preserve all Git objects, branches and tags byte-for-byte. Real native pointers must retain verified payload closure; do not convert missing payloads into ordinary content merely to pass import.

## Current state and ownership

- crates/crab-git/src/pointer_detect.rs: classify(bytes) parses pointer syntax without path intent.
- crates/crab-git/src/object_check.rs: blob inspection calls classify; import_graph.rs and receive_plan.rs aggregate pointer dependencies by blob.
- crates/crab-server/src/git_import/native.rs: imported graph pointer dependencies and mirror plans flow into lfs::copy.
- crates/crab-server/src/git_import/lfs.rs: wanted returns ImportError::NativePointer(dependency.blob) for every PointerKind::Crab.
- crates/crab-read/src/dependency_proof.rs: native pointers must exist in authenticated PointerCatalog, match size, and verify shard/xorb closure. Preserve this invariant.
- crates/crab-metadata/src/capsule_protocol/pointer.rs: PointerCatalog holds files/shards/xorbs; format is strict. Do not introduce an incidental format change or legacy reader.
- crates/crab-remote-git/src/objects.rs: parse_blob special-cases symlinks then classifies all other bytes. Snapshot/diff/blame callers and server query/representation/artifact-content consume this result.
- crates/crab-git/src/filter_attr_cache.rs owns existing Git attribute interpretation. It works from a local index and cannot directly serve diskless historical import. Reuse dependency contracts, not local Git subprocesses on server.
- Native SDK/S3 writers can produce native pointers without .gitattributes; their authenticated capsule catalogs are authoritative. A blanket rule requiring attributes would corrupt these reads.
- CLI clean/smudge/receive paths, native fork, external Git import/mirror, LFS delivery and SDK snapshot reads must agree on the invariant. Inspect all callers/callees before settling semantics.

## Scope

Only these owner directories and their directly adjacent tests/docs may change: crates/crab-git; crates/crab-metadata/src/capsule_protocol; crates/crab-read/src/dependency_proof.rs and adjacent tests; crates/crab-remote; crates/crab-remote-git; crates/crab-write; crates/crab-server/src/git_import; crates/crab-server/src/git/receive; crates/crab-server/src/api/query.rs, representation.rs, artifact_content.rs and associated tests; crab/src/git and crab/tests for directly required consumer alignment. Do not change UI, identity/admin, dependency manifests/lockfiles/overrides, baseline inventories, or root instructions.

## Steps and verification

1. Trace and document the smallest canonical intent contract across import/receive/read/CLI, including actual tagged-format constraints and upstream Git attributes source/types. Identify at least caller, callee, sibling, tests per boundary. Send design to reviewer BEFORE implementing a serialized contract change. If format change seems necessary, stop for review with precise alternatives; do not create fallbacks.
2. Add a deterministic failing regression at the import/read seam for ordinary pointer-shaped content in history (including non-tip branch) and a real attributed native pointer with missing content. Show original failure and distinguish literal content from broken managed content. Existing Git source fixtures are the pattern; read whole modules first.
3. Implement the generic canonical contract in the owning shared layer; thread it through imports/mirror and reader/receive siblings. Avoid broad secondary paths, skip flags, path allowlists or error-message special cases. Comment non-obvious lifecycle/integrity invariants.
4. Verify focused Rust tests for every touched owner, affected-consumer cargo check, fmt. Prove ordinary bytes/refs unchanged and real missing native/LFS payloads still fail; preserve valid catalog-backed native SDK content without attributes. Include same blob at literal and managed paths if contract depends on path.
5. Commit logical source/docs/test changes on codex/crab-import-recovery; do not push. Reviewer performs original public repository repro against local RustFS and Kubernetes after integration.

## Commands / host constraints

Run from executor checkout, default Rust toolchain, --locked, no RUSTFLAGS or toolchain overrides. Every Cargo command: `CARGO_TARGET_DIR=$HOME/Workspace/crabbuild-target/crab-import-recovery cargo ...`. Workspace volume must be mounted. Coordinate with reviewer before first build: wait until b26f baseline build completes, then APFS-seed your build directory from the idle b26f checkout per root instructions. Do not run concurrent giant server builds. Build frontend before server compile; dependencies absent => npm install --prefix packages/ui once, then retry once. No manual copying of binaries; no cargo install, no global sccache restart. Server broad suites/live qualification use dedicated environment; focused tests use cargo nextest or cargo test --lib filters. `cargo fmt --all -- --check` exits zero. Inspect manifests/test names instead of guessing commands.

## Done criteria

Focused regressions pass; affected-consumer checks pass; fmt passes; no unverified payload accepted; ordinary Git objects and full ref history preserved; no files outside scope; exact commands/results recorded; no secrets or temporary debug logs. Reviewer independently verifies each criterion and reads full modules/siblings before approval.

## STOP

Stop and report if drift; semantic contract cannot distinguish literal/managed content safely; a tagged serialized contract requires compatibility/migration decision; out-of-scope changes needed; verification fails twice; missing tooling persists after documented install/retry; workspace unmounted. Report evidence and smallest next decision, not a partial workaround.

## Reviewed contract decision

Tagged `v2.0.0-alpha.1` already authenticates pointer catalogs with strict v1 codecs; existing syntax semantics are therefore a tagged contract. An import-only dependency exception or catalog-absence fallback would break readers and conceal missing native payloads. Approved approach:

- Authenticate literal Git blob OID plus exact byte length in a versioned catalog; create evidence only after complete external import/mirror graph and committed-attribute inspection. Real attributed native content without backing proof remains an error. No name/path/OID product exceptions.
- Literal classification is immutable and repository-wide for that OID. Reject explicit managed preparation or mixed literal/managed source occurrences for the same OID before effects. Never silently prefer literal evidence over managed intent.
- Root envelope/payload v2 fences old writers; a capability string alone is insufficient because tagged writers do not check it. New readers explicitly retain tagged v1 read support; canonical new writes use v2. Existing v1 repositories remain readable until explicit coordinated upgrade. No implicit serving migration or reset.
- Explicit upgrade reuses checkpoint/root-CAS lifecycle and rotates ref_epoch to reject stale publication; interruption must recover. Existing CLI restore composition in crab/src/cmd/history_recovery_v2.rs is the reuse boundary.
- Normalize v1 catalogs as empty literal evidence; preserve exact evidence through v2 deltas, checkpoint/compaction, fork and restore. Read classification, dependency proof and prepared managed publication share captured authority.

Directly required scope additions approved: crab-metadata/src/pages.rs; crab-read/src/capsule_protocol; crab-vfs, crab-sdk and packages/desktop Rust captured-reader consumers; CLI history recovery owner and narrowly required command wiring; private server upgrade management if needed. No dependency/lockfile changes. Implementation checkpoint required after first versioned metadata slice; regression must fail against unchanged original formats before source edits.

## Reviewed SDK recovery boundary

Tagged v2.0.0-alpha.1 includes SDK RecoveryToken version6, documented for pinned Git consumers, with hash/size/shard ContentFileBinding and no root epoch in RequestBinding. Do not infer old tokens are stale after root upgrade: current resume re-prepares against current root. New prepared content must bind actual verified Git blob OIDs, not only payload hashes; equal payload hash on different literal/native OIDs is valid. New canonical tokens use a new version. Retain strict tagged-v6 decoding/round-trip and read-only historical outcome reconciliation with its original digest/plan identity. A proved old commitment remains committed; unproved old attempts retain their token/indeterminate state with zero write/resume effects, including the managed backend path. Unknown versions reject. No inferred hash-only exclusions, retagging, generic fallback or automatic new request identity. Golden tagged fixtures and real receipt/missing-proof/no-write tests required. Operator docs require resolving outstanding old attempts before upgrade. The delivered server/UI image must contain usable preparation tooling or an explicit matching released CLI artifact; no undeclared missing operator binary.

## Additional reviewed consumer and operator boundaries

Approved directly required changes, discovered by complete consumer tracing:

- CLI read/stat/list/download, filter prefetch/inline/delay/speculation, hydrate inventory, clean/add recipe accounting, VFS and desktop must select literal intent and native recipes from one captured authority. A configured remote failure retains typed uncertainty; it cannot become an empty catalog. Ordinary non-pointer local work keeps its established offline behavior.
- Remove clone/hydrate/dehydrate best-effort extension inference: a synthesized broad rule can reinterpret a literal report sharing an extension with a real native model. Preserve explicit track/setup/add policy. Document changed convenience behavior; prove existing native hydration and same-extension literal preservation.
- Advanced conversion/unadopt/release/reset mutation surfaces may fail closed before effects only for literal-bearing roots where semantic support is unproved. Do not blanket-refuse ordinary Root2 roots. Diagnostics must identify their actual semantic limits; no all-client qualification claim from compilation.
- Auth-server receive and scoped-view repack/verification/publication share exact OID/length authority. Inspect its scoped guide. Do not add a managed product mode or duplicate scanner/dependency proof. SDK/service/gateway parsers already downstream of semantic classification need caller proof rather than gratuitous edits.
- Initial fork fetch and receive retain one authorized immutable source capture across internal stock-Git clone/push. Source catalog lookup cannot refresh latest. Shared publication selects source literal rows against authenticated final visibility, including already-visible leaves omitted from incoming dependencies. Destination-visible candidates without exact literal evidence reject conservatively before publication.
- Delivered offline `crab-server repository upgrade-format --owner ... --name ...` owns catalog placement, captured adopted root identity and shared epoch-fenced upgrade. Include pending imports with an existing root; enforce their existing reserved-creation identity. Missing roots reject without initialization. Catalog application and job state stay unchanged. Stop all serving/direct/coordinated writers and take full-root plus external-key backup first. Signal cancellation drains owned work and preserves a proved committed result.
- Logical history restore already merges selected/current catalogs before proof and before begin_restore. Add an actual retention regression. Low-level restore is a caller-verified checkpoint API; do not invent a generic storage overlay merely to query pending pages. Canonical compact and xorb replacement owners must carry immutable literal rows unchanged.
- SDK explicit `FileEdit::git` preserves raw bytes for every supported entry mode, including a pointer-shaped symlink. Native factory gathers one candidate-wide verified prepared-chunk inventory and complete per-file recipes; identical and overlapping hydrated edits reuse that inventory, with native file deduplication only after source-byte/hash/size verification. Per-input pointer order and exact OID associations remain bound. No literal/native decision by payload hash.

Parent review found the compaction/reconciliation omission and SDK duplicate-hydrated/symlink defects; executor reproduced relevant red paths before corrections. A deleted ref's frontier/control records currently remain catalog sources, so no new permanence ledger is authorized; prove retention through deletion and subsequent checkpoint with the existing owner.

Final source freeze and independent review remain required. Early passing checks belong only to their recorded mutable checkpoint; final combined-source RustFS/Kubernetes acceptance is not yet complete.

## Advisory shard-hint contract

Pointer.shard_hint is a cold-cache hint, not file identity or catalog authority (`crab-types/src/pointer.rs`; with_shard_hint_attaches_hint_without_changing_identity). Existing origin proof accepts a separately authenticated shard recipe and cannot let the hint select outside its captured catalog (`crab-read/src/pointer_proof.rs`). Exact prepared native attachment must bind the original blob OID and actual length, so its serialized hint bytes stay authenticated; it must not require that advisory hint equal a newly grouped/reconciled candidate shard hash. Local SDK push legitimately rebinds original pointer encodings to a newly prepared verified recipe. Reproduce the differing-hint case and retain exact original bytes; no hash-only exclusions or unverified payload admission.

## Tagged descriptor constructor

Tagged alpha1 publicly exports const ContentFile::new(file_hash,size,shard_hash). Preserve this descriptor-only constructor; exact Git claim binding belongs in the new PreparedContent binding owner and must be mandatory at Prepared::attach_content before exclusions/uploads. A legacy descriptor is not authority for hash-only exclusion. This avoids an unnecessary constructor break without restoring the unsafe old write path. Other changed public signatures require a tagged-contract inventory and an explicit security/format migration decision; do not preserve missing identity by guessing bytes or a size.

## Final cross-capture review decisions

Metadata-aware sharing and restore must preserve both authenticated captures' intent. A current literal row cannot mask a visible counterpart OID lacking exact literal evidence, including historical restore and the reverse source-native/target-literal direction. Reuse one pure OID overlap rule; no payload-hash inference, permanent native-OID ledger or new format. Auth uses the actual verified filtered+incoming candidate subset, rather than its synthesized full-private graph, so unchanged hidden private literals remain supported. Treat all verified native-shaped counterpart bodies conservatively, including symlink-only bodies without exact rows. SDK explicit Git symlinks and captured literal symlinks retain their exact evidence and bytes; no symlink hydration or new mode-specific exception.

Initial native import must reject an existing Root1 destination before new staging, mirror-credential or LFS effects, with a defensive check on the publisher's captured base. Preserve read-only already-published reconciliation. Independent review also found a pre-existing unchecked digest-trailer length addition in the touched root decoder; the approved checked-add correction and tagged1/new2 malformed-envelope regression return corruption without a debug panic. Final component and runtime receipts must follow these corrections.
