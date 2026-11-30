# Repository identity preparation

Status: implementation under qualification. This procedure describes the Phase 1
source contract; it does not establish enterprise support, active GitHub/Okta
connections, scoped SCIM, or release-image qualification. Follow the
[delivery evidence](crab-server-identity-progress.md) for executed proof and the
[identity plan](crab-server-identity-plan.md) for the remaining gates.

Preparation preserves existing accounts, original attribution, submission
reservations and historical Git outcomes. Public serving does not resolve
resource ownership from provider claims. A missing or conflicting owner keeps the
resource closed until an operator supplies verifiable original evidence.

## Operator boundary

Use the existing private management listener and its client certificate through
`crab-server --config server.toml identities`. No public browser role grants
private management access. Register the operator's existing Directory account
before supplying its UUID as audit attribution. An operator UUID in a request is
not an authorization credential.

Stop and drain original serving replicas and direct-storage publishers before
copying retained state. A closed HTTP gate cannot revoke cloud IAM permission or
cancel every already-admitted operation across Cells. Keep private recovery
available. Preserve a contained backup and the original registration metadata;
never put credentials or live configuration in preparation reports.

Resolve the original identity roster before the source-account fence. Opaque
reviewer/watch keys require their exact original identity hash preimage. Bind a
human to the already registered account under the exact original configured
client. Do not enroll a replacement account, match email addresses, or choose a
current organization for a historical service after a transfer. Previously bound
canonical UUIDs remain authoritative; a missing bound UUID requires Directory
recovery.

## Ordered cutover

First complete the existing catalog, Directory, account lifecycle and retained
import/worker preparation. Finish required feature-schema preparation before
copying its owner facts. Resource preparation adds a separate aggregate gate.

Read the current aggregate certificate and source with:

```sh
crab-server --config server.toml identities resources certificate
crab-server --config server.toml identities resources inventory --input-file page.json
```

The inventory query is `{"after":null}` for its first page. Follow the returned
exclusive repository UUID cursor. Pages contain at most eight live or restorable
deleted repository Cells. Pending, unpublished storage can also be inspected
through its UUID-specific private commands; it is not a public repository.

Restart an existing aggregate certificate before changing any certified child:

```sh
crab-server --config server.toml identities resources certify --input-file restart.json
```

The input has `expected_source`, `expected_revision`, registered operator `actor`,
`reason`, `writers_drained:true` and `action:"restart"`. Restart durably stores a
closed checkpoint before probing dependencies. It may use a newly registered
operator or a changed source; the superseded certificate is retained. Ordinary
advances use `action:"advance"` and the same source/operator/reason. Repeat an
uncertain request exactly, or read durable status before constructing another.

Prepare children in this order:

| Owner | Private commands under `identities resources` | Contract |
| --- | --- | --- |
| Resource actors | `actor-preparation`, `inspect-actors`, `prepare-actors`, `certify-actors` | Every source family and reverse owner relation must be covered. Copy the inspected address exactly; bind only reviewed existing authority. Opaque decisions remain reservations. |
| Watches and notices | `watch-preparation`, `inspect-watches`, `prepare-watches` | Preserve preferences, queues, chronology and reciprocal pending-follow/outbox relationships. Capture and verification follow the persisted partition/cursor. |
| Email consent | `email-consent-preparation`, `inspect-email-consent`, `prepare-email-consent` | Preserve opt-in and preference versions. Active delivery requires verified consent from the exact original client and identity; preparation never opts anyone in. |
| LFS/native locks | `lock-preparation`, `inspect-locks`, `retire-locks`, `certify-locks` | Select `--namespace lfs` or `native`. String-owned originals are retired with immutable evidence before CAS; a display name never becomes account ownership. |
| Publication plans | `publication-preparation`, `inspect-publications`, `certify-publications` | Inspect historical commitment without marker/receipt repair. Unresolved attempted plans block certification; settle the exact original outcome through its publication owner. |
| Discussion search | `discussion-index`, `rebuild-discussion-index` | Rebuild derived account keys after actor and watch preparation, including retained deleted Cells. |

Repository commands take `--repository REPOSITORY_UUID`; framed mutations and
inspections take `--input-file`. Use the returned typed query, digest, revision
and continuation rather than inventing a cursor or replaying the latest UI state.
Source reports are private and may contain original identity claims. Resource
input files are bounded to 1 MiB; native transport retains its own byte limit.

An unbound service requires its exact original constructor witness and actual
native metadata. Integration scope includes the repository UUID and recorded
connection. Automation without a bound owner requires an unambiguous original
organization: an initial ownership epoch and a native identity in that same
organization. Current ownership after transfer/restoration does not establish
historical scope. Unknown or deleted metadata is a recovery case.

After child certification, advance the aggregate inventory. It captures and then
rechecks the complete ordered inventory, child certificates, catalog scope and
email consent state. Both passes must agree. Missing children, source changes or
invalid data leave admission closed. The status endpoint is the authority after
success, conflict or response loss. These resource-domain preparation routes refuse
changes while the aggregate certificate is complete; explicitly restart first.

Fresh unpublished repositories use real preparation protocols before catalog
publication. Empty lock namespaces capture and verify their inventory; unexpected
retained locks refuse automatic initialization. Publication initialization also
handles already committed import plans, using their durable outcomes. Interrupted
initializers resume their own checkpoints rather than writing ready markers.

## Pending commands and ownership

Account/local authority owns contribution edits, review decisions, reviewer keys,
private drafts, watched resources and lock operations. Provider/name fields remain
captured attribution. Linked aliases count as one reviewer; dismissal retains a
decision high-water mark so an older alias cannot restore approval. Service actors
retain explicit organization/repository scope and never acquire human roles from
synthetic issuer strings.

Repository Project receipts retain their existing account-v2 digest and keys.
Opaque older digests remain occupied. Project history retains its exact stored
events and reads a mandatory canonical owner companion for public enrichment.

Publication previews carry a signed snapshot bound to repository, operation,
request UUID, account/local authority and captured tips/version. Branch choices
remain authenticated caller input bound into the publication intent. Keep the
entire captured submission for retries. Unsigned historical requests require a
fresh preview; they are never rehashed under a new account domain. Already
committed historical plans remain readable through their exact durable proof.
Retained queued attempts require an explicit canonical plan binding or an inert
preparation disposition before another candidate publication.

Authenticated deployments derive preview signing from the existing auth state
key owner. Replicas need the same persistent configured key. Local development
uses the existing node private-key source and supports same-node restart;
node-specific local keys do not establish cross-replica preview verification.

## Direct-storage locks

The product CLI shares the same strict lock codec and publication lease:

```sh
crab doctor locks status --namespace lfs --json
crab doctor locks inspect --namespace native --json
crab doctor locks retire --namespace lfs --input reviewed.json --reason REASON --writers-drained --json
crab doctor locks certify --namespace native --input reviewed.json --reason REASON --writers-drained --json
```

These commands resolve the current worktree's direct-storage repository. Managed
repository URLs use private server administration. Retirement input contains only
`source`, `after` and `expected_frame`; certification input contains `source`,
`expected_revision` and `action`. Both files are bounded to 64 KiB. The CLI derives
its advisory operator from the actual Git identity; caller-supplied account or
operator authority is rejected. Original lock bytes and retirement evidence stay
in storage. Old local lock caches require explicit archival/removal and rebuild
after cloud certification, rather than serving-time adoption.

Direct-storage identity is advisory cloud authority. Its publication path does
not supply the hosted server's final lock/ref atomicity guarantee. Hosted Git
and lock mutations share the publication resource lease through their final
checks and effects.
