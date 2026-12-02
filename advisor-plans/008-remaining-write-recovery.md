# Plan 008: Preserve remaining editor intent and bind mutation effects to their owner

> Executor: implement the independent slices below in order, verifying each.
> The reviewer owns the index; do not edit `advisor-plans/README.md`. Read the
> entire plan before editing. A successful guard/draft slice does not qualify
> an unimplemented server replay or binary recovery contract. Implement the
> bounded native decisions below; keep any unproven gate OPEN while independent
> scoped fixes proceed. Necessary server/UI wire changes are already authorized;
> the reviewer checkpoint is technical review, not another user permission gate.
> No automatic replay.

## Current execution constraint (December2)

Use focused regressions, ordinary CI logs and concise PR notes. Do not add a
verification receipt/manifest framework, per-file proof inventory or bespoke
proof-bundle validator. Record exact source, image/chart digest, embedded UI,
Cellar runtime and provider identity in existing run output and release metadata;
keep failed/not-run gates explicit. Earlier steps proposing new evidence
packaging machinery are superseded. Native command/event receipts remain product
persistence and are unaffected.

## Status, scope order and drift

- Priority P1; effort L; risk HIGH; category correctness/security/UI reliability.
- Planned November30,2026 at `70fce87dc8390b968d88dbe6ab51eb52acfaddbb`.
- Refined against that source plus tagged `v2.0.0-alpha.1` at
  `7e8aa458cc5356c1f9040e50b4feb075bbd33130`; none of the proposed native
  command/digest changes is implemented or verified by this plan itself.
- Depends on `003-managed-enrollment.md`, `004-provisioning-security-audit.md`
  and `007-access-loss-drafts-and-fork-sync.md`; reconcile their final UI/server
  contracts before dispatch. Discussion/create/import recovery from002 is
  accepted and must remain intact. Execute before claiming005/006 full UI proof.
- Continue the existing task branch/PR; reviewer handles push/PR coordination.
  Do not commit these advisor plans, merge, publish, create another checkout,
  rebuild/restart preview or change infrastructure without its owner.

```sh
git status --short
git diff --stat 70fce87dc8390b968d88dbe6ab51eb52acfaddbb -- \
  packages/ui/src/components/discussion packages/ui/src/lib \
  packages/ui/src/app/index.tsx packages/ui/src/features/releases \
  packages/ui/src/features/repository packages/ui/src/features/settings \
  packages/ui/src/features/profile packages/ui/src/features/git-access \
  packages/ui/src/features/organizations/settings.tsx packages/ui/tests \
  crates/crab-server/src/api/releases crates/crab-server/src/api/contents.rs \
  crates/crab-server/src/api/discussion_attachments \
  crates/crab-server/src/api/asset_transfer.rs crates/crab-server/src/cells/repository \
  crates/crab-server/src/git/receive crates/crab-server/src/auth \
  crates/crab-server/src/cli crates/crab-server/src/server/management
```

The007 executor was actively changing the worktree during recon. Read its final
diff and current `useMutation`, account provider, journals and root recovery
views; do not reimplement or overwrite them. A changed line number is not a
reason to retain a stale implementation. Record the reconciled source checkpoint.

## Why this remains necessary

Issue/PR creation now has persistent exact submission recovery. Team/Project
draft discovery and fork commands are owned by007. Other substantive editors
still keep drafts only in React state, while remaining direct mutation handlers
can apply navigation, session-expiry events or callbacks after their account/
route owner disappears. Release creation already has a durable server UUID
receipt, but the UI loses that UUID on reload. Browser file commits, versioned
settings and one-time credential issuance have different contracts: a common
transport guard must not invent one universal retry policy for them.

Read root instructions, UI README, full changed owners/callers/siblings/tests,
server scoped instructions and the actual native contracts below. Match semantic
controls and existing recovery copy. No dependency/lock changes, generic offline
cache/command framework, credentials in storage, serving DDL, automatic rebasing,
fallback readers or optimistic claims without side-effect evidence.

## High-confidence findings

### [CORRECTNESS-08A] Guard late non-discussion mutations at the common lifecycle boundary

- Evidence: `packages/ui/src/features/releases/api.ts:45` dispatches401 before
  any lifetime check; list/detail deletion callbacks then refresh/navigate in
  `features/releases/index.tsx:353`, `:443`. `features/repository/page.tsx:321`
  and `:365` mutate refs/navigation after raw fetch. Settings/profile siblings
  listed below also bypass the mounted guard.
- Impact: an old request can navigate the current page or revalidate the new
  account's session after the original subtree unmounted. React ignoring an
  old component's setState does not protect global events/navigation/callbacks.
- Effort M; risk MED, because transfer budgets and204 success must be retained.
- Confidence HIGH. Fix: one mounted/account-scoped transport seam shared with
  existing `useMutation`; domain-specific recovery remains with each owner.

### [CORRECTNESS-08B] Retain release and browser editor drafts outside gated routes

- Evidence: `features/releases/form.tsx:247`, `:424` retain title/body/target
  only in useState; `:437` uses in-memory useSubmission. File editors at
  `features/repository/files/editor.tsx:140`, `:507` retain content/message only
  in memory. `features/releases/index.tsx:498` hides edit UI on access loss.
  Protection/access forms similarly hold their proposals in component state.
- Impact: reload, route loss or permission-gated remount loses authored text,
  expected revision and original operation intent. A retry can acquire a new
  release request UUID or silently use a new branch tip.
- Effort L; risk MED. Confidence HIGH. Fix: domain-owned account/UUID/revision
  checkpoints with root export/discard; exact release-create bytes persist before
  HTTP. Do not call a stale CAS write a receipt-backed retry.

### [CORRECTNESS-08C] Preserve uncertainty without inventing missing replay contracts

- Evidence: release asset helper `features/releases/api.ts:73` generates a new
  upload UUID per call; selected File objects are memory-only. Server release
  creation has permanent UUID/digest recovery in
  `crates/crab-server/src/cells/repository/releases/operations.rs:17`.
  Browser contents/uploads instead check current expected head before building
  a timestamped commit (`src/api/contents.rs:438`, `:532`, `:858`), with no
  client request UUID. General release PATCH is version-CAS, not a permanent
  command receipt (`cells/repository/releases/operations.rs:146`).
- Impact: a lost reply is not proof of rejection. Reload/new request IDs or
  refreshed versions can turn recovery into another effect or an unrecoverable
  name/version conflict. Exact file retry cannot be supplied by UI persistence
  alone under the current server contract.
- Effort L; risk HIGH. Confidence HIGH. Fix: use existing release-create receipt,
  freeze browser-file commands into canonical capsule-plan identity, bind binary
  size/SHA256 before effects, and retain truthful current-state reconciliation
  for CAS writes. Close each replay gate only after its native proof passes.

### [SECURITY-08D] Reconcile uncertain one-time issuance without persisting a secret

- Evidence: PAT/S3 UI send helpers at `features/profile/personal-access-tokens.tsx:89`
  and `s3-access-keys.tsx:69` report failure then allow another POST. Native
  `auth/account_credentials.rs:206` allocates a fresh UUID per issue; PAT/S3
  CreateRequest carries no request ID. Git-token controls have the same local
  async lifecycle in `features/profile/settings-sections.tsx:410` and
  `features/git-access/index.tsx:50`.
- Impact: an issue may commit while its response is lost, leaving a credential
  the user never received. Blind retry can create more credentials. This is not
  evidence of a cross-account plaintext leak; do not claim one.
- Effort M; risk HIGH if retry/secret handling is wrong. Confidence HIGH.
  Fix: guarded ephemeral secret display plus account-scoped non-secret uncertain
  attempt metadata, inventory/revoke reconciliation and explicit new issuance.
  Never journal/replay plaintext or add a secret retrieval endpoint here.

## Evidence map and contracts

Paths beginning `features/`, `components/`, `lib/`, `app/` below are under
`packages/ui/src/`; native paths begin `crates/crab-server/src/`.

| Surface / entry | Owner, caller and callee | Sibling / proof / current limit |
| --- | --- | --- |
| Release create/edit | `Releases`→`NewRelease`/`EditReleaseForm`→raw POST/`mutateRelease`→native `api/releases/mod.rs::{create,edit}` | `useSubmission` is only a ref; native CreateRelease UUID+payload digest deduplicates. PATCH rejects stale version except matching pending publication. `tests/browser/releases.e2e.ts`; native `api/releases/tests.rs` proves tags/assets/replay. |
| Release binary assets | `ReleaseAssetsEditor`→`uploadReleaseAsset`/`removeReleaseAsset`→native reserve/stage/attach/delete | Reserve deduplicates request UUID, expected version/name/type/uploader; attach additionally verifies size/digest. A completed reservation can return before consuming a retried body. File bytes are not in browser persistent state. |
| File create/edit/delete/upload | `RepositoryPage`→file editors/`useCommitTarget`→`changeContent` or uploads POST→native `api/contents.rs`→canonical `receive::publish_objects` | Expected head/blob/new branch are safety predicates; server rebuilds commit with current seconds. Lower publication journal exists but API performs stale-head preflight before replay. `tests/browser/repository.e2e.ts:3420` preserves same-mount conflict text only. |
| Branch create/delete | `RepositoryPage`→refs picker/list→native `api/branches/mod.rs`→`receive::{create_branch,delete_branch}` | Plain ref operations use fixed OID predicates. PR retarget deletion has its own request UUID and signed proof; do not treat it as a plain ref or invent token persistence rules. |
| Default/protection/archive | `features/settings/{general,protections,archive}.tsx`→native settings/lifecycle owners | Expected branch/head/OID or version. `repository/settings.rs:742` checks current version; no general permanent receipt inference. |
| Member/team access | `features/settings/members.tsx::{load,save}` and `team-access.tsx::save`→native `api/members`/`team_access`→catalog | Current account/UUID/revision authority must remain. Native team access checks revision before catalog mutation; managed-source authority belongs003, security event ownership004. Load is GET, not a mutation. |
| Organization avatar | `ProfileAvatarPicker::saveAvatar` custom callback→`organizations/settings.tsx::saveOrganizationAvatar`→versioned organization PATCH | Normal profile save already uses useMutation. Custom callback later invokes onSaved and closes dialog; both layers need current-owner proof. |
| PAT/S3/Git credentials | Profile panels and `GitAccess`→POST/DELETE→existing credential authorities | PAT secret stored as digest; S3 secret derived from key material; listing omits secrets. Fresh issue is not idempotent.004 owns security events/revocation authority;008 only UI transport/uncertainty. |
| Discussion attachment | `Editor`→`useEditorAttachments`→stable UUID raw upload→native attachment Reserve/Ready | Existing unmount abort, same-mount UUID retry, placeholder and transactional pending checks work. Check abort/current ownership BEFORE401 dispatch as well as before draft edit. Reload loses File queue; existing test reloads after completed submission, not pending transfer. |

Actual source anchors:

```ts
// features/releases/form.tsx, current NewRelease POST
body: JSON.stringify({ request_id: submission(input), ...input }),
```

```ts
// features/releases/api.ts, current binary upload identity
const params = new URLSearchParams({
  request_id: crypto.randomUUID(),
  name: file.name,
  version: String(release.version),
});
```

`components/discussion/mutations.tsx::useMutation` already checks a mounted ref
before/after HTTP and parsing, and accepts exact prepared bytes plus checkpoint
save/current guards. `app/index.tsx` derives account from issuer/subject (or
local mode), installs `RequestIdentity`, and keys the app shell by account.
Extend that ownership, not a second mutation system. Existing hook error copy
suggests retrying an exact submission; that is inappropriate for a one-time
credential issue with no receipt and must not be imposed by a shared transport.

`lib/submission-journal.ts` owns Team/Project exact intent persistence and007
extends command recovery. It requires request_id and currently has a bounded
kind union; read007's final implementation before a release kind is added.
`components/discussion/create/storage.ts` is discussion-specific (templates,
metadata/forks), not a generic release/file draft schema. Do not coerce new
domains into its fields. Use small domain parsers/records; reuse genuine existing
checkpoint mechanics without a catchall workflow/schema.

Native details that constrain recovery:

- Release create validates current write access/tag target, then permanent
  CreateRelease UUID/digest; completed/pending publication returns same release.
  A changed current tag/access can deny replay before the receipt—denial is
  not proof the earlier operation was unapplied.
- Release update preserves exact pending publication recovery, but an ordinary
  completed update increments version; old version then conflicts. Delete has
  its own tombstone/version semantics. Keep current-state comparison separate
  from asserting a particular request committed.
- Release asset reservation digest does not bind file bytes; attach does. After
  attached, reserve can return the existing result before reading retry bytes.
  A newly selected same-name/type/size file is not proof of identical content.
- Contents/uploads accept no request UUID (`deny_unknown_fields`) and use current
  head validation plus server timestamped commit. Do not add a client-only UUID,
  recompute expected_head after reload, or retry until conflict disappears.
- PAT/S3 CreateRequest has name/scope/lifetime but no receipt ID. The issuer
  allocates a fresh UUID and stores a new authority. Inventory returns public
  IDs/metadata only; existing revoke by ID is the recovery action. Git controls
  can revoke tokens from the current sign-in; do not promise individual Git
  token inventory if its current API does not expose one.
- Attachment native upload stages bytes, reserves exact UUID/name/owner/digest,
  and verifies current authority before publication. Existing25MiB/20file UI
  bounds and125s client timeout differ from release assets' native5minute
  transfer budget and512MiB maximum; do not apply JSON35s timeout to all bytes.

## Refined native contract decisions

These decisions close the earlier design-only gaps without a second publication
journal or new public recovery endpoint. Review their concrete types/record shapes
with the reviewer before implementing the serialized slice; user authorization
already includes the necessary server and UI work. Review is not permission to
retain an unsafe fallback or leave an independently implementable slice undone.

### Tagged boundary and rollout

Read these exact historical paths before changing compatibility:

```sh
git show v2.0.0-alpha.1:crates/crab-server/src/api/contents.rs
git show v2.0.0-alpha.1:crates/crab-server/src/api/releases/mod.rs
git show v2.0.0-alpha.1:crates/crab-server/src/cells/repository/releases/assets.rs
git show v2.0.0-alpha.1:crates/crab-server/src/cells/schema.sql
```

The tag ships strict contents/uploads inputs without a request ID, and strict
release asset query inputs `{request_id,name,version}`. Its release reservation
table/digest has no content size/hash; attached assets themselves have canonical
size/SHA256. Discussion attachments are absent from that tag. Thus required new
wire fields are an intentional coordinated server/UI upgrade, not an invented
claim that no old contract existed. Stop old writers, back up full root/external
keys and prepare existing repositories explicitly before serving new uploads.
Document old-tab refresh/actionable refusal; never accept missing IDs/digests
through a second unchecked path. Old image rollback requires its matching old
root/keys. No runtime fallback reads or serving DDL. The permanent file-command
guarantee begins with the new UUID protocol; do not manufacture historical file
receipts for earlier tagged requests that had no such identity.

### File commands: small native reservation, canonical publication proof

Current owner/callee proof:

- `git/receive/mod.rs:216` routes generic browser objects as NativePush, whose
  `Publication::plan_id()` is None. Add a file-command publication variant and
  a narrow browser-file entry, preserving generic/LFS/S3/native Git callers.
- `git/receive/fork_sync.rs:59` already checks canonical committed-plan evidence
  before tip predicates after current access checks. Use that ordering principle.
- `git/receive/publish.rs:1473` resolves exact ref edits from a historical capsule
  plan; it does not infer success from the current ref value.
- `crates/crab-remote/src/publication.rs:564` takes a plan-operation lease and
  checks an unattempted plan before existing ref/GC lease publication.
- `crates/crab-write/src/capsule_protocol.rs:535` uses the single-ref fast path
  only WITHOUT plan_id. With a plan, it writes an immutable pre-commit intent,
  commits through the canonical transaction marker, then publishes its receipt.
- `crates/crab-metadata/src/capsule_protocol/plan.rs:196` repairs a missing terminal
  receipt from the original immutable committed marker/coordinator. That is the
  commitment proof even when the branch later advances, rewrites or disappears.
- `crab/src/cmd/gc/mod.rs:3360` enumerates capsule/checkpoint/catalog/layer/history/
  derived-index candidates, not `v2/plans`/committed transaction control paths.
  Add a receipt-survives-compaction/repository-GC regression; do not introduce
  expiration/pruning of these historical identity records.

Proposed bounded record: one native Repository-owned file-command reservation
under a new domain prefix, keyed by the client request UUID. Bind qualified
actor, repository UUID, normalized full-input digest, command kind, captured
ownership/placement identity, first server timestamp and frozen Git author
presentation. After building, atomically freeze intended destination ref,
expected old/new OIDs and stable plan ID. A matching retry returns the same
frozen record; different actor/input/target under the same UUID conflicts. New
transport MutationIdentity values may be used to read/update it; application
request identity, not the SDK's24hour retry window, is permanent.

Keep this record small. `cells/application.rs` limits documents to128KiB and
requests to4MiB. Hash content in the HTTP owner and pass only digest/compact
metadata to the native command. Do not put900KiB text or4MiB uploads/base64
in a Cell document/envelope. Native metadata is an immutable request/build
binding; ONLY canonical capsule receipt proves Git publication. Do not invent
another applied flag/ledger that can disagree with that receipt. Result paths
can be reconstructed from the matching validated original input; no need to
store100 full path strings in a128KiB reservation.

All four browser operations require one client request UUID and use this owner:
create, update, delete and multi-file upload. Validate syntax/limits and current
account/repo UUID/write access first; obtain/freeze the original record; if an
intended ref update exists, resolve its canonical receipt BEFORE current-head,
path-existence/new-branch or timestamp/author rebuilding. If committed, return
the ORIGINAL commit/ref/result even when current HEAD is different. Preserve
current authorization denial without falsely marking an old command rejected.

If uncommitted, validate original head/blob/new-branch/placement predicates and
build from the original parent using frozen timestamp/author. All concurrent
same-UUID builds must derive the same commit. Freeze that OID before publication,
pass stable plan ID through the file variant and existing plan/ref/GC/permission
leases, and recheck current target authority at the publication boundary. A
display-name change does not change the original commit; another issuer/subject
cannot recover it. Repository rename may resolve the same UUID, never another.
Do not apply native Git's 'new repeat after tip returned' rule to a permanent
browser command: an explicit later effect requires a NEW UUID.

Known canonical limit: `with_capsule_plan` refuses an already-attempted intent
without commitment. `resolve_capsule_plan_receipt(None)` is not proof it never
committed; absent/unreadable markers remain uncertain. Preserve that exact
command and surface actionable uncertainty rather than delete intent, switch
plan ID or auto replay. Existing coordinated repair can publish a repair receipt
only with its real committed repair activation; do not call it a generic blind
retry. This does not block the required committed-lost-reply recovery. If the
implementation promises forward recovery of uncommitted attempted plans too,
prove it in the canonical owner under its operation/ref leases before claiming
that additional gate. Do not duplicate coordinator recovery in the HTTP layer.

### Binary bytes: declared digest, staged verification, stable native identity

Use the existing POSTs. Add required declared byte size and lowercase full-file
SHA256 to release asset query/reservation and discussion attachment query. Keep
original UUID/name/content-type/version/owner binding. For multi-file contents
uploads, include per-file size/SHA256/path in the validated manifest and require
the decoded base64 bytes to match it. Size/hash fields are data identity, never
authorization; current access and ownership checks remain mandatory.

Release Reserve must bind size/hash in a versioned reservation digest BEFORE
any canonical object write/attach. Reuse its existing32byte `payload_digest` SQL
column; new size/hash columns or a new submission table are unnecessary. Server
`api/asset_transfer.rs::stage` already computes actual SHA256, BLAKE3 and size.
Compare actual body against declaration before object-store put/attach; a changed
body cannot win a pending UUID. A completed matching receipt may return its
original result without consuming replay bytes only if declared identity matches;
that is receipt recovery, not accepting a replacement body. Attach rechecks the
same reservation and staged bytes. Identical concurrent retries produce one
version increment/asset/event.

Discussion attachment Reserve already binds owner/name/actual digest/size before
put and returns exact Pending/Ready/Unavailable/Conflict. Preserve its24hour
draft lifetime, transfer window, expiry tombstone and native publication checks.
Required declared size/hash plus staged comparison makes the browser's saved
identity verifiable without a new status endpoint. A matching reselected file
can manually POST the same UUID; expired/collected records never resurrect.
After exact Ready response, replace only the original matching local pending
placeholder; do not rewrite edited/replaced text or another account's draft.

Explicit release preparation: add a small native readiness/preparation marker
and bounded ordered cursor in the existing release owner/private preparation
composition. New repositories initialize Ready. Existing writes stay closed
until preparation completes; reads/downloads retain their existing authority.
For old attached reservations, validate/join their canonical asset metadata
and recompute the v2 reservation digest using original expected version/name/
type/uploader plus stored size/SHA256. For old UNATTACHED rows there is no hash
to recover: atomically seal the old UUID in a domain tombstone and retire its
unpublished name claim. Do not fabricate a content hash or historical upload
event. Old writers/workers must already be verified drained/stopped; candidate
handlers reject old wire/native inputs lacking their required content binding.
Cursor/progress updates and each bounded frame are native transactions. No
old decoder/default hash at serve time and no mixed-writer claim.

The readiness marker/v2 digest is NOT an arbitrary old-binary fence: old code
does not check that marker and can attempt fresh v1 reservations if allowed to
run/own the Cell. Assert old-browser rejection by the candidate separately from
old-process quiescence. Any claim that an old binary cannot return needs actual
credential/placement/startup-epoch fencing supplied and proven by005. Do not add
speculative SQL triggers, silently rotate the shared preview's credentials or
mislabel this preparation as that stronger fencing guarantee.

Keep native tombstones when a v2 asset is removed: atomically retain UUID plus
immutable request digest and terminal removed state before dropping the active
asset/submission/name claim. An old exact retry returns truthful removed/gone
history or denial, never recreates it; a new UUID can intentionally reuse the
filename. Current DeleteReleaseAsset deletes both rows, so this must change in
the same owner. Tagged deleted submissions already erased from storage cannot
be reconstructed; document that the permanent v2 guarantee begins at the
prepared cutover, with no fabricated earlier history.

Client computes original size/SHA256 BEFORE checkpoint and HTTP, then stores
only account/repo UUID, original route/operation metadata, UUID/version, ordered
file manifest and digest. Raw files/File handles, base64/huge bodies, credentials,
CSRF or grant URLs are not persisted. On reload, require reselection and verify
the original name/path/type, size and SHA256 before enabling manual retry; an
equal-size different file sends ZERO HTTP. Preserve original content-type and
wire/manifest ordering rather than normalizing a retry differently.

No new hashing dependency/custom cryptography is required: native WebCrypto
SHA256 can hash the existing bounded files, serialized one at a time off the
main UI thread. It is NOT streaming; `digest` copies a BufferSource. At the
current512MiB release limit it can need multiple large buffers. Qualify actual
peak memory/error/cancellation behavior; release buffers promptly, never hash
many selected assets in parallel, and fail visibly before HTTP if the client
cannot hash or lacks secure-context SubtleCrypto. Follow existing bundled-worker
construction in `features/repository/files/previews/data/sqlite.ts` or
`features/repository/files/symbols/index.ts`; verify production asset/CSP behavior,
do not relax CSP or load a remote hashing script. Do not silently reduce upload
limits or claim constant memory.
If measured memory is unacceptable, bring a narrowly reviewed bounded SHA256
implementation choice to the reviewer; do not add dependencies or invent a new
chunk/Merkle digest to avoid the existing full-file SHA256 contract.
[WebCrypto digest contract](https://www.w3.org/TR/2017/REC-WebCryptoAPI-20170126/#SubtleCrypto-method-digest).

### Reload/server restart versus browser close

Retain the existing tab-scoped promise, stated in `packages/ui/README.md:45`
and `:70`. Session storage is tied to that window's origin/session; browser
session restoration may preserve it, but a fresh tab/profile or closing and
reopening the application is not guaranteed to recover local command IDs or
unsubmitted drafts. Durable server receipts survive server restart; they do
not magically rediscover a discarded local UUID. Require file reselection even
when a browser restores the journal. Do not silently switch to localStorage,
IndexedDB or a server draft store and claim browser-close durability. A product
decision to add that longer lifetime is separate from implementing this plan.
Test same-tab reload/server restart, restored-session behavior separately, and
a fresh page/session with no inherited journal. Explain the boundary and allow
non-secret export before closing. [Storage contract](https://html.spec.whatwg.org/multipage/webstorage.html#the-sessionstorage-attribute).

## In scope / out of scope

Only changed owners and their adjacent tests/docs:

- `packages/ui/src/components/discussion/mutations.tsx`, narrowly required
  transport/lifetime owner beside it, and `editor-attachments.tsx`.
- `packages/ui/src/features/releases/{api.ts,form.tsx,index.tsx}` plus a small
  release-specific draft/recovery owner; `generate-notes.tsx` only to preserve
  captured target integration (its read path is not a finding).
- `packages/ui/src/features/repository/files/{editor.tsx,commit.tsx}` plus small
  file-editor draft/recovery owner; `repository/page.tsx` and affected ref callbacks.
- `packages/ui/src/features/settings/{general,members,team-access,protections,archive}.tsx`
  and necessary local settings draft/recovery owner.
- `packages/ui/src/features/organizations/settings.tsx`, directly needed custom
  avatar callback handling; `features/profile/{personal-access-tokens,s3-access-keys,settings-sections}.tsx`
  and `features/git-access/index.tsx` for credential lifecycle only.
- `packages/ui/src/app/index.tsx`, existing journal only for immediately used
  exact release/file command support, a narrowly used file-digest worker/helper,
  UI README and targeted browser/unit tests.
- `crates/crab-server/src/api/contents.rs` (or coherent split into its own module),
  `src/cells/repository/files/` native command binding, Repository module/dispatch
  registration and directly needed initialization/preparation composition;
  `src/git/receive/{mod.rs,publish.rs}` for one file-command publication variant
  and canonical historical receipt recovery. Keep lower shared mechanics intact.
- `crates/crab-server/src/api/{releases,discussion_attachments}`, the existing
  `asset_transfer.rs` owner only for exact size/hash verification, native release
  reservation/validation/assets/preparation and attachment owner, matching tests.
  Use existing SQL payload_digest/documents, not an unnecessary schema/table.
- Existing private management lifecycle/CLI preparation owners and tests for
  bounded release-reservation cutover; server CELLAR/REFERENCE/operations docs.
- Shared capsule metadata/write/remote/GC owners are read/proof dependencies,
  not default edit scope. A missing canonical primitive needs precise reviewer
  review before a narrowly necessary extension; no HTTP-side second journal.
  Credential production authority remains004; only its contract tests if needed.

Do not edit003/004/007 authority work, generated contracts manually, unrelated
profile/preferences/settings, libraries/lockfiles, expected-failure inventories,
legacy readers or infrastructure. No universal offline storage, binary cache,
new secret retrieval API, auto retry/rebase or production debug surface.

## Ordered implementation and red/green gates

### 1. Add lifecycle regressions before changing the common seam

In existing release/repository/organization/credential browser tests, delay a
mutation after a simulated real side effect; navigate away or switch the mocked
session to a different issuer/subject and revalidate it. Then resolve headers,
body or401. Assert no old global navigation, session-expiry event, profile callback,
draft mutation or credential display. Test both before headers and during body
parsing; suppressing only the final setState is insufficient.

Test release DELETE204 and binary transfers explicitly. Retain useful domain
errors/status/code, expected UUID headers, CSRF and pending/busy serialization.
Use one real side effect in the mock, not a mocked successful UI callback alone.
Add an attachment delayed401 after unmount/abort regression without deleting its
existing stable UUID/placeholder/same-mount retry test.

Verify: the selected new regressions fail against unchanged owners for the
claimed stale effect, while existing happy path tests remain unchanged. Document
exact failing assertions; do not add broad snapshot/expected-failure allowances.

### 2. Consolidate mounted/account-scoped mutation effects

Keep one transport lifecycle owner shared with existing useMutation: capture
current account/target scope at request start; check active owner before sending,
before401/global events, after awaited parsing and before resolving usable
results/callbacks. Account changes inside a surviving provider must also invalidate
old work. For callbacks on a surviving RepositoryPage, bind the captured repo/
operation/route scope rather than allowing old success to hijack a newly selected
page. Preserve independent background completion semantics where appropriate.

JSON normalization/prepared checkpoint behavior remains in the existing JSON
mutation path. Raw File/body and204 callers delegate to the same small lifecycle
boundary with explicit typed success vs stale/failure; do not change existing
callers' success contract incidentally. A void204 success cannot be represented
as the same undefined used for failed/stale requests. Domain owners keep their
actual transfer timeout/controller and uncertain-result policy. Do not expose
an unrestricted fetch framework, duplicate401 parser or global pending manager.

Move scoped direct mutation callers onto that path; remove superseded wrappers.
For members GET, use existing UUID/account-bound read request/cancellation
instead of calling it a mutation. Do not change preview/download/generate-notes
GETs merely because they use fetch. The attachment hook already owns abort;
put its abort/current check before401 and preserve upload ID/budget semantics.
Guard custom avatar success at both callback owner and picker boundary.

Credential issuance must not inherit generic 'retry exact submission' copy:
return typed uncertainty to its domain and reconcile inventory instead. Secret
responses remain ephemeral and are usable only under the issuing active owner.

Verify: step1 regressions and relevant existing browser tests pass. Common
mutation tests cover204, raw body, JSON prepared bytes, account change, unmount,
delayed body/401 and error preservation. Inventory remaining direct fetch calls
with reasons (read, owned transfer, or still-open gap), not a zero-fetch target.

### 3. Persist substantive domain drafts and expose root recovery

Release draft: account/repository UUID, new-vs-edit, stable release number if
editing, original version, tag/selected ref plus captured target OID, title,
body, draft/prerelease choice. File editor draft: account/repo UUID, action,
branch, original expected_head/blob, exact path_hex/directory, name/content,
commit message and direct-vs-new-branch choice. Never silently substitute a new
HEAD/blob/ref when restoring. Keep text and baseline visible when current state
changes; explicit compare/continue creates a new reviewed intent.

Preserve protection rules and member/team-access proposals with their original
version/revision and organization/repository UUIDs. These are local proposals,
never current grants or authority. Do not auto apply them after offboarding,
access loss, managed sync, repository replacement or organization transfer.
Tiny confirmation dialogs/default selections need no new draft subsystem; their
unknown command still requires truthful status/reconciliation in step5.

Use bounded domain records, validators and exact raw checkpoint comparison;
no second generic command framework. Save changes as authored; before a network
effect require the exact checkpoint to succeed. Quota/storage failure means no
new write and copyable current text. Do not truncate content or report saved.
Cleanup/discard checks exact captured raw bytes so a newer edit survives late
completion. Invalid/future records retain raw export and do not hide valid siblings.

Add account-scoped root recovery views outside repository/organization Results
beside the established recovery panels. A denied/missing/renamed route must not
hide export/discard. Link to an editor only when stable target identity matches;
same-name replacement must never adopt an old draft. Other accounts see none.
No credentials, CSRF, cookies, signed authority tokens, binary File objects or
full backend responses in drafts. Explain sessionStorage/tab lifetime and local
copy/privacy behavior in README. Do not promise tab-close durability.

Verify red/green: draft reload, access/read denial, archive, latest-version change,
same-name new UUID, account switch, malformed sibling, unavailable/quota storage,
newer checkpoint vs stale clear. Export retains exact text/baseline. Browser
create/edit/file tests must still exercise protected branch→new branch→PR intent.

### 4. Complete exact release creation using its existing native receipt

Before first HTTP, freeze account/repo UUID, route, exact normalized JSON bytes,
request UUID, target OID/tag and all chosen fields in the existing command-journal
mechanics with a release-specific parser. Do not reuse useSubmission ref alone.
Changing visible text/branch after an uncertain result must not alter that saved
command or allocate another UUID. Keep it separately recoverable before new work.

Manual retry sends identical saved bytes and repository UUID. A timeout, reload,
401/403/404/409, tag move or access change does not prove prior rejection and
does not authorize dropping identity. Current server permission/tag predicates
still apply. Only exact acknowledged result, explicit domain-proven rejection,
or explicit user discard can release/replace the checkpoint. Do not broaden
X-Crab-Write-Outcome semantics from a different endpoint. A cleanup failure
retains a copyable acknowledged result, not a false failure/new request.

Verify: one server/mock effect then lost reply; reload, branch tip move and
manual retry preserve exact bytes/UUID and recover one release/tag. Record both
draft and published paths, storage-before-effect failure (zeroPOST), denied
replay retaining export, and late completion not clearing a newer draft. Native
`api::releases::tests::browser_release_publishes_and_recovers_native_git_tags`
is the current real-contract sibling test; add focused regressions only where
the changed assumption needs new proof.

### 5. Implement the native file and binary contracts; retain CAS reconciliation

For release PATCH/DELETE, settings/member/team/archive/default-branch and plain
ref operations, checkpoint original non-secret target/predicate/proposal before
HTTP. On missing reply, preserve that intent. Re-read current state under current
account/UUID and show a comparison: matching current data is evidence about now,
not proof that this particular request committed. Conflicting current version
is not proof the old request was rejected. Do not replace expected version with
latest and resubmit automatically. Explicit new confirmation must be a new intent,
and only after explaining the unresolved prior result. Preserve security-sensitive
grant/protection review and authoritative server access checks.

First send the concrete wire/record/preparation shapes described in Refined
native contract decisions to the reviewer. This is a normal implementation
checkpoint under existing authorization; do not end work asking the user whether
necessary server changes are allowed. Then implement these bounded slices:

1. Native file command owner and registration. Add request UUID to the existing
   contents/uploads inputs and strict validation. Normalize/hash full input in
   the HTTP owner; reserve only compact digest/frozen actor/time/target state in
   the native Repository. Update all current callers, not an optional-ID alias.
   Do not route large bytes through native Cell envelopes/documents.
2. Stable build/publication. Use the reservation's author/timestamp, atomically
   freeze intended ref/OID, add one Publication file variant and pass plan_id
   through existing generated-object publication. Factor duplicated create/
   update/delete/upload orchestration into one command path while keeping their
   existing path/blob/protection semantics. Current authorization precedes
   historical receipt resolution; receipt resolution precedes current-tip/new-
   branch checks on replay. Failed/absent proof is not an applied flag. Preserve
   uncommitted attempted plans as uncertain; never clear their canonical intent.
   Carry plan001's final ordinary-file/pointer intent through the new publication
   variant; do not reintroduce content-shape guessing or alter sibling Git/LFS/S3
   publishers that retain their existing canonical entry points.
3. File UI command journal. Text operations checkpoint original request UUID,
   repo/actor scope, expected head/blob/branch/path/message and exact text before
   HTTP. UploadFiles checkpoints ordered original path/name/size/SHA256 manifest,
   operation metadata and a digest of deterministic wire bytes, not File/base64
   payloads. After reload require original files and reconstruct identical
   validated request bytes; a mismatch sends nothing. A new source tip does not
   alter a retry. A known committed receipt returns original commit/ref even
   after current HEAD advances; display current state separately.
4. Binary wire and server binding. Add required size/SHA256 to existing release
   asset and attachment POSTs, propagate through native reservation validation/
   digest and compare staged actual bytes before canonical object put/attach.
   Use existing transfer owners and budgets. Update upload tests/clients/tooling;
   missing fields fail actionably after coordinated UI upgrade, not via fallback.
   Content identity is never an authorization grant.
5. Release reservation cutover and deletion coupling. Implement bounded explicit
   readiness/preparation in the existing private lifecycle/CLI owner, no public
   recovery endpoint. Validate/backfill attached legacy hashes, seal unbound
   pending IDs and release only their unpublished name claims transactionally.
   Preserve removed v2 UUID/digest history in native tombstones when DeleteAsset
   retires the active row/name. Exact old retry cannot recreate a deleted asset;
   explicit new UUID can reuse the name. No fabricated history for already
   deleted tagged requests and no mixed old/new writer qualification.
6. Binary UI recovery. Hash original file before checkpoint/HTTP, one at a time;
   retain stable UUID/size/hash/name/type/version and account/repo binding.
   Same-mount or reload retry uses that exact record. Reselection with equal name/
   size but different bytes is rejected locally. For attachments reconstruct the
   pending queue from its domain record, retaining the exact placeholder and
   replacing it only on matching authorized Ready response. Expired/removed
   records show truthful terminal state; no automatic new UUID or resurrection.
7. Hash/lifetime proof. Use supported native WebCrypto in a narrowly owned worker,
   no handwritten cryptographic implementation/dependency. Check max-size memory,
   hashing failure/cancellation and account/route changes before HTTP. Explain
   sessionStorage lifetime; a fresh browser tab/session does not inherit recovery
   and is not promised to. Do not add persistent binary/draft storage silently.

Required red/green regressions, native plus browser:

- For each file command: same UUID/body concurrently twice; changed body/actor/
  repository under that UUID; initial committed reply lost, server restart,
  branch advanced/rewritten/deleted, manual retry returns SAME original OID and
  no second ref edit/webhook/issue closure. Frozen first author/time survive
  clock/profile change. New explicit UUID can create an intentional later effect.
- Same client command UUID still resolves after the transport's24hour retry
  window using fresh native transport identities; permanent app metadata/capsule
  proof is retained, never replaced by expired transport deduplication alone.
- Marker commit with missing terminal receipt is repaired using canonical proof;
  receipt survives compaction and repository-scoped GC. No-marker/unreadable/
  uncommitted attempted plan stays uncertain and never uses a fresh plan ID.
  Authority loss, archive or target replacement cannot publish through replay.
- Native command stays below document/envelope limits even at current content/
  upload limits; changed manifests/decoded bytes fail without object/ref effects.
  Upload reload reconstructs identical wire digest only after exact reselection.
  Literal pointer-shaped ordinary text remains byte-identical under001's rules.
- Release attachment before first put: declared-size/hash mismatch writes no
  canonical object/asset; pending same UUID with changed declared bytes conflicts;
  concurrent identical retry attaches once. Completed retry with a later release
  version returns prior asset proof; removed UUID returns historical removed
  outcome and cannot recreate. Same-name replacement with new UUID remains valid.
- Explicit preparation: interruption/resume, old attached backfill preserves
  content and receipt identity, unbound legacy pending is sealed, no premature
  readiness/serving conversion, no historical events fabricated. Candidate rejects
  old browser protocol without effects; verified old writers are stopped during
  cutover. Separately proven old-binary fencing is required before claiming it;
  marker presence or a successful same-version fixture is not such proof.
- Binary browser: equal-size wrong file/name/type/path rejected before HTTP;
  correct reselect then lost-reply/reload/server-restart/manual retry creates one
  asset/attachment/file commit. Original UUID/metadata retained on403/404/unknown.
  Quota/hash/worker failure means zeroPOST and exportable metadata/current text.
  No raw binary, credentials or grant URLs in storage/export.
- Attachment expiration/collection does not resurrect; pending text is never
  silently removed or submitted as already ready. Session-restored reload is
  distinguished from fresh tab/browser context with no journal.

Verify each independent slice with its exact new regression names and affected
siblings before proceeding. A real-effect missing-reply test must count actual
native publication/asset/event effects, not merely request count or current
content equality. Close exact-file/binary gates only after these proofs; retain
honest partial status if actual contract/resource failure remains.

### 6. Make one-time credential recovery safe and explicit

PAT/S3/Git issuance/revoke use guarded transport. Persist only account-bound
non-secret attempt metadata sufficient for a truthful unknown outcome (family,
requested public scope/name/expiry/target where appropriate and captured public
inventory identity/time). Never response secrets, CSRF, storage digests, salts,
bearer values or raw request/response objects. Do not add backend secret recovery.

If issue response is lost, do not automatically repeat POST or tell the user
the credential was not created. Refresh current authorized inventory; display
possible new public records and let the user explicitly inspect/revoke them
before another issuance. Concurrent identical names/multiple devices prevent
definitive correlation; do not auto revoke based on name/time or claim exact
association without a contract. Git's existing revoke-this-sign-in action is
the available recovery boundary where individual inventory is absent. Preserve
its exact semantics; no new revoke-all-account action.

An acknowledged secret is displayed only while its issuing account/component
remains current, in memory, and cleared on identity/target change as appropriate.
Unknown revoke rechecks inventory/current authority and permits an explicit
safe revoke of the captured stable public ID; it never creates a replacement.
004 owns durable security event/revocation contracts; do not duplicate its audit
or change authority here. A more exact issuance correlation would require a
separate reviewed protocol, not plaintext client replay.

Verify: one committed issuance followed by lost response/reload produces no
second POST, no secret in any storage/export, truthful inventory review and
explicit revocation. Delayed response/401 after account change does not render
the old secret or mutate current session/UI. Existing successful reveal/copy/
revoke flows and credential scopes remain intact. Concurrent same-name records
are not guessed or auto revoked.

## Commands and tests

Do not run broad suites concurrently with another executor/build. Use the final
reconciled owners and actual new test names; a zero-test filter is not proof.
Examples below are existing commands, not claims that they were run in recon:

```sh
npm run test --prefix packages/ui
npm run typecheck --prefix packages/ui
npm run contracts:check --prefix packages/ui
npm run test:browser --prefix packages/ui -- \
  tests/browser/releases.e2e.ts tests/browser/repository.e2e.ts \
  tests/browser/organizations.e2e.ts tests/browser/user-settings.e2e.ts \
  tests/browser/personal-access-tokens.e2e.ts tests/browser/s3-access-keys.e2e.ts \
  tests/browser/discussion-attachments.e2e.ts --workers=1
git diff --check
git diff --numstat
```

Browser test config owns Vite5175; it does not reuse an arbitrary existing
process. Coordinate that port; never kill another owner's Vite/browser. Use
changed-file Prettier checks inside packages/ui, not a formatter over unrelated
code. Review newly added tests for duplicate implementation assertions.

If native contract tests/source are touched, coordinate with reviewer before
UI production build or Cargo. Freeze embedded UI inputs throughout Cargo and
use the assigned target, mounted workspace, default toolchain/--locked, no
RUSTFLAGS/dependency change. A focused existing native check is:

```sh
npm run build --prefix packages/ui
CARGO_TARGET_DIR="$CARGO_TARGET_DIR" RUST_MIN_STACK=8388608 cargo test \
  -p crab-server --locked --features provider-cdn --lib \
  api::releases::tests::browser_release_publishes_and_recovers_native_git_tags
CARGO_TARGET_DIR="$CARGO_TARGET_DIR" cargo fmt --all -- --check
```

Use additional exact approved contents/credential regressions by name, and the
appropriate clippy/build checks if production Rust changes. Do not silently let
a packaging/Make script trigger another full build. Root-approved make install
is required for an actual native installation; no manual binary copies.

## Local real-effect acceptance

Reviewer coordinates frozen source/UI/image and owned fresh RustFS/Kind fixture;
no VM changes by the advisor. Human Mac8843/login, shared RustFS and Keycloak
stay intact. Use synthetic accounts and isolated bucket/root. Mocks alone are
not Level3 proof; capture exact source/UI/runtime/provider for each accepted slice.

- Releases: create draft and publish real tag; lost-reply/manual exact create
  recovery gives one release/tag; edit notes survive reload/permission loss and
  restart. CAS update comparison never reports unproven request attribution.
- File editor: create/edit/delete/upload through real Git publication, verify
  Git refs and exact bytes, preserve expected head/blob/branch proposal on reload
  and access loss. Drop the actual committed reply, advance current HEAD, restart
  server and retry original command: canonical receipt returns the original
  commit with no extra effect. Unknown/uncommitted evidence stays exportable.
- Protection/member/team/archive/ref callbacks: actual authorized change plus
  delayed reply/route/account change cannot hijack current UI. Reconcile current
  state with the original predicates; managed-source/grant authority stays003.
- Credentials: actual issue with reply lost, no extra issue on reload, authorized
  public inventory and explicit revoke; revoked credential fails its transport
  on every tested replica. Never log secret bytes. If S3 listener/profile is
  unavailable, that runtime credential gate is unverified rather than mocked green.
- Attachments/assets: actual same-UUID retry and byte check; pending reload
  requires exact file reselection and manually recovers one effect after restart.
  Wrong bytes send nothing; native mismatches cannot publish. Verify explicit
  release preparation and deleted/expired tombstones. An unimplemented/unverified
  case remains OPEN; current-state equality cannot substitute for these proofs.

## Done criteria and explicit remaining gates

- [ ] Scoped lifecycle regressions and all affected existing checks pass;
  shared transport owns mount/account/global-event guards without domain-policy
  duplication or transfer-budget regression.
- [ ] Substantive release/file/protection/access drafts survive tab reload,
  denied routes/restarts and remain account/UUID/revision-bound/exportable;
  malformed/quota/cleanup races preserve content.
- [ ] Exact release-create command persists before effect, replays identical
  bytes manually and recovers one native release/tag.
- [ ] CAS unknown operations compare current state truthfully without implicit
  rebase, inferred receipt, authorization broadening or second effect.
- [ ] One-time credential UI never persists/replays plaintext, automatically
  reissues or guesses inventory ownership; real inventory/revoke acceptance done.
- [ ] Exact browser-file publication recovery uses frozen intended commit and
  canonical historical receipt; binary reload uses original manifest/SHA256,
  native pre-effect binding and verified reselection. Tagged cutover/deletion/
  expiry behavior passes. Any unimplemented/unverified case is explicitly OPEN;
  no enterprise UI reliability/full qualification claim while it remains open.
- [ ] Scope clean, no index/dependency/lock/generated-baseline edits; reviewer
  receives commands/results, real-effect receipts, diff-size/source-growth
  explanation and open gates. No automatic replay or secret-bearing artifacts.

## STOP conditions / audit limits

Stop the affected protocol work and report if it needs formats beyond the
bounded decisions above without reviewed native ownership/migration, secret persistence,
binary cache/dependency, lost File byte identity, signed-token persistence,
receipt pruning, grant/protection auto-rebase, new credential authority, unsafe
inventory correlation or a second publication journal. Continue independent
verified slices. Stop source editing after two reasonable failed verification
attempts and report exact evidence rather than modify expected baselines.

Known non-blocking limits must stay visible: no generic blind resumption of an
uncommitted attempted capsule plan; no historical reconstruction of tagged
already-deleted request IDs; no browser-close/fresh-session local persistence
promise. These are not reasons to leave the bounded committed-file and
digest-bound binary reload contracts as mere design stubs. Peak memory at the
existing512MiB browser asset limit is a measured qualification gate, not a
streaming/constant-memory claim.

This audit traced the named direct mutation handlers, their immediate callers,
native authority/replay owners and adjacent tests. It did not exhaustively audit
all useMutation consumers, saved-reply/profile preference drafts, every discussion
edit/review/comment, notification forms, SARIF/CI/scanner inputs, all organization
admin forms, accessibility/performance, or every external IdP/browser failure.
PR-retargeting branch deletion uses a volatile confirmation UUID plus signed
preview proof; its complete token lifetime/native replay path was not audited
here. Lifecycle guards apply, but persistent retarget-command recovery is not
certified by the plain-ref reconciliation slice and requires its own contract
review before storing that signed proof or claiming coverage.
Those areas are not certified by this plan. Read-only previews/downloads and
abort-guarded generate-notes GETs are not findings. Release asset URL concatenation
is valid because `endpoint()` already appends '?'; do not fix that non-bug.
Re-review earlier plans' final work and ask whether the proposed common boundary
is the best fix; per-handler mounted refs and a universal replay policy are not.
