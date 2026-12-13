# Fully managed Crab Server billing

Proposed design and implementation plan. Audited against `origin/main`
at `070742908bb` on 2026-12-11. Rates, deployment and payment policy below
are pilot proposals.

## Implementation status

Crab Server has an opt-in Stripe test-mode integration, PostgreSQL storage,
owner-only billing views and payment actions, and pageable invoice and usage
APIs. Owners can page through invoice history and expand the repository
breakdown for a specific UTC month. Open invoices refresh while visible.
Billing identifies the oldest unresolved service month even when a later
invoice has been paid. It separates incomplete or quarantined usage,
verified months awaiting invoicing and Stripe reconciliation. The notice
clears when that month has an invoice or a confirmed zero charge.
Owners can resolve an open invoice from either list. Crab retrieves its
[hosted payment page](https://docs.stripe.com/invoicing/hosted-invoice-page)
only after checking the payer and current invoice. Reconciliation inspects
the [default InvoicePayment](https://docs.stripe.com/api/invoice-payment/object)
and its PaymentIntent so delayed notifications do not hide a decline or
customer authentication request. Payment and service status remain separate.
The overview shows current-month download and storage observations,
remaining allowances and a provisional pre-tax subtotal when both meters have
enough evidence. It shows the latest verified month separately. The
read-only estimate uses projected payload and asset lifetimes and the same
rating function as period close. Git/LFS, raw browser
files, inline images, dataset downloads, archives,
release assets, attachments and catalog S3 delivery observations complement
point-in-time Git/Xet/LFS observations from native integrity scans. The
delivery meter records successful payloads and excludes preparation responses.
Private management binds an independent enrollment audit to a deployment
fingerprint. A hosted deployment must report a known source revision. The
binding includes the build target, profile, features and embedded UI manifest
reported by `cells runtime`. The independent audit records the exact image.
Checkout completion and activation both require the authorizing
owner to remain eligible in the bound tenant with an unsuspended account.
After Stripe confirms a payment method, the activation worker
revalidates the consenting owner's authority, private catalog placement,
and both native storage baselines. It binds the initial source cuts and
service start in one ledger transaction at a drained delivery boundary.
A native Git publication records its payer, placement, sequence and immutable
run identity before releasing its recovery pin. The receipt binds the actual
activation used by publication or repair to the canonical committed transaction
bytes and the provider's reported version, ETag and Last-Modified. It also
records the independent timestamp of the matching committed marker.
Before a managed ref activation can become visible, Crab saves the prepared
checkpoint root and both sides of each edited ref head in PostgreSQL. Only
the activation that actually committed can join this capture to a numbered
receipt.
Native asset transactions record ordered release asset attachments and
retirements, plus discussion attachment publication, including issue transfer
copies. A bounded background follower
mirrors those receipts into PostgreSQL and detects gaps or divergent replay.
It also records an initial asset baseline at one receipt head and catalog
placement, with the origin key and metadata for each retained reference.
The asset projector replays the ordered suffix into reference intervals.
Release attachment and removal update the affected reference without
duplicating the underlying object, and the interval updates and cursor
commit together. The shadow intervals use source sequence.
The native organization audit records the affected repository ownership
epochs for managed deletions and restorations. A follower replays the durable
chain even when both operations occur between scans. Deletion marks the old
asset and Git/Xet/LFS baselines retired. The retention worker can still
replay a lagging retired baseline through the Git and asset heads sampled
while the repository is tombstoned. It saves a terminal witness only after
both projections match those heads. Storage certification requires that
witness for each retired scope. Restoration prepares the new
baselines before the repository is writable when the retired projections
match the native heads.
The billing worker records an initial physical Git/Xet/LFS inventory from
the current ref view and retained checkpoints, pinned to one native root and
catalog placement. Each inventory persists its source cursor, canonical root
bytes, and the committed side of every captured ref head. A Repository Cell
read checks the publication sequence before and after capture and defers while
a write is pending. The ledger also requires the publication's verified
provider observation at that position. The inventory excludes unreferenced
LFS uploads and counts shared physical keys once.
For publications at an unchanged checkpoint root, the worker replays the
numbered activations against the anchored ref heads. It verifies the old and
new committed frontiers, inventories the exact retained payloads, and commits
physical object interval changes with the replay cursor. Replaying the same
object under another ref preserves its original interval while it remains
retained. The interval boundaries remain in publication sequence.
Managed checkpoint and repack publishers now stage the exact predecessor and
candidate roots before reserving the native repository publication position.
The Repository Cell serializes the root change with Git publication and
releases the reservation after the provider receipt is durable. The billing
worker and write entry point can recover the exact reserved CAS and mark
recovered observations for separate timestamp qualification.
The projector can now apply a checkpoint receipt at its recorded Git position
when both native observations agree. It can then replay later Git publications
against the new root even if origin has already moved again. Each Git or root
change owns a separate interval step and a durable source identity. Checkpoint
replay also verifies that the retained heads resolve to the same refs on both
sides of the root change.
The private managed history command queues the exact fence entry, history
replacement, and fence release for a confirmed root. The worker resumes the
queued operation from provider and native receipts. Fence entry and release
preserve the payload set. The interval projector applies the replacement at
its own sequence and acknowledges the operation after replay reaches release.
After replay, the worker releases obsolete browse and ref-capture references
under exclusive repository admission. The operation retains origin bytes and
prior billing evidence for later physical reclamation.
The CLI and managed worker share the repository-local GC planner and executor.
The planner authenticates current Git, retained history, catalog, browse and
active reader roots. The managed worker uses a 24-hour grace period after both
retirement and capture pruning. It saves the exact sweep fence and release
before publishing the fence, then rechecks provider identity, size and age
before each delete. A replacement resumes from the saved plan and receipts
after obtaining exclusive storage admission. Expired leases retain their normal
quarantine, and active reader claims defer completion.
For repository-local LFS, reclamation uses the verified provider incarnation of
the lifetime closed by the retirement. It preserves later references, protects
newly uploaded or reused objects through a renewed 24-hour upload claim, and
holds shared admission through LFS delivery and publication.
For Xet, the same interval proof releases only the retiring repository's
reservation after grace and reader drain. An ordinary checkpoint can retain
the catalog after a branch rewrite. Only retirement of the last retained
catalog reference qualifies the key. Sibling claims preserve the payer's
balance. Physical cleanup of global shards and xorbs requires separate
storage-root-wide proof of retained references, readers and pending writers.
Period closing checks certified source totals against the union of physical
retention intervals and terminal delivery checkpoints. PostgreSQL serializes
admission with period close for the payer. A request samples the database
clock after acquiring that lock, and closing checks terminal delivery evidence
again after acquiring it. Owners can schedule cancellation at the UTC cutoff.
Private management can pause or resume Stripe draft collection. The pause
waits for active draft reconciliation and leaves usage ingestion running.
Billing shows the deployment's collection hold to owners with activated
billing while preserving their usage and issued invoice history.
Private management can set a shared outgoing byte rate for each billing
account. PostgreSQL serializes reservations per organization in fixed UTC
seconds. A grant expires by the end of that second. The metered response
checks the database service cutoff before sending, including after a wait.
Only emitted payload reaches delivery checkpoints. Free exports share the
rate without contributing to charges. Test accounts with no configured
rate remain unshaped. See [outgoing traffic limits](../crates/crab-server/docs/billing.md#limit-outgoing-traffic-for-an-organization).
[Shared upload limits](../crates/crab-server/docs/billing.md#limit-uploads-for-an-organization)
bound active body reservations and concurrent uploads for Git receive,
LFS, release assets, discussion attachments and catalog S3. Multipart
parts retain their allocation between requests until provider cleanup.
The hourly S3 sweep retries interrupted aborts and completed sessions
independently after writers drain. It preserves completion ETags until
expiry. An expired empty ledger entry can be removed after excluding
concurrent writers. Active reservations survive a worker crash until
reviewed. Private `billing recover-upload` binds an audit digest to the
stopped worker, attempt, payer, reserved bytes and multipart session.
Recovery releases an ordinary ticket after external fencing and cleanup.
Bound parts retain their byte reservation through provider reconciliation.
Generated publication scratch, provider lifecycle policies and
deployed multi-replica qualification remain open.
Delivery attempts carry the metered surface, version, and placement generation.
Private management records the independent delivery-route audit for an exact
payer and past service window. The worker freezes admission to that window
after all relevant attempts are terminal and supported. It streams the
immutable attempts to build the certificate, which binds the audit digest,
window, attempt identities, and actual byte totals. An empty audited window
can certify zero. A stale attempt holds the window open until private
management records an independent review of the fenced checkpoint. Only
the confirmed bytes can enter the certificate. Each waiver digest is bound
to its attempt in the delivery evidence. Ambiguous activation overlaps and
unsupported meter revisions still block certification.
The test plan pins a 30-day read-only export deadline, records export traffic
outside invoice usage, and checks the deadline on managed reads.
Private management accepts a retained-storage audit manifest with paired
payload and asset baselines, exact source positions, and independent asset and
retirement clock evidence. Approval checks live native heads for the listed
repositories. The worker resolves Git and root clock observations, pages
retained intervals as of those positions, and unions overlapping lifetimes by
physical provider and key before certifying byte-seconds. Conflicting custody
observations hold the period.
Older checkpoint receipts with unproven ordering remain held. Storage coverage
requires a baseline by activation or period start, or a verified empty
inception. Before a fresh managed browser repository becomes writable, Crab
checks its dedicated origin, empty Git root and native asset state. The ledger
saves both empty baselines and their inception in one transaction. Billing
starts that repository's usage at the first qualified retained-object change,
including an initial commit from the creation form. An audited restoration
reopens storage at the qualified catalog event when the restored baseline and
retired epoch's final Git and asset inventories match. Crab verifies both
native positions, ref heads, physical object identities, and asset references.
The deleted interval contributes zero. The restore request durably pins the
tombstoned Git root, ref heads, and asset position before publishing the new
catalog epoch. The worker finishes the retired projections at that cut and
rechecks the original provider objects before completing both restored
baselines. Post-restore writes can arrive while either inventory is pending
and replay from the saved cut. A missing anchor, missing historical baseline,
or incomplete provider verification keeps billing on hold.
Managed Git imports pin the initial inventory before catalog publication.
The catalog records the publication with the readiness change. The worker
inventories the pinned refs and replays subsequent writes, while storage
certification starts the imported inventory at the independently qualified
publication time. An unpublished import never enters that payer's certified
inventory. A private repository can transfer between active billing
organizations on the same managed placement. Crab pins the native Git and
asset positions before the ownership CAS and records both payer epochs in
one catalog audit event. A single pending preparation per repository binds
the expected catalog revision and the receiver's storage reservation.
The copy waits for earlier reservations under both payer locks. Preparation
freezes new claims and releases for the sender's ownership epoch. To reopen
that epoch after a failed attempt, the worker must replay the sender's audit
and prove the original write cannot still commit. If the revision has not
advanced, it conditionally fences that attempt under the ownership lease,
preserving the offer. For a committed transfer, the worker closes the
sender's inventory, verifies
custody, and starts the receiver's inventory at the same qualified time.
Downloads use the payer that owned the repository at admission. Physical
moves between placements still need a qualified cutover. Independent audit
evidence supplies asset commit times and the catalog lifecycle boundaries.
Crab keeps the first durable observation of these receipts in PostgreSQL.
Storage approval and certification both reject review timestamps outside the
native recorded time and that observation. Completed import inventory supplies
the corresponding upper bound for imported repositories. Operators can replace
a pending audit that fails these checks. Valid pending audits and certified
audits remain immutable.
Managed repository authorization compares the runtime origin and placement
generation with the current catalog before admitting payload traffic.
An isolated versioned AWS S3 run in `us-west-2` verified three native Git
activation receipts and six root transitions against exact S3 versions. Billing
replayed all nine changes in order, kept the original clock after a lost
checkpoint acknowledgement, and applied the history-retirement job. A fenced
repository sweep hid retired history from current reads and verified its S3
recovery version and a retained file before removing the test bucket. Managed
history reclamation also covers exact retired LFS object versions. The
repository worker expires recorded, unlinked LFS uploads independently of
history retirement. Provider evidence for asset and catalog commit clocks,
production deployment and cost qualification, and reclamation of shared Xet,
remaining staging and other payload families remain open.
[AWS S3 billing qualification](../crates/crab-server/docs/billing.md#verify-billing-on-aws-s3)
The two-payer qualification on versioned AWS S3 also verified a transfer's
fixture catalog version, retained Git bytes and a discussion attachment.
It matched authorized HTTP payload bytes to each payer's ledger and rejected
an unsigned read of the attachment at the origin. The fixture replayed the
measurements into a closed test calendar, sealed both periods with collection
paused, and then verified two distinct paid Stripe sandbox invoices in the
owner API. The full calendar cycle on the intended deployment remains open.
The Stripe fixtures seed earlier source observations and generate both period
certificates before checking issued invoices through the owner API. A separate
customer on a Stripe Test Clock exercises
automatic collection of a one-off Crab invoice and confirms that the owner
sees the settled status.

The collector records the request digest and first-attempt time for draft
creation, each invoice line, and finalization before contacting Stripe.
Replacing the worker preserves those records and the Stripe draft ID.
After an ambiguous reply, the worker checks Stripe for the intended effect
and can advance after the safe retry window only when Stripe proves the
operation took effect. A database restored to before the first attempt
still needs the separate restore reconciliation described below.
The Stripe sandbox fixture discards the reply after each of the five accepted
mutations and replaces the worker between attempts. It ages each ambiguous
journal entry and verifies that one invoice with the expected three lines
reaches the owner's Billing page. A separate fixture verifies that an expired
journaled draft request with no matching Stripe invoice stays on hold.
Private management can reconcile a finalized Stripe invoice or a held draft
after a ledger restore. The command checks the restored payer's sealed period,
the original Stripe invoice intent and exact lines before restoring the
binding. It uses the normal payment and adjustment reconciliation for issued
invoices. For a draft it records the original Stripe item IDs so a removed or
changed item blocks collection after resume.
PostgreSQL 17 backup fixtures restore a sealed ledger from before the
Stripe requests. One recovers the paid sandbox invoice and credit note in
the owner API. The other adopts a partially populated draft, holds after
an external line edit, and adds the remaining usage line after the original
item is restored. Repeating recovery and resuming collection leaves one
Stripe invoice for each customer.

The managed billing worker samples durable coverage, delivery, webhook and
invoice ages for private Prometheus metrics. The Helm chart includes alerts
for these backlogs, storage capture failures, Stripe evidence conflicts and
stale sampler replicas. Rule tests verify release-level deduplication, isolation
of overlapping Helm release names and stale-replica suppression. A PostgreSQL
17 fixture verifies the sampled ages on the private management endpoint and
confirms that reconciliation clears the unresolved operation age.
The native process drill on build
`579b4bdf9b2` restored a pending locally signed Checkout fixture and collection
hold after forced shutdown. The retried event produced one ledger row.
Prometheus scraped over mutual TLS and Alertmanager delivered both firing
and resolved notifications for that backlog to a loopback receiver.
Repeat on the release build with cluster discovery and the on-call route.
The Helm chart can render Stripe test billing against a dedicated Secret.
It uses the deployment's browser URL for Stripe returns and mounts only the
three billing credential files in the server container.

Billing configuration rejects the Hub listener, standalone S3 gateway, and
CDN delivery configuration. The HTTP composition excludes OCI and package
protocol and management routes on a billing deployment. Qualification still
requires proving that no separate infrastructure grants direct data access.

Billing deployments also disable the Iceberg catalog REST API, browser table
API, maintenance worker, and the catalog S3 listener's dedicated table
storage. The S3 listener continues serving repository files. Iceberg
qualification requires a table object retention and delivery source.

Stripe notifications and periodic reconciliation preserve invoice linkage for
credit notes, standalone refunds and disputes. Billing shows successful
standalone refunds separately from credit notes, along with dispute status
and amount. The ledger records dispute balance movements without changing
invoice totals or service access.

The current main branch adds Hugging Face Xet file copies and additional
deduplication. The retained-storage producer must account for those copies
using their committed references and actual physical placement. A copied file
can keep a physical object retained after retirement of its original reference.

[Stripe test and deployment setup](../crates/crab-server/docs/billing.md)

## Product contract

Crab operates the server and owns the object storage, network and backups.
An enrolled organization pays one monthly USD invoice in arrears. Users, service
accounts and CI share its allowance. Organization owners manage payment and
see usage. Current repository grants still authorize work.

| Invoice line | Pilot terms |
|---|---|
| Crab Team | $39 per organization per month |
| Retained storage overage | First 250 GiB-month included, then $0.05/GiB-month |
| Download overage | First 250 GiB included, then $0.08/GiB |

The storage meter covers committed repository payloads, including Git packs,
Git LFS objects, native Xet objects, and committed release assets and
attachments. Count distinct physical objects within the payer's storage
scope, using their stored size after compression and deduplication. History
counts while retained. Internal metadata, caches, backups, replicas, staging,
abandoned uploads and unpublished objects are service costs. Uploads, ordinary
API operations and included background work have no separate invoice line.

The download meter covers repository payload bytes emitted by the final
customer-facing Crab endpoint. It covers Git fetch/clone payloads, LFS and Xet
content, catalog S3 downloads, archives and assets. It includes bytes emitted
before an interrupted response and bytes emitted again on a range retry. HTTP
headers, error bodies, HEAD responses, redirects and origin-to-edge traffic
contribute zero. The organization supplying the repository pays, regardless of
the reader's account or credential.

Pilot with private, organization-owned repositories in one managed region and
one qualified object-store profile. Use AWS S3 as the initial qualification
target. Close the paid deployment's bypass paths with enroll-time and runtime
placement policy. Serve file downloads through the metered Crab origin.
Static assets may use ordinary CDN delivery. Qualify a CDN data path before
turning it on for billed content. CloudFront documents that standard and
real-time access logs can omit requests. Use them for cost reconciliation.
[CloudFront logging](https://docs.aws.amazon.com/AmazonCloudFront/latest/DeveloperGuide/AccessLogs.html)

## Current boundaries and planned ownership

| Existing boundary | Billing implication |
|---|---|
| [Catalog record](../crates/crab-server/src/catalog/mod.rs#L100) persists the repository UUID, placement generation, physical prefix and ownership epoch. [Transfers](../crates/crab-server/src/catalog/transfer.rs#L317) change the owner and epoch together. | Resolve payer from current catalog authority. Persist attribution at event time. The archive of usage survives rename, deletion and a future ownership transfer. |
| [Repository ownership](../crates/crab-server/src/repository/mod.rs#L188) distinguishes owning organization from the organization whose authority a personal fork inherits. | Enroll using the owning organization and a verified managed placement. A namespace string or source organization's grants cannot assign a payer. |
| [HTTP composition](../crates/crab-server/src/server/http/mod.rs#L14) has an outer browser/Git boundary and in-process GitHub delegation. [ObservedBody](../crates/crab-server/src/metrics/mod.rs#L511) tracks an in-flight size estimate. | Carry a typed billing binding out of repository admission. Install one payload observer at the customer-facing boundary. Keep Prometheus for operations. |
| [Git upload-pack](../crates/crab-server/src/git/mod.rs#L226), [LFS](../crates/crab-server/src/git/lfs/mod.rs#L404), [asset delivery](../crates/crab-server/src/api/artifact_content/delivery/mod.rs#L165), and [catalog S3](../crates/crab-server/src/s3/mod.rs#L106) have distinct adapters. The standalone S3 gateway has a separate configuration and keyspace. | Add catalog S3's response adapter explicitly. Keep the standalone gateway and direct cloud grants outside the pilot deployment. Attribute the outer response on delegated or peer-forwarded requests. |
| [Hub listener and routing](../crates/crab-server/src/huggingface/mod.rs) and [Xet CAS chunk delivery](../crates/crab-server/src/huggingface/xet/reconstruction.rs) add alternate Git, LFS, content and Xet transfer paths. [OCI and package protocol routers](../crates/crab-server/src/server/http/mod.rs) are merged outside the browser middleware. | The pilot exposes native Git, native LFS/Xet, browser downloads and catalog S3 only. Gate the entire Hub listener, OCI and all package registry surfaces, including management writes, in the paid deployment until their source coverage is qualified. The browser middleware alone cannot enforce that policy. |
| [Native Cellar](../crates/crab-server/CELLAR.md#object-storage-layout) owns repository and collaboration durability. The [managed API types](../crates/crab-auth/src/managed/operations.rs#L71) describe usage reports. | Keep billing policy in `crab-server`. Reuse native publication identity, authorization and replay patterns. The managed report schema alone supplies no billing observations. |

Add a private `crates/crab-server/src/billing/` owner for payer binding, event
ingestion, rating, billing API and Stripe transport. Use one managed PostgreSQL
ledger for reconciliation across producers, concurrent workers, uniqueness
constraints and financial retention across repository restores. Cellar and the
catalog remain authoritative for repository state. Stripe remains authoritative
for invoice collection and payment state. Validate the PostgreSQL client
choice against the workspace dependency policy before implementation.
[PostgreSQL conflict handling](https://www.postgresql.org/docs/current/sql-insert.html)

```mermaid
flowchart LR
    Pull["Authorized Git, LFS, Xet, browser, or S3 delivery"] --> Egress["Metered Crab response"]
    Repo["Verified repository publication and retention"] --> Retained["Retained-object changes"]
    Egress --> Ledger["Crab billing ledger"]
    Retained --> Ledger
    Ledger --> Estimate["Owner usage and estimate"]
    Ledger --> Close["Period close and invoice reconciliation"]
    Close --> Stripe["Stripe draft and payment collection"]
    Stripe --> Events["Verified webhook inbox"]
    Events --> Ledger
```

## Metering and period close

### Attribution and durable records

Use an explicit enrollment record keyed by organization UUID. Managed placements
start with a dedicated Crab-owned storage root and catalog-issued repository
prefixes. Bind each record to an owning organization, repository UUID,
ownership epoch and placement generation. Keep billing and private storage
credentials in the service. A private transfer between active billing
organizations on the same placement uses one catalog ownership cutover and
two independently attributable storage scopes. Managed forks stay within one
payer. Moving custody across placements requires separate qualification.

| Ledger entity | Key and purpose |
|---|---|
| Billing account | Organization UUID, unique Stripe Customer in the configured account and mode, immutable accepted plan revision, service state and activation time |
| Usage sources | Repository UUID, ownership epoch, placement generation, source sequence and committed occurrence time. Preserve provenance after repo removal. |
| Delivery attempts | Unique attempt ID, fixed attribution, confirmed cumulative checkpoints, terminal totals and completeness status |
| Storage projection | Physical object identity and billable intervals. Track retention transitions and source cursors for replay. |
| Billing period | Organization and UTC period start. Store source watermarks, rated lines in integer cents, digest, and a unique invoice intent derived from the merchant mode, payer and period. |
| External operations | Durable request and response state, operation ID, immutable parameters and Stripe ID when known |
| Webhook inbox | Configured Stripe account/mode and event ID. Store a minimal verified envelope and a processing checkpoint. |

Accept duplicate source IDs with identical payloads. Quarantine mismatches and
sequence gaps. Transactionally update source offset and projection so consumer
restarts replay correctly. Leave rated periods immutable and post audited
adjustments against the original invoice.

Maintain an allowlist of paid read and write capabilities at deployment and
repository enrollment. Derive it from the listeners, configured adapter
bindings and available producer versions. Read admission treats missing or
incomplete placement evidence as a retryable failure on paid routes. Default
new paths to ineligible until an explicit coverage decision. A purchase can
activate only when every enabled source passes the same versioned coverage
check. Re-evaluate that check on configuration changes and rolling upgrades.
Keep unmetered pilot features unreachable through alternate public hosts,
reverse proxies and peer delegation.

### Retained storage

Create one replayable source for committed publication and retention changes.
Use native publication/retirement receipts to pin the previous and next retained
root identities. A billing worker derives object additions/removals from
verified roots and provider sizes, outside the Git write path. Coalesce
committed changes incrementally and share the canonical Git/Xet/LFS
retained-root readers with this worker. Capture initial baselines under a
pinned catalog and repository generation before enabling billing on an
existing hosted repository. Give billing sources a durable cursor and retain
the size/identity evidence until consumed. Keep the Git and GC admission rules
with their existing owners. Work through pages and persist progress. Reconcile
against provider inventory for physical costs and drift. A live bucket listing
can include uncommitted objects and is unsuitable as the sole billable source.

The Git receipt's Cell acknowledgement time can lag storage visibility during
owner handoff or repair. Certify interval boundaries using the authoritative
publication or retirement commit evidence and its exact retained-root pair.
Hold certification when reclamation or restoration removed that evidence.
Identify the exact qualified placement and immutable object for each verified
reference. The ledger unions overlapping reference lifetimes for that pair
within a payer. Conflicting encoded sizes hold the period for review.

Native pushes update ref heads through the transaction record's conditional
transition to committed. An ordinary push can leave the checkpoint root
unchanged. The shadow receipt captures the activation's canonical record
and provider metadata from one read, validates the immutable marker, and
replays the persisted observation when recovery resumes pin cleanup. The
marker can be created after the transition. The staged checkpoint and dual
ref heads capture the exact prepared frontier, including after repair. A
capture without a matching committed activation confers no charge. Before
rating, verify the provider clock, reconcile checkpoint changes concurrent
with publication, and retain referenced-object evidence through projection.
History retirement has a separate commit point at the checkpoint root's
conditional replacement. Record entry into and exit from the GC fence in
the same ordered root chain. Only the history replacement changes the retained
payload set. Keep the predecessor's immutable objects available until its
interval step is committed, including when the sweep resumes after a restart.
A restore, copy, or missing provider version holds the affected interval
until independently reconciled. Qualify the version and clock of the exact
conditional write used to commit each transition. S3 uses multipart initiation
time as the creation time, so a multipart payload's `Last-Modified` cannot
establish when its Git or history transition became visible.

The AWS deployment uses bucket versioning. Its workload role may read the
committed version of repository root keys for billing. Noncurrent repository
objects follow the configured recovery window, which defaults to 90 days.
Treat those versions as provider storage cost and
measure them separately from the customer's retained byte-seconds. Retirement
candidate checks must precede any delete that would hide the current version.
[AWS deployment policy](../crates/crab-server/deploy/terraform/aws/main.tf)
[Deleting S3 object versions](https://docs.aws.amazon.com/AmazonS3/latest/userguide/DeletingObjectVersions.html)

[Capsule transaction commit](../crates/crab-write/src/capsule_protocol.rs)
[S3 conditional writes](https://docs.aws.amazon.com/AmazonS3/latest/userguide/conditional-writes.html)
[S3 object timestamps](https://docs.aws.amazon.com/AmazonS3/latest/userguide/UsingMetadata.html)
[S3 object version and last-modified metadata](https://docs.aws.amazon.com/AmazonS3/latest/API/API_GetObject.html)

An asset receipt's `recorded_at_ms` comes from the server clock sampled before
the native transaction runs. Its digest proves the reference change and
sequence. The timestamp still needs evidence of when the commit became durable.
The payload object's creation time can precede attachment by an arbitrary
interval. [Native transaction clock](../crates/crab-server/src/cells/application.rs)
[Asset retention receipt](../crates/crab-server/src/cells/repository/asset_retention.rs)

| Change | Native owner to extend |
|---|---|
| Publish or repair a Git transaction | [Repository publication fence](../crates/crab-server/src/git/receive/fence.rs). Bind the confirmed activation and captured roots to the existing numbered receipt. |
| Replace retained Git history | [History root replacement](../crates/crab-write/src/capsule_protocol.rs). Capture the old and committed root under the GC fence. The old source evidence remains available until its retirement is projected. |
| Resolve committed Xet and LFS payloads | [Authenticated Xet catalog capture](../crates/crab-metadata/src/capsule_protocol/catalog_capture.rs) and [reachable dependency verification](../crates/crab-read/src/capsule_protocol/dependency.rs). Reuse the object identities, placement and verified encoded sizes from the retained capture. |
| Attach or retire release and discussion assets | [Release asset transactions](../crates/crab-server/src/cells/repository/releases/assets.rs), [release deletion](../crates/crab-server/src/cells/repository/releases/operations.rs) and [discussion attachment transactions](../crates/crab-server/src/cells/repository/collaboration/attachments.rs) record committed changes. Count identical release payload keys once per placement. Discussion attachments use per-upload keys and remain retained while their published records stay addressable. A transferred copy has its own key. Bind both sources to a qualified catalog placement and close their references at repository retirement. |

Build the eligibility proof for each producer. Git and Xet follow the committed
retained-history roots. An LFS upload becomes billable at the first retained
publication referencing its verified object. Asset uploads become billable
when the owning record commits. Account once while a physical object has at
least one retained reference in the payer's scope. Drop the interval at
canonical retirement, even if reclamation runs later. Use the verified
physical object identity, including placement and an immutable key or object
generation. Scope deduplication by actual placement. For rewrites that replace
an object, close the old interval and open the new one at committed cutover.
Native Git LFS and catalog S3 writes record a managed LFS claim before storing
bytes. Git LFS negotiation refreshes the claim when it finds verified bytes
already present. The worker considers up to 64 expired claims per repository
pass. It requires a completed projection at the current root and native
publication position, no retained interval for the key in any payer epoch of
the placement, and 24 hours since both the claim and current object write.
The worker holds exclusive repository admission and rechecks the provider
object before deletion. Missing objects clear expired claims. Unlinked staging
outside these LFS paths needs its own bounded retention.

[Storage admission](../crates/crab-server/src/billing/capacity.rs) serializes
new object claims per organization. Configure `billing storage` for each
fresh account before its first repository, alongside `billing uploads` and
`billing egress`. A shared physical key consumes capacity once per payer.
Reserve both placements during a transfer until catalog replay proves the
handoff. The operating limit can include protected or uncertain writes.
Only the retained interval projection contributes to the invoice. History
sweeps persist deletion intent on matching claims before provider cleanup.
After a crash, workers recheck those keys under exclusive admission and
release only confirmed absences still bound to that sweep. Qualify this
recovery on the deployed origin and exercise orphan cleanup after rejected
or interrupted immutable preparation.
See the [capacity runbook](../crates/crab-server/docs/billing.md#limit-stored-payloads-for-an-organization).
Metered charges alone do not cap resource consumption. An alert or customer
spend limit requires its own admission and reservation proof.

### Delivery

At admission, capture repository and owner proof into a metering context after
authorization. Sign or otherwise bind any context forwarded across the private
peer boundary and strip externally supplied attribution headers. The final
metered HTTP interface, including the catalog S3 listener, creates a durable
attempt before yielding chargeable payload. Instrument accepted response data
frames, with progression checkpoints and a terminal completion or abort. Use
bounded cumulative checkpoints with an initial threshold of 8 MiB or five
seconds. Split large frames as needed to keep the uncheckpointed tail bounded.
Batch asynchronous ledger writes fairly, bound unacknowledged bytes
and memory, and retain the existing stream cancellation semantics.
Use a fenced writer lease per attempt. On shutdown, finish checkpoints or mark
attempts incomplete. A lost writer lease cannot emit further chargeable frames.

The billable boundary is Crab's payload output, with TCP acknowledgements and
client-side storage outside that boundary. A crash between frame emission and
checkpoint can lose a bounded tail. Detect stale open attempts, record the gap
and hold that period for review. A reviewed correction can settle using the
confirmed lower bound and explicitly waive the uncertain tail. Deduplicate
checkpoints by attempt, UTC period and monotone cumulative byte offset. A new
customer request gets its own ID and counts its own emitted data. Attribute each
frame to its period at emission using an authoritative service clock, split
large frames for checkpoint bounds and seal each period prefix independently.
An open stream crossing midnight cannot block the prior month once its prior
prefix is sealed. Use explicit negative cases for metadata-only responses,
cache fills, peer forwarding, internal GitHub dispatch and redirects.

If durable metering is down, briefly backpressure or return a retryable
availability error on new metered deliveries. Keep existing repository state
and independent operator recovery accessible. Stripe calls are asynchronous and
outside repository operations.

### Rating

Use half-open UTC calendar periods. Activation starts after enrollment and
metering readiness are durably proven. Prorate the initial base fee and both
allowances by active seconds. Schedule cancellation at period end and switch
to read-only export for the published retention window at that cutoff.
Crab absorbs those export and retention costs. Pin each organization's rate
version for the period and apply price changes prospectively.

The Stripe test plan provides 30 days of free read-only export. Persist the
cutoff and deadline together. HTTP and catalog S3 enforce the same deadline.
Split open streams into independent active and export attempts at the cutoff,
and report waived export traffic separately from invoice usage. Expiring
access and retiring stored data require separate records.

Let `G = 2^30` bytes, `F` be seconds in the full UTC month, and `A` be
active seconds in that month. Sum `S` as positive retained byte-seconds
across the period and `D` as delivered bytes. Rate in cents using checked
wide integer arithmetic and round half up once per line:

```text
team_cents     = round(3900 * A / F)
storage_cents  = round(5 * max(0, S - 250 * G * A) / (G * F))
download_cents = round(8 * max(0, D * F - 250 * G * A) / (G * F))
```

For a full month with 2,500 GiB-month retained and 3,000 GiB delivered, the
pre-tax invoice is $39.00 + $112.50 + $220.00 = $371.50. At 1,000 GiB-month
retained the same downloads yield $296.50. Use the same pure rating function
for owner estimates and invoice lines. Label provisional estimates and expose
the most recent complete measurement time.

Close a period only after source coverage passes the end of the period and
any gaps have documented dispositions. Capture the exact cursors, totals,
rate revision and expected pre-tax subtotal in an immutable close record.
Freeze the inventory of eligible sources against the period's placement
history. Require each source to prove completeness through the cutoff,
including explicit empty intervals and terminal retirement receipts. A
timestamp on the newest event only proves freshness. The source manifest
and proofs must establish coverage. Fence the close against concurrent
late ingestion and retries. Record late evidence separately after sealing
and review material differences against the original invoice.
Inventory drift, unfinished imports and unknown placements hold close if they
prevent proof for a billable source. Retriable work stays pending. A held
period leaves the preceding payment state and verified usage intact.

Use a stable invoice intent distinct from the close digest. Replaying the
same period after a restore must address its original Stripe invoice even if
the restored database predates the first Stripe request. Reconcile existing
customers, invoice intents, payments, refunds and disputes before resuming
collection from a restored ledger. Wait for source proofs or waive uncovered
usage explicitly. A restored database with no local invoice row is insufficient
evidence to create or collect a replacement invoice.

## Stripe integration

Use **Stripe Invoicing with explicit draft finalization** for this pilot.
Crab rates the two usage dimensions in its ledger. Stripe receives up to three
reviewed dollar-denominated lines per month and handles payment collection.
This gives Crab a concrete control point for incomplete periods and keeps
customer estimates and invoice rounding identical. Stripe Meters aggregate
asynchronously and accepted late usage can miss a finalized invoice. Reassess
Stripe's metering options if future plans need a separate rating platform.
[Stripe usage reporting](https://docs.stripe.com/billing/subscriptions/usage-based/recording-usage-api)

### Enroll and manage payment

1. A current organization owner opens Billing and accepts the applicable
   pricing, terms and authorization for off-session collection. Save the
   terms/rate revision and one active setup attempt. Check current ownership,
   browser mutation protection and configured service origin.
2. Create or resume one Stripe Customer and a server-created Checkout Session
   in `setup` mode with that customer. Bind opaque organization and attempt IDs
   in metadata. Derive return URLs from service configuration. Expose Stripe's
   hosted URL only to the owner with a non-cacheable response.
3. On `checkout.session.completed`, retrieve the Checkout Session and
   SetupIntent. Verify the environment, Customer, current pending attempt,
   successful setup and attached payment method. Confirm the account is still
   eligible and the authorizing owner still holds authority. Set the customer's
   default invoice payment method through a durable operation. Activate only
   after this update and the usage baseline are verified. Use the return page
   to display the current setup state.
4. Create owner-scoped Customer Portal sessions on demand for payment details
   and invoice history. Use Crab for plan consent, usage and cancellation.
   Keep payment card details in Stripe.

[Checkout Sessions](https://docs.stripe.com/api/checkout/sessions/create) ·
[SetupIntents](https://docs.stripe.com/api/setup_intents/object) ·
[Customer Portal sessions](https://docs.stripe.com/api/customer_portal/sessions/create)

### Draft, reconcile and collect

| Step | Stripe operation and verification |
|---|---|
| Create draft | `POST /v1/invoices` for the bound customer. Set `auto_advance=false`, `collection_method=charge_automatically`, and `pending_invoice_items_behavior=exclude`. Include the internal invoice intent and period in metadata. |
| Attach lines | `POST /v1/invoiceitems` with the explicit draft invoice ID and integer amounts in USD cents. Use one stable line ID per charge and describe the rate, quantity and period. Omit zero-dollar overage lines. Map the half-open period to Stripe's inclusive item period at the API boundary. |
| Reconcile | Retrieve the Stripe draft and page all lines. Verify the exact line set, customer, currency, untaxed subtotal and metadata against the close record. Unexpected items, credits or divergences hold collection for operator review. Give the billing worker sole write authority for these drafts during reconciliation and finalization. |
| Collect | Finalize the verified draft with `auto_advance=true`. Let Stripe collect from the saved payment method. Track payment failure and required customer action. Route the owner to the hosted invoice or payment update flow. |
| Correct | Use an approved credit note for a finalized overcharge and persist the linkage. Handle undercharges as disclosed adjustments under the agreed billing policy. |

[Create invoice](https://docs.stripe.com/api/invoices/create) ·
[Create invoice item](https://docs.stripe.com/api/invoiceitems/create) ·
[Finalize invoice](https://docs.stripe.com/api/invoices/finalize) ·
[Automatic collection](https://docs.stripe.com/invoicing/integration/automatic-advancement-collection) ·
[Credit notes](https://docs.stripe.com/api/credit_notes/create)

Qualify the configured tax treatment before collecting live payments. Record
the customer's required tax location at enrollment and the approved tax codes
for each charge. Compare Crab's rated pre-tax subtotal to Stripe and capture
Stripe's finalized tax and total separately. Hold drafts with missing tax
evidence. Report pre-tax estimates and final invoice totals with distinct labels.
[Stripe Tax with Invoicing](https://docs.stripe.com/tax/invoicing)

Pin a tested Stripe API version and use one Stripe merchant account. Use the
server's existing Rust HTTP and cryptographic dependencies if they satisfy the
verified contract. Load restricted credentials and webhook signing secrets via
mounted secret files. Keep environments isolated and log opaque references.

Persist each Stripe mutation before sending it. Derive its idempotency key
from the stored operation ID. Serialize execution per invoice intent and use
the same key and parameters for retries within the supported window. After an
ambiguous response, reconcile by saved Stripe ID or by the exact metadata and
customer binding. A unique positive match can be adopted. After the guaranteed
idempotency window, ambiguous absence or multiple matches require operator
resolution before another create. Keep a duplicate or unexpected draft on
collection hold until resolved. Keep the original close and external
operation evidence together. [Stripe idempotency](https://docs.stripe.com/api/idempotent_requests)

Accept Stripe webhooks at a dedicated, bounded HTTPS route. Verify the signature
against the raw body, enforce timestamp tolerance and expected mode, and persist
the event ID before acknowledging. Browser billing routes use organization owner
authority and CSRF protection. The webhook uses Stripe's signed request
boundary. Workers retrieve the current Stripe object for duplicate or
out-of-order events and apply only verified state to the known local intent.
Handle setup completion, payment success, payment failure, required customer
action, invoice voiding, refunds and disputes. Periodic reconciliation recovers
missed webhooks. Store collection, dispute and service state independently.
Keep immutable invoice identifiers and amounts for dispute support. Preserve
signed webhook replay state across restores and separate Stripe test and live
environments in storage and routing.
Keep unresolved payments visible and use a documented grace policy. The pilot
uses operator-reviewed write restrictions and preserves customer export.
[Stripe webhook delivery](https://docs.stripe.com/webhooks)

For a refund or dispute, bind the charge's PaymentIntent to the exact paid
Stripe InvoicePayment and verify its invoice, customer, and account against
Crab's ledger. Hold ambiguous allocations for operator review. Preserve
credit note links to refund IDs so one refund associated with a credit note
contributes once. Track dispute status and Stripe balance adjustments
independently of service access and the original invoice amount.
Search InvoicePayments by `payment[type]=payment_intent`,
`payment[payment_intent]` and `status=paid` across the merchant account before
checking Crab's invoice binding. The pinned test API returns a single paid
association for the pilot invoice and returns the credit note's refund ID
alongside its refunded amount. Use those IDs to reconcile incoming events and
avoid counting a credit note refund twice.
[InvoicePayment listing](https://docs.stripe.com/api/invoice-payment/list)
[Refund details](https://docs.stripe.com/api/refunds/object)
[Dispute details](https://docs.stripe.com/api/disputes/object)

## Organization Billing and Plan

Put both views in owner-only organization settings, using the existing UUID
bound organization route and settings navigation. The initial UI shows the
current deployment's unavailable state and a clearly labeled proposed plan
with a local full-month estimator. Billing amount estimates for enrolled
organizations come from the server's rating function.

| View | Live contract required before enabling it |
|---|---|
| Billing overview | Show authoritative enrollment state, billing period in UTC, metering freshness, current usage, remaining inclusions, estimate so far, and last known payment state. Display provisional, incomplete, held and unavailable measurements distinctly. An unknown value has no numeric amount. |
| Usage detail | Show organization totals for storage and downloads. Provide bounded, period-bound repository breakdown by stable UUID with historical name snapshots. Use quantities for repository rows and apply shared allowances only in the organization-level rating. |
| Invoices and payment | Use bounded invoice history with period, currency, total and collection status. Show the due date from Stripe when available and keep an estimate separate from an issued invoice. Open payment management via a fresh owner-authorized Stripe Portal session. |
| Plan | Show the accepted rate revision, effective date, shared allowances, overage rules and renewal or cancellation state. Display the actual checkout or change action only when explicitly available. |

Implement `GET /api/organizations/{id}/billing` for the bounded overview,
`GET .../billing/invoices` and `GET .../billing/usage` for cursor-based history,
and owner-authorized `POST .../billing/setup`, `.../portal`,
`.../invoices/payment` and `.../cancel` for actions. Return generated Rust/TypeScript contracts with
integer minor-unit amounts, exact decimal quantity strings, explicit period
boundaries, and a server-assigned action set. Keep payment links out of the
overview. Use owner-bound rechecks and private, non-cacheable responses.
Reset loaded finance data on organization changes, viewer switches and
authorization loss. Bind cursors to payer and period. Treat ledger outages as
retryable and keep missing usage visibly distinct from true zero usage.
Exercise loading, empty, missing/late usage, collection hold, card update,
broken or delayed setup return, rate revision changes, and canceled/export
grace states on phone and desktop with keyboard and accessibility checks.

## Implementation plan

| Slice | Implementation and acceptance evidence |
|---|---|
| 1. Managed enrollment and ledger | Add paid-deployment placement and protocol coverage policies, schema and pure rating code. Seed two explicitly enrolled private organizations in an isolated environment. Prove payer isolation across rename, stale catalog state, personal forks and mismatched placement. Probe each bypass path through native and alternate listeners. Verify a mid-month activation, month-end cutover, rounding, distinct allowances and the example invoice. |
| 2. Shadow delivery | Add typed response attribution and the durable attempt collector. Start with Git and LFS, then wire Xet/browser content, archives/assets and catalog S3. Exercise full streams, HEAD, ranges, aborts, peer forwarding, duplicate reports and crash recovery. Assert exact eligible payload totals with an independent client fixture. Confirm the deployment prevents direct and CDN bypasses. |
| 3. Shadow storage | Add publication and retention sources, initial baselines, and incremental storage projections. Prove same-content pushes, repeated chunks, compressed size, LFS activation, fork scope, history retirement, interrupted upload expiry, asset attachment, rename, and restoration. Check captured intervals against an independent fixture and reconcile aggregate spend with provider evidence. |
| 4. Owner billing and Stripe sandbox | Connect Billing and Plan to the owner-authorized projection, usage and invoice history. Add setup/resume, portal and scheduled cancellation. Create the sandbox draft, attach lines, reconcile and finalize. Test setup success and failure, duplicate/out-of-order webhooks, invalid signatures, Stripe timeout after each mutation, approval hold, retries beyond the key window, refunds, disputes and payment recovery. Prove two organizations with the same owner retain separate customers and invoices. |
| 5. Managed pilot | Qualify the configured provider through real Git/LFS/Xet data operations, browser download and catalog S3 use. Run a full invoice cycle with charging disabled and compare the ledger to provider costs. Price approval requires measured egress including origin fetches, object requests, storage, replication, support and Stripe. Run a sandbox production-like cycle with restart and worker failover, then enable real collection for explicitly opted-in organizations. |
| 6. Expansion | Qualify CDN delivery, the Hub listener and Xet CAS routes, package registries, transfers across physical placements, and additional regions and storage providers. Managed import and private same-placement transfers have sandbox coverage and still need provider qualification. Each new path needs a payer binding, a complete source and a replay/close proof before it can affect an invoice. |

Extend the existing
[LFS/Xet browser qualification](../crates/crab-server/tests/qualify_browser_downloads.py),
[transfer tests](../crates/crab-server/src/api/repository_transfer/tests.rs#L269)
and [HTTP body lifetime tests](../crates/crab-server/src/metrics/tests.rs#L51).
The new release proof is an authenticated write and download in two organizations,
verified independent storage and egress totals, owner-visible billing, and two
correct Stripe sandbox invoices. Stage fault tests for exact-commit builds in CI.

### Fresh hosted v2 release

Start with an empty database and a dedicated storage root. No customer
backfill, historical invoice conversion or old schema support is planned.
Install one schema on the empty database and keep it across process restarts.
Recovery of new data, including ambiguous Stripe requests, remains required.

The first release candidate is local and uses Stripe test mode. Exercise
two internal organizations, set storage, upload and egress limits before intake,
and leave live collection disabled. Keep the sandbox ledger and customer
IDs out of the live deployment. Qualify the exact source and image under
the [native deployment contract](../crates/crab-server/deploy/operations.md)
before releasing a server image. The existing release workflow blocks
publication until that evidence is available.

### Live pilot gates

1. **Qualify the deployed origin and entry points.** Run against the exact
   production-like build, dedicated versioned S3 placement, proxy and IAM
   configuration. Prove repository access isolation and independently compare
   observed payload bytes for Git, LFS, Xet, browser and catalog S3 paths,
   including retries, ranges, disconnects and UTC cutovers. Verify that
   credentials, alternate listeners and CDN routes cannot bypass metering.
2. **Certify storage and exercise limits.** Qualify native asset and catalog
   commit timestamps across the UTC boundary. Reconcile Git, Xet, LFS and
   asset byte-seconds against independent provider inventory for two payers,
   including import, transfer and deletion/restoration. Qualify reclamation
   and recovery for shared Xet and the remaining staging families. Exercise
   durable per-organization limits for storage, staging, upload concurrency
   and outgoing traffic across replicas.
3. **Run a full shadow close, then sandbox collection.** Use two private
   organizations with the same owner. Start from real writes and reads and
   independently reconcile the closed usage, rating, Stripe invoice lines,
   and totals shown to that owner. Restart workers during capture and Stripe
   mutations. Exercise database restore, collection hold, duplicate and
   delayed webhook delivery, lost acknowledgements and invoice corrections.
   Alert on source lag, incomplete attempts, invoice drift, webhook backlog
   and the age of unresolved operations.
4. **Qualify the owner view for the open period.** Verify usage freshness,
   remaining allowances and the provisional subtotal against the shadow
   cycle. Exercise delayed evidence, owner authorization, payment recovery
   and export states on desktop and mobile. Confirm the merchant identity
   shown in Checkout, the portal, hosted invoices and 3D Secure prompts.
   Exercise default card replacement and recheck the payment method used
   by the next invoice attempt.
5. **Approve economics and live collection.** Measure provider and Stripe
   costs before approving the $39/$0.05/$0.08 pilot rates. Qualify tax
   treatment, accepted terms, payment grace, data retention and secret
   rotation. The current Stripe client accepts test credentials and events
   only. Implement explicit, environment-isolated live mode and enable it
   only for opted-in organizations after the other gates pass. In rollback,
   suspend new Stripe finalization and preserve usage and operation evidence.
   Reconcile Stripe and the restored billing database before resuming.
