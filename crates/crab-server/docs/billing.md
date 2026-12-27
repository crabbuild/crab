# Stripe test billing

| I need to | Start here |
| --- | --- |
| Investigate a charge | [Invoice history](#review-invoices) and [current usage](#reading-current-usage) |
| Prepare a deployment | [Enrollment checks](#qualify-a-deployment-for-enrollment) and [Stripe test mode](#verify-against-stripe-test-mode) |
| Set an organization limit | [Outgoing traffic](#limit-outgoing-traffic-for-an-organization), [storage](#limit-stored-payloads-for-an-organization) or [uploads](#limit-uploads-for-an-organization) |
| Investigate an interruption | [Upload worker](#recover-a-stopped-upload-worker) or [delivery](#review-an-interrupted-delivery) |
| Recover billing records | [Ledger restore](#restore-the-billing-ledger) and [monitoring](#monitor-the-billing-ledger) |

## Review invoices

Organization owners open **Settings → Billing overview** for payment setup,
observed usage and issued invoices. **Plan** uses the server's hosted test
terms when billing is configured. Unconfigured instances show the plan preview.

Open **View invoice history** under Recent invoices to page through older
charges. Select **View repository usage** on an invoice to inspect its UTC
month. Each page stays bound to that month. Use **Back to billing** to return
to payment management. Open invoices refresh every 30 seconds while the page
is visible. Once Stripe confirms payment, the previous payment warning and
retry date disappear.

On an open invoice, use **Resolve payment** for a failed attempt or a
payment requiring authentication. **View invoice on Stripe** opens the
same hosted page for other open invoices. Stripe collects the payment
details. Use **Manage payment details** for the default method on future
invoices. Neither a failed payment nor opening a payment page changes
repository access.

```mermaid
sequenceDiagram
    participant U as Owner
    participant C as Crab Server
    participant S as Stripe
    U->>C: Resolve payment for a UTC month
    C->>S: Fetch the current invoice
    S-->>C: Invoice and payment state
    alt Already settled
        C-->>U: 409, reload the invoice list
    else Open and verified
        C-->>U: Private payment link
        U->>S: Open hosted invoice
    end
```

Both invoice lists call `POST /api/organizations/{id}/billing/invoices/payment`
with the UTC `period_start` in seconds and the normal owner session and CSRF
token. Crab checks the stored customer, invoice ID, intent, currency, total
and Stripe mode against a fresh invoice.

A settled invoice returns HTTP 409
and the UI reloads the list. The link is private and uncacheable. It never
appears in invoice history or the ledger. See the
[Stripe hosted invoice page](https://docs.stripe.com/invoicing/hosted-invoice-page).

**Pending billing** shows the oldest completed UTC month still awaiting
resolution. It can appear alongside a later paid invoice. The notice
distinguishes missing usage evidence, usage under review, verified usage
awaiting invoicing and a Stripe request awaiting reconciliation. It shows
no amount. A reconciled invoice or a confirmed zero-charge month clears
that period. A deployment-wide collection hold appears separately.

For a new hosted v2 release, start with an empty, dedicated PostgreSQL
database. The server installs [the billing schema](../src/billing/schema.sql)
on first startup. Use the same ledger on every replica and restart. The
unreleased development schemas have no upgrade path.

Keep sandbox and live
ledgers separate and retain backups once the service accepts writes. The sandbox qualification uses PostgreSQL 17. Set up a Stripe test
account and a snapshot webhook destination
for `/api/billing/stripe/webhook`. Use a separate database and secrets for
each Stripe test account. Configure the Stripe Customer Portal for test mode.

```toml
[billing]
database_url_file = "/run/secrets/crab-billing/database-url"
stripe_key_file = "/run/secrets/crab-billing/stripe-key"
stripe_webhook_secret_file = "/run/secrets/crab-billing/webhook-secret"
stripe_account = "acct_REPLACE_ME"
public_url = "http://localhost:8788"
```

Use a PostgreSQL URL with verified TLS for remote database connections and
an HTTPS public URL for remote browser deployments. For a local Stripe CLI
forwarder, use its webhook signing secret and target the local listener
without `--live`. Keep credentials out of logs, shell arguments and Git.
The server checks the configured Stripe account before making payment requests
and accepts only test-mode Stripe keys.

Enable snapshot notifications for checkout completion, invoice finalization,
payment success, payment failure, required payment action, voiding and
uncollectible invoices. Include `credit_note.created`, `credit_note.updated`,
`credit_note.voided`, `refund.created`, `refund.updated`, `refund.failed`, and
the `charge.dispute.*` events for creation, updates, closure, withdrawals and
reinstatements. The public webhook verifies the raw body signature
and stores accepted event IDs before acknowledging. Owner API sessions
require the normal organization authority and browser mutation protection.

## Operate the billing service

### Qualify a deployment for enrollment

Payment setup starts shadow metering. Qualify the dedicated AWS S3 placement,
the enabled delivery and write paths, provider clocks, and access controls
outside Crab. Keep that evidence and submit its lowercase BLAKE3 digest for
the exact running deployment over private management.

```sh
crab-server --config server.toml billing deployment
crab-server --config server.toml billing deployment \
  --fingerprint "$fingerprint" --audit-digest "$audit_digest"
```

Build from a clean checkout with `GIT_SHA` set to the full commit ID.
Compare `crab-server --config server.toml cells runtime` on each replica
with the audited build. A missing or malformed revision yields `unknown`
and prevents hosted enrollment approval.

The fingerprint binds the source
revision, target, profile, features, embedded UI manifest digest, meter
revision, public origin, storage root and catalog S3 listener. Keep the exact
image digest with the independent audit. A changed fingerprint
requires fresh approval before new enrollments can activate.

Before setting the Stripe customer's default payment method and again before activation,
the worker checks the original owner's role, account suspension and active
membership in an enabled tenant when the organization is bound to one.
Lost eligibility blocks pending enrollment. The worker retries after access
returns. These checks leave existing invoices intact.

The worker rechecks the current private repository placements. It requires
completed Git/Xet/LFS and asset baselines projected through their native heads.
The Billing Cell serializes activation with delivery admission. It waits
for a quiet whole second after the last shadow download and records the
service start and repository evidence together. The UTC start cannot predate
payment confirmation or deployment approval. The first invoice prorates
from that start.

Issue approved invoice corrections from the Stripe Dashboard. Crab records
the Stripe credit note against the exact invoice, shows issued credits in
Billing, and removes voided amounts from the displayed total of credits.
Periodic reconciliation recovers missed credit note notifications. A credit
note can include a refund, a balance credit, or a reduction in the amount
due. [Stripe credit notes](https://docs.stripe.com/invoicing/dashboard/credit-notes)

Crab verifies each refund and dispute against the Stripe charge and a single
paid invoice payment. The invoice view shows standalone refunds separately
from amounts already included in credit notes. Dispute status and Stripe
balance movements are independent of the original invoice and service
access.

#### Disputes and usage

Billing shows the most recent open dispute, or the most recent closed
dispute when no dispute is open. Invoice polling also recovers missed
adjustment notifications. Ambiguous payment allocations stay in
reconciliation for review.

Repository usage shows observed native Git, Git LFS, raw browser files,
inline images, dataset downloads, archives, release assets, attachments and
catalog S3 deliveries. Billing overview shows current-month usage, remaining
allowances, a provisional subtotal, and the latest verified month's rated
subtotal. Repository storage columns show the
latest native integrity scan in the selected period.

These point-in-time Git,
Xet and LFS values are separate from verified period totals. Continuous retained
storage producers and complete protocol coverage remain release gates. Owners
can schedule cancellation for the current UTC month's cutoff.
The test plan provides 30 days of free read-only export after cancellation.

Billing and Plan show the saved cutoff and export deadline. Ordinary
repository grants still apply to HTTP and catalog S3 export requests. At the
deadline, repository access closes and Billing stays available to owners.
Storage retirement remains an operator lifecycle action.

Crab records export bytes in separate delivery attempts. An open transfer
seals its active segment at the cutoff and continues as export while access
is available. Usage shows free export totals separately, and those attempts
contribute no bytes or completeness holds to a paid invoice.

In test mode, private repositories can transfer between active billing
organizations on the same managed placement. Managed forks stay within the
same organization payer. Run this pilot without the Hugging Face listener,
separate S3 gateway, or either CDN data path.

Billing deployments do not expose
the package registry management API, OCI, package-manager protocol routes,
or the Iceberg catalog and browser table API. The `[s3]` listener serves
repository files. Iceberg table buckets remain unavailable during the pilot.

Release asset attachment and deletion, release deletion, and discussion
attachment publication emit ordered native receipts. The worker mirrors them
for repositories in organizations with billing accounts. The receipt chain
exposes a missing or divergent position during replay. The worker also pages
through assets already retained in the repository.

Each page shares a native
asset head and catalog placement. The baseline records the canonical object
key, expected digest, and provider size, version, ETag, and last-modified
metadata. Multiple release references share one object record when their
physical key matches. A missing object, size mismatch, or conflicting
provider observation leaves the baseline incomplete.

#### Which assets count

Draft discussion uploads and assets in deleted releases are excluded. A
completed baseline initializes the asset reference intervals. Attachments
open a reference and removal closes it in the native receipt sequence.
Multiple open references to the same physical key retain one object. The
cursor and reference updates commit together.

Missing provider evidence
leaves a publication pending for replay. Managed repository deletion and
restoration also record the affected ownership epochs in the organization
audit chain. The follower retires old asset and Git/Xet/LFS baselines and can
follow the new ownership epoch, even when both operations occur between
scans.

While a repository is tombstoned, the retention worker can resume both
retired projections through the native Git and asset heads. It records a
terminal witness after the projections and the tombstone are rechecked. The
audit still supplies qualified commit clocks before billing can use those
intervals.
[S3 object metadata](https://docs.aws.amazon.com/AmazonS3/latest/API/API_HeadObject.html)

The Git shadow ledger records the actual committed activation and the object
version, ETag and timestamp returned with the transaction record. It also
verifies the matching committed marker before releasing the recovery pin.

On a managed write, the provider's visibility change waits for one database
transaction to save the prepared checkpoint and the before and after states
of every affected ref. The numbered receipt selects the capture belonging to
the activation that actually committed.
Recovering pin cleanup uses the durable observation, even if reclamation has
since removed the source objects.

A failed observation keeps the publication
pinned for recovery. If a restore removed the source before the observation,
reconcile the publication against the original provider version. Before using
these observations for charges, qualify the provider's timestamps and versions,
reconcile concurrent checkpoint transitions and project the retained objects.

The billing worker also builds an initial Git, Xet and LFS object inventory
for enrolled repositories. It records the current committed view and each
retained checkpoint from one root. PostgreSQL tracks the baseline and the
next source to scan. Cellar preserves the original refs, staged observations,
and the interval during which each physical object was retained.

It uses the Repository Cell's publication sequence only
while the Cell has no pending write and the matching provider observation is
durable. A changed sequence, root or physical ref frontier defers completion.
Older inventories without a source position stay available for audit while
the worker captures an anchored replacement. Git entries store compressed
pack bytes and full container size.

Xet entries come from authenticated catalog descriptors. LFS entries come
from reachable Git pointers, including pointers retained only by history,
and are verified at origin. Physical keys are counted once within the
capture. Root, ref, or catalog placement changes prevent completion of stale
evidence. The worker follows committed Git publications in sequence at an
unchanged checkpoint root.

It verifies the recorded predecessor of each
edited ref and reads the immutable payloads for that activation without using
the current ref tips. The complete capture opens or closes physical-object
intervals and advances the replay cursor in one database transaction. An
unchanged object keeps its original interval. A missing source or conflicting
origin identity defers replay.

#### Checkpoint the ledger

Foreground checkpointing and background checkpointing and repack stage both
root records before reserving the Repository Cell's Git publication position.
The reservation and a pending Git publication exclude each other. After a
successful CAS, the server reads the exact committed root within the root
size limit and checks the returned provider version.

It records the version,
ETag and last-modified time before releasing the reservation. The billing
sweep and Git write entry point recover
an interrupted reservation with either the same conditional root write or
verified readback. Recovery supersedes a candidate only after every supplied
conditional-write identifier has changed.

Receipts mark recovered observations
explicitly.
The worker can replay a checkpoint when the recorded positions agree and
both roots resolve to the same refs. It reads immutable sources under the captured root so a later checkpoint
cannot erase the earlier step.

A Git publication advances the native cursor.
A checkpoint advances the interval cursor while keeping the native position.
A receipt from before native reservation with different positions requires
ordering evidence before replay. Keep billing configured while its native root
reservations and history-retirement jobs are being drained.

### Retire managed repository history

Inspect the origin root and the latest job through private management. Queue a
retirement using that exact root digest and the number of newest checkpoints
to retain.

```sh
crab-server --config server.toml repository retire-history --repository "$repository"
crab-server --config server.toml repository retire-history --repository "$repository" \
  --expect-root "$root_digest" --keep-last 20
```

A repository needs a completed billing baseline projected through the selected
root. The worker records entry into the GC fence, replacement of the retained
history, and release of the fence. The status becomes `applied` when billing
replays the release receipt.

`superseded` means the requested root or ownership
changed before the operation could finish. Repeat the status command to inspect
progress. After replay commits, the worker uses exclusive repository admission
to trim obsolete browse and ref-capture retention records. `captures_pruned`
shows when this step completes. An active writer defers the trim until a later
pass.

After a 24-hour grace period, the worker queues a repository-local
sweep. It records the exact root fence before publishing it. A replacement
worker resumes the saved sweep after it obtains exclusive storage and ownership
admission, including the normal quarantine for an expired storage lease.

Before deleting objects the worker marks matching storage claims with the
fenced root digest. If a batch stops or its database acknowledgement is lost,
the next worker checks those keys under exclusive admission, even if the
native fence has already been released. It checks 64 keys per page with at
most 16 concurrent requests.

Only a confirmed missing object frees capacity.
An existing object keeps its reservation and needs a new sweep decision.
Other storage errors leave the page pending. A writer reusing a key clears
the old marker so a delayed acknowledgement cannot release its reservation.

`reclaimed` shows when an eligible sweep has finished and released its native
fence. Active reader claims can defer completion. Use the managed command so
object intervals have an ordered source and billing can replay the retirement
before any bytes are removed from current reads.

Xet shards and xorbs are shared across the storage root. The sweep can
release the retiring repository's claim once the applied retirement closes
the key's interval, no later interval references it, grace has elapsed and
readers have drained. A branch rewrite can leave the catalog intact.

In that case the key remains reserved. A sibling's claim keeps the key in the
payer's balance. Other organizations keep independent balances. A completed
sweep says nothing about physical deletion of global Xet objects. Keep
their provider footprint in the capacity forecast.

For LFS, the sweep uses the verified object incarnation from the interval closed
by the retirement. Later retained references and recent uploads protect that
object. Managed Git LFS and catalog S3 uploads hold shared admission and record
24 hours of protection after verifying bytes. An upload negotiation that reuses
an existing object renews its protection before returning success.

For a versioned AWS origin, grant the server `s3:GetObjectVersion` on
repository `v2/root` keys within the configured storage prefix. The EKS
Terraform module includes this permission for billing's exact checkpoint
and retirement readbacks. [AWS S3 GetObject permissions](https://docs.aws.amazon.com/AmazonS3/latest/API/API_GetObject.html)

### Reading current usage

Billing shows recorded download bytes, estimated retained byte-seconds
converted to GiB-months, and the remaining allowances for the active UTC
period. The provisional subtotal includes the prorated monthly plan charge
plus overages so far. Free export traffic is shown separately.

The storage estimate reads the payer's current and retired projection
scopes. It uses provider observations for Git and root changes, the first
durable observation for asset receipts, and recorded catalog cutovers
until an independently verified cutover is available.

It unions overlapping
lifetimes for the same physical object. Pending coverage and failed
metering attempts leave the affected estimate fields empty. The owner
view is read-only. Period certification and Stripe collection use their
own source evidence and closed totals.

### Certify a delivery month

Review the enabled Git, LFS, browser, and catalog S3 delivery paths and their
placement coverage for the payer's completed UTC service window. Keep the audit
artifact and record its lowercase BLAKE3 digest over private management.

```sh
crab-server --config server.toml billing delivery-coverage --organization "$organization" \
  --period-start "$utc_month_start" --audit-digest "$audit_digest"
crab-server --config server.toml billing delivery-coverage --organization "$organization" \
  --period-start "$utc_month_start"
```

The approval records route coverage for the exact active window. The worker
generates the usage proof and byte total from terminal attempts. It keeps
incomplete attempts, unsupported meter revisions and ambiguous activation
overlaps pending. Export attempts stay outside the charged total. An audited
month with zero eligible attempts records an explicit zero certificate.

### Limit outgoing traffic for an organization

Use private management to inspect or set a positive byte rate for an existing
billing account. Choose the rate from qualified service capacity. An unset
test account returns `null` and has no rate limit. Check each payer before
pilot enrollment. The included monthly download allowance is independent
of this operational limit.

```sh
crab-server --config server.toml billing egress --organization "$organization"
crab-server --config server.toml billing egress --organization "$organization" \
  --bytes-per-second "$bytes_per_second"
```

The Billing Cell grants one shared allocation per payer per UTC second. Git pack responses, LFS downloads, browser payloads and catalog
S3 downloads consume it together, including free exports.

A fixed window can
allow two bursts on opposite sides of a second boundary. The rate measures
payload leaving Crab, excluding protocol overhead and internal origin reads.
It does not impose a monthly spend cap.

The response waits for the next window after exhausting capacity. Reservations
are bounded by the next 8 MiB checkpoint and expire at the second boundary.
A rate change preserves existing reservations. Allow one window for it to
take full effect.

A dropped stream can waste capacity until the next second,
but its invoice only counts confirmed output. If the ledger is unavailable,
Crab cannot grant more capacity. A client may need to resume a partial download.

On a disposable ledger with the Stripe test setup below, run the shared
rate tests. They use an authenticated browser API download and signed S3
range read through local listeners, plus a Git data stream at the common
delivery boundary on a second worker.

Another test restores an exhausted window across cancellation and verifies that
traffic resumes as free export and ends at expiry. Repeat the exercise
through the deployed listeners on separate replicas.

```sh
cargo nextest run -p crab-server --lib --locked --run-ignored ignored-only \
  --test-threads 1 -E 'test(billing::tests::egress::)'
```

### Limit stored payloads for an organization

Use an empty storage root and create each test billing account before its
first repository. Set a positive byte limit over private management before
opening intake. Use one provider root per ledger.

```sh
crab-server --config server.toml billing storage --organization "$organization"
crab-server --config server.toml billing storage --organization "$organization" \
  --max-bytes "$bytes"
```

The response reports `max_bytes` and `reserved_bytes`. An unset limit is
`null`. Reservations start with the billing account, even without a limit.
The [Billing Cell](../src/cells/billing/physical.rs) reserves each distinct
encoded key once per payer. Each batch commits in full or rolls back.
A retry must agree on size. [LFS upload protection](../src/cells/billing/lfs.rs)
commits with the reservation. Renewal invalidates any pending expiry for that key.

A shared Xet key counts once per payer while
any repository in that payer holds it. Lowering the limit preserves existing
claims. Reads, same-key retries and cleanup remain available. A larger
limit allows new writes immediately.

| Write | Admission point |
| --- | --- |
| Git and catalog S3 commits | Reserve the leaf, successor runs including compacted runs, and the authenticated Xet shard and xorb delta before pinning the native decision. |
| Import and mirror | Reserve the initial external run before streaming it to its destination. Mirror commits use the native decision. External Git catalogs allow only literal Crab pointers. |
| Checkpoint | Reserve the authenticated pack sources before authorizing root replacement. |
| Git LFS, S3 LFS, import and fork copies | Reserve with the upload protection record before storage. Unlinked expiry releases the claim after verified deletion or absence. |
| Releases and discussions | Reserve verified bytes before object publication, including discussion copies. A collected draft releases its claim. |
| Repository transfer | Reserve the incoming placement before catalog acceptance. Release the outgoing claims after verified replay. |

Use the operational balance to admit writes. The Billing page and invoices
use only verified retention intervals. A reservation can outlast a failed
write, a lost transfer response or a retired reference. For a stalled history
sweep, check the storage balance through private management and inspect the
history retirement job. Cellar marks claims before deletion. A worker
recovering a marked batch rechecks up to 64 keys at a time and releases
only missing objects whose marks still match. Reuse clears the old mark.

Restore provider access and worker connectivity and allow the sweep to
resume. Never reset the counter or release shared keys from one repository's
listing.

This limit covers admitted payloads. Immutable preparation can write Git
and Xet artifacts before the decision. Qualify cleanup of abandoned artifacts,
shared keys, expired placements and noncurrent versions separately. Maintain
provider headroom for those objects, metadata, multipart staging and
checkpoint work. A repository created before enrollment lacks a complete
reservation history and is outside the fresh pilot.

```sh
cargo nextest run -p crab-server --lib --locked --run-ignored ignored-only \
  --test-threads 1 -E 'test(billing::tests::capacity::)'
```

### Limit uploads for an organization

Inspect or set both limits for an existing test billing account over private
management. The read returns `null` before configuration. Drain uploads on all
replicas before first enabling limits. Configure each payer before opening
intake. Requests admitted before configuration have no reservation.
Multipart sessions must start under the policy.

```sh
crab-server --config server.toml billing uploads --organization "$organization"
crab-server --config server.toml billing uploads --organization "$organization" \
  --max-concurrent "$uploads" --staging-bytes "$bytes"
```

The read reports `max_concurrent`, `staging_bytes`, `active` and
`reserved_bytes`, plus `stored_part_bytes` already included in that total.
The Billing Cell shares one budget per organization across replicas.
A policy change preserves active reservations.

Lowering a limit can temporarily leave usage above the new
limit. Existing requests can shrink or finish. New reservations require
room under both limits. A full budget or unavailable ledger refuses intake.
These reservations never contribute to invoice quantities.

| Operation | Reservation |
| --- | --- |
| Git receive | The declared body size, or 16 MiB for a push that streams its body. Then growth before writing and shrinkage at end of input. Git pack expansion reserves scratch before growing files. |
| Git LFS | Declared object size. The worker keeps its reservation through storage completion or abort. |
| Release asset or discussion attachment | Content length or the route maximum for unknown lengths. Completed release replays skip intake. |
| Catalog S3 | PUT, cross-repository copy, part upload and part copy reserve the body size or the operation maximum. Multipart completion reserves the assembled size. Xet preparation adds its scratch allocation. |

Size the budget for the largest supported operation and its temporary
copies. Local disk and transfer slots still apply.
Each multipart part consumes an active slot during upload. Its bytes stay
reserved while the part sits in storage. An identical retry needs temporary
headroom, then shares the original reservation.

A replacement with a new
digest leaves both objects reserved. Allow room for both staged parts and
the assembled upload. If the budget fills, abort abandoned sessions to
recover capacity. Completion, abort and expiry fence new part writers
before cleanup. Failed writes with uncertain outcomes stay reserved until
cleanup.

The hourly S3 worker reads up to 64 upload records at a time. It retries
interrupted managed aborts and completed uploads with outstanding claims
as soon as writers drain. A busy upload or unreadable record defers that
session while the worker continues with the others.

A provider listing
failure or ledger outage can still interrupt a pass. Recheck the balance
after retries. The worker keeps the published ETag for completion retries
until the upload expires seven days after creation.

If creation stopped before the provider record was written, the worker
also removes up to 64 expired empty ledger entries per pass. It locks each
entry against incoming writers and rechecks for tickets before removal.

The budget measures payload, excluding object metadata and noncurrent
provider versions. Verify the bucket lifecycle for noncurrent versions and
abandoned provider uploads. Configure the separate storage limit for retained
payloads and leave scratch space for generated packs.
Server-side links to existing content do not stream a body.

Reservations have no time-based expiry. A stalled worker could still write
after an arbitrary timeout. A disconnected client can see temporary
backpressure while the owning worker drains. For an unexpected reservation
after a crash or ledger restore, keep intake paused. Drain all writers
before restoring a ledger so uploads cannot outlive their reservations.

### Recover a stopped upload worker

Use private management to inspect the oldest active attempt. Add
`--worker "$worker"` to limit the search to a worker UUID. An empty result
is `null`. The inspection includes the repository, the start time in UTC
epoch seconds, the reserved bytes and any multipart binding.

```sh
crab-server --config server.toml billing recover-upload --organization "$organization"
```

Match the worker UUID to startup records. Stop and fence that process on
its host, verify local scratch cleanup and confirm all provider I/O has
drained. Keep the evidence and calculate its lowercase BLAKE3 digest.
The receiving server rejects its own worker ID. It cannot prove a different
replica has stopped. If that evidence is missing, leave the attempt reserved.

For an ordinary attempt, run the following command on a surviving replica.
For a multipart attempt, **also include** `--multipart "$multipart"` with the
session UUID returned by inspection.

```sh
crab-server --config server.toml billing recover-upload \
  --organization "$organization" --worker "$worker" --attempt "$attempt" \
  --reserved-bytes "$reserved_bytes" --audit-digest "$audit_digest"
crab-server --config server.toml billing uploads --organization "$organization"
```

The Billing Cell commits the original reservation and audit digest
with the capacity change. An ordinary
attempt returns its slot and bytes. A bound part returns only its slot.
Its bytes stay reserved until normal part reconciliation or provider
cleanup.

Abort the abandoned session or allow its expiry sweep to run.
An identical retry returns the same review after cleanup. A conflict
requires fresh inspection. Never use age alone to reclaim a slot.

On the disposable Stripe test fixture below, exercise independent pools,
resizing under contention, an interrupted LFS request, signed catalog S3
writes, multipart replacement, interrupted abort and completion, and a
browser attachment. The sweep fixture verifies the provider parts, staging
balance, repeated completion ETag and published bytes after cleanup.

```sh
cargo nextest run -p crab-server --lib --locked --run-ignored ignored-only \
  --test-threads 1 -E 'test(billing::tests::uploads::)'
```

### Review an interrupted delivery

A delivery without a checkpoint for 15 minutes can be fenced by the billing
worker. Use private management to inspect the oldest unresolved attempt for
that payer and month. A null result means no fenced, non-export attempt
matches the current meter revision.

```sh
crab-server --config server.toml billing delivery-waiver --organization "$organization" \
  --period-start "$utc_month_start"
```

Check the origin logs and the checkpoint against the incident. If the
confirmed bytes are trustworthy, retain a review identifying the operator,
reason, payer, month, attempt, repository, surface, times and confirmed byte
count. Explicitly waive only the unconfirmed tail. Submit the lowercase
BLAKE3 digest of that artifact and the exact attempt and byte count.

```sh
crab-server --config server.toml billing delivery-waiver --organization "$organization" \
  --period-start "$utc_month_start" --attempt "$attempt" \
  --confirmed-bytes "$confirmed_bytes" --audit-digest "$review_digest"
```

The operation preserves the original checkpoint and stores the digest and
review time. Repeating the same request returns the same receipt. A different
digest, amount, payer or month conflicts. Repeat inspection for any remaining
attempts. Route approval remains separate. Leave disputed checkpoints on
hold. The worker still rejects unknown meter revisions and ambiguous service
boundaries. The delivery certificate includes each attempt's waiver digest.

Run the private management and worker test against a fresh test ledger.

```sh
cargo nextest run -p crab-server --lib --locked --run-ignored ignored-only \
  -E 'test(private_review_seals_only_the_fenced_checkpoint_and_unblocks_delivery_coverage)'
```

### Certify a retained-storage month

Keep the external coverage audit for the completed service window. It must
identify every relevant placement and qualify the version and clock used for
each provider publication.

It must also supply the durable commit time for
each asset receipt in the captured suffix and the terminal cut of any retired
scope. Certification also requires the retired projections to match the
native terminal witness. Record the audit inputs through private management.

Crab keeps the database time when it first stores an asset or catalog receipt.
An audit timestamp must fall between the native recorded time and that
observation. It must also match any transfer cutoff already certified for the
other payer. For imports, completion of the pinned inventory provides the
upper bound.

The bounds rule out impossible timestamps while the external
audit supplies the exact commit time. An operator can correct a rejected
manifest and submit it again. An already saved manifest can be replaced only
while it is uncertified and fails these source clock checks.

For S3, verify `Last-Modified` for the exact committed object version around
the UTC cutoff. Cloud Storage reports object finalization and later metadata
updates separately. Qualify the timestamp actually returned by the configured
adapter. [S3 GetObject](https://docs.aws.amazon.com/AmazonS3/latest/API/API_GetObject.html)
· [Cloud Storage timestamps](https://docs.cloud.google.com/storage/docs/metadata#timestamps)

```sh
crab-server --config server.toml billing storage-coverage --organization "$organization" \
  --period-start "$utc_month_start" --audit-manifest storage-audit.json
crab-server --config server.toml billing storage-coverage --organization "$organization" \
  --period-start "$utc_month_start"
```

The JSON document uses `period_start`, the lowercase BLAKE3 `audit_digest`,
and a `scopes` array. For each scope record `repository`, `ownership_epoch`,
`placement_generation`, `payload_baseline`, and `asset_baseline`. Set
`payload_step` to the captured projection position and `payload_digest` to
its evidence digest, or the baseline's root digest when the cut is at the
baseline.

Use the captured `asset_sequence` and `asset_digest` for the asset
head. A zero asset head has a null digest. Each `asset_clocks` entry binds
`sequence`, `receipt_digest`, and `committed_at_ms`. A retired scope carries
`retirement` with its catalog `event` and independently proved
`committed_at_ms`. Use null for an active scope.

For a restoration during the service window, include the retired and restored
epochs in the same manifest. On the restored epoch, set `restoration` with
its catalog `event`, `previous_epoch`, and independently proved
`committed_at_ms`. Leave it absent for ordinary scopes. Crab checks that the
restoration follows the matching deletion in the native catalog.

It compares the retired epoch's final Git and asset positions and inventory with the
restored epoch's initial baselines. Matching evidence resumes storage charges
at the restoration time. A missing cut, changed ref, or different object
identity holds certification. The restore request saves the tombstoned Git
root, ref heads, and asset position before publishing the new catalog epoch.

The worker finishes the retired projections through that saved cut and
rechecks custody before completing the restored baselines together. It
replays writes that happened after restoration in the new epoch. Missing
historical evidence keeps billing on hold while owners have access to their
data.

For an enrolled organization's managed Git import, use
`import_committed_at_ms` on the initial scope to supply the independently
qualified time when the catalog made the repository available. Approval
requires that time to be consistent with the catalog publication record and
any subsequent Git or asset events.

Billing scans the Git/LFS/Xet inventory
pinned by the import worker before publication and starts its retained
intervals at the approved cut. Quarantine and pack staging stay outside
invoice usage.

For transfers on the same managed placement, both organizations need
active billing and the repository must be private. Use `retirement` on
the outgoing scope and `transfer` on the incoming scope.

Each carries the
same native event and independently established `committed_at_ms`. The
first successful certificate saves the shared boundary. The second must
use that exact time. A repository whose original inventory is incomplete
must finish capture before it can transfer.

Acceptance reserves the receiver's storage while the sender still owns the
repository. Preparation locks both balances in organization ID order and
waits for admitted changes before copying the claims.

Requests that reach
the ledger later cannot reserve or release bytes against the sending
ownership epoch. This includes Git, checkpoint, LFS and asset reservations.
Reads keep their normal access checks. A second acceptance cannot replace
a pending reservation.

After a timeout, allow the asset worker to replay the sender's catalog audit.
It checks up to 64 pending transfers per pass. If the catalog has advanced
without an outgoing transfer for that ownership epoch, the worker discards
the preparation and releases the receiver's claims in one transaction.

On an unchanged catalog, it takes the ownership lease and conditionally
updates the pending offer to invalidate the delayed request. The same offer
can then be accepted again. Discarding a preparation also reopens the
sender's storage admission.

A committed transfer keeps both reservations
until the worker verifies custody and releases the sender's claims.
Later transfers back use a new ownership epoch.
Never remove transfer records based on elapsed time.

The worker checks the audit against the durable source evidence and clips the
physical lifetimes to the paid window. It counts shared keys once within the
same provider placement. An incomplete baseline, unknown event clock, or
conflicting object generation keeps certification pending. Baselines must
cover the start of the service window or carry verified empty inception.

Crab saves that evidence before publishing a newly created managed browser
repository to the catalog. An initial README is published afterward and
contributes storage from its verified publication time. Use the same audit
manifest fields for an inception-linked scope. Imported and adopted data need
separately qualified placement evidence.

The worker seals a period only after both source records are certified for the
same UTC month and service window. Their totals must match the physical
retention intervals and terminal delivery checkpoints. The [delivery meter](../src/cells/billing/meter.rs) uses the Cell clock
at admission. A freeze excludes new paid attempts from the reviewed month.
The worker hashes terminal attempts in UUID order, 128 at a time.

The [retention meter](../src/cells/billing/retention.rs) stages one review
at a time per payer and month. Retries fence older writers and replace only
unpublished pages. The Cell publishes the intervals and certificate together.
[Period close](../src/billing/close.rs) recounts the union of overlapping
references to each physical object across page boundaries. A size, identity
or quantity mismatch quarantines the month before Stripe collection.

Use private management to inspect, pause, or resume Stripe draft collection.

```sh
crab-server --config server.toml billing collection status
crab-server --config server.toml billing collection pause
crab-server --config server.toml billing collection resume
```

The [Billing Cell](../src/cells/billing/collection.rs) grants one renewable
90-second claim per period. A pause blocks new collection and waits for
active claims to finish or expire. Resume drains recovery claims first. Usage ingestion and status
updates for issued invoices continue during the hold. Stripe can still attempt
payment on an already finalized invoice. Keep billing configured while
recovering publications that already hold a billing receipt.
[Stripe invoice finalization](https://docs.stripe.com/api/invoices/finalize)

Owners of organizations with an active or previously active billing period
see **New invoices are on hold** on Billing while collection is paused.
Usage and issued invoices remain visible during the hold.

Cellar commits the [invoice journal](../src/cells/billing/payments.rs)
before each Stripe draft, line, and finalization request. It preserves
the first-attempt time and exact request digest while
the worker verifies the result in Stripe. A verified Stripe draft ID stays
in the journal until all expected lines and totals match and the invoice is
finalized.

If an ambiguous operation reaches 23 hours and Stripe has no
matching result, collection holds the affected period for reconciliation.
Back up the Cellar root alongside the billing database.
[Stripe idempotency](https://docs.stripe.com/api/idempotent_requests)

### Restore the billing ledger

1. Pause collection on the running deployment and keep a read-only copy of
   the original ledger for comparison. Record the Stripe account and the
   latest durable capture and invoice positions before restoring.
2. Isolate both stores from writers. Verify the Stripe account and restore
   the matching Cellar root and PostgreSQL capture database. Preserve the
   latest Cellar receipts when testing a PostgreSQL-only restore. After
   import, only the Cellar hold controls collection. Use a recovery point
   taken with collection paused and keep the old deployment offline.
3. Compare the restored payer/customer bindings, period intents, journal,
   invoices, payment attempts, credits, refunds, and disputes with the
   original ledger and Stripe. Check Stripe for the stable intent even when
   the restored database has no local draft or issued invoice. Resolve each
   ambiguous attempt and any missing usage coverage with independent evidence.
4. Verify collection is paused through private management after bringing up
   the restored workers. Replay native sources and check that usage and
   invoice state match the audited cut. For each identified Stripe invoice
   or draft, reconcile it against the sealed period as shown below.
5. Resume on one authoritative ledger after validating its reconciliation.

```sh
crab-server --config server.toml billing recover-invoice \
  --organization "$payer_uuid" --period-start "$utc_month_start_epoch" \
  --invoice "$stripe_invoice_id"
```

The command uses read-only Stripe calls and requires a single matching
invoice intent for the restored payer. It verifies a finalized invoice's
lines and total, then refreshes credits, refunds and disputes through the
normal reconciliation path. For a draft, it verifies automatic advancement
is disabled and that each existing line matches the sealed period.

It records the draft and the original Stripe invoice item IDs while collection
stays paused. After resume, collection can finish the same draft. A
disappearing, replaced, or changed recovered item holds collection for
review. Resolve missing periods and ambiguous Stripe evidence before resuming.

Run the ledger backup fixtures with PostgreSQL client tools
(`pg_dump` and `pg_restore`) and a disposable database role with `CREATEDB`.
Each fixture takes a backup before any Stripe invoice mutation and restores
the SQL capture database on the same PostgreSQL 17 instance while retaining
the Billing Cell and its newer Stripe receipts.
The paid fixture recovers the original $39.00 sandbox invoice and $1.00
credit.

The draft fixture loses the base-item acknowledgement, restores
the ledger, and recovers the original draft and base item. It verifies
that changing the item in Stripe holds collection after resume. Once the
original line is restored in Stripe, Crab adds the $0.08 usage line and
the owner sees the same paid $39.08 invoice.

```sh
cargo nextest run -p crab-server --lib --locked --run-ignored ignored-only \
  -E 'test(stripe_test_recovers_paid_invoice_after_ledger_backup_restore) | test(stripe_test_recovers_partial_draft_after_ledger_backup_restore)'
```

A production-like restore drill must also qualify source replay and the
operator's cutover to the restored deployment.

### Monitor the billing ledger

The private management `/metrics` endpoint includes a ledger sample every
30 seconds when billing is configured. The sampler reads Cellar
independently of Stripe requests and period close. The Helm chart's
Prometheus rules aggregate shared ledger ages by release and ignore a replica's
backlog values when its sample is stale.

| Alert | Default threshold |
| --- | --- |
| Delivery or retention coverage late | A completed UTC service month lacks its certified source for 24 hours |
| Delivery stalled | A billable transfer has missed its 15-minute checkpoint deadline |
| Stripe webhook backlog | The oldest pending event has been queued for 15 minutes |
| Invoice operation unresolved | A period is still unissued, one hour after its first Stripe mutation |
| Stripe invoice mismatch | The worker detects conflicting invoice or adjustment evidence |
| Storage capture failing | More than three asset or payload capture failures in 15 minutes |
| Ledger sample expired | All replicas of an enabled billing release have gone without a sample for two minutes |

Coverage alerts require 30 minutes above the threshold. Invoice mismatch
alerts require two minutes. The other rules require five minutes.

An unfinished delivery can hold period close. Keep its receipts while
reconciling. For invoice mismatches and unresolved operations, compare the
ledger with the original Stripe intent and use the collection hold while
reviewing ambiguous evidence. Capture failures can surface during an open
month. Coverage lateness uses completed months and includes missing and
quarantined source certificates.

### Rehearse alert delivery across ledger restore

Use an isolated host with Docker, PostgreSQL 17's `postgres:17-alpine`
image, RustFS with the `server` subcommand, AWS CLI, OpenSSL with Ed25519,
Prometheus and Alertmanager on PATH. Build Crab with `GIT_SHA` set to the
checked-out commit. Follow the [Helm rule test](../deploy/helm/crab-server/README.md#install-baseline-alert-rules)
to produce `billing.rules.yaml` for release `billing` in `billing-test`.

Set `CRAB_BILLING_TEST_ACCOUNT` and provide `stripe-key` in
`CRAB_BILLING_TEST_SECRETS`. The server verifies the Stripe test account.
The drill generates its own signing key and starts a disposable PostgreSQL
container. Use a fresh output directory on the workspace volume.

```sh
python3 crates/crab-server/tests/qualify_billing_alerts.py \
  --server "$server_binary" --source-revision "$(git rev-parse HEAD)" \
  --rules "$evidence/billing.rules.yaml" --artifacts "$evidence/alert-restore"
```

The drill pauses collection through management, submits a locally signed
Checkout event for an unrelated session and kills the server after HTTP 204.
It restores a PostgreSQL backup into a second database, checks the hold and
empties the restored SQL webhook table. The server must reject a conflicting
object for the original event ID and accept an identical redelivery.

The fixture also imports a 20-minute-old pending event with a seven-minute
retry delay before the crash. Prometheus scrapes the restarted server over mutual TLS
with a separate client identity. After the chart's five-minute hold,
Alertmanager sends a firing notification to a loopback receiver. The worker
then drains the event.

A passing run requires a zero backlog sample and a
matching resolved notification before collection resumes. Keep `result.json`
with the build and rendered rules. Repeat the exercise through the target
cluster's discovery, ingress, real test webhook and on-call route before cutover.

## Stage the billing ledger in Cellar

Keep PostgreSQL configured and back up both stores together. The
[Billing Cell](../src/cells/billing/mod.rs) checks its Stripe merchant on
startup and skips completed imports. PostgreSQL still coordinates repository
baselines, ownership changes and the catalog cursor.
Activation, provisional estimates and storage reviews still use that metadata.
The database retains a payer row for repository foreign keys. Read checkout
consent, activation and cancellation dates from Cellar. A successful Stripe
confirmation retires the refresh request and queues activation atomically.

Cellar now stores [Git publication evidence](../src/cells/billing/publication.rs),
[checkpoint transitions](../src/cells/billing/roots.rs),
[history retirement jobs and sweep fences](../src/cells/billing/history.rs),
[Git, LFS and Xet inventory](../src/cells/billing/payload.rs) and
[asset references](../src/cells/billing/assets.rs). An inventory step exposes
its ref changes and object intervals together. Recovery can retry that step
after losing an acknowledgement. A missing provider observation prevents
certification.

Drain all older servers before the first start. Startup imports egress limits,
spent windows, upload policies, multipart sessions, reservations, recovery
receipts, checkout attempts, deployment approvals, service dates, invoice
operations and signed webhook receipts in pages of 128. The meter import
includes the collection hold, deliveries, storage observations, retention
intervals, reviews, certificates, seals, payments, credits and disputes.
It also copies storage limits, distinct claims, pending deletion marks, LFS
grace deadlines, transfer fences, lifecycle events, catalog cursors and
interrupted history sweeps. A sweep keeps its original grace period and
retry deadline. A worker must resolve pending deletion claims before
releasing its recorded fence.
Startup checks each imported balance against the sum of its distinct keys.
Activation evidence is copied one receipt at a time. Keep the old writers
offline. An interrupted copy restarts on the next launch.

[Lifecycle capture](../src/billing/lifecycle.rs) reads up to 64 audit
entries per page. Cellar commits the events, cursor and observation time
together. Inventory workers replay missed pages from Cellar in cursor order.
The PostgreSQL baseline rows still serialize retirement with new captures.
Large publications stage reservation pages below the 4 MiB request limit.
One decision applies all claims and LFS grace updates under the current
quota and custody fence. Rejected quota checks discard the staged pages.
After interruption, pages expire after one hour. The storage worker removes
up to eight expired pages per tick. Retry the entire publication.

A transfer reserves the receiver’s capacity and fences the sender together
before catalog publication. Verified receiver inventory permits release of
the sender’s claims. Recovery of a rejected transfer requires proof that the
catalog write can no longer succeed.

[Storage approvals](../src/cells/billing/review.rs) are imported one
manifest at a time. Cellar assigns a writer to each due month and retries
after one minute. A replacement must identify the same pending approval
whose clocks failed verification. The worker checks asset and Git evidence
against the inventory snapshot. Cellar commits both payers’ transfer time,
the retention certificate and the approval status together. A superseded
writer cannot publish its interval pages.

A worker claims one webhook event for five minutes. Failed reconciliation
retries after one minute. Duplicate events preserve the original deadline.

The [checkout worker](../src/billing/checkout.rs) uses Cellar for the owner,
customer, consent attempt, session and retry deadline. A completed setup
updates the SQL account for activation. If the worker stops after saving
confirmation, the next reconciliation retries that update without changing
the Stripe payment method again. An expired session requires fresh consent.

The [activation worker](../src/billing/activation.rs) reads approvals and
claims eligible payers in Cellar. The [Billing Cell](../src/cells/billing/service.rs)
stores the activation evidence, cancellation cutoff and export deadline.
Repository access checks use those dates. Usage queries still read a copy
in PostgreSQL. A pending update survives restart and the worker retries it
before processing new enrollments. Repeating cancellation preserves both dates.

PostgreSQL backups alone cannot restore this state. Restore the Cellar root
with the database. Never roll back to a worker that reads the SQL queue.
Period close saves certified quantities and the seal in Cellar. The
[issuer](../src/billing/collection.rs) checks sealed usage, request digests,
original attempt times and recovered line IDs in Cellar before dispatch.
A conflicting receipt or invoice holds the operation. The owner’s pending
status and the unresolved invoice alert read the same Cellar journal.
A successful invoice binding clears the alert for that period.
[Settlement](../src/cells/billing/settlement.rs) records payment state,
credit notes, refund links and dispute balances. The owner sees standalone
refunds net of any amount already represented by an active credit note.

Use the private management listener to stage one consistent snapshot.
Staging replaces the previous snapshot after verification, including its
historical Stripe evidence. Never stage a restored or older database over
the recovery copy.

1. Record the current collection status. Pause collection and wait for the
   acknowledgment. Leave any existing operator hold in place.
2. Run the copy from a host with the server configuration and management
   client identity.

   ```sh
   crab-server --config server.toml billing stage-cellar
   ```

3. Check the returned generation, table count, row count, parts, bytes and
   digest. The [importer](../src/billing/migration.rs) streams all 50 tables
   in primary-key order under repeatable read. It verifies each page from
   Cellar before publication. On interruption, run the command again.
   A retry starts a fresh generation. Identical source rows yield the same
   digest. The client timeout is one hour.
4. Resume collection only if this procedure established the hold and the
   evidence agrees. A collection hold allows usage and payment updates.
   Writes after the PostgreSQL snapshot require another copy.

Each page holds up to 128 parts and 512 KiB before request encoding.
Budget one Cell mutation and one verification read per page, plus generation
management and cleanup in batches of 128 parts. Allow room for both generations
and interrupted attempts. Replica and checkpoint traffic depends on the
Cellar storage backend. Staging does not switch database authority.

## Compare capacity reservations with Cellar

The capacity batch worker runs only in tests.
The comparison creates synthetic payers and
uses a disposable PostgreSQL 17 container and a local Cellar node with object
durability. It needs Docker and the embedded UI build. It uses no Stripe account.

Run from the repository root.

```sh
python3 crates/crab-server/tests/qualify_billing_capacity.py
```

To measure the same six workloads without Docker or a database URL, run
`python3 crates/crab-server/tests/qualify_billing_capacity.py --cellar-only`.
This reports Cellar medians without making a PostgreSQL parity claim.

To measure physical reservations through the Cellar client, run this
separate benchmark. It keeps each batch in the same payer and checks the
balance after each series of 256 batches. It reports throughput and latency
for 1, 16 and 128 keys with one or eight clients.

```sh
cargo test --release --locked -p crab-server --lib \
  cells::billing::tests::physical_capacity -- --exact --ignored --nocapture
```

To compare a change with an earlier Cellar build, save the earlier
`crab-server` release library test executable outside the build cache before
recompiling. Pass its path with `--baseline`. The runner alternates the two
builds within each profile and round, with a fresh PostgreSQL container per
run. A qualifying concurrent configuration must also match or improve the
earlier build's throughput and p99 for all six workloads.

Each row measures 512 operations after 32 warmups. Egress reserves 8 MiB.
An upload reserves 2 GiB, shrinks to 16 MiB and releases the ticket.
These are capacity decisions. The benchmark transfers no payload data.
The runner rotates three configurations through three rounds. Each comparison
uses a new database and pairs Cellar with PostgreSQL. It records host load
at the start of each run where available. Raw latencies are in microseconds.
To pass, one concurrent configuration must match or improve throughput and
p50, p95 and p99 latency in every workload using the three-run medians.

| Configuration | In-flight groups | WAL truncation threshold |
| --- | ---: | ---: |
| Serial | 1 | 128 pages |
| Concurrent | 2 | 128 pages |
| Concurrent with longer WAL | 2 | 2,048 pages |

The [batch worker](../src/cells/billing/batch.rs) combines up to 32 pending
reservations in one shared capacity Cell. Payer keys isolate limits and tickets.
Each member keeps its own receipt so a retry can arrive alone or in a new
group. Callers await the durable reply before submitting a dependent step.
When several callers wake together, the worker yields to collect both
egress and upload requests. It stops requesting extra yields at the
previous completion count or a 40 µs budget. The first yield applies to
all groups. Scheduler delays can exceed that budget. A small second group
queued during a direct upload can otherwise incur Cellar 0.4.0's 1 ms
follow-up wait. The worker still admits two independent groups.

Each group sweeps expired receipts once. Every member retains its own
digest, expiry, replay and rollback checks. Egress decisions still sample
the clock individually on admission.

Cellar serializes SQL mutations and replica uploads for each Cell. A second
independent group can enter while the first waits for durability.

Raising the write-ahead log (WAL) threshold defers blocking truncations that
can capture a full database image. It allows more temporary disk use.
Passive checkpoints and object durability remain enabled. The runner first
checks recovery after an abrupt process exit with the local replica removed.
These fixed thresholds reproduce the original experiment. The server uses
4,096 pages. Only the benchmark and crash fixture override that setting.

Each `group` line includes warmups. Divide requests by commits to get the
mean batch size. Mean times per batch cover routing into the Cell, the
transaction and the wait for Cellar's durability proof. `p99_gate_us` is
the 99th percentile of that wait per group, including scheduling delays.
One upload requires three separate decisions. Client p99 covers the entire
operation. Commit counts do not measure object requests. The local fixture
makes no cloud calls.

### Local batching results

Neither of these historical batching experiments passed the
PostgreSQL and previous-build checks together. Each experiment ran three
comparisons of three rounds each on a shared 12-core Mac with Cellar 0.4.0,
a SQLite development bucket and disposable PostgreSQL 17 containers.

The previous worker grouped follow-up uploads. The candidate also groups
egress requests. The table shows nine-run medians for eight clients.
Wait is the per-run mean time to release a group after the response is
ready. The first two values in each column are previous and candidate
Cellar. A third value gives the paired PostgreSQL result.

| WAL pages | Workload | Payers | Wait (ms) | Operations/s | Client p99 (ms) |
| ---: | --- | ---: | ---: | ---: | ---: |
| 128 | Egress | 1 | 14.5 / 13.3 | 380 / 501 / 175 | 96 / 118 / 166 |
| 128 | Egress | 8 | 17.3 / 20.9 | 346 / 271 / 214 | 116 / 139 / 142 |
| 128 | Upload | 1 | 13.1 / 17.5 | 150 / 122 / 62 | 162 / 288 / 363 |
| 128 | Upload | 8 | 13.6 / 19.0 | 149 / 108 / 66 | 179 / 296 / 254 |
| 2048 | Egress | 1 | 17.3 / 25.1 | 370 / 237 / 161 | 147 / 200 / 213 |
| 2048 | Egress | 8 | 21.6 / 18.4 | 276 / 337 / 206 | 152 / 148 / 159 |
| 2048 | Upload | 1 | 13.2 / 22.0 | 154 / 94 / 57 | 207 / 321 / 338 |
| 2048 | Upload | 8 | 16.1 / 17.3 | 133 / 114 / 76 | 229 / 293 / 298 |

The worker needed a median 68 commits per 544 concurrent egress decisions,
down from 74–92. The one-minute load at run start ranged from 22.18 to
35.44. Even unchanged upload code varied considerably. Fewer commits did
not reliably reduce wait or preserve throughput.

A separate experiment combined batching with compact reservation receipts.
The longer WAL matched PostgreSQL in one comparison but single-client
egress fell from 485 to 403 operations/s against the previous build. The
candidate retains the original receipt format. Production durability and
acknowledgment rules remain unchanged.

The [recovery test](../src/cells/billing/tests.rs) restored 64 outstanding
reservations after abrupt process exit and removal of the local replica.
It replayed resize and release receipts for eight completed uploads and
eight egress grants after their original one-second windows closed.

This local comparison excludes remote object storage and peer handoff.
Before cutover, also verify multipart recovery, storage claims, transfers,
month close, Stripe reconciliation and ledger restore against the current
billing fixtures. Keep the existing ledger until those checks pass.

## Verify against Stripe test mode

The full server tests use a disposable PostgreSQL database, a test API key and a
Stripe test account ID. Build the embedded UI and make `agent-browser`
available for the owner Billing and Plan smoke check. Give
`CRAB_BILLING_TEST_SECRETS` the directory of
`database-url`, `stripe-key` and `webhook-secret` files. Set
`CRAB_BILLING_TEST_ACCOUNT` to the account ID. Keep all files private.

To exercise checkout and invoice issuance without a database URL, provide
only the Stripe files and account ID. Use an isolated sandbox. This test
creates a customer, completes hosted checkout, drops the draft response and
pays the recovered invoice. It replays collection and checks that the
customer has exactly one invoice. The fixture supplies a completed service
month and runs the issuer without the server's period selection worker.

```sh
cargo nextest run -p crab-server --lib --locked --run-ignored ignored-only \
  -E 'test(cellar_checkout_confirms_consent_without_postgres)'
```

Run the full server tests with all three files.

```sh
cargo nextest run -p crab-server --lib --locked --run-ignored ignored-only --test-threads 1 \
  -E 'test(transfer_divides_certified_storage_and_delivery_between_payers) | test(immediate_restore_replays_both_epochs_after_new_writes) | test(deletion_replays_unprojected_git_and_assets_while_tombstoned) | test(stripe_checkout_activates_after_native_qualification) | test(stripe_test_checkout_shadow_delivery_and_settled_invoice) | test(stripe_test_clock_collects_crab_invoice) | test(expired_draft_attempt_without_a_stripe_match_stays_on_hold) | test(stripe_checkout_uses_the_native_owner_session) | test(mid_month_creation_rates_the_first_native_publication) | test(restored_storage_resumes_at_the_catalog_cutover) | test(retained_payload_baseline) | test(managed_import_bills_from_catalog_publication_and_replays_later_writes)'
```

Use a fresh database for the tenant test. Both activation fixtures approve
the same deployment with different evidence. The tenant fixture disables
the tenant, restores it, suspends the consenting owner and verifies that
enrollment waits until both the tenant and account are eligible.

```sh
cargo nextest run -p crab-server --lib --locked --run-ignored ignored-only \
  -E 'test(activation_waits_for_a_current_owner_and_an_enabled_tenant)'
```

For the hosted activation fixture, put the native Stripe CLI on PATH
(tested with 1.56.3). Use an isolated sandbox that allows CLI event
forwarding. The fixture starts a listener scoped to that test account
and `checkout.session.completed`. It captures the CLI signing secret in a
private temporary file. The owner opens Billing and completes Stripe's
hosted form.

The test requires the matching event in the ledger and the
payment method saved before replaying the event to check deduplication.
It verifies the automatic service start after
deployment approval, both native baselines, and a drained shadow transfer.
The owner sees the active state after returning to Billing.

Use a fresh database for each payment recovery fixture. The first uses the
same CLI and browser as the activation test. It forwards the failed and
paid events and pays the original sandbox invoice with a Stripe test card.

It checks the warning before consuming the failure event and verifies
the paid result in invoice history. The second opens the invoice from
Billing and completes the [Stripe test 3D Secure challenge](https://docs.stripe.com/testing).
It withholds the specific action event until after payment and checks
that a stale payment request refreshes the ledger.

The third uses the
[customer portal](https://docs.stripe.com/customer-management) to replace a
declined default method, retries the invoice without specifying a card and
checks the payment intent against the new default. Both need agent-browser.
Enable payment method updates in the test portal before running the third
fixture. Check the merchant name displayed by Checkout, the portal, invoice
and authentication prompt against the approved customer-facing identity.

```sh
cargo nextest run -p crab-server --lib --locked --run-ignored ignored-only \
  -E 'test(stripe_hosted_invoice_recovers_a_declined_payment)'
cargo nextest run -p crab-server --lib --locked --run-ignored ignored-only \
  -E 'test(stripe_invoice_action_survives_misordered_notifications_and_stale_payment_link)'
cargo nextest run -p crab-server --lib --locked --run-ignored ignored-only \
  -E 'test(owner_replaces_the_default_payment_method_in_stripe_portal)'
```

The mid-month fixture creates a managed repository with an initial README,
retries the same request, and renames the repository. It replays the native
Git publication from the empty baseline. The fixture moves the recorded
instants into a completed month and compares the certified byte-seconds with
the real encoded Git pack size.

The transfer fixture uses two organizations with the same owner and separate
Stripe customers. It reads the same blob before and after transfer, publishes
a new Git file and attachment under the receiver, and checks the actual
download bytes and certified storage byte-seconds for each payer.

It settles two Stripe test invoices for the closed storage period and checks their status
through each organization's billing API.

The restoration fixture deletes and restores a repository with a native Git
pack and attached discussion bytes. It publishes a file and another
attachment immediately after restoration and proves that both followers replay
the writes. The fixture moves the catalog cutover times into a completed
period and verifies that storage charges exclude the deleted interval.

The import fixture rejects a clock after inventory completion and corrects a
pending audit through private management before verifying exact byte-seconds.
The retirement fixture deletes a repository before either follower has seen
its first file or attachment.

It verifies that both followers finish the
retired scope even if a restore attempt saved the anchor and then hit a
catalog name conflict. A second fixture restores immediately, writes a new Git file and attachment
before the workers run, and verifies the retired and restored positions
independently.

The billing fixture creates and expires a real Checkout setup session, resumes setup,
and uses Stripe's sandbox card to collect a test invoice. It sends a body
through the shadow meter, seeds earlier storage observations and delivery
attempts, and creates both certificates for the exact `$371.50` invoice.

An authenticated browser verifies the storage total and paid invoice on
Billing and the accepted rate revision on Plan.
It verifies the test-mode Portal session and submits a
Stripe payment event to the inbox twice with a local test signature.

The HTTP fixture drives a native owner session through Checkout and checks the ledger
against exact archive, raw blob, range, inline image, dataset and signed
catalog S3 bytes. HEAD and preparation responses contribute zero. It also
checks the Iceberg table bucket gate, mirrors a published discussion
attachment, and verifies baseline recovery after its object becomes
available again.

It exercises two release references sharing one
object, retries projection after lost origin evidence, and checks that
the object remains retained until its last reference is removed. A signed S3
write publishes a numbered Git receipt. The test verifies that the payload
baseline preserves the matching root and committed ref head.

Two later S3
writes use the same LFS payload before the worker runs. The test checks that
the replay opens one interval at the first write and keeps the earlier
reachable payload retained. It deletes and
restores the repository between two capture passes, then checks that both
inventories keep the old retired baseline and capture the new epoch.

It then checks that a pending Git publication prevents a checkpoint from
writing its root. After the gate clears, the fixture verifies the checkpoint
receipt against the provider. It discards the acknowledgement for the next
checkpoint and checks that the worker recovers and replays it after the
intervening Git publication.

A second sweep leaves the replay cursor and
interval evidence unchanged. The fixture also interrupts a checkpoint before
the root write and checks that recovery completes the reserved conditional
write before admitting another Git publication. The historical payload fixture
queues a retirement through private management, interrupts it after the fence
write, and verifies that the worker resumes it.

The LFS interval closes at the
replacement step and the origin object remains readable.
It also verifies that cancellation preserves
downloads during export, rejects writes and repository creation, and closes
repository access at the deadline while keeping Billing available. The invoice
fixture crosses the cancellation and export deadlines in one response and
checks both terminal byte counts.

During collection, it discards successful
Stripe replies for the draft, all three lines, and finalization. A fresh
worker checks Stripe after each simulated expiry and recovers the same
invoice, which settles for $371.50 and appears in the owner's Billing page.
A separate sandbox fixture verifies that an expired journaled draft request without
a matching Stripe invoice stays on hold.

The invoice fixture also repairs a Git publication
on an in-memory object store, verifies that PostgreSQL holds the prepared
checkpoint and ref frontier, and replays the committed activation after
removing the provider records.

It verifies issued and
voided credit notes, a refund linked to a credit note, a standalone refund
and a disputed payment for a second organization. It covers missed webhook
reconciliation, duplicate delivery and separate invoice history for both
payers. Continuous retained-storage coverage requires separate qualification.

The payload baseline fixture retains a Git LFS object only through a
historical checkpoint. It interrupts capture by removing that object from
the test store, then restores it and verifies cursor recovery, exact LFS
and Xet totals, and exclusion of an unreferenced LFS upload.

The companion `retiring_xet_claim_preserves_sibling_capacity_and_download` fixture replaces
the catalog before capture, retires its historical reference, then verifies
the sibling's claim, payer balance and byte-identical HTTP download. Run each
fixture with a fresh database.

The automatic collection fixture attaches a separate Stripe test customer to a
Test Clock, saves a sandbox payment method, and seals a period from certified
test input. Advancing the clock past the issued invoice's next payment attempt
collects the $39.00 invoice. The test checks `paid` in both Stripe and the
authenticated owner invoice API.
[Stripe Test Clocks](https://docs.stripe.com/api/test_clocks/advance)

### Verify billing on AWS S3

Run this qualification with the same disposable PostgreSQL and Stripe test
configuration and an authenticated AWS profile. Store the evidence on the
mounted workspace volume.

```sh
python3 crates/crab-server/tests/qualify_billing_s3.py --profile "$aws_profile" \
  --region us-west-2 --evidence-dir "$run_directory"
```

The runner builds the test binaries before provisioning the private,
versioned bucket or exporting temporary AWS credentials. It verifies two
distinct versions of a disposable object, runs the prebuilt tests, then
removes the bucket and its object versions.

It keeps the build log, test
output, and resource receipt. If cleanup is interrupted, repeat the command
with `--cleanup` and the same evidence directory.
[Nextest build reuse](https://nexte.st/docs/ci-features/archiving/)
[AWS S3 versioning propagation](https://docs.aws.amazon.com/AmazonS3/latest/API/API_PutBucketVersioning.html)

The fixture checks the actual S3 versions for three Git activations, three
checkpoints, and the three root changes in one managed history retirement.
Independent S3 writes bracket the measured changes on the provider clock.
The fixture drops one checkpoint acknowledgement and verifies that recovery
retains the original commit time.

Billing must replay all nine steps in
native order and persist the capture retention floor. The fixture ages the
retirement and interrupts the managed sweep after fence publication. The
replacement waits for exclusive admission, resumes the saved sweep, and
releases that fence.

The fixture checks that a retired history key disappears
from current reads, its recovery version remains readable, and a retained
repository file still opens.
The LFS fixture negotiates a previously retired object's reuse and confirms
that the active upload claim defers reclamation.

After the fixture ages that
claim, the sweep removes the retired LFS object from current reads and opens
its original recovery version. The current LFS object stays readable.
Managed Git LFS and catalog S3 uploads record their claims before writing to
the bucket.

The repository worker handles abandoned uploads independently of
history retirement. After both the claim and the current object are 24 hours
old, it checks the current Git root and publication sequence against the
completed billing projection. It checks for a retained interval in every
payer epoch at that placement.

It rechecks the object under exclusive
repository admission before removing it from current reads. An already
missing object clears the claim, and an object that is still too fresh is
retried later. Abandoned uploads do not enter billable retained storage.
The versioned S3 test uploads through the native Git LFS endpoint.

It verifies that a fresh object, an active writer, and a stale projection each
defer expiry. An aged unlinked upload disappears from current reads while
its original S3 version remains readable. The fixture changes neither the
native Git root nor the retained LFS inventory.
The two-payer fixture transfers a repository between private organizations
with the same owner.

It reads back the exact catalog version that published
the transfer and the exact version of a discussion attachment. An unsigned
request for that existing attachment returns HTTP 403. The fixture derives
Git storage from native inventory and S3 object lengths, and delivery from
the actual HTTP response bodies before and after the transfer.

The fixture replays those measured delivery receipts and Git lifetimes into
a closed test calendar. It preserves the original terminal delivery rows and
keeps the attachment's real retention clock.

It verifies both sealed totals
while Stripe collection is paused, then collects two distinct sandbox
invoices and checks the amounts in the owner API. The deployed service still
requires a full calendar cycle, independent asset and Cellar catalog commit
clock evidence, and infrastructure access qualification.
