# Plan 009: Concrete schema and API checkpoint

**DESIGN CHECKPOINT ACCEPTED by parent, 2026-11-30; not implemented or qualified.**
Source dispatch remains blocked on plan 001 acceptance/integration.
Companion to `009-pinned-import-recovery.md`. Source baseline is b26f
`c9601d0ed16`; Root2 API observations are from the mutable importer checkout.
No Cargo, infrastructure or human-job actions performed. Human pending v1 root
stays unupgraded. Parent owns index and exact combined-source qualification.

All proposed serialized structs reject unknown fields; versions, UUIDs, hashes,
lengths and enum combinations are validated explicitly. Names below are concrete
proposals, not claims that these new types or methods already exist.

Accepted execution conditions: use the existing owners' decoders/constructors;
complete all 64 GC slots and checked writer-history sum; typed owned/unknown
refusal; enforce GET body bounds before allocation rather than blindly reusing
an unbounded read helper. `Some(lease)` must validate the actual capability and
handle its own heartbeat-renewed identities without weakening holder/acquisition
checks. Raw stored-job-byte hash, explicit pre-pin format, single catalog CAS
and exact replay remain required. Missing root, LFS receipts and unresolved
ancestry stay unsupported. No broader human actor migration, online cancellation
or backup codec. No source/Cargo/human/infrastructure actions authorized yet.

Read-only candidate-map evidence additionally checked:
`/Volumes/Workspace/crabbuild-target/b26f-first-slice-qualification/009-original-map-candidates.json`.
Current 328 refs, current minus task branch 327 refs, and existing local-origin
tracking refs/tags 347 refs each fail the original `e5211ed681dd…` digest.
The artifact records no job writes and no local tracking-ref fetch/update.
These failed candidates do not prove that every possible original map is lost;
none authorizes resnapshot, guessed ref names or retirement eligibility.

## 1. Full snapshot body, descriptor and identity

Owned by `crates/crab-server/src/git_import/jobs.rs`, replacing the current
digest-only new-job capture; `Document.snapshot` remains the sole pin authority.
Existing account scope derives from issuer/subject with the current jobs hash;
organization scope uses its actual UUID. No identity is inferred from a handle.

```rust
#[serde(tag = "kind", rename_all = "snake_case")]
enum JobScope {
    Account { digest: String }, // existing lower-hex jobs account digest
    Organization { id: Uuid },
}

struct JobKey { scope: JobScope, id: Uuid }

struct FullSnapshot {
    format: u32,                       // exactly 2
    job: JobKey,
    request_digest: String,             // existing jobs::digest, unchanged
    default_branch: String,             // bare branch; captured once
    refs: BTreeMap<String, String>,      // full selected heads/tags -> SHA-1
    peeled: BTreeMap<String, String>,    // annotated tags -> verified target
}

struct SnapshotDescriptor {
    format: u32,                       // exactly 2
    default_branch: String,
    refs_digest: String,               // current v1 ordered-ref digest
    body_blake3: String,
    body_bytes: u64,
}

struct LegacySnapshot { default_branch: String, refs_digest: String }
```

Add `Document.capture_format`: new jobs serialize exactly 2; absence is the
explicit legacy-1 reader case. Unknown, null or inconsistent capture/snapshot
versions are unsupported without rewrite. Request digest and nonce do not
include/change this storage format. New-format snapshot=None records a real
pre-pin phase: after a crash it may perform its **first** capture, only after
proving no destination reservation, durable Git staging or publication exists
at its deterministic UUID/prefix/job staging key. Native and stock-fork paths
must both obey pin-before-those-effects. A local ephemeral source clone and an
unpinned immutable snapshot body confer no destination authority. Once pinned it never
recaptures. Legacy absence is not silently converted into that phase. This
small field prevents future pre-pin crashes from becoming irrecoverable while
keeping the legacy recovery boundary explicit.

Persisted snapshot decoder: absent format accepts **only** the exact legacy
two-field shape; format 2 accepts only `SnapshotDescriptor`; other versions,
mixed fields, explicit nulls or malformed shapes fail closed. This is one named
human-data recovery boundary, not a generic fallback reader. Retain legacy bytes
and publication identity; do not turn a legacy record into a full snapshot.

Canonical full-body bytes are `serde_json::to_vec(&FullSnapshot)` using declared
field order and sorted BTreeMaps; reject any read whose re-encoding differs.
`body_blake3 = blake3::hash(bytes)` as lower 64-character hex. Derive key only as:

```
.crab/http-server/v1/git-imports/<scope>/<jobUUID>/snapshots/<body_blake3>.json
<scope> = <existing account digest> OR organizations/<organizationUUID>
```

The authorized job document pins hash/length; hash alone is not authorization.
No public API accepts a snapshot, descriptor, storage path or ref map. Reader
derives the key from trusted current job scope/UUID and descriptor, verifies
length/hash/canonical bytes, then validates embedded job/request identity and
header/body default/ref digest equality. Validate 40-hex SHA-1 OIDs, supported
head/tag names, namespace conflicts, default branch present, at most 100,000
refs, and peeled keys belonging to captured tags. Pack graph verification still
proves actual tag peeling and complete object closure before publication.

Keep the original user request digest and request UUID unchanged. New full
snapshot publication identity derives from the body hash under a distinct
`crab Git import full snapshot publication v2` BLAKE3 context; legacy publication
digest remains the current v1 algorithm. Do not reuse old authorization receipts
for different full snapshots.

## 2. Snapshot persistence, recovery and bounds

Retain the existing 144 KiB job-document limit; bound full encoded snapshot at
32 MiB. This is supported-profile admission, not a promise every combination of
100,000 arbitrarily long valid refs fits. Exceeding either bound fails **before**
destination reservation or publication; never truncate or select fewer refs.

Proposed internal signatures retain the existing owner/method names:

```rust
impl Writer {
    async fn snapshot(&self) -> Result<Option<LoadedSnapshot>, ImportError>;
    async fn pin(&self, captured: &FullSnapshot) -> Result<(), ImportError>;
}
enum LoadedSnapshot {
    Legacy(LegacySnapshot),
    Full(FullSnapshot),
}
```

`LoadedSnapshot` is validated work input; persisted descriptor stays separate
so heartbeat/status never fetch or rewrite a 32 MiB map. Writer must retain its
trusted JobKey/request digest from Jobs creation/claim; it does not trust caller
fields to select another job's object.

Pin protocol:

1. Validate/canonicalize full body, derive descriptor/key. If a pin already
   exists, require exact same identity; never rediscover and overwrite it.
2. Write exact immutable bytes via existing
   `Store::put_if_absent_verified` (`store.rs:724`). A lost reply can be reconciled
   only by bounded exact-byte/hash readback. Unknown readback stops, no effects.
3. Pin descriptor through the existing leased job-document ETag CAS. This is
   the only authority commit. If the CAS reply is lost, reread the bounded job,
   require the same active lease UUID and exact intended pin, and retain its
   fresh ETag before continuing. Another lease/pin fails; orphan bytes confer
   no authority. No request-ID change or second journal.
4. Worker loads pinned body before discovery. Complete staged pack is rescanned
   first; missing bytes may be fetched only by exact saved OIDs under current
   source authority. Provider/current-visibility refusal preserves intent.

`jobs::digest` keeps current source/owner/name/description/visibility/properties/
fork/default-only/mirror semantics and credential omission. Tokens remain memory
only, except the separately existing sealed pull-mirror credential owner.
Legacy unpublished records do not execute current refs: status is read-only/
unsupported, not a migration inferred from today's advertisement.
Test new capture-format2 crashes before pin, after immutable body write, and
after descriptor CAS separately; each preserves request UUID and correct phase.

## 3. Catalog retirement row and single authority CAS

Owned by `catalog/import_recovery.rs` and existing catalog validation/insertion.
New `CatalogDocument.retired_imports: Vec<RetiredImport>` uses default empty and
skips empty serialization. Once nonempty, old `deny_unknown_fields` readers
refuse the catalog. All old writers still must be stopped; this is not online
cancellation or permission for mixed versions.

```rust
struct RetiredImport {
    format: u32,                      // exactly 1
    job: JobKey,
    operation: Uuid,                   // nonnil original retirement operation
    input_blake3: String,              // exact normalized CLI intent
    repository: CatalogRecord,         // original GitImportPending reservation
    job_blake3: String,                 // exact original durable job bytes
    proof: UnpublishedEvidence,
    occurred_at_ms: u64,
    initiator: RetirementInitiator,
}
struct UnpublishedEvidence {
    format: u32,                      // exactly 1
    kind: UnpublishedKind,            // only eligible first-slice proof
    root_digest: String,
    inventory_blake3: String,
    inventory_keys: u64,               // non-coordination keys in that digest
}
enum UnpublishedKind { PristineOrigin }
```

The original job, staging pack and physical namespace remain untouched. Persist
root-relative placement/key data only; no bucket endpoint or root-qualified key
inside catalog authority, preserving full-root restore portability. Provider/
runtime evidence belongs in the operator receipt outside the authority record.

CAS removes exactly the captured pending reservation and adds its tombstone in
one write, with one version increment and strict existing size validation.
Retired IDs/prefixes participate in active/deleted/retired uniqueness and the
10,000 total-record bound; 8 MiB catalog ceiling remains. Original historical
name may be reused by a new currently-authorized intent; original UUID/prefix
may never be reserved, adopted, restored, made ready or reused. Historical
namespace bindings are evidence, not grants to a replacement account.

Exact retry first finds matching operation+input digest+job/destination and
returns the stored receipt, before requiring the old active reservation. A
conflicting operation or input fails. A failed/lost `write_document` reply is
read back and matched exactly; uncertain readback remains uncertain. No job
status write is required after this CAS, so its failure cannot authorize resume.

## 4. Truthful initiator and source-event ownership

```rust
#[serde(tag = "kind", rename_all = "snake_case")]
enum RetirementInitiator { OfflineOperator }
```

Only this truthful fact is recorded now. Authority is the operator's configured
provider access plus the verified offline procedure, not a submitted human name,
OIDC account, organization-owner UUID or invented issuer/subject. Do not modify
human `MembershipActor`, call ready deletion's human audit encoder, add an audit
ledger or claim verified peer identity. Plans 003/004 later consume this same
durable source event and may deliberately unify its typed actor representation.
The tombstone already couples the event to the authority decision.

## 5. CLI inspection, exact inventory and mutation API

```rust
struct ImportRecoveryTarget {
    job: JobKey,
    repository: Uuid,
    owner: String,
    name: String,
}
struct InspectImportRecovery { target: ImportRecoveryTarget }
struct AbandonUnpublishedImport {
    target: ImportRecoveryTarget,
    request_id: Uuid,
    expected_catalog_version: u64,
    expected_job_blake3: String,
    expected_root_digest: String,
    expected_inventory_blake3: String,
    expected_writer_epoch: Option<GcWriterEpoch>,
    confirmation: String,              // exact captured owner/name
}
struct ImportRecoveryObservation {
    catalog_version: u64,
    job_blake3: String,
    root_digest: String,
    inventory_blake3: String,
    writer_epoch: Option<GcWriterEpoch>,
}
enum ImportRecoveryInspection {
    Eligible(ImportRecoveryObservation),
    Ineligible { reason: IneligibleReason },
    Unsupported { reason: UnsupportedReason },
}
enum IneligibleReason {
    NotPending, IdentityMismatch, PublicationEvidence,
    ActiveImport, OwnedCoordination,
}
enum UnsupportedReason {
    UnresolvedAncestry, MissingRoot, UnknownControl,
    InventoryLimit, StorageIdentityUnavailable, CoordinationUnsupported,
}
struct RetiredImportReceipt {
    request_id: Uuid,
    job: JobKey,
    repository: Uuid,
    retired_at_ms: u64,
}
```

CLI input is at most 16 KiB. Existing config selects storage; target inputs do
not select arbitrary URLs/prefixes or grant a human identity. Proposed narrow
CatalogStore public methods (binary/library boundary), implemented beside this
owner, expose only these CLI-used records:

```rust
async fn inspect_import_recovery(&self, input: InspectImportRecovery,
    cancel: &CancellationToken) -> Result<ImportRecoveryInspection, CatalogError>;
async fn abandon_unpublished_import(&self, input: AbandonUnpublishedImport,
    cancel: &CancellationToken) -> Result<RetiredImportReceipt, CatalogError>;
```

Commands: `repository inspect-import-recovery --input-file <reference>` and
`repository abandon-unpublished-import --input-file <reference>` under existing
`crab-server --config`. No online mutation route or backup-manifest authority.
Inspect returns observations, **not a deserializable proof capability**. Execute
repeats the inspector and creates a private in-memory eligible proof from actual
storage; caller-supplied digests only compare expected observations. Execute
cannot bypass this with an `eligible:true`/manifest/JSON snapshot. External all-
writer shutdown is a documented mandatory operating precondition, never inferred
from elapsed lease time. New server, direct/coordinated/old executables and
automation remain stopped until catalog commit and accepted-reader restart.

### Identities and bounds

- Read catalog <=8 MiB with actual ETag/version. Locate exact raw pending row
  (not ready-only `repository_by_id`). Match scope/job derivation via existing
  `Jobs::repository_id`, exact UUID, canonical `git-imports/{UUID}` relative
  prefix, creation visibility/source/fork/properties/namespace binding, name,
  placement generation/ownership epoch, and unexpired active job absence.
  Refuse renamed/transferred/adopted/deleted/ready or related lifecycle state.
- Read job <=144 KiB; preserve original raw bytes and hash, request digest,
  snapshot identity and creator disclosure. Validate owner/scope against the
  reservation; none of its saved identities provides a fresh grant.
- Root <=8 MiB via existing metadata `load_root`; exact repository identity is
  current initializer's `blake3::hash(repositoryUUID.as_bytes())` hex. Bind HEAD
  to saved default branch, and require the owner-level pristine-origin query.
- Full destination-prefix census: `Store::list_prefix_bounded` on the exact
  normalized prefix plus trailing slash, <=100,000 keys, <=16 MiB encoded
  sorted metadata (relative key, length, ETag/version). `None`/truncation is
  unsupported, never an empty list. Do not fall back to unbounded listing.
- Two complete matching censuses around reads; reread exact catalog/job/root
  bodies and identities. For controls read bounded bodies using owner limits;
  no usable provider identity, drift, missing expected row, cancellation or
  failed GET/LIST refuses proof. Before CAS repeat capture and compare the input.
  Public/content `inventory_blake3` excludes only keys positively classified
  by the coordination owner; record its separate writer epoch/capture digest.
  Inspection performs no clock sampling, lease acquisition, root initialize/
  upgrade or receipt repair. Execution's exclusive admission is a separate
  canonical coordination operation described below, not a root mutation.

### Exact key families relative to the destination prefix

Use existing StoreLayout and owner key constructors/parsers; the table records
their current values, not permission to duplicate schemas in the server.

| Family | Pristine recovery rule |
| --- | --- |
| `v2/root` | Required, authenticated exact pristine v1 or v2 origin; not merely empty current refs. Missing root is unsupported in this first slice. |
| `layout` | Optional; if present, read <=existing `MAX_LAYOUT_DESCRIPTOR_BYTES` and validate through `crab_metadata::layout_descriptor::read_canonical_layout`; malformed/foreign layout unsupported. |
| `v2/refs/heads/**` | Must be completely absent across **all** epochs. Any object, even deleted/empty ref, is evidence or uncertainty, not orphan data. |
| `v2/transactions/records/**`, `v2/transactions/committed/**` | Must be absent. Preparing/aborted/malformed records still refuse this narrow pristine proof; single-ref commit needs no marker, hence refs census is also mandatory. |
| `v2/checkpoints/**`, `v2/catalogs/**`, `v2/pack-layers/**`, `v2/history/**` | Must be absent, including `history/source-heads/**`, `history/source-floor` and `history/source-roots/**`; never follow only current root pointers or current-epoch filtering. |
| `v2/plans/**` | Must be absent, including `intent.json`, `terminal.json` and recovery children. Unknown/unfinished plan is not proved unpublished. |
| `v2/browse-indexes`, `v2/browse-retention`, `v2/browse-roots/**`, `v2/readers/**` | Conservative unsupported when present; do not mistake historical/captured-read controls for harmless payload. |
| `manifest`, `manifests/**`, `refs/journal/**`, `metadata/**`, `generated-packs/**` | Legacy/derived foreign control surfaces: unsupported, not ignored simply because this import expects capsule-v1. Includes manifest history, old ref heads/transactions/active/frontiers/plans and visibility/pending/edit/shallow controls. |
| `v2/capsules/<twohex>/<hash>` | Retain only exact canonical immutable artifact keys classified by the capsule/layout owner. Their presence alone is not ref publication; do not claim their payload is valid without verification or delete them. Unknown suffix/key is unsupported. |
| `lfs/objects/<aa>/<bb>/<sha256>` | Retain only exact keys equal to `LfsObjectStore::object_path_for_prefix` for the parsed SHA-256, or the exact StoreLayout LFS classification; no token export/deletion. Existing receipt key/decoder is private, so `lfs/receipts/**` and other unfamiliar LFS controls are unsupported in this first slice rather than copied into a server parser. |
| `locks/**` | Canonical owner must distinguish released coordination history from publication controls, as detailed below. Never blanket-ignore this subtree or treat expiry as release. |
| Any other object | Unsupported; no generic orphan heuristic. Shared global Xet objects and job staging live outside this exact prefix and remain untouched; the original staging key uses destination UUID. |

Root-only absence is not the algorithm: all control families are censused,
and only explicitly classified immutable artifacts/released ledgers may coexist.
No negative claim is derived from opaque unknown object bytes.

### Smallest required owner queries

Parent approved proposing ONE pure read-only method in
`crates/crab-metadata/src/capsule_protocol/root.rs`:

```rust
#[must_use]
pub fn is_pristine_origin(&self) -> bool;
```

Check **all** actual tagged initialization fields in the owner: recognized
format 1 or 2; `ref_epoch == repository_id`; generation/depth zero; no parent
or latest transaction base; refs/peeled/compacted maps empty; no checkpoint,
history, frontier or GC fence; capabilities exactly the tagged initial empty
set. Caller separately binds actual UUID/HEAD and full control census. No public
v1 writer, reconstructed root, JSON-layout duplication or serialized change.
Unit tests change each private field, epoch/capability, ancestor/base/depth,
fence/history independently and reject; both actual origin versions accept.

This proves no *discarded ancestor* for eligible product state: the root is the
unmodified origin, not a retarget/maintenance/checkpoint/restore/format successor
(those record ancestry/epoch/history), and independent per-ref commit/control
evidence is absent. Pending imports expose only exact create-on-empty initial
refs before ready; there is no authorized delete/reset cycle inside quarantine
that can erase evidence. Out-of-protocol edits, manual restoration or provider
lifecycle removal are outside that proof and must be unsupported, not assumed
to have happened safely. Already-upgraded roots with unresolved predecessors
fail; no new backup verifier is required.

**Additional missing API requiring parent checkpoint acceptance:** GC ledgers
are not ordinary orphan files. Current GC `Control`/`Slot` decoders are private;
`GcReadBarrier::observe` deliberately ignores writer slots. Do not use it to
claim quiescence or decode a duplicate JSON schema in crab-server. Proposed one
bounded read-only observation in the existing coordination owner:

```rust
async fn inspect_domain(
    store: &Arc<dyn ObjectStore>,
    domain: &str,
    exclusive: Option<&GcFenceLease>,
) -> Result<DomainInspection, CoordinationError>;

enum DomainInspection {
    Stable {
        writer_epoch: Option<GcWriterEpoch>,
        recognized_keys: Vec<String>,    // domain-relative; caller excludes only these
        capture_blake3: String,
    },
    Owned {
        kind: CoordinationHolderKind,
        appears_expired: bool,          // diagnostic only; always blocks
    },
    Unsupported,
}
enum CoordinationHolderKind { Writer, Sweep, PushLock }
```

`None` is pure offline observation; `Some` accepts only the caller's actual
existing exclusive lease, verified internally against this store/domain and
current holder/acquisition. It does not accept an untrusted holder string or
JSON proof. The same internal read/validation path serves both phases.
Minimal output is canonical recognized key identities/digest plus absence or
released/exclusively-owned history, or bounded owned/unsupported reason; not a
new lease or permission to write. Owner validates:
`locks/internal/gc-fence/state`, all 64 exact
`state/writers/<incarnation>/<00..63>` ledgers, their schema/incarnation/epochs,
ready=true, sweep/acquisition=None (or exactly the supplied owned sweep) and
every writer=None. Even expired non-None holders refuse. Distinguish a present
holder, one appearing expired but still owned, and malformed/unknown state;
clock-based age is diagnostic only and never permission to clear a holder.
Missing initialized slots, unknown/retired incarnation, old
unsupported schema or incomplete initialization refuse, without migration.
Read control/slots <=16 KiB each; compare their identities before/after and
checked-sum existing control writer history plus all 64 slot epochs using the
same owner rule as sweep. This yields existing `GcWriterEpoch` for comparison.
Bound lock-subtree listing at 100,000 keys/16 MiB metadata, aggregate decoded
coordination bodies at 16 MiB, and every push-lock body at 16 KiB. Limits return
unsupported without truncation or cleanup. `recognized_keys` and the canonical
capture hash include complete stable key/length/ETag/version/body-hash
observations; no authority-bearing holder IDs or JSON are returned to browser.
Validate
canonical `locks/refs/<ref>/lock` and `locks/internal/<resource>/lock` released
payloads through the push-lock owner, and its exact `/clock` probe bytes; clock
presence itself is not a Git commit and inspection never writes a probe.
Unknown lock descendants refuse. Observation does no acquire/release/quarantine
clearing. Empty canonical `/clock` objects are bounded size-zero observations;
they never prove there is no holder.

### Exclusive retirement and compliant delayed-worker ordering

The initial CLI inspection remains read-only. Mutation first repeats the
released-domain/census checks, then acquires the **existing repository-domain
exclusive sweep admission** (`GcFenceLease::acquire_sweep`) with its normal
heartbeat/cancellation/release owner. Do not introduce another lock, format or
acquisition loop. It excludes existing native/stock publication's repository
writer admission; the global writer fence remains the publication owner's
responsibility and is not needed as a second destructive lease for catalog-only
retirement.

Under that actual lease, call `inspect_domain(...,Some(&lease))`, require captured
writer history matches the initial observation/input, and repeat the complete
non-coordination census, exact job/root/catalog observations and eligible
predicate. Own canonical sweep/clock changes are not publication drift; unknown
lock/control changes still fail. Another active ref lock must cause a bounded
refusal, never wait while holding the sweep for a publisher waiting on admission.
Do not compare pre-acquisition control/slot ETags byte-for-byte after acquisition.
Normalize only the lease owner's verified lifecycle changes; compare semantic
writer history plus the unchanged non-coordination inventory/root/job/catalog.
The inspector's complete raw capture still records before/after identities for
each observation, without treating its earlier digest as an immutable lease.
Do not use retirement as expired-claim recovery. Any changed writer history
during canonical admission refuses catalog retirement even if acquisition itself
performed its normal protocol handling.
If the initial domain was absent, canonical exclusive acquisition may initialize
it; accept only the owner-verified newly observed history at epoch zero with no
writer admissions. Never treat a changed incarnation of an existing observed
domain as fresh/empty. This is coordination initialization, not a publication
absence inference or a reset of existing history.

Hold exclusive admission through the authoritative catalog CAS and its exact
readback reconciliation; always drain/release afterward, including cancellation
and provider failure. This operation may write temporary **coordination** state;
the only new product authority is the catalog retirement CAS. It writes no Git
root/ref/epoch, original job or payload. Do not claim mutation is zero-PUT.

All in-scope import publication must check current job/catalog retirement
**after writer admission**, before publication effects, including outer import
work and native/stock publish seams. Extend the existing job verification owner,
not just handler/heartbeat preflight. Catalog reservation/readiness must also
reject retired IDs. A deterministic test pauses the current compliant worker
before admission: if it admits/publishes first, retirement sees evidence and
refuses; if retirement's exclusive lease wins, the worker later acquires writer
admission, observes retirement and refuses with replacement bytes unchanged.
No timing sleep is sole proof. This ordering is not a promise to cancel arbitrary
old executables or an arbitrary paused physical write already in flight;
all-serving/direct/old-writer shutdown and accepted-reader restart remain
mandatory.

This shared-owner scope is accepted as part of the design checkpoint; source
execution still waits for plan 001 acceptance/integration. If unavailable,
ledger-present cases must
return typed `coordination_state_unsupported`, including a human job with such
ledgers; do not misreport publication or eligibility. Scope would be GC/lock
inspection owner plus adjacent tests, with **no** coordination format change.

## 6. Status projection, explicit new intent and acceptance limits

Server response adds terminal `state:"abandoned"`, `resumable:false`; a minimal
typed `recovery: Option<ImportRecoveryReason>` uses exactly
`LegacySnapshotUnavailable` / `UnpublishedProofUnsupported`, serialized
snake_case; absence retains ordinary retryable failure handling. No full snapshot,
provider token or private original job bytes enter browser status. Existing
start/resume request bodies remain unchanged.

Jobs status/replay/resume/claim and all destination reserve/adopt/publish owners
consult exact catalog retirement first. After the CAS, abandoned is authoritative
even if old job bytes still say running. Its original scope/viewer/creator
disclosure rules remain; operation knowledge is no read grant. Catalog/provider
errors remain errors and never fall back to a resumable stale document.

UI retains original intent, status link and export through reload. A recognized
blocked legacy reason explains operator recovery; denial/404/unknown status is
not proof. After authoritative abandoned status, the user explicitly chooses a
fresh form and submits a fresh UUID (and token reentry if needed). Do not auto-
start or reuse original repository UUID/prefix. Existing same-name current
catalog entries cannot receive replay of original intent. Root exports are
local evidence only, not a new grant.

Smallest unsupported cases: unresolved root ancestry/upgraded predecessor,
missing/foreign root, any uncertain historical/control object, unknown key,
missing provider identity, unstable/oversized census, unreleased/unsupported
coordination, unproved all-old-writer shutdown, legacy snapshot without execution
metadata, or original fork OIDs/payloads outside current authorized visibility.
Keep evidence intact. No backup JSON oracle, guessed refs or direct state reset.

Parent accepted this six-item design checkpoint, including the coordination
query scope. After plan 001 acceptance/integration and explicit source dispatch,
execute plan 009's red→green native/UI/CLI gates
and exact-source RustFS/Kubernetes proof. Nothing here establishes current human
eligibility, runtime correctness, measured capacity or enterprise readiness.
