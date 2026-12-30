# Immutable releases in Crab Server

**P0 in development · Independent of runner groups and cloud identity.** Design
baseline is `origin/main` at `3bd60a935ab`. Deliver this first. A consumer
who downloads a published release by tag must keep getting the same commit
and set of verified files for the lifetime of that repository.

## User contract

1. A repository Admin enables **Settings → General → Immutable releases → Lock future releases**.
2. A writer creates a draft, uploads assets and reviews the tag, target,
   file names, sizes and SHA-256 values. The confirmation shows that
   publishing will permanently lock this release. A release created directly
   as published locks with an empty asset list.
3. **Publish** returns the locked release. A reader can inspect the tag object,
   target commit and digests, then verify a download. To fix a mistake, the
   writer publishes a different tag.

| Decision | Proposed behavior |
| --- | --- |
| Default | Off. Enabling covers subsequent publication reservations, including existing drafts and prereleases. |
| Policy change | Disabling affects future reservations only. Show the effective choice on every pending publication. |
| Existing publications | Remain editable. Withdrawing and publishing again under the policy locks the new publication. |
| Locked fields | Freeze the entire public record, including title, notes, prerelease state, tag object, peeled commit and asset metadata. |
| Authority | No bypass for administrators, rulesets, bots or imports. Readers retain ordinary repository access checks. |
| Lifetime | The repository UUID owns the lock across rename, transfer, archive and restore. A fork has its own UUID. |

This protects changes through Crab Server. Bucket administrators, out-of-band
writers and recovery to an earlier backup are outside this guarantee. Require
exclusive managed writes. Do not offer the setting on pull mirrors. Repository
destruction, legal takedown, object-store retention policies, signatures,
package versions and Lance promotion are separate policies. An operator can
restrict repository access during an incident without changing the release.

## Implementation status

The first implementation uses [Repository Cell documents](../../../crates/crab-server/src/cells/repository/releases/protection.rs)
for the policy, change receipts and tag claims. A missing policy means off
at version zero. Existing release rows need no backfill. A pending publication
stores its sealing decision. Its release number and expected version identify
the attempt. A direct Git decision records acceptance on the claim, preventing
a later refusal from releasing the tag. A proven refusal before acceptance
can return the release to draft. Ambiguous outcomes require an exact retry.
The [HTTP guide](../../../crates/crab-server/docs/repository-apis.md#lock-future-releases)
describes the settings and publication contracts.

Keep production adoption gated on the qualification below. Automatic owner
reconciliation, restore integrity checks, mixed-version writer exclusion and
multi-peer fault injection remain open. Today operators must fence old
writers. A fresh import writes an unpublished destination before its Cell
exists. Verify every path that could replace an existing repository before
extending the guarantee to those operations.

## Baseline path and ownership

Follow [create and finish publication](../../../crates/crab-server/src/api/releases/mod.rs)
through [the Repository Cell](../../../crates/crab-server/src/cells/repository/releases/operations.rs)
and [the browser integration test](../../../crates/crab-server/src/api/releases/tests.rs).
A draft claims a unique tag name. Publication checks an existing tag or
creates one through Git receive, then records its object ID and notifies
watchers. Deleting a release currently frees its name. The
[asset ledger](../../../crates/crab-server/src/cells/repository/releases/assets.rs)
stores immutable bytes but permits membership changes.

The critical race is a Git edit between checking the tag and completing
publication. A check in the release handler alone cannot protect the tag.
Keep enforcement in the Repository Cell that accepts ref mutations. Keep Git
leases and publication in [receive](../../../crates/crab-server/src/git/receive/publish.rs).
Paths below are relative to `crates/crab-server/src/` on the design baseline.

## Records and HTTP surface

| Owner | Change |
| --- | --- |
| Repository settings | Store a versioned `lock_future_releases` boolean. Admin updates use expected version and request UUID. Audit actor, old and new values. |
| Release pending record | Capture policy version, lock decision, authorizing actor, publication identity, expected and result versions. Retain the existing create UUID and versioned edit contracts. |
| Existing unique tag claim | Add protection state `ordinary`, `sealing` or `locked`. Bind the exact short tag, release number and publication identity. Index by exact tag bytes, including case and slashes. |
| Release row and attached assets | Store lock time and publisher once. Reuse the recorded tag OID, target OID, release version and bounded asset rows as the immutable manifest. No second object copy. |

Propose `GET` and `PUT /api/repos/{owner}/{name}/settings/releases`.
Include `immutable` and nullable `locked_at_ms` on list, detail and by-tag
responses. Show pending state only to authorized writers. Preserve existing
draft concealment and validation order. Return 403 for insufficient authority,
409 for version conflicts, pending uploads or locked mutations, and 503 for
temporarily unavailable authority. Give each conflict a stable reason such as
`release_locked` or `release_assets_pending`. Git reports a ref rejection with
the protected tag. Never expose draft details to a Git caller.

Have the browser send the reviewed settings revision on publication.
Compare it inside the reservation transaction and return 409 on change
so the writer can review the new policy. For API clients omitting the
revision, apply the current policy at reservation. Document that clients
which upload after publication must switch to draft-first uploads before
an Admin enables locking. Exact retries use the recorded choice.

## Publication protocol

```text
ordinary draft -> sealing -> exact tag proven -> locked
                     |                            |
                     +-> proven abort -> draft    +-> read or exact replay
```

1. **Prepare.** Validate the actor, repository, target and normal ref policy.
   Finish already accepted pushes through the existing owner settlement path.
   In the create or publish-draft transaction, read current policy, check
   the expected version and require zero unfinished asset reservations.
   For a lock, require `git_log::settle` and no `git_publication::undecided`
   in that same transaction. Retry busy settlement outside the Cell. Store
   pending publication and the sealing claim together. A competing upload
   either reserves first and blocks sealing, or sees sealing and fails.
2. **Exclude competing ref edits.** After exact replay handling, apply one
   Repository Cell guard before any new acceptance. A sealing claim permits
   only the named internal publication to create an absent tag at the exact
   target. A locked claim rejects every change. Never infer the exception
   from a matching OID or user-supplied request ID alone.
3. **Prove the tag.** Read the current ref after sealing. For an existing
   lightweight or annotated tag, require the peeled commit to match and
   retain the actual outer object ID. Otherwise carry the internal claim
   identity through `receive::create_tag`, normal ref authorization, the
   ref lease and direct decision. Re-read the committed tag. A tag pointing
   at another tag object with the same peeled commit is a different identity.
4. **Finish.** In `CompleteReleasePublication`, compare the pending identity,
   version, tag proof and sealing claim. Atomically lock the claim and row,
   clear pending, advance revision and enqueue the audit, watch and release
   events. Replays return the same result without emitting more events.
   Serve the published release only after this commit.
5. **Recover.** A lost response resumes the same pending identity. Reconcile
   a decided Git write using its receipt before any new attempt. A committed
   decision finishes even after authority changes. Before a fresh write,
   recheck access and archive state. On a proven refusal with no pending or
   committed write, atomically retire that attempt and restore an editable
   draft, retaining its claim and request history. An old attempt cannot
   finish a newer one. Advance the draft version on abort and remember
   the failed request so a delayed retry cannot publish that draft.
   Ambiguous outcomes remain sealed for owner recovery.
   Never unlock on timeout or delete a pre-existing tag.

Keep recovery bounded by an index of incomplete attempts and a resumable
owner task. Record the age and last safe reason. An administrator can retry
reconciliation with the same identity. A locked record with missing or
mismatched backing data raises an integrity alarm and fails the affected
read. Do not let replay call `ensure_tag` to repair it silently.

### Cover every write path

| Entry | Enforcement |
| --- | --- |
| Logged Git push | In `cells/repository/git_log/mod.rs`, inspect every tag edit of each push in `Append` before events or acceptance. Reject the whole offending push. Preserve independent grouped requests. |
| Direct Git publication | Carry a complete bounded tag edit list derived from the prepared transaction through `git/receive/fence.rs` to `cells/repository/git_publication.rs`. Bind it to the exact decision. Check before accepting `Decide`, including browser, automation and import writes. |
| Branch batches and settlement | Keep `DecideBatch` branch-only. Never filter edits from an accepted log entry or reauthorize a committed receipt. A branch-only write needs zero claim reads. |
| Release and asset commands | After validating exact retries, guard edit, withdrawal, deletion, reserve, attach, cancel and detach in Cell mutations. A stale streaming completion cannot attach after sealing. |
| Transfers, restore and mirrors | Carry claims with the Repository Cell. Reject conversion to a mirror with protected claims. Validate restored claims, refs and asset roots before reopening writes. |

The direct decision currently carries a descriptor. Prove complete coverage
of tag edits from the canonical plan, including deletions and pushes with
Actions disabled. An optional webhook or Actions event list is insufficient.
Reject oversized or unverifiable decisions before publication. Keep normal
per-ref lock release and staging cleanup on all exits.

## Implementation order

| Change | Deliverable and merge gate |
| --- | --- |
| 1. Prepare storage | Add versioned settings, claims, pending recovery index and audit records. Initialize fresh repositories. Prepare existing ones in resumable pages with policy off. Prove backups, migration interruption and idempotent retries. |
| 2. Protect writes | Add shared claim validation to logged and direct decisions and every release mutation. Exercise synthetic claims with both Git paths, mixed pushes and lost acknowledgements. Keep enablement unavailable. |
| 3. Publish and recover | Wire create, draft publication, tag adoption, settlement and recovery. Prove fault injection after each step and owner handoff. |
| 4. Expose controls | Add settings and release contracts, regenerate UI types, update `packages/ui/src/features/releases/`, settings, API guides and operator recovery instructions. Include publish confirmation and copyable digests. |
| 5. Qualify | Run real browser, Git and HTTP tests on a multi-peer deployment. Restore to an isolated root, compare manifests and record request counts before allowing opt-in. |

## Acceptance criteria

- [ ] Publish a draft with two assets. Read it by number and slash-containing
  tag after restart. Both downloads match their original sizes and hashes.
  Repeat for direct publication, prerelease and annotated tag adoption.
- [ ] A writer and Admin both fail to edit notes, withdraw, delete, add,
  replace or remove assets. Disabling the policy leaves all locks intact.
  Existing mutable releases and future opt-out publications still edit.
- [ ] Real Git clients cannot force-update, delete, recreate or replace an
  annotated tag with an equivalent target. Exercise both publication paths.
  An atomic branch plus protected-tag push changes neither ref. An unrelated
  push still succeeds. Ordinary tag rules still apply to initial creation.
- [ ] Race tag movement, upload completion, setting change and publication.
  Every outcome corresponds to one serial order. A stale owner cannot commit.
  No lock references a partial asset list or unverified tag.
- [ ] Kill the owner after reservation, Git decision, tag visibility and
  final commit. Recover exactly one release, lock and logical publication
  event. Preserve at-least-once webhook delivery. Test a proven abort too.
- [ ] Restore and transfer the repository. Verify retained asset roots,
  old-actor denial and permanent name reservation. A missing body fails
  visibly. No cleanup task removes shared or locked bytes.

## Cost and rollout

Compare policy off and on with 0, 2 and 96 assets, including a 512 MiB
asset, and repositories with 100 and 100,000 releases. Require zero extra
asset GET, HEAD, LIST, PUT or DELETE calls and zero additional asset bytes
on publication. Reuse the verified upload ledger. Batch indexed claim reads
by touched tag. No idle bucket scans. Report Cell persistence traffic and
push-log settlement separately, including retries, retained metadata and
p95 tag-push latency. Reject growth with unrelated release history.

Stop old writers and back up the complete root before preparation. Require
all writers to understand the new format before creating any lock. Canary
one repository and alert on stuck seals or integrity failures. Roll back
new adoption by disabling future locks. Keep enforcing existing claims.
After the first seal, refuse incompatible writers and roll forward for
repairs. Restoring an old backup can lose locks and needs reconciliation
against published history before writes resume.
