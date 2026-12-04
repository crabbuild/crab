# Plan 009: Resume pinned imports and retire unrecoverable unpublished jobs

> Executor: follow the steps and their gates in order. Stop on the conditions
> below. Parent maintains the index, dispatches implementation, coordinates
> build windows and performs human-state operations. Do not edit the index,
> fold this work into plan 001, or operate on a person's import while implementing.
> Concrete types/signatures and census rules are in
> `advisor-plans/009-schema-api-checkpoint.md`; parent accepts that six-item
> checkpoint before dispatch. Its narrow root/coordination query additions
> supersede the generic shared-API stop boundary once accepted.
>
> Drift check: `git diff --stat c9601d0ed16de1e6e911e4871c31a170e38a70be..HEAD -- crates/crab-metadata/src/capsule_protocol/root.rs crates/crab-coordination/src crates/crab-server/src/git_import crates/crab-server/src/catalog crates/crab-server/src/cli crates/crab-server/src/lib.rs packages/ui/src/features/imports packages/ui/src/lib/api.ts packages/ui/tests/browser/organization-repositories.e2e.ts crates/crab-server/src/tests/git_host.rs crates/crab-server/REFERENCE.md crates/crab-server/deploy/operations.md packages/ui/README.md`.
> Plan 001 and its Root2 operator changes are deliberately still mutable.
> Reconcile their accepted commit and the excerpts here before execution;
> report substantive contract drift, rather than preserving an obsolete path.

## Status

- Priority: P1. Effort: L. Risk: HIGH — catalog retirement and publication authority.
- Category: bug / explicit recovery migration.
- Planned at: `c9601d0ed16de1e6e911e4871c31a170e38a70be`, 2026-11-30.
- Cross-check: `origin/crab-v2` at `298bf8907a54b80e5ac4a8a9042fde9c9323f7a7`
  has the same digest-only snapshot and rediscovery-before-rescan sequence.
- Depends on: accepted plan 001 source, including its Root2 offline upgrade
  contract, and plans 002/007 recovery UI. Execute before managed identity 003.
- State: DESIGN CHECKPOINT ACCEPTED by parent, 2026-11-30; source dispatch waits
  for plan 001 acceptance/integration. No implementation or qualification claim.
  No source implementation, builds or infrastructure changes
  performed for this plan. No new runtime acceptance claimed.

## Finding

### [CORRECTNESS-09] Preserve the original import ref namespace through recovery

- Evidence: `crates/crab-server/src/git_import/jobs.rs:112` stores only default
  branch and ref digest. `workflow.rs:394` rediscovers current refs and pins
  before `workflow.rs:435` rescans the cached pack. `jobs.rs:477` rejects a
  different snapshot. `catalog/mod.rs:1173` reserves `git-imports/{UUID}` and
  `catalog/deletion.rs:287` refuses non-ready imports.
- Impact: an interrupted import can retain all original Git bytes yet cannot
  resume once its source refs move. The hidden reservation prevents another
  import using the same name. A pack contains objects, not the original
  branch/tag-to-object map; the missing namespace cannot be inferred.
- Effort: L, including native publication safety, explicit legacy recovery,
  UI and real RustFS/Kubernetes acceptance.
- Risk: HIGH. Guessing absence of publication or reusing a namespace can lose
  human evidence or let a delayed worker affect a replacement repository.
- Confidence: HIGH for the recovery gap. The original human job has a saved
  digest different from today's source, with no full ref map. Its eligibility
  for retirement has **not** been established by this planning read.
- Fix sketch: retain bounded full snapshots in the existing job owner for new
  jobs. For legacy jobs, retain read-only historical inspection/reconciliation;
  otherwise require explicit offline retirement, proved unpublished, through
  one authoritative catalog CAS. A later user action starts a fresh intent.

## Concrete evidence and current behavior

Read before editing: root and scoped `AGENTS.md`, server README/CELLAR.md,
`crab/docs/architecture/enterprise-server-ui.md`, and the complete owners below.
Errors retain typed source errors. UUIDs, source credentials and current grants
remain separate. Session storage grants no server authority.

| Surface / boundary | Entry, owner, caller and callee | Siblings / existing proof |
| --- | --- | --- |
| Durable intent | `git_import/mod.rs:742` submit → `jobs.rs:396` create; request digest at `jobs.rs:562` excludes replaceable credentials, binds visibility/properties/fork scope | Actor-scoped paths or organization UUID scope; organization viewer check retains creator-versus-owner disclosure. `jobs.rs:604` tests claim CAS, expired workers, credential omission and conflicting intent. |
| Recovery | `mod.rs:813` resume → `jobs.rs:309` saved request → `jobs.rs:354` claim → `workflow.rs:33` worker | Status expiry projects interruption; it is not cancellation. Lease UUID + ETag fence job-document updates, not every Git publication. No existing abandon/cancel/restart endpoint in the route table at `mod.rs:580`. |
| Native external import | `workflow.rs:384` import_source → `native.rs:79` discover → pin → reserve → rescan/stage → `native.rs:529` publish → finish_destination | `native.rs:61` Discovered already has full refs **and peeled targets**. `tests/native.rs:216` proves cached-pack resume only with unchanged source; extend it with source movement. |
| Stock Git fork | `workflow.rs:247` source FetchGrant → isolated clone → `git.rs:98` mirror_refs → pin → `workflow.rs:494` publish_snapshot → ReceiveGrant | `mod.rs:331` accepts_updates requires empty destination and exact pinned snapshot, old=None on every creation. `tests.rs:21` proves published-snapshot worker-loss recovery; `tests/members.rs:13` and `tests.rs:587` cover membership/LFS recovery. |
| Initial pull mirror / later sync | Initial mirror uses import_source and the same job. Later `mirror.rs:265` pull intentionally discovers a **new** upstream snapshot for each sync → `native.rs:655` publish_updates | `tests/mirror.rs:14`, `:245`, `:368` cover exact refs, tokens and real history. Do not freeze future syncs to initial import refs. |
| Catalog exposure | `workflow.rs:540` finish_destination → late policy checks → `catalog/mod.rs:1594` publish_cell | `repository/catalog.rs:141`, `server/mod.rs:185`, `catalog/rename.rs:62` expose only CellReady. Reservation is pending; valid product transitions do not demote a ready UUID to pending. Ordinary hidden-import receive permits only exact initial creation; it is not an arbitrary editable repository. |
| Retirement owner | `catalog/deletion.rs:248` existing deletion preserves ready records and audit; `api/repository_deletion.rs:184` is organization/ready-resource admitted | Pending imports cannot enter this path: deletion validation also requires CellReady and organization authority. Do not mark ready merely to delete. Reuse catalog conditional-write/validation ownership, not its ready-only semantics. |
| Name and physical identity | `jobs.rs:241` repository_id hashes account/org scope + request UUID; `catalog/mod.rs:1173` uses that UUID for prefix; `catalog/mod.rs:1676` insert owns unique names/UUIDs/prefixes | `catalog/rename.rs:45` retires ready addresses; `catalog/mod.rs:329` validates namespace ownership. A new request UUID must yield a new repository UUID **and** prefix. Names do not authorize replay. |
| Publication evidence | `crab-write/src/capsule_protocol.rs:1412` single-ref commit is a ref-head CAS; `:1432` multi-ref commit uses transaction control/markers | Root refs/generation alone cannot prove no publication. `crab-metadata/src/capsule_protocol/store.rs:679` captures ref heads; `ref_head.rs:185` resolves committed/prepared visibility. Some write-side resolution repairs markers; an inspection must use read-only capture, never repair. |
| Browser | `packages/ui/src/features/imports/index.tsx:252` remembers job; `:344` resumes; `:928` renders retry/status/reset controls. `recovery.ts` freezes nonsecret original intent | `lib/api.ts:29` job union has no abandoned state/typed legacy reason. `organization-repositories.e2e.ts:267`, `:486` cover organization/member/fork recovery. Use existing request lifetime and account binding; no parallel transport/journal. |
| Storage contract | `crab-storage/src/store.rs:982` update → provider PutMode::Update with complete ETag/version | No automatic retry: network failure may follow successful CAS. Read back the exact operation/payload before saying rejected. Preserve this at catalog retirement. |

Historical contract checks, performed read-only:

- Tagged `v2.0.0-alpha.1` is annotated tag object
  `9faf3596848db5838533fefef0e4e41bfb323c05`, resolving to source commit
  `7e8aa458cc5356c1f9040e50b4feb075bbd33130`. That source
  has `git_import/{mod,git,source}.rs`, no `jobs.rs`, native importer or
  workflow module. Its jobs were in-memory with one-hour retention. There is
  no shipped durable full-snapshot or cancellation contract to preserve.
- Current `origin/main` (`cc2e4e25f46eeaee3cfd30025d257397c17a6049`) has no
  `crab-server/src/git_import` tree. This is crab-v2 recovery work, not a main
  compatibility adapter. Existing human durable jobs are nevertheless an
  explicit data-preservation boundary.
- Parent's read-only evidence artifact:
  `/Volumes/Workspace/crabbuild-target/b26f-first-slice-qualification/001-original-import-source-drift.json`.
  Human job `2878b2b5-d7f9-45e9-9a32-4406a0be4250`, `hpfu/crab`:
  saved ref digest `e5211ed681dded4d24a2bd19decfde75a168f62c9253278852ae1686faa87827`;
  current 328-ref digest `d904a418a1fbe435137bb6fd4b17684d4a25579ffc61c3983962186a10f4691a`.
  This proves source drift, not absence of publication or authority to retire.
  These example identifiers belong only in evidence, never production logic.

## Bounded alternatives and selected design

| Alternative | Benefit | Cost / decision |
| --- | --- | --- |
| New jobs: full pinned snapshot | Resumes exactly the original namespace from cached bytes, independent of later advertisement | Required. Same jobs owner, bounded authenticated storage; exact original tips may be unavailable from the provider if no complete pack was staged. Fail visibly without adopting new refs. |
| Inline map versus immutable job metadata | Inline needs fewer object reads; immutable metadata avoids large heartbeat/status amplification | Select one immutable snapshot object owned by jobs, hash/length-bound by its existing pin CAS. `Writer::persist` rewrites the entire job every 15 seconds; copying a 100,000-ref map into each heartbeat is unnecessary. An unpinned object confers no authority. |
| Legacy: independently recover original ref map | Could support a separately reviewed explicit migration | Not selected here. The human may possess original names, but a pack/digest cannot reconstruct them. This slice never changes GitHub, accepts a guessed map or resumes legacy execution using today's refs, even if their digest matches. Historical published-state inspection remains available. |
| Offline abandon-unpublished | Smallest safe release of a stale reservation; no new online publication coordination | **Selected.** All serving/direct/old writers stopped; conservative absence proof; catalog tombstone is sole authority. Preserve job/objects. UI receives terminal state and offers explicit new intent. |
| Online cancellation | Avoids planned downtime | Deferred. Needs job generation/retirement fenced at the actual native/stock publication and catalog-ready commit points, under a shared ordered lease/authority. A job heartbeat or preflight read alone leaves a check-to-commit race. Do not add an endpoint that only changes job state. |

**Is this the best fix, rather than merely plausible?** Yes for this bounded
recovery decision: the job owner already captures and checks intent, the
catalog owner already serializes reservation/visibility, and fresh prefixes
isolate bytes physically. A handler-only reset, guessed ref reconstruction or
new publication saga fails those owner boundaries. This is a design judgment,
not approval of an unimplemented candidate or a claim of runtime qualification.

## Required contract checkpoint before implementation

Return a short concrete schema/API sketch to parent for review before code.
Recommended minimum below; no further user permission is needed to implement
the already-authorized product work. Parent must reconcile Root2 first.

1. **Pinned snapshot:** one explicitly versioned immutable full snapshot in the
   SAME jobs owner: selected default branch, sorted complete
   `refs: BTreeMap<String,String>` and sorted `peeled` map. Proposed key:
   `.crab/http-server/v1/git-imports/{account-or-organization-scope}/{jobUUID}/snapshots/{bodyHash}.json`.
   `Document.snapshot` pins its version, content hash/length, default branch and
   ref digest by existing job ETag CAS. Derive the key from trusted scope/job/hash;
   do not persist/follow an arbitrary path supplied by a client. Hash covers the
   canonical complete body including scope, job UUID and peeled targets. Write
   immutable bytes with existing strict/verified-create semantics, then pin;
   effects require the pin. A concurrent different capture losing the pin CAS
   cannot publish; its orphan object remains non-authoritative.
   Preserve the exact legacy digest-only representation as a named migration
   case; never rewrite its saved snapshot/nonce/publication digest just to make
   a retry proceed. New publication identity binds all full-snapshot fields,
   separately from replaceable source tokens. Retain the existing v1 ref-digest
   algorithm for verifying captured historical publication. No public snapshot input.
2. **Bounds:** keep at most 100,000 refs, existing ref-name/OID/namespace
   validation, and a hard **32 MiB encoded full-snapshot ceiling**. Keep the
   existing 144 KiB job-document bound and terminal-message headroom. Reject
   oversized capture before destination reservation/staging/publication. These
   are internal limits, no environment/config knob. Confirm memory/provider
   budgets at review; do not truncate refs or increase unrelated limits. Verify
   exact object length/hash before decoding and compare embedded scope/job,
   header/body/default/ref digest. Heartbeat and status read only the bounded
   job descriptor; working/recovery code alone loads the complete snapshot.
   Status HTTP does not return the map. No independent snapshot journal/service.
3. **Retirement authority:** one versioned, non-restorable pending-import
   retirement entry in the existing catalog document, committed atomically
   with removal of the exact pending reservation. Store operation UUID,
   account/org job scope, original job UUID, original destination UUID/prefix
   and original catalog reservation, original job-body digest, captured
   publication-proof identity/digest, time and truthful initiator. No automatic
   replacement reservation, data deletion, job rewrite or secondary ledger.
   Include retired IDs/prefixes in all uniqueness checks and catalog bounds.
   Never reuse them, including retrying the original submit or adoption path.
4. **Initiator/audit:** recommended source fact is
   `initiator: { kind: "offline_operator" }`, with operation identity and
   executable/source evidence; it asserts no human account or verified peer
   certificate. `MembershipActor {issuer,subject}` is human-shaped today.
   Do not synthesize an organization owner, issuer/subject or certificate.
   Keep this typed fact in the retirement owner now; do not migrate human
   MembershipActor prematurely. Plans 003/004 later consume the same source
   event and deliberately reconcile representation. The retirement record
   is the durable source event; later audit/export consumes this same source,
   not a parallel log. This slice does not claim completed global audit export.
5. **CLI, not an online mutation:** proposed
   `crab-server --config <reference> repository inspect-import-recovery --input-file <bounded-json>`
   and `repository abandon-unpublished-import --input-file <bounded-json>`.
   Input binds job scope + job UUID, nonnil operation UUID, exact expected
   job-body digest, exact catalog revision and destination UUID, plus explicit
   confirmation of the captured owner/name. Output is bounded nonsecret JSON.
   Inspection performs zero writes. Execute rechecks and performs one catalog
   CAS; exact replay returns the same retirement receipt, conflicting replay
   fails. No shell-provided owner identity becomes a grant. Use existing config
   and provider resolution; no direct-SQL, raw object reset or hidden HTTP path.
6. **Status wire:** add terminal `state: "abandoned"`, `resumable:false`, and
   a typed recovery reason such as `"legacy_snapshot_unavailable"` for the
   earlier failed/blocked state. Preserve existing start/resume request shapes.
   Status, original-submission replay, resume and claim consult canonical
   retirement before issuing authority. Project abandoned even if the original
   job document still says running/failed; do not depend on a later status
   write. No secret snapshot/credentials in browser JSON. UI permits explicit
   fresh intent only after authoritative retirement; it never rewrites the old
   request into a new one after a timeout/401/403/404.

Inspection result must distinguish `eligible`, `ineligible` (publication or
identity evidence), and typed `unsupported` with a reason such as
`upgraded_predecessor_unavailable` or `control_inventory_unbounded`. These are
not aliases for an empty repository. Only the eligible exact capture can feed
retirement; unsupported never yields a usable mutation proof. Keep this union
in the existing recovery owner and CLI output, not a new proof service.

Root2 implementation prerequisite, **not an instruction to upgrade pending
human jobs first**: mutable `cli/repository_upgrade.rs`,
`CatalogStore::upgrade_repository_format`, and
`crab-remote/src/checkpoint/format_upgrade.rs` currently document stopping all
serving/direct/coordinated writers, acquiring the existing exclusive admission
and rotating the root ref epoch. At execution, cite their accepted commit and
test results. An epoch alone does not stop an old catalog process; capture
actual fleet/process/direct-writer shutdown, deploy only the accepted reader,
and preserve conditional-write fencing. This plan does **not** authorize
epoch-resetting, upgrading or reusing the retired prefix to create a replacement.

### Root2 predecessor and operational ordering checkpoint

Reviewed the actual mutable owners, not just the upgrade's name:

- `crab-write/src/capsule_protocol/format_upgrade.rs:40` `upgrade_unborn`
  encodes the successor and updates the single root key. It does not archive
  the old `RootRecord` bytes or write a HistorySegment.
- `crab-metadata/src/capsule_protocol/root.rs:713` clones an eligible old root,
  changes format/ref epoch and replaces `parent_root_digest` with the exact old
  record digest. That digest identifies bytes; it does not recover them.
- Nonempty upgrade's `publish_checkpoint_inner` writes a HistorySegment with
  refs, peeled refs, compacted transactions, capsule runs and a checkpoint
  pointer (`crab-write/src/capsule_protocol.rs:1783`,
  `crab-metadata/src/capsule_protocol/history.rs:102`). It is not a complete
  old-root archive. Current ref capture explicitly filters retired epochs
  before activation resolution (`store.rs:748` in the mutable Root2 source);
  an empty current view hides
  neither the need to inspect older controls nor the missing ancestry proof.

**Selected ordering:** leave the actual human pending tagged-v1 root unchanged
until plan 009's read-only inspection/retirement. Plan 001 acceptance upgrades
ready roots and only its own pending-upgrade fixtures. The candidate already
has tagged-v1 read support. Inspection opens the exact existing layout/root
using `load_root` and read-only captured-view/control APIs; it must not call
`workflow::open_destination`, initializer, receipt repair or format upgrade.
Successful retirement changes only catalog authority, not the Git root, ref
epoch, original job or content bytes. Offline admission means independently
proved all-writer shutdown; a successful ordinary read is not that proof.

**Already-upgraded boundary:** when exact predecessor/control history is not
available from the current authenticated state, return typed unsupported and
retain everything. Do not derive old bytes by clearing fields of the new root,
trust generation zero, or accept arbitrary caller JSON as an absence oracle.
This includes a generation-zero format-2 root with an unaccounted predecessor.

An external pre-upgrade full-root backup could supply the exact predecessor:
decode its RootRecord, require its digest equals the successor's parent digest,
and compare canonical `old.upgrade_unborn(oldDigest, newEpoch)` to the current
record. This can bind **root bytes**, without changing shared Git formats.
It does not authenticate completeness or timing of independent ref/control
inventory, and is not sufficient eligibility proof by itself. The existing
fixture `tests/project_root_backup.py:40` inventories the full prefix, copies
with source IfMatch/version selection, verifies every object's SHA-256,
metadata/properties/tags and source/destination inventories before/after.
`deploy/operations.md:171` requires all writers stopped for that capture.
These are useful operator provenance, not an existing product input validator.

Smallest missing primitive for *that deferred backup-assisted case*: a trusted,
bounded complete-control capture/provenance verifier linking backup storage
identity, job/catalog identity, predecessor bytes and an offline stable inventory
to the upgrade transition. No such product verifier was found; do not invent
a backup codec/security surface in this slice or change plan 001 formats.
Retain the backup for operator evidence; no backup URL/manifest grants product
retirement authority. This missing primitive does not block unupgraded pristine
jobs meeting the full predicate, but it does block eligibility claims for an
unresolved already-upgraded predecessor.

Mutable-checkpoint provenance: the seven Root2/catalog/import owner files
fingerprinted at the end of this follow-up matched the fingerprints taken
when those specific owners were first read. Root2 format-upgrade publisher
`eabef7ab8059…`, orchestration `08beac1fbcff…`, metadata root
`eb870f5b488d…`, CLI upgrade `aac1f10c1015…`, catalog `7d61e96d089d…`,
import workflow `b6cc95758b7a…`, import grants `75ceefd2a3f2…` (SHA-256).
This establishes a stable read of these files, not an immutable candidate or
qualification of concurrent SDK/auth edits. Reconcile the final commit again.

## Scope

Only directly required files:

- `crates/crab-server/src/git_import/{jobs,workflow,native,git,mod,authority}.rs`
  and adjacent `tests.rs`, `tests/{native,mirror,members}.rs`.
- `crates/crab-server/src/catalog/{mod,read}.rs`; one bounded new
  `catalog/import_recovery.rs` and `catalog/tests/import_recovery.rs` if that
  separates retirement from ready-only deletion. Existing catalog validation,
  insertion, audit-source and version/preparation owners remain canonical.
- `crates/crab-metadata/src/capsule_protocol/root.rs` plus adjacent unit tests:
  the parent-approved proposal for ONE pure `is_pristine_origin()` query only;
  no wire/format mutation or v1 writer. After checkpoint acceptance only:
  `crates/crab-coordination/src/{gc_fence.rs,gc_fence/state.rs,push_lock.rs}` and
  adjacent tests for the narrow read-only coordination inspection query.
- `crates/crab-server/src/cli/{mod,tests}.rs`, one `cli/import_recovery.rs`,
  and `src/lib.rs` only if required for the existing binary/library boundary.
- `crates/crab-server/src/tests/git_host.rs` only for deterministic source
  advertisement/fetch gates, plus adjacent native recovery tests.
- `packages/ui/src/features/imports/{index.tsx,recovery.ts,recovery.test.ts}`,
  `packages/ui/src/lib/api.ts`,
  `packages/ui/tests/browser/organization-repositories.e2e.ts`.
- `crates/crab-server/REFERENCE.md`, `deploy/operations.md`, `packages/ui/README.md`.

No dependencies/locks/baselines/instructions, generic identity framework,
shared Git format changes, source credential persistence, automated login,
ready-repository deletion semantics, GC, or ongoing mirror-sync policy changes.
Do not change plan 001's SDK/native literal-content fix. Any required new shared
publication primitive or broad actor migration requires a revised parent plan.

## Commands and workflow

Reuse the dispatched isolated checkout; branch `codex/<assigned-slice>`.
Commit only reviewed slice files; no push, plan index or generated dist staging.
Coordinate all Cargo and embedding windows with parent; native Rust/UI inputs
freeze together. Never kill another Vite owner. Inspect port 5175 ownership.
No commands in this table were run during planning. Add focused pure-origin
metadata tests and coordination GC inspection tests (existing
`object-store-lock` feature used by server) after checkpoint acceptance.

| Purpose | Command from repo root | Expected |
| --- | --- | --- |
| Rust analysis | `CARGO_TARGET_DIR=$HOME/Workspace/crabbuild-target/crab-b26f cargo check -p crab-server --locked -j2` | exit 0, coordinated window |
| Focused import behavior | `CARGO_TARGET_DIR=$HOME/Workspace/crabbuild-target/crab-b26f cargo test -p crab-server --locked -j2 git_import::` | all focused native/stock/mirror/member tests pass |
| Retirement/CLI | `CARGO_TARGET_DIR=$HOME/Workspace/crabbuild-target/crab-b26f cargo test -p crab-server --locked -j2 import_recovery` | all new named recovery/CLI tests pass; nonzero selected count |
| UI unit/type | `npm test --prefix packages/ui` and `npm run typecheck --prefix packages/ui` | exit 0 |
| Browser | `npm run test:browser --prefix packages/ui -- tests/browser/organization-repositories.e2e.ts --workers=1` | all pass; browser fixtures are not live proof |
| Format | `CARGO_TARGET_DIR=$HOME/Workspace/crabbuild-target/crab-b26f cargo fmt --all --check`; scoped installed Prettier `--check` on touched TS/TSX | exit 0; do not format unrelated source |
| Embedding | `npm run build --prefix packages/ui` before the coordinated native check/build | exit 0; freeze inputs after build |
| Scope | `git diff --check`; `git diff --numstat`; `git status --short` | clean diff syntax, scoped files; justify non-test growth |

Use default rustup toolchain, `--locked`, existing host sccache. If deps missing,
follow repository install instructions once and retry; no lockfile churn.
If `/Volumes/Workspace` is absent, stop. Dedicated CI/test environment owns
broad proof; parent uses `RUST_MIN_STACK=8388608` for native server runtime.

## Steps

### 1. Reconcile and lock the contract; add red regressions

Read complete job/workflow/native/stock fork/mirror and catalog insertion,
publication/read/retirement owners, all callers and adjacent tests. Capture the
accepted 001/Root2 commit. Review the six contract checkpoint items above with
parent. Add failing source-drift tests using the real stock GitHost; assertions
must compare the **original** full refs, default branch and peeled tags.
No real user's job is modified.

Verify: focused tests select the new cases and fail because current resume
rediscovers changed refs or has no retirement operation. Record exact first
failures; do not edit expected outputs to preserve today's failure behavior.

### 2. Persist complete snapshots before any destination effects

Extend jobs::Snapshot in its current owner, with strict new-format validation:
valid refs/namespace/OIDs, default branch present, peeled keys correspond to
captured refs, full shape/digest agreement, bounded encoded immutable body.
Discover once, validate, store exact immutable bytes and pin their descriptor
durably, then reserve/fetch. New snapshots include actual
peeled targets; native graph verification remains final authority. Malformed,
future, oversized and mismatched snapshots fail closed without overwrite.
No credentials enter snapshot, request digest, errors or CLI export.

Verify: jobs unit tests cover roundtrip, field/digest tampering, invalid peeled
targets, boundaries just under/over snapshot/job limits, missing/corrupt/cross-job
snapshot objects, lost immutable-create reply, concurrent different captures,
pin/lease loss, legacy bytes and unchanged credential-rotation identity.
Assert heartbeat/status do not rewrite/load the full map. Run focused jobs tests
then coordinated check; all pass before continuing.

### 3. Resume captured intent on native and stock Git paths

For a full snapshot, read it before discovery. Rescan a complete staged pack
first; neither current refs nor an unavailable advertisement may replace or
block use of those bytes. If no complete pack exists, request **exact saved
OIDs**, never latest refs; unavailable original objects remain retryable with a
truthful message. Verify all selected refs/peeled targets against the pack.

For stock Git forks, the current clone of moving refs must not become the
original intent. First attempt captures selected/default-only refs and peeled
targets; resumed staging fetches their exact OIDs into the ephemeral bare
mirror and installs only those captured refs/HEAD. A missing original object
fails without new pin or destination changes. Do not call `clone --mirror`
and pin the new result on a resumed full-snapshot job. Retain current fork UUID,
late grants, source policy and exact-create-only ReceiveGrant checks.

Saved OIDs preserve intent, **not a historical read grant**. Mutable plan 001's
`FetchGrant` captures a view for one attempt and rechecks job/destination/source
authority in `principal` (`git_import/mod.rs:221`); the capture is not durable
across process restart. `git/mod.rs:264` uses that attempt's capture, and
`:347` authorizes fetch wants through its visible Git closure via
`crab-read/src/upload_pack.rs:764`. A retry must capture current authorized
source state. A deleted old tip may still be readable if reachable from its
current visible refs; if no longer visible/reachable, access is revoked, or
the provider no longer retains/serves it, exact-OID fetch can fail despite a
correct saved snapshot. Source LFS/native payload availability has the same
limitation. Do not widen upload-pack visibility, reuse an old principal/view
as a durable grant, restore deleted source refs, or substitute latest tips.
Ephemeral stock-Git staging is not a promise that bytes survive restart.

Legacy digest-only: read-only reconciliation first. If already ready, report
that historical success without requiring current source refs or rerunning
import. For a pending destination, inspect and report captured publication
evidence against its saved default/digest; never infer original names, fetch
today's refs as replacement authority, upgrade its snapshot or execute new Git
publication. Unsupported unpublished recovery exposes a typed
legacy-snapshot-unavailable reason, retains evidence and offers operator
recovery; it does not clear the reservation. Any pending already-committed Git
state is ineligible for abandon-unpublished: preserve it for an explicitly
reviewed existing-publication completion contract, not a replacement import.
Initial mirror jobs follow these rules; later mirror pulls continue following
new upstream refs. Do not manufacture a legacy execution fallback.

Verify: real Git tests move/delete/add branches and annotated tags, change
default branch, then resume from saved pack with one fetch and original output.
Cover no pack/exact-OID fetch, provider refusal, stock fork default-only/full,
replacement source UUID, full-snapshot published reply loss and subsequent user
push. Legacy fixtures prove zero Git execution/repin, ready-state inspection,
and conservative retention of pending already-committed state.
Stock-fork tests must separately cover a deleted saved tip still reachable
from a current authorized ref and one unreachable from every current visible
ref. The latter reports original-object unavailability/denial, retains the
original snapshot and leaves destination refs unchanged; it does not have to
succeed. Also revoke source access and remove a historical payload before retry.
Run the focused import suite, including existing mirror/member tests; all pass.

### 4. Prove strictly unpublished state without repair

Implement one read-only bounded inspection in the existing import/catalog
owners. It binds exact job scope/UUID/digest, deterministic destination UUID,
record prefix/owner/creation intent, catalog revision and root/control capture.
No listing outside the configured storage root, credential export or data write.

Required preconditions: all serving/direct/coordinated and old executables
stopped, no active job lease, exact matching GitImportPending reservation, never
CellReady/deleted/restored/transferred/renamed/adopted; no forks/other grants
that would require the ordinary lifecycle saga. Catalog pending-only transition
and exact initial-import receive boundary support the no-prior-exposure proof;
record those assumptions, and refuse foreign/manual history that violates them.
Support read-only tagged-v1 inspection before any upgrade. If an ancestor
transition cannot be accounted for, return unsupported; neither current v1
nor v2 root fields alone are a full historical absence proof.

For Git publication, inspect the **full captured** current-epoch per-ref
frontiers/control state, root checkpoint/history/frontier/catalog sources,
transaction/committed markers and relevant older epoch/compacted evidence.
Single-ref commit needs no multi-ref marker. An empty ref value, absent marker,
generation-zero checkpoint or expired heartbeat alone proves nothing. Prefer
conservative refusal on any historical, prepared, unresolved, unreadable,
unbounded or conflicting evidence. No write-side receipt/activation repair.
First-slice missing-root inspection is typed unsupported; unknown residual data
is not permission to initialize/reset it. The concrete checkpoint requires exact
origin with no ancestor, initial ref epoch and every private initialization
invariant through the metadata owner; generation zero alone is insufficient.

Pure orphan staged pack/LFS/immutable artifacts can remain, only when their
presence is distinguished from visibility/publication by existing typed owners.
Never delete them. Released GC/push-lock ledgers are recognized by the canonical
coordination owner, not guessed as artifacts. Unknown/unreleased states refuse.
The bounded key families and two pure owner-query proposals are in the concrete
checkpoint; any further missing primitive requires parent review.

Verify: inspection records zero PUT/DELETE/CAS with real dependency wiring.
Fixtures refuse visible/deleted/foreign/mismatched IDs, nonempty ref, committed
then deleted ref, single-ref commit with unchanged checkpoint generation,
multi-ref committed control with missing marker, pending transaction,
old-epoch/historical source, incomplete listing, access/read denial and active
lease. Genuine pristine pending state and safely orphaned pack are accepted.
Add an actual `upgrade_unborn` fixture: current generation zero/empty refs with
only a parent digest must be unsupported without adequate predecessor/control
evidence. Its original unupgraded pristine fixture remains inspectable with
zero writes. A supplied fabricated/incomplete backup manifest cannot change
unsupported into eligible; no backup authority input is introduced here.

### 5. Retire through one canonical catalog CAS

Extend catalog validation/insertion with the reviewed typed retirement entry.
Retirement atomically removes the exact pending reservation and records its
original UUID/prefix/job evidence plus operation receipt. Preserve namespace
and all unrelated rows; bound counts and serialized bytes. Do not use ready
deletion, automatic restore or a second publication/cleanup saga. Preserve
the original job bytes and all object data.

CLI inspect/execute uses a bounded input file and explicit captured confirmation.
Inspect is zero-write. Execute obtains existing repository-domain exclusive
admission, compares writer history, and repeats captured identity/revision/
non-coordination-census checks under that lease; reject stale evidence.
Canonical temporary coordination writes are allowed during execute, but no
root/ref/job or payload writes. Hold admission through reconciliation and always
drain/release. A failed/ambiguous CAS is read back by exact
operation+payload. Exact replay returns the original result; another operation
or mismatched input cannot steal that receipt. Catalog is sole authority: any
following job-status projection failure cannot restore resumability.

Status/replay/resume/claim and every reservation/adoption/publication path must
observe retirement. Old ID/prefix is permanently rejected. Fresh UUID/prefix
is required even for the same owner/name; no old in-memory repository handle
or process-local Git grant can point at replacement bytes. Combined with the
offline/accepted-reader precondition, retired namespace writes cannot publish
the replacement or re-reserve the old UUID. Publication rechecks retirement
after writer admission; heartbeat/preflight alone is not a fence. No automatic
data cleanup.

Verify: native retirement/CLI tests include lost CAS reply, exact retry,
conflicting replay, job-status write failure after catalog commit, stale catalog
ETag, cancellation, malformed confirmation/input, non-human initiator and
unrelated-row preservation. In an isolated fixture, pause a current compliant
worker before writer admission. Either publication owns admission first and
retirement waits/refuses after seeing evidence, or retirement wins and the
later-admitted worker observes the tombstone and refuses; a new same-name import
has distinct UUID/prefix and remains unchanged. Normalize only the owned
admission lifecycle changes, not raw pre-acquisition control ETags, as specified
in the checkpoint. This does not promise cancellation of an arbitrary paused
physical write or old executable: all-serving/direct/old-writer shutdown remains
required. Do not introduce an online saga to satisfy an overbroad race assertion.

### 6. Explain terminal recovery and require explicit new intent in UI

Use the existing import transport and local intent owner. Render typed legacy
blocked reason, original job link, evidence export and operator instructions;
do not parse message strings for authority. Abandoned status remains visible
through reload/access failures as retained local evidence, with no automatic
resume. Only authoritative terminal recovery permits the same-name new-intent
flow. Its button explicitly separates the preserved old job from a fresh form;
the user reviews and submits a new UUID. Unknown status never substitutes for
retirement. Source credentials must be re-entered and never persisted/exported.

Verify: unit/browser tests cover failed legacy job → blocked → operator
retirement visible → reload → explicit new intent; exactly one start POST per
new intent, original UUID retained during unknown responses, new UUID distinct,
same-name replacement cannot receive original recovery, other-account denial,
storage read/write failures, malformed retained intent and manual token reentry.
Typecheck, all units and affected browser file pass. Document offline limitation.

### 7. Freeze exact candidate; parent performs real acceptance

Run changed formatting, tests, typecheck, diff/scope/LOC checks. Production UI
build then freeze Rust/UI inputs through the coordinated native build. Parent
reviews complete owner/caller/callee/sibling evidence, reruns focused criteria
and records exact source/tree/binary/UI manifest/runtime/provider identities.

Dedicated fresh RustFS/Kubernetes fixtures: interrupt after snapshot/pack,
change source refs, restart and manually resume; clone and compare all original
refs, tag peeling, Git/LFS bytes and server-visible result. Separately prove
legacy offline inspect/retire, restart, terminal UI and explicit fresh same-name
import with different physical identity. Inject lost CAS reply and stale worker
gate; retain evidence. Test initial mirror recovery and later new-ref sync.
Human authenticates manually. Operator shutdown/retirement of the actual human
job happens only through this implemented, reviewed path after its own evidence
meets the predicate; no direct object deletion/reset/SQL or source Git changes.

Verify: exact-candidate real user action → real effects → visible result receipts
on RustFS and local Kubernetes. Fixture/native tests alone are component proof.
If runtime proof is unavailable, report source implementation complete but live
acceptance pending; do not mark feature working/enterprise ready.

## Done criteria

- [ ] Reviewed exact persistence/wire/authority/actor checkpoint recorded.
- [ ] New jobs restore full original refs/default/peeled targets after drift;
  cached-pack recovery does not rediscover as authority. Exact OID failure does
  not mutate pinned intent or publication.
- [ ] Legacy snapshot absence remains explicit; no inferred ref names, silent
  resnapshot, replacement nonce or lost human evidence.
- [ ] Read-only inspect proves full publication absence or refuses; zero writes.
- [ ] Catalog retirement is one CAS, exact replayable and non-restorable;
  failed later projection cannot authorize resume. Original UUID/prefix cannot
  be reserved/adopted again; fresh same-name destination is physically separate.
- [ ] Typed offline operator attribution retained truthfully in canonical source;
  no fake owner, parallel audit ledger or claim of global audit completion.
- [ ] Native import/mirror/member and recovery/CLI tests, UI unit/type/browser,
  formatting and exact-candidate build pass; all commands/results captured.
- [ ] No unrelated files, dependencies, locks, baselines or human-state changes;
  non-test LOC growth justified by snapshot/retirement ownership.
- [ ] Parent's exact-candidate RustFS/Kubernetes acceptance recorded separately
  from component proof; no blanket readiness claim.

## STOP conditions

- Accepted 001/Root2 contract differs materially; online cancellation becomes
  necessary; original ref snapshot cannot be preserved at the job owner.
- Any source/secret URL token would enter snapshots, exports or logs.
- No proof all old writers stopped, or mixed executables can overwrite the
  retirement field; a preflight job check is being used as a publication fence.
- Publication/history/ref control evidence is missing, ambiguous or exceeds
  bounds; do not loosen the predicate to make the human example eligible.
- Implementation needs shared format changes, ready deletion weakening, a
  second journal/saga, destructive conversion, namespace reset or fake identity.
- Same actionable verification failure repeats after its targeted fix.
- Build source cannot freeze, workspace volume absent, or an active coordinated
  native build owns inputs. Report smallest blocker; do not bypass coordination.

## Maintenance / deferred work

Snapshot schema and publication-digest evolution interact with organization
authorization receipts; preserve exact legacy identity and review all consumers.
Retirement tombstones and their source evidence belong in full-root backup and
retention/capacity accounting; no automatic expiry/GC in this slice. Future
003/004 typed actor and security export must consume this same canonical event.
Online cancellation remains a separate publication-fencing design, not an
implied property of offline retirement. Provider retention of old Git/LFS objects
still limits resumes when bytes were never staged. Initial snapshot recovery
does not change the intentionally moving semantics of subsequent mirror sync.

Review limits: no source implementation or test execution in this planning
task; no final immutable 001/Root2 snapshot available. Root2 source was read as
mutable prerequisite evidence only. No conclusion about the rest of the SDK,
managed identity, enterprise readiness or eligibility of the actual human job.
