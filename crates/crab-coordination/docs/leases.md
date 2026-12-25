# Lease renewal and garbage collection

[Back to crab-coordination](../README.md)

```text
Writer  read open control → claim slot → recheck control
                                          ├─ unchanged → upload
                                          └─ changed   → stop
Direct  create private pin → check control → capture root → CAS ref → delete pin
Sweep   close control → drain slots and pins → revoke registered heads → validate gate
```

## Claim a slot

A successful release writes a tombstone. The process remembers up to
256 release versions, each bound to the exact store client and path.
The next claimant can consume that version once and try a single conditional
PUT. A stale version cannot replace a successor. On conflict the claimant
reads the current holder and version before deciding whether to retry.

Without a cached version, a new contender tries a conditional create.
An existing tombstone costs an additional GET and conditional PUT.
Nonblocking admission can decline a live claim using diagnostic expiry.
Reclamation still checks backend age.

## Protect writers from collection

New GC domains use schema 4. One control record closes sweep admission, and
eight durable ledgers each hold eight writer slots. A writer reads
an open control, conditionally owns a slot, then verifies unchanged control
before uploading anything.

A sweep closes control first and reads every known
slot before returning exclusive admission. A late stale contender cannot upload;
an admitted live writer or expired claim inside the 24-hour uncertainty window
blocks sweeping.

Each resumable sweep also has a distinct acquisition ID, so
concurrent contexts sharing a journal ID cannot adopt each other’s live claim.
A sweep conditionally retires expired slots after quarantine, revoking pending
old writes before destructive admission.

Validate the whole slot snapshot
before cleanup so duplicate expired holders cannot disappear as a repair.
Acquisition and renewal recheck backend expiry after conditional success; a
suspended successful PUT alone cannot establish live ownership.

Sweep phases read the eight exact ledger keys and validate all 64 slots.
Writers spread across ledgers and retry a conditional update when another
writer changes a sibling slot.

Ordinary admission, renewal and release never update the shared control or its
clock. Ledger clocks use backend-authored time. Slot admission and release
advance monotonic history; renewal does not. Released slots are tombstones and
must never be deleted or reset.

Under exclusive admission, the complete sum plus
the migrated writer-history base forms the GC journal token. Per-slot budgets
reserve release increments and prevent aggregate overflow. Writer leases cannot
return an incomplete token as domain history.

`GcFenceLease::writer_epoch()` now returns `Result<GcWriterEpoch>` and requires
sweep admission. Rust callers must handle that result; writer acquisition no
longer observes a complete domain counter. The CLI sweep owner validates and
caches the complete token before exposing it to GC journals.

Initialization publishes control as unready, creates the zero ledgers, then
conditionally marks it ready. Interrupted initialization resumes. An initialized
fence fails closed if any ledger is missing or malformed. Existing schema-3
domains retain their individual writer slot objects and history.

Ordinary admission rejects schema-1/2 stores. They require an explicit,
externally quiesced `crab migrate gc-fence`.
Migration preserves the domain incarnation when present and writer-history base,
refuses every recorded holder/quarantine even if expired, prepares zero ledgers,
then publishes schema 4 with the original control's CAS token.

Old binaries must
remain stopped; use a fresh GC plan after upgrade.

GC writer fences retain a distinct post-commit release: after authoritative
publication durably roots every uploaded object, this release can clear its own
expired holder without a clock probe. Error and cancellation paths must use
ordinary release. Lost conditional-write responses retain the selected slot and
recognize its already-installed claim without creating another holder/history.
Malformed state is never deduplicated or repaired by normal admission.

### Pin a publication decision

[Publication pins](../src/gc_fence/publication_pin.rs) survive the writer
lease. Retain every original claim while writing a global discovery pin
and then a repository pin. Each pin protects the whole domain. The first
attempt in the ordered decision identifies the pair for recovery. Every
member must share the same backend and both domains. If the first attempt
withdraws before dispatch, pin the remaining group again. Retire the pair
only after rejection or durable materialization of the whole decision.

Managed Git uploads can share non-expiring pins within one Cell owner epoch.
Create both pins before checking either gate and recording writer history.
The last borrower deletes these pins. The decision uses a separate pair
that survives an uncertain result. A warm admission and one decision cost
four pin PUTs, two gate GETs and four deletes, plus history CAS writes on
the first admission after a sweep. Keep the owner epoch check in the Cell
decision. Only an owner that has recovered pending work can reap pins from
displaced epochs.

A managed push log keeps one such pair for a whole owner session, which can
span many pushes. Its owner polls `PublicationPin::blocks_gate` and gives the
pair up once a gate is closed.

A sweep or handoff that has closed its gate waits for pins to retire. The wait
is 30 seconds, or a third of a lease shorter than 90 seconds. It lists the pins
once a second and then fails, which reopens the gate. New writers are refused
during that time.

For renewable leases, verify every distinct writer slot and its control
record after pinning.
One post-check clock sample covers the earliest expiry on the same backend.
Four attempts sharing one pair of claims require two pin PUTs, four GETs
and one PUT/HEAD clock probe. Separate claims still need separate checks.
See the [request and expiry test](../src/gc_fence/renewal_tests.rs).

## Direct Git publication

A native, single-ref fast-forward with an exact Git-only delta can use
[`DirectGitPin`](../src/gc_fence/publication_pin.rs). The writer creates
an empty, unique `git-<UUIDv7>` object under repository publication pins
before reading control. This requires consistent create, GET, LIST and
delete. If a sweep closes first, the writer sees the gate. Otherwise the
sweep sees the pin or a completed publication. A restore uses the same
gate, so the writer can rely on the ref epoch captured under its pin.

Pin deletion must leave evidence for a paused GC journal. The first direct
writer after a destructive sweep conditionally records the sweep epoch as
`direct_epoch` in control. Writers in the same open interval share that
value. A sealed plan compares it alongside the slot history and incarnation
before every delete batch. An absent value means zero. A handoff cannot
delete data and does not advance the sweep epoch.

A pin authorizes starting the ref CAS for five minutes at most. The writer
checks elapsed time including preparation. An expired preparation needs
renewable admission or must stop. An uncertain CAS or process exit leaves
the pin behind. A gate can retire an abandoned direct pin only after both
backend and local time place its storage timestamp beyond the lease plus
24 hours of quarantine. Unknown keys and unresolved Cellar decisions block
admission indefinitely. Normal completion deletes only the caller's pin.

Upgrade every participating reader of GC control before enabling these
writers. Older strict decoders reject nonzero `direct_epoch` and older
sweepers cannot reclaim abandoned direct pins.

### Revocable branch grants

An upgraded direct writer can register a branch under its transient
pin. The control CAS records the branch and crosses the latest sweep
epoch before the writer installs a fresh grant in a committed head.
Control holds up to 64 names of at most 256 bytes. Excess branches use
ordinary pins. There is no timer or background worker for grants.

A successor reads the granted head from origin. The grant binds the
provider target, repository, global prefix and branch. Only a conditional
replacement of that head version can publish the next Git-only tip.
An ordinary replacement or a transaction prepare drops the grant.
Rollback must never recreate a granted version.

After closing admission and draining ordinary writers, a gate reads
each registered head and conditionally removes its grant. A competing
push either commits first and the gate retries from that tip, or loses
its conditional write. Only after all revocations may the same gate
clear the registry and expose a sweep, restore or handoff. An interrupted
scan leaves the registry for retry. The head version also fences a late
write after an ambiguous reply. Revocation costs one GET and at most
one successful PUT per name, plus a control GET and CAS, before retries.

Keep control and heads together. A raw copy of granted heads without
control is not a valid restore. Use the supported migration path. Older
strict readers reject the optional control and head fields while present.

## In-place publication handoff

[Live migration](../../crab-cli/docs/storage.md#hand-off-a-live-repository)
keeps Git at one physical prefix. Paired writers supply the shared prefix
first and repository second. Plain Git uses `acquire_git_writer` or a
direct pin. Both check the active shared prefix after claiming admission. Shared retention protects
a copy without granting publication authority.

[`PublicationHandoff`](../src/gc_fence/handoff.rs) checks the repository slots and pending decisions.
Its exclusive claim cannot authorize deletion. Readers retain their sweep
history. Commit compares the prior generation and atomically reopens the
gate with the new binding. On ambiguous completion, read `PublicationRoot`
before retrying. Preserve the control and ledgers in the repository backup.

## Retain reads

Read retention uses a private conditional claim for each immutable capture.
`GcReadBarrier` observes both repository and global sweep history before capture;
the caller validates both after creating the claim, before admitting reads.
`ReadRetentionLease` changes its sequence on renewal so content-derived ETags
cannot let stale retirement overwrite a fresh renewal.

Cancelled, uncertain or
late renewals permanently lose local ownership. Callers must stop and drain
reads before release; this primitive does not run a renewal worker.
Trusted services can carry an acknowledged incarnation and sequence between
requests.

Renewal checks backend age and performs conditional update on that
exact revision. Release checks the same revision and can acknowledge a replay
of an already released claim. The caller authenticates the holder and binds
the revision to the native target and path.

`ReadRetentionSession` owns that worker and tracks capture admission through
claim registration. Captured views retain renewal through clones; operation
pins retain claims through child workers after the caller stops waiting.
Shutdown closes admission, cancels reads, and waits for pins and releases.

Renewal continues during normal draining. Lease loss stops reads, preserves the
provider error, and never replaces an uncertain claim with a fresh owner.

Repository GC conditionally retires expired claims, retains their roots through
the existing uncertainty quarantine, then reclaims aged private objects. Global
GC planning conservatively retains active and retired roots until that cleanup.
Linux RustFS qualification covers retained cold reads, renewal, native NFS/FUSE
teardown and subsequent repository GC reclamation. Managed issuer authority,
other providers/platforms and existing-store rollout remain production gates.

## Lease lifecycle

`while_renewing` borrows a `PushLock` and polls work alongside lease renewal.
CLI maintenance and shared journal compaction use this path.

| Event | Result and cleanup contract |
| --- | --- |
| Work finishes before renewal | Return the work result without waiting for a pending backend retry. |
| Renewal fails | Signal the supplied cancellation token, stop renewing, and await the work to completion. |
| Work and renewal both fail | Return the work error. |
| Work succeeds after renewal failed | Return the renewal error. |
| Caller drops the wrapper future | Work is not drained; the borrowed lock is not released. |

Await the wrapper to completion, then explicitly release the lease on both
success and error paths. The operation must cooperate with the cancellation
token and close its own resources before returning. Without a token, renewal
failure still waits for the operation; the wrapper cannot stop it for the caller.

CLI repair, diagnostics publication and experiment writes use the product GC
admission owner to await work before releasing repository and global fences.
Cancellation stops repair before regional publication begins; an entered
publication drains through commit resolution. A cancelled repair can require an
idempotent retry to acknowledge already-visible regional state. Storage failures
remain the primary error even when cancellation also reaches cleanup.
