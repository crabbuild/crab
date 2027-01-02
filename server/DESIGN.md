# `crab-server` system and write design

Follow a Git push from the [HTTP boundary](#validate-receive-framing-and-authorization)
through [journal commit](#commit-the-ref-journal) to [read readiness](#make-committed-refs-readable).
No checkout is required.

| Area | Current coverage |
| --- | --- |
| Replicas | Shared storage root, durable CAS catalog, shared identity, dynamic refresh, private probes and bounded metrics |
| Deployment | Local Compose and Helm profiles for EKS, GKE and AKS. ECS Fargate cannot preserve the full shutdown budget. |
| Checks | Fresh-workload catalog test and a portable gate for three replicas and rolling replacement |
| Container CI | One abrupt native receive and an isolated full-root cold restore |
| Still open | Live cloud qualification, further write-process crash tests and index-receipt reconstruction |

Use [the HTTP server reference](docs/git.md#native-git-push) for operator commands and route limits. Use this document when changing receive, publication, coordination, or recovery code.

The [native runtime contract](CELLAR.md) describes repository SQLite ownership,
Cellar persistence, and shutdown. Git publication remains owned by Crab's shared
write layer.

## Read the design by responsibility

Use this map to jump from a write concern to its owning contract.

| Question | Section |
| --- | --- |
| What must never change? | [Preserve the write invariants](#preserve-the-write-invariants) |
| What happens during a push? | [Follow the end-to-end write](#follow-the-end-to-end-write) |
| How does pack quarantine work? | [Quarantine untrusted pack bytes](#quarantine-untrusted-pack-bytes) |
| How are refs and Git objects validated? | [Validate the graph and exact ref plan](#validate-the-graph-and-exact-ref-plan) |
| How are Crab and LFS pointers proved? | [Prove pointer content before upload](#prove-pointer-content-before-upload) |
| Why does visibility belong to each ref? | [Plan per-ref visibility](#plan-per-ref-visibility) |
| Which leases protect publication? | [Hold publication authority](#hold-publication-authority) |
| Where is the atomic commit boundary? | [Commit the ref journal](#commit-the-ref-journal) |
| How does a committed push become readable? | [Make committed refs readable](#make-committed-refs-readable) |
| What happens after cancellation or response loss? | [Classify failures by commit boundary](#classify-failures-by-commit-boundary) |
| Why not reuse protected-view receive? | [Keep protected-view translation separate](#keep-protected-view-translation-separate) |
| What evidence exists? | [Read the evidence map](#read-the-evidence-map) |
| How are repositories discovered? | [Use one durable repository catalog](#use-one-durable-repository-catalog) |
| How do replicas share identity? | [Keep identity state outside the pod](#keep-identity-state-outside-the-pod) |
| How does one build run on three clouds? | [Keep deployment provider-neutral](#keep-deployment-provider-neutral) |

## Set the system boundary

The server is a composition boundary, not a new Crab data service. One
deployment points at one storage root and serves a cataloged set of repositories
inside it.

![The TLS edge sends requests to replicas that share an OIDC provider and one storage root for catalog, identity state and repositories.](../diagram/crab-server/team-storage.svg)

The following are deliberate non-goals:

- No bucket scan for repository discovery
- No reuse of the garbage-collection ref registry as an application catalog
- No per-repository cloud client or credential block
- No durable state on pod or Fargate scratch disks
- No Lambda deployment pretending to support the streaming data plane
- No automatic creation or deletion of the operator's bucket/container

The last rule applies to production roots. The local Compose profile owns a
dedicated RustFS volume and can safely bootstrap its bucket and demo repository
inside that explicit development boundary.

## Use one durable repository catalog

The deployment configuration contains one provider URL. Cellar persists
catalog shards and their committed manifest below the root's `.crab/cellar/`
namespace. The server and CLI reconstruct a catalog snapshot from these Cells.

The snapshot is bounded to 8 MiB and 10,000 records. A record carries a stable
UUIDv7 identity, public owner/name, relative repository prefix, placement
generation, presentation metadata, membership, and initial branch-protection
rules.

```json
{
  "schema_version": 3,
  "version": 42,
  "membership_audit_head": ".crab/http-server/v1/audit/membership/42-event.json",
  "pending_membership_audit": null,
  "repositories": [
    {
      "id": "01991c9d-77c0-7d67-bf60-aef10eb9f081",
      "owner": "team",
      "name": "service",
      "prefix": "team/service",
      "placement_generation": 1,
      "application": "cell_ready",
      "description": "Production service",
      "members": [],
      "protected_branches": []
    }
  ]
}
```

A mutation reads a snapshot and manifest revision, validates and orders the
next catalog state, and stages changed pages at the shard owners. The manifest
owner compares the expected revision and commits the new snapshot.

Mutations
with retryable conflicts reload the snapshot in a bounded loop.
Names are unique ignoring case; prefixes and IDs are exactly unique. Only catalog
schema version 3 is accepted. Audit references must be canonical relative paths;
older schemas and absolute-path aliases are rejected without conversion.

Membership replacement is a logical catalog mutation. It retains the caller's
complete presentation-order array, requires an administrator in authenticated
deployments, and records a chain-linked event in the same CAS commit.

The event
contains the actor's stable issuer and subject, canonical membership digests,
catalog revision, timestamp, and prior event pointer; it never contains browser,
Git, CSRF, or provider tokens.

A single pending outbox event is flushed to the
immutable `.crab/http-server/v1/audit/membership/` prefix and then becomes the
catalog head without incrementing the logical revision. A crash leaves the
committed pending event retryable before another mutation, never silently
unaudited.

### Create and adopt without scanning

```mermaid
sequenceDiagram
    participant O as Operator CLI
    participant C as Catalog store
    participant R as Repository prefix
    participant A as Repository application Cell

    O->>R: create canonical layout + generation-0 manifest
    O->>R: read layout and manifest back
    O->>C: CAS insert empty_cell_pending record
    O->>A: provision, bootstrap SQLite, publish LTX root
    O->>A: restore UUID and drain owner to idle
    O->>C: CAS state to cell_ready
    C-->>O: ready record or resumable failure
```

`repository create` is idempotent for the same case-insensitive name and exact
prefix. A catalog conflict can leave initialized but undiscoverable Git objects;
this is safe and recoverable with `repository adopt`.

Once the pending record is
published, exact retries retain its UUID, restore and verify the authoritative
SQLite root, and complete the ready-state CAS. The server rejects pending records
at startup and catalog refresh, so a partial initialization is never routable.

Adopt performs the two canonical Git metadata reads, inserts an
`empty_cell_pending` record and initializes a new empty application Cell through
the same publication and verification path as create. Old application JSON is
not read or preserved.

For an authenticated deployment, the administration CLI requires an initial
administrator before either operation reaches storage. Membership can stream
from standard input so Kubernetes operators do not need to persist repository
identities in a ConfigMap or copy a file into a pod.

Later `set-members`
replacements use one catalog CAS attempt: a concurrent catalog writer returns a
conflict instead of silently rebasing a stale access-control decision.

The server does not infer public names from object paths. That would make
listing permissions, rename behavior, partial uploads, and unrelated bucket
contents ambiguous.

### Refresh replicas without invalidating requests

At startup the server reads and validates the catalog, materializes each
repository, and refuses readiness if the catalog is unavailable or any
cataloged repository cannot open its current Git view. This keeps a fresh pod
out of endpoint routing while shared read-index maintenance is still pending.

Every replica polls the small catalog every five seconds. On a new version it
constructs a complete next routing map and swaps it under a short synchronous
write lock.

Handlers clone an `Arc<Repository>` at route admission. A catalog refresh can
therefore remove or replace a route without invalidating a request already
using the old handle. New requests see the complete old or complete new map;
they never observe a partially rebuilt catalog.

```text
Serving version N → observe N+1 → build a complete map
  ├─ Validation or open fails → keep serving N
  └─ Map complete → publish N+1 → watch for the next version
```

## Keep identity state outside the pod

OIDC authorization-code flows, browser sessions, and repository-scoped Git
tokens live below the same storage root. Only hashes of random bearer values
appear in object keys. Raw browser and Git tokens stay in cookies or the one
creation response.

| State | Lifetime | Cross-replica rule |
| --- | ---: | --- |
| Login flow | 10 minutes | Callback consumes the record with CAS exactly once |
| Browser session | Earlier of ID-token expiry or 8 hours | Any replica resolves the hashed cookie key |
| Git token | Never beyond its browser session | Any replica resolves token then durable parent session |
| Cursor signature key | Operator rotated | Every replica reads the same mounted 32-byte-or-longer secret |

Queued checks for one session can share verification before its storage reads
start. Enrollment closes under the same lock before reading the durable parent
and identity marker; later arrivals start fresh checks. Shared results contain
immutable verified fields; runtime session revocation flags keep their existing
per-lookup/cache ownership. A bounded weak registry lets the last departing
caller cancel unfinished work. Batch size is opportunistic.

[Personal token checks](src/auth/personal_tokens.rs) can enroll together
for two milliseconds on one replica, keyed only by public credential ID.
The group closes before the first storage read. Each caller verifies its own
secret, expiry and access.

A replica remembers which account and which material belong to a credential,
because neither ever changes. It then reads everything that can end the
credential at once: preparation, primary, inventory and account. The first
check of a credential on a replica needs a second round, for its inventory,
account and material. The first check of a process also waits for preparation,
which can still end a credential from before an upgrade. S3 keys are checked in
the same way.

A push sends two requests within milliseconds. A successful check of a Git
token or personal access token therefore serves the same replica for two
seconds, counted from before its first storage read.

| Rule | Why |
| --- | --- |
| Check expiry, local revocation and a personal token's secret on every use | Only the storage reads are reused |
| Never reuse a failed check, a browser session or an S3 key | A new grant works at once |
| A push checks its credential again right before it commits | A revocation also stops a push that is still uploading or being checked |
| A durable revocation waits 2.75 seconds before it reports success | No replica accepts a credential, or commits a push with it, after its revocation was reported |

The wait covers sign-out, token revocation, account suspension, provider
logout and provisioning. [Both times](src/auth/state.rs) are constants,
because every replica has to agree on them.

Logout deletes the durable parent session. Subsequent browser and Git-token
requests therefore fail on every replica even when token objects remain for
bounded lifecycle collection.

A hashed `(issuer, subject)` reverse index points
to each durable session, so identity revocation does not expose identities in
object names or scan the whole auth namespace. Identity-index markers and stored
session fields are mandatory; unindexed sessions must sign in again.

The process does not interrupt a request that already passed authorization, but
a push has to pass it again before it commits. Every request after a reported
revocation observes it. A 24-hour object lifecycle on the auth prefix collects
state after its active lifetime.

Replay records at `.crab/http-server/v1/logout-replays/` live outside that prefix;
cleanup must respect signed token expiry.

The provider callback at `/auth/backchannel-logout` accepts a signed OIDC
Back-Channel Logout Token and revokes only its exact issuer/subject identity.
Replay records make retransmission safe. It is deliberately the sole unsafe
public route exempt from browser Origin and CSRF checks; the signed token is its
authentication. Subject-scoped tokens are supported; a `sid`-only token is not.

Shared state is not an excuse to broaden credentials. The workload identity
may access the configured root and nothing else. The OIDC client secret and
cursor key remain separate mounted secrets; neither enters the catalog.

## Keep deployment provider-neutral

`StorageRoot` parses one raw URL and delegates provider construction to
`crab-storage`. Repository identities include normalized provider, account or
host, container/bucket, relative prefix, and placement generation. That keeps
cache and coordination identities from colliding across clouds.

| Runtime | Provider-native identity | URL |
| --- | --- | --- |
| Local Compose | Synthetic stack-local credentials | `s3://crab-server/repositories` |
| EKS | EKS Pod Identity | `s3://bucket/root` |
| GKE | Workload Identity Federation for GKE | `gs://bucket/root` |
| AKS | Microsoft Entra Workload ID | `az://account/container/root` |
| ECS/Fargate | ECS task role | `s3://bucket/root` |

Provider Terraform roots create dedicated versioned storage and workload
identity for an existing cluster. They emit a non-secret overlay containing the
storage URL, identity wiring, and required environment. A provider-neutral team
overlay supplies the image, OIDC, ingress, and monitoring policy.

One Helm chart owns the runtime contract:

- Deployment, ServiceAccount, private ClusterIP Service, and disruption budget
- Security context, hard two-node/two-zone spread, bounded scratch, and graceful
  termination
- Storage-aware probes and a fresh-workload full storage-contract test
- TLS ingress plus mandatory source-restricted NetworkPolicy
- Optional autoscaling, mTLS `PodMonitor` with a dedicated client Secret, and
  bounded baseline alerts
- An immutable image digest and typed generated configuration

The chart owns ingress isolation but leaves provider-specific egress to the
cluster. Every replica must reach DNS, its workload-identity endpoint, object
storage, and the configured OIDC issuer.

Port 8789 remains private and requires
a CA-trusted client certificate for probes and metrics; the public route
reaches only port 8788 through TLS ingress.
GKE Standard overlays also select metadata-server-enabled nodes; Autopilot
overlays omit the Standard-only selector.

Empty or match-all ingress peers and unrestricted IPv4 or IPv6 CIDRs fail
rendering, so an enabled public or metrics path always names a bounded source.

Before either listener binds, every process reads the catalog, performs a
bounded list, exercises the storage-backed admission CAS, writes and
deletes a unique probe object, and verifies that the object is no longer
visible.

The standalone `storage-probe` command performs the same sequence in
a fresh Helm test pod. Probe objects use the short-lived auth namespace so a
provider lifecycle rule collects residue if the process dies between write and
delete.

```text
Terraform → provider values ─┐
Team values + Secret ────────┴─→ Helm
                                   ├─ Fresh-pod storage test
                                   └─ Replicas in two zones
                                              ↓
Protected GitHub OIDC workflow → cross-replica checks
                                              ↓
                                    Secret-free JSON receipt
```

S3 and GCS retain noncurrent root versions for a configurable 90-day recovery
window and abort multipart uploads left incomplete for one day. Azure versions
remain unexpired because Azure's available lifecycle condition measures age
from version creation, not from the transition to noncurrent state.

On termination, Kubernetes removes the endpoint, waits 15 seconds for routing
to converge, then gives Crab its complete ten-minute drain budget.

The live
gate checks provider placement, the admitted EKS Pod Identity, GKE Workload
Identity Federation, or AKS Workload ID contract on every original and
replacement pod, the signed chart version, every pod's readiness, public OIDC
initiation, direct token use against three replicas, cross-replica Git and LFS,
lock-owner publication, uninterrupted reads during rollout, and byte-identical
state after replacement.

Its JSON receipt binds the evidence to the provider,
immutable image and chart, workload identity mechanism and ServiceAccount,
repository, commit, payload digest, and completion time.
The optional manual GitHub workflow uses a protected environment and a
separate short-lived OIDC runner identity to reach an existing cluster.

It
derives the expected artifacts from the tag's signed release record and
requires explicit rollout approval and a dedicated repository, then retains
the verified receipt. The runner does not need direct storage authority.

Helm upgrades are atomic and keep bounded revision history; the chart refuses a
disruption budget or placement override that would make its availability claim
impossible.

Server releases use their own annotated `crab-server-vX.Y.Z` tag and do
not inherit the CLI's version tag. The tag must match the server crate, resolve
to `main`, and pass the exact-source container and Compose qualification before
publishing.

The registry receives one AMD64/ARM64 image index under immutable
version and source-commit tags, the same-version OCI Helm chart, BuildKit SBOM
and provenance attestations, and GitHub-signed registry attestations.

A
non-latest GitHub Release retains the packaged chart plus a signed JSON record
that binds the release tag and source commit to both registry digests and the
supported image platforms.

The record also binds the downloadable chart
package's SHA-256 checksum, so an operator can install the verified file
without resolving its mutable registry version. Deployment profiles consume
the image manifest and chart digests from that operator handoff.

The
exact-source qualification also scans the final runtime image and rejects
fixable HIGH or CRITICAL vulnerabilities before publication. Existing image
tags and chart versions fail closed instead of being replaced.

ECS cannot mount Secrets Manager values as files, so its task entrypoint writes
the HTTP configuration, OIDC secret, session key, and three peer mTLS files to
disposable scratch, unsets the injected environment variables, and execs the
same binary.

Each task discovers its task-scoped `awsvpc` address through the fixed
task-local ECS metadata endpoint and substitutes only the configured peer
advertise host. Repository, catalog, and session state never depend on that
scratch volume.

Fargate limits container shutdown to 120 seconds. That limit is shorter than Crab's five-minute Git and LFS budgets and ten-minute archive budget. Treat the task definition as evaluation evidence until abrupt-crash qualification proves safe replacement outcomes.

### Preserve local trust through a container proxy

Unauthenticated operation accepts loopback listeners only. Publishing Crab's
listener directly from an ordinary bridge-network container would require it
to bind to an unspecified address and would erase that invariant. The Compose
profile instead shares one network namespace between Crab and a small Caddy
proxy:

![Host port 8788 maps to Caddy on 8080. Caddy forwards to the server on shared loopback. Only the private network reaches RustFS.](../diagram/crab-server/compose.svg)

Caddy disables automatic HTTPS, preserves streaming by flushing upstream
responses immediately, and normalizes the upstream `Host` to Crab's loopback
origin. Docker publishes only Caddy's port and restricts it to host loopback.
No server flag, trusted-proxy escape hatch, or alternate authentication path is
needed. Production profiles terminate HTTPS at their provider load balancer
and require OIDC instead.

### Exclude Lambda from the data plane

Receive-pack, upload-pack, LFS, archives, and maintenance have streaming bodies,
multi-minute cooperative budgets, and potentially tens of GiB of bounded
scratch. Lambda and common HTTP front doors impose buffering, request/response
payload, duration, and ephemeral-lifecycle behavior that changes this contract.
The implementation therefore makes no full-server Lambda claim. A future
bounded catalog-control function would be a separate executable and API.

## Preserve the write invariants

Every implementation change must preserve these properties:

1. **Exact object identity:** An accepted ref points to the OID submitted by Git. The server never synthesizes a replacement commit for native receive.
2. **Atomic ref batch:** Every command commits, or no command commits. A protected, stale, malformed, or conflicting ref rejects the complete batch.
3. **Authorization before effects:** Repository membership and token write scope are checked before intake and again before commitment.
4. **Pinned base:** Graph validation, dependency proof, visibility planning, and journal commitment bind to the same admitted repository snapshot.
5. **Objects before refs:** Packs, sidecars, pointer content, and visibility evidence become durable before the active journal marker exposes refs. A logged push commits them together with its refs.
6. **Ref serialization:** Every edited ref retains its lease, or its lock in the owner's push log, through the outcome. Creates and deletes also serialize the complete ref namespace.
7. **GC exclusion:** Global and repository writer fences stay alive until publication and cleanup finish. The push log's pin stays until object storage has every accepted push.
8. **Known outcome honesty:** The server distinguishes rejection, commitment, pending readability, and an indeterminate marker result.
9. **Cancellation safety:** Cancellation before the marker leaves refs unchanged. Cancellation after a marker attempt cannot trigger rollback or false rejection.
10. **Byte-identical reads:** A successful readiness path lets an independent reader reconstruct the exact commit, tree, and blob bytes.
11. **Bounded untrusted work:** Wire bytes, decompression, delta depth, object size, graph traversal, dependency reads, temporary disk, and worker admission have explicit bounds.
12. **No local repository:** Production receive uses temporary files but no clone, checkout, Git executable, or local Git object database.

## Follow the end-to-end write

The HTTP worker owns the request after admission. A disconnected handler cannot drop stateful publication or lease cleanup.

| Stage | Work in order |
| --- | --- |
| Admit | Validate Host, repository, token and content headers. Count the push among those in progress. |
| Read | Spool up to 8 GiB to a private file. Parse shallow lines, ref commands and capabilities. Take one of the process's push slots. |
| Protect | Join the repository's push log, or take sorted ref leases and both GC fences. Open one snapshot. Check branch protection and ref policy. |
| Validate | Quarantine the pack, resolve thin bases and check graph, refs, pointers and visibility. |
| Prepare | Complete the received pack and build its index sidecars. Prove dependencies and upload immutable artifacts. |
| Commit | Recheck authorization, archive state and snapshot. [Append to the push log](#log-branch-and-tag-pushes-in-the-cell), or obtain the Repository Cell decision and materialize the refs. |
| Report | Invalidate local probes and request maintenance, then return Git `report-status`. |

[Transfer admission](src/transfer_admission.rs) is local to each process and
makes no storage request. Memory and disk are what a transfer uses up, and both
belong to one process.

| Slots | Used by | Count per process |
| --- | --- | --- |
| Push | Git receive while it prepares a pack, browser merges and file edits, ref changes, fork sync | 4 to 64: half of the process memory divided by 256 MiB |
| Transfer | Git fetch, LFS, archives, release assets, attachments | The same number again |

Separate slots keep a burst of clones from rejecting pushes. A push takes its
slot once its pack has arrived, and returns it before it waits for the push log.
So neither a slow upload nor a slow disk below the log keeps other pushes from
preparing theirs. A direct publication keeps its slot until it ends, and a push
waits with its slot for another one that changes the same ref.

A process takes eight pushes per slot at a time. Two of them can have a pack
that is too large for memory, so that there is disk space for each.

A fetch gives its slot back once its pack is complete on local disk, so a slow
client holds disk space and not a slot.

A pack of up to 4 MiB that is complete within two seconds goes out from
[memory](src/git/replies.rs) in one piece. These replies together take at most
1/64 of the node's memory. Without room for another one, a small pack streams
from disk like a large one.

A request of a Git client waits up to 30 seconds, because Git reports a refusal
and does not try again. A push whose pack has arrived waits for its slot without
a limit of its own, since the client would have to send the pack again.

Browser merges, file edits and ref changes wait two seconds for a slot. Only the
first of the waiting pushes asks for one, so a long line of them does not make
these requests fail.

A response pack takes [disk space](../crates/crab-remote-git/src/pack_space.rs) before
its files are written. All responses share three quarters of the
[staging budget](src/local_disk.rs), and pushes keep the rest. A
[download that stalls](src/git/stall_limit.rs) for a minute ends and returns
its space. A slow one ends only when another response finds no space.

These files live in the process's own folder below `sessions` in the data
directory. The process holds a lock there while it runs. The next one to start
deletes every folder whose lock is free, so a crash leaks no disk.

The process also keeps [copies of immutable objects](../crates/crab-storage/docs/transport.md#keep-copies-on-the-local-disk)
in one file. A push looks up the objects that it builds on: a dictionary page, a
closure page, an index page, then the object itself. The result of each read names the
next one, so without copies a push would wait for object storage about seven times.
The owner uploads most checkpoints and packs itself and keeps a copy at once. The
[browse indexes](docs/browse-projection.md#what-does-a-server-keep-of-the-index) and the
versions of a file that somebody blames are in the same file.

[Identical fetches](src/git/clones.rs) on one process can share a pack.
Every client still proves it can see its wants. Scoped requests and pinned
imports build their own packs.
Disconnected waiters leave independently. A waiter that becomes the
producer drains its storage work before giving up the build.

- A clone key names the placement, wants, depth, filter and relevant tags.
  An unrelated branch update can leave that key unchanged.
- An incremental fetch also binds the captured repository identity, haves
  and thin-pack mode. Each client negotiates its own acknowledgments.
- Clients with shallow history or named exclusions get their own packs.

When [tracing fetches](../docs/architecture/crab-server-git-hosting-plan.md#measure-local-pack-generation),
the owner checks which explicit selections can travel to a worker.
It binds the object list to the admitted epoch, placement, repository and
settled capture. Version hints can refer only to objects in that list.
This check runs locally. The opt-in
[retention qualification build](../docs/architecture/crab-server-git-hosting-plan.md#qualify-retained-assembly-locally)
uses a bounded snapshot containing the root, committed heads and selection.
After both GC barriers validate, the worker takes over a private reader
claim by conditional renewal. It reopens immutable sources under its own
pin, even across repacking. A changed Cell owner invalidates the result.
With an [eligible peer](../docs/architecture/crab-server-git-hosting-plan.md#qualify-authenticated-dispatch),
the worker confirms a one-use job with the current Cell owner over mutual
TLS and streams the pack to private staging. The owner verifies every
reconstructed ID against its selection before sharing those bytes. Each
waiter rechecks repository access and Cell authority before delivery.
Default builds omit these management routes and create no new claims.

A client whose own request builds a pack of more than 8 MiB gets it
[while the rest is written](../crates/crab-remote-git/REFERENCE.md#send-a-large-pack-while-it-is-written).
If the build fails halfway, the reply ends with the reason. Clients that share the pack
wait until it is finished. If the first client leaves or stops reading, the next one
starts over and then reads along itself.

A reply starts after two seconds even if its pack is not there yet. Stock Git
then gets empty packets until it is. Clients without `sideband-all`, such as
go-git, can read those only after the boundary of their pack. If they wait for
the pack of another clone, they plan it themselves after two seconds to learn
that boundary.

A finished pack stays for five minutes. It gives way at once to a push or a
fetch that needs its disk space. At most 64 packs stay, and those of updates
leave first.

A node can [retain small shared replies](src/git/replies.rs) for five
minutes. The reply cache checks age on lookup, holds at most 256 entries
and charges memory until the last reader releases the bytes. An impossible
reservation leaves existing replies intact.

Each relayed fetch still goes to the owner for authorization and selection.
When a peer asks, the owner computes a BLAKE3 digest over the entire framed
reply, including the final flush. Ingress verifies the announced length and
digest before retaining a new copy. A matching tag on a successful empty
response lets ingress deliver a copy it already verified. The tag grants
no access on its own. Replies without a verifiable tag, length or available
memory pass through without being cached.

Concurrent requests can wait once for ingress to verify a matching reply
and once for the owner to frame the same shared pack and response prefix.
Each wait has a 10 ms budget. A process tracks up to 256 pending keys.
On a miss or timeout the request proceeds independently. Releasing the
producer wakes its waiters even when the producer disconnects.

Native dataset projections share eight slots across the deployment, through
leases beneath `.crab/http-server/v1/admission`. Each process limits its share
using the effective CPU and memory budgets. A projection takes its slot before
binding the retained catalog and holds it until range workers finish. A crash
leaves the slot reclaimable after expiry.

Before opening either listener, startup acquires and releases one of 16 separate
probe slots in that namespace. A missing conditional-write permission therefore
fails before the pod can become ready.

Dataset pages also have an
eight-page limit within shared bulk admission, leaving four bulk slots available
to ordinary requests during dataset bursts.

Interactive dataset sessions share at most 64 MiB of verified xorb range
results per server. The reuse key binds the repository UUID, ownership epoch,
placement generation, xorb identity, and chunk ranges. Preparation uses its
own operation cache. Every interactive request still binds its committed
pointer, retains the selected catalog, and rechecks repository access before
returning the page.

The implementation spreads this sequence across four owners:

| Stage | Owner | Entry point |
| --- | --- | --- |
| HTTP body and worker lifetime | `crab-server` | `receive::receive` |
| Receive framing and report status | `crab-git` | `receive_wire` |
| Quarantine, graph, visibility, and pack preparation | `crab-remote` over `crab-git` | `prepare::prepare` |
| Leases, fences, journal outcome, and readiness classification | `crab-remote` | `publication` |
| Durable ref journal and generation maintenance | `crab-write` | `journal` and `generation` |

### Separate the four outcomes

Ref durability and read readiness are different results:

```text
Validate request
  ├─ Validation or policy failure → rejected
  └─ Immutable uploads complete → prepared
       ├─ Failure before marker → rejected
       ├─ Marker uncertain → indeterminate
       └─ Marker proven → committed
            ├─ Catalog and visibility open → ready
            └─ Failed or superseded → pending
                 └─ Authorized maintenance succeeds → ready
```

Only `Rejected` proves that the attempted ref transaction did not commit. `Pending` describes committed refs whose derived read state still needs repair. `Indeterminate` preserves the transaction identity because current ref values cannot prove which historical attempt committed.

## Validate receive framing and authorization

`crab-git::receive_wire` parses the bounded command section without consuming pack bytes. It advertises supported capabilities and encodes unpack and per-ref status for an atomic result.

The HTTP boundary performs these checks before publication:

- Repository path has the canonical `.git` suffix
- Principal can read the configured repository, otherwise HTTP 404
- Principal and scoped token can write, otherwise HTTP 403
- Content type is `application/x-git-receive-pack-request`
- Content encoding is absent or `identity`
- The process can take another push within 30 seconds, otherwise HTTP 429
- Body remains within 8 GiB and the 30-minute cooperative budget

The request can contain bounded `shallow <oid>` declarations before its first ref command. They describe the client but do not prove server connectivity. Every omitted parent must still resolve from committed remote visibility.

Git sends old OID, new OID, and ref name. It sends no separate force flag. Non-fast-forward policy therefore compares the submitted graph and tips.

Read tokens never inherit write permission from a repository grant. Effective access is the intersection of session membership and token scope. Revocation is rechecked before publication.

## Quarantine untrusted pack bytes

`crab-git::incoming_pack::quarantine` turns the untrusted receive stream into a private, bounded object source. Dropping the quarantine removes only its temporary directory.

### Validate the pack envelope

Quarantine verifies:

- Git pack signature and supported version
- Declared entry count
- SHA-1 trailer
- Zlib stream termination
- Canonical object headers and declared sizes
- Offset-delta boundaries
- Object identities after reconstruction

The server rejects corrupt, truncated, overlong, or trailing data before any ref can become visible.

### Bound reconstruction work

The [receive limits](docs/git.md#apply-receive-limits) constrain pack size,
object counts, inflation and delta depth independently. The server applies
them through [receive validation](src/git/receive/validate.rs).

Inflated entries go to disk, and memory holds only a few decoded objects at a time. The objects of a large push are [never written in full](../crates/crab-git/docs/receive.md#decode-a-pack-without-storing-its-objects). Cancellation checks run between chunks and delta instructions.

Forward reference deltas resolve inside the pack. Unresolved thin-pack bases come from an injected reader bound to the admitted remote snapshot. The reader must return bytes whose computed OID matches the requested base.

The shared `crab-git::delta` implementation validates overflow-sensitive size headers and bounded copies for both incoming packs and remote reads.

## Validate the graph and exact ref plan

`crab-git::receive_plan::validate` checks every quarantined object and constructs one exact atomic ref candidate.

### Validate refs as one namespace

The planner rejects:

- Duplicate commands
- Stale old OIDs
- Invalid push ref names
- Final namespace collisions such as `refs/heads/feature` and `refs/heads/feature/child`
- Non-commit branch tips
- Deleted refs that policy retains
- Non-fast-forward updates when policy forbids them

Tag objects retain their submitted OIDs. The plan records peeled tag targets without rewriting refs.

HTTP policy forbids deletion of the symbolic HEAD. Exact protected branch names reject native creation, update, or deletion after the repository has any branch. The first branch may initialize an empty or tag-only repository.

### Validate every object

Validation parses all quarantined objects, including objects unreachable from the requested refs. Typed links must exist and match Git object kinds:

| Object | Required links |
| --- | --- |
| Commit | Tree and parent commits |
| Tree | Blobs, trees, or gitlinks with valid modes and raw names |
| Annotated tag | Declared target of the declared kind |
| Blob | No Git graph links; valid Crab and LFS syntax becomes a dependency |

Tree validation rejects malformed modes, duplicate or unsorted entries, traversal components, and protected `.git` aliases. Gitlinks remain references to another repository and are not traversed.

### Trust only closure proof

A committed locator hit proves that bytes exist. It does not prove that a ref authorizes those bytes.

The injected `GraphSource` can stop traversal only when the generation-bound catalog proves that the object belongs to a complete committed ref closure. Unknown objects are read and traversed within graph limits.

Git leaves out only commits that the client has and the server lists. A client that has not fetched for a while can therefore send its whole history again. The receiver asks for proofs of these commits and trees, and checks the links of a tree only if there is none.

| Graph resource | Limit |
| --- | ---: |
| Ref updates | 1,024 |
| Traversal steps | 100,000,000 |
| One object | 128 MiB |
| Aggregate remote object reads | 64 GiB |

The publisher must recheck the same base while holding writer authority. A graph result from an earlier snapshot is not publication proof.

## Prepare the received pack

`IncomingPack::prepare` stores the client's pack byte for byte, because its deltas
keep it small. A 23,600-commit history takes 66 MB this way and 787 MB in full. A
small edit in a large directory takes about 1 KB instead of 180 KB.

The client leaves out delta bases that the repository already has. The stored pack
names them as outside bases. It holds full copies only of those that would make reads
too long or depend on the push itself.

Preparation writes a new pack if other packs or readers could not build on the
received one, such as a pack with very long delta chains. The
[rules](../crates/crab-git/docs/receive.md#keep-the-pack-that-the-client-sent) name each case.

Preparation then creates:

- Git pack bytes with a verified SHA-1 trailer
- Git index version 2
- Reverse index
- Crab object-kind sidecar
- Git pack identity, Blake3 body identity, size, and object count

The index must name every quarantined object, except for bases that the repository
supplied and the stored form does not need. Preparation writes the version 2 index
after normalized validation and verifies it through the locator.

An empty deletion-only request needs no pack. A push whose new tips the repository already has needs none either, so the server drops the one that the client sent. Partial output and sidecars remain private and disappear with their temporary owner.

Peak temporary disk can contain the receive body, incoming spool, inflated entries,
prepared pack and index sidecars at the same time. Decoded objects join them for a
push of up to 1 MiB and for a pack that has to be written anew. A kept pack is the
incoming spool itself, unless it needs more bases. The server's 8 GiB wire limit is
not a disk-capacity estimate.

One caller-owned
scratch ledger covers quarantine and preparation through the existing shared
Cell disk reservation. Writers admit growth first; sidecar writers admit their
format bounds before creation. Cleanup releases bytes after workers close their
files, without charging renames twice.

Capacity refusal remains a typed cause:
HTTP 413 means the transfer exceeds total capacity, and HTTP 429 means temporary
shared-capacity contention.

## Plan per-ref visibility

[`crab_remote::prepare`](../crates/crab-remote/src/prepare/evidence.rs) creates a `GitVisibilityEdit` for each updated ref. Visibility is an authorization proof, not only an object inventory.

A closure is everything that one commit or tag reaches, and it never changes. A walk can therefore end at any tip whose closure the repository recorded, whichever ref had it. The evidence then lists only the difference to one known closure.

An annotated tag also tells what its commit reaches: the same, less the tag. So a branch that starts at a release lists only what is new, even if no ref points at the release's commit.

```text
Walk backward from the new tip until every path ends at a recorded tip.
Which known closure is close to what the walk found?
  ├─ The ref's own previous one → list the difference
  ├─ A new tip of the same push → list the difference and name that tip
  ├─ Another ref's current one  → list the difference and name its tip
  └─ None                       → list the full closure
```

A push can bring many refs that find none. Nothing tells how the closures of one checkpoint differ, for example, so this happens to refs that were deleted and come back. Only the first of them lists its full closure. Each later one lists the difference to the one before it, unless its own closure is shorter.

| Push | Stored evidence |
| --- | --- |
| Fast-forward | New objects |
| Branch or tag at an existing tip | Nothing but the tip |
| New branch, amend or rebase | New objects, and those that the known closure has beyond it |
| Several tags or branches along one history, also if they were deleted before | That history once, then the steps from one ref to the next |
| History that no ref shares | Every reachable object |

The difference is exact in both directions. An object too many would let a fetch skip what its client lacks, and one too few would break a clone. Membership in the union of unrelated refs is no proof, because the new tip may not reach all of them.

Refs of one push become visible together, so each can build on another one's new tip. The planner takes refs that move first. New ones follow in the order of their history, so that each lies near the one before it.

The push that brings a long history leaves one recorded tip for each ref. A branch or tag at an older commit would have to list everything beneath it. So the planner also notes what each commit on the first-parent line of one branch added: the default branch, or else the longest one. Any other commit of that line then differs from a known one by the steps between them, and nobody has to read the history again.

| Who plans the push | What it knows about older commits |
| --- | --- |
| The node that took the long push | Every commit, in memory ([`repository/history.rs`](src/repository/history.rs)) |
| A later owner, or the same node after a restart | Older tips that a checkpoint recorded, 32 commits apart near the tip and further apart behind it |

Without either such a push takes longer, and its evidence is still exact.

Only a [logged push](#build-on-another-branch) uses the closure of a ref that it does not move. A direct publication lists the full one instead, because the other ref can move or disappear before anyone reads the evidence.

Native Git receive requires an active allow rule for non-fast-forward branch
updates. A generated pull request head rebase can replace the exact leased
head through browser publication. Both paths honor matching block rules and
their current bypasses.

The receive plan records verified rewrites and
checks the old and new trees for locked paths even when both commits were
already visible. Final authorization rechecks policy under the shared lease.
Replacement visibility authorizes only the rewritten ref's new history.

Commits, trees, and tags require their outgoing edges when a closure expands. Proven blobs are leaves. Gitlinks remain external. Unreachable incoming objects never enter a ref's visibility evidence.

### Send a fetch only what its client lacks

A client names the commits that it wants and some that it has. [`FetchNegotiation`](../crates/crab-read/src/fetch_negotiation.rs) answers from the recorded closures, so its cost follows the difference and not the size of the repository.

```text
Which commits of the client does a visible ref reach?
  └─ The client has everything that these reach
What does the wanted commit reach beyond that?
  ├─ Every step between them is recorded → list those steps
  ├─ Up to 16,384 commits are not        → walk them and compare their trees
  └─ More are missing                    → compare the complete closures
```

A recorded step can bring many commits, for example all that one push brought. If the client already has some of them, a walk over the others leaves out what it has. The walk ends early if the client lacks far more commits than it named, because it would cost more than it saves.

| Rule | Reason |
| --- | --- |
| Only visible refs decide what the client shares | The answer must not confirm a hidden commit |
| An undecided object is sent | One too many costs bytes. One too few breaks the clone |
| A wanted object is sent, whatever the filter says | A client that left content out asks for it later by its ID |
| The server is ready once every wanted commit reaches a shared one | An earlier answer would send history that the client has |

While it compares trees, the walk learns which files and directories are versions of each other. A fetch of 100 objects or more sends them as deltas of each other, because its client would otherwise copy the versions that it has into the new pack. See [how a large fetch gets new deltas](../crates/crab-remote-git/REFERENCE.md#new-deltas-in-a-large-fetch).

Other requests differ in what tells the server which objects to send:

| Request | Source |
| --- | --- |
| Clone | The closures of the wanted refs. Those of other refs stay unread |
| Filter by object type, such as `blob:none` or `tree:0` | The same closures, and the type of each object, which its pack records |
| Clone with a depth or another filter | A walk from the wanted commits. Beyond 1,024 commits Git itself selects the objects from local copies of the packs |
| Fetch of a shallow client, or with another filter | The complete visibility index of all refs. A shallow client lacks part of the history that its commits reach |

A push can take a commit away after the client listed it. The owner keeps its views before the last 16 such pushes for up to 30 seconds, and answers from the latest one whose refs reach every wanted commit. A push that only adds commits needs no such view, because the listed ones stay reachable.

## Prove pointer content before upload

Graph validation returns valid Crab and LFS pointer dependencies. `crab-read::dependency_proof::verify_dependencies_except_crab` proves the referenced payloads against the admitted repository snapshot before immutable Git artifacts upload.

### Normalize the dependency batch

Before storage input/output, the verifier rejects:

- More than 1,024 dependencies
- Dependencies exceeding their pointer-format or provider object limits
- Unrecognized pointer shapes
- Conflicting sizes for one content identity

Repeated content is verified once. Crab Blake3 identities and LFS SHA-256 identities remain distinct.

One 120-second deadline covers selection, admission wait, and content verification for the complete batch.

### Verify Crab pointers

`verify_crab_pointer` uses an origin-only store and an explicit shard selected from the captured snapshot. It validates:

1. Shard identity and bounded record structure
2. The exact ordered reconstruction recipe
3. Xorb identity and serialized payload digest
4. Each selected chunk after decompression
5. Reconstructed byte length
6. Whole-file Blake3 identity

Repeated chunk occurrences retain order. Empty files need no xorb. The proof writes no ref, receipt, cache entry, or local Git object.

Snapshot-bound lookup cannot read a newer manifest, journal transaction, or acceleration row. Each scan reserves its complete shard-visit budget before dispatch. Failure and cancellation do not refund visits or cache incomplete absence results.

### Verify LFS pointers

`LfsObjectStore::verify_origin` reads the exact primary object from origin. It rejects a mismatched response size before streaming, then checks actual length and SHA-256.

Publication proof bypasses receipts and replica fallback. Existing ordinary LFS reads retain their receipt and fallback behavior.

The primary LFS OID and size identify stored bytes after extension processing. Extension hashes describe client transform inputs, not extra server objects. See the [Git LFS extension specification](https://github.com/git-lfs/git-lfs/blob/main/docs/extensions.md).

### Make LFS locks authoritative at publication

LFS file locks are repository-path policy inputs at the Git publication
boundary. The HTTP adapter authenticates the repository request, stores the
stable provider subject through `crab-lfs::LfsLockManager`, and resolves display
names only while forming a response.

```text
Git LFS lock, verify or unlock
  └─ HTTP auth and limits → CAS lock manager → lock record

Early client verification → receive-pack → changed-path hashes
                                               ↓
HTTP lock operations ──────────→ renewing lfs-locks lease
                                   ├─ lfs/locks/blake3(path)
                                   └─ atomic ref journal
```

A conditional create makes one path exclusive across replicas. Release writes
an owner- and ID-checked CAS tombstone, so a stale request cannot release a
newer holder. Same-owner create and exact unlock retry recover lost HTTP
responses without creating a second state transition. Bounded list scans return
ID-sorted pages; verification divides that page using the authenticated
subject.

The receive plan retains fixed-size Blake3 identities of exact raw Git paths
changed by every newly introduced commit. It walks to the already visible
repository frontier, compares merge commits with every parent, expands
tree/leaf replacements, and treats a rename as deletion plus addition.

This
history-wide proof prevents a change-and-revert pair in one push from hiding a
locked edit. Hashing preserves non-UTF-8 Git path identity without adding
attacker-controlled strings to the long-lived plan; a collision can only cause
a conservative rejection because lock paths are compared by the same identity.

Lock creation, unlock, and the final receive check share the renewing
`lfs-locks` repository lease. Receive already holds ref leases and GC fences,
then acquires this guard, reads at most 10,001 active records, rejects an
over-limit set, verifies that no changed hash belongs to another subject, and
commits the journal before releasing the guard.

Therefore either the lock
mutation linearizes first and the push observes it, or the push commits first
and the later lock applies to subsequent changes. Storage or coordination
failure is fail-closed.

A logged push takes no lease. It checks the owner's copy of the lock list, which
is at most ten seconds old. Lock changes run on the same owner. Each one waits
for the pushes that rely on the copy, then discards it. The two orders above
therefore still hold.

The standard Git LFS pre-push hook remains useful for earlier feedback, but it
is not trusted. Native pushes, browser content publication, and pull merges all
reach the same receive publication boundary. The supported deployment gives
object-store write authority only to server workloads; a direct storage writer
is an operator outside this authorization model and could mutate any Crab
state, not only locks.

### Retain CPU admission after caller cancellation

Shard scans, hashing, recipe extraction, and pointer reconstruction use blocking workers. A timed-out caller can return while its bounded worker continues cleanup, but the worker retains its semaphore permit until exit.

Four shard scans, four Crab pointer proofs, and four LFS bodies can overlap per process at their respective stages. These stage limits supplement the push and transfer slots; they do not replace the whole-request deadline.

## Hold publication authority

`crab_remote::publication::with_leases` acquires the writer authority that spans validation, upload, marker commitment, invalidation, and cleanup.

Receive queues recovery and final publication on the loaded repository.
It releases the local mutex between those phases so disjoint pushes can
validate and upload concurrently. After upload it takes the mutex before
the LFS and policy leases, then releases it once the commit attempt returns.
Each wait is cancellable and bounded to 30 seconds. Reads never take this
mutex. A catalog replacement or owner handoff can create another queue, so
every writer still needs the storage leases and the managed Cell decision.

### Admit managed Git pushes

This section and the next one describe publications that write object storage
directly. Most Git pushes use the
[push log](#log-branch-and-tag-pushes-in-the-cell) instead.

For native pushes to personal repositories without a fork or import grant,
[admission](src/git/receive/fence.rs) reads the owner epoch, pending work,
branch protections, rulesets and recent transaction IDs in one Repository
Cell snapshot. Independent validation can overlap a publication turn.
When admission finds pending work it waits for the turn, then rereads
the decision before recovery.
The [owner sweep](src/server/background.rs) checks for displaced pins every
ten seconds. It skips a busy publication turn and reads the cleanup token
and pending decisions in one Cell snapshot. The next sweep retries work
left by an interrupted leader.

| Operation | Owner reuse | Required origin evidence |
| --- | --- | --- |
| Discover refs | Up to 64 recent activation IDs select terminal records for reuse | Fresh matching head inventories and a verified committed record for each hit, including ref membership |
| Protect uploads | Overlapping writers on one placement and owner epoch share GC claims for up to ten seconds of admissions | Upload pins in both domains before checking either gate, separate ref leases and an exclusive pin pair per decision |
| Authorize refs | The Cell checks archive state and both policy versions inside the decision | Retain policy leases for concurrent catalog, membership and default branch changes. After the upload, read the credential and the pusher's access again. The Cell refuses a decision that executes more than 500 ms later |

[Ref capture](../crates/crab-metadata/src/capsule_protocol/store.rs) always reads
unresolved records again. Concurrent readers share the first verified
read of a selected terminal record. An empty projection costs extra reads. It cannot
change the visibility of a push.

After group publication, the owner retains the last transaction record
confirmed by the storage CAS, exact marker and epoch check. It can answer
discovery and the next predecessor check for a matching store, prefix,
ref epoch, activation and member transaction. The writer always reads the
current branch and obtains its CAS token from storage. A cold or mismatched
projection uses ordinary record and marker resolution. Cellar selection
can evict this evidence but cannot create it.

[Managed admission](../crates/crab-remote/src/publication.rs) pins the global and
repository domains before checking either sweep gate and the storage binding.
The first admission after a sweep records writer history in each domain.
A sweep must see a pin or finish before the publisher captures state.
The last borrower retires the upload pins unless the decision has taken
exclusive ownership. Displaced
owners cannot authorize new decisions. After recovery the owner sweep can
reap orphaned pairs from older epochs. A failed upload cleanup can block
GC and handoff until the owner epoch changes.

[Webhook reservation](src/server/webhooks.rs) checks for active local
subscriptions in the Repository Cell before queuing public ref events.
A fork's upstream reservations remain independent. Discovery checks for
due deliveries before issuing a durable claim. The claim still rechecks
delivery state and current subscriptions. An empty queue needs no write.
A logged push starts this work only if its append found a delivery that waits.
The sender also looks for missed ones in the background.

### Group independent Git pushes

After immutable upload, [the receive queue](src/git/receive/batch.rs) can group
up to 16 ready pushes to different existing branches of one personal repository.
Each push must change paths. The first writer collects waiters while acquiring
the LFS and ruleset leases. It checks the queue again after the first
writers prepare their capsules. A lone writer proceeds immediately.

An eligible native request to move one existing branch gets a plan ID
derived from the repository, actor and exact wire request. Every attempt
of this plan contends on the same branch. The owner checks the plan intent
and terminal receipt under the branch lease, without writing a second lease
for the plan. Recovery and callers with independently supplied plans still
acquire the plan lease before the branch lease.

After proven publication, the [branch owner](../crates/crab-remote/src/branch_lease.rs)
can lend the renewing storage lease exclusively to the next push on the
same store, repository, branch, owner and Cell epoch. Up to 256 idle grants
can wait 250 ms each. Handoffs stop five seconds after acquisition begins,
or sooner for a short lease. An external writer can encounter a busy branch
during this interval. A local ordinary writer drains an idle grant before
claiming. Failed or uncertain pushes release the lease. A process crash
leaves the storage TTL in force. Each request checks authorization, GC
admission, policy and the expected ref independently.

A prospective member registers before claiming the branch. Concurrent
candidates with ref and GC protection can share a repository view. Enrollment
closes after three milliseconds and before any origin read. A lone writer
skips this wait. Checkpointing always forces a new read.

Only a validated lease holder enters the ready queue. If peers
are still preparing when the first wave finishes, the leader can wait once
before the final queue check. The limit is the leader's own preparation
time before queuing, capped at two seconds. Enqueuing or abandoning the last
candidate wakes the leader. Later arrivals cannot extend the deadline.
A writer that misses this turn can lead the next one.

Single-leaf uploads use the [direct capsule integrity checks](../crates/crab-storage/docs/integrity.md).
A successful write of up to 64 KiB can populate the existing bounded
verified cache. Reusing a section requires a matching transport and path,
current read authorization and a fresh section verification. Strict origin
proofs bypass this cache.

Imports, organization billing, branch creation or deletion, tags, HEAD
changes, API writes and multi-ref requests keep individual publication turns.
So does a rewrite that has to keep the previous tip for Actions.

1. Writers retain exclusive ref leases and GC protection. They read
   LFS locks once and individually check authorization, paths and rulesets
   and reserve events. When all borrowers of one upload pair are in the
   decision, the queue seals admission and transfers the pair to the first
   attempt. The new attempt ID is the pin's ID. No further upload can borrow
   that pair. This saves two creates and two retirements per complete group.
   If other borrowers remain or the window changed, the queue
   [creates separate decision pins](../crates/crab-coordination/src/gc_fence/publication_pin.rs)
   after validating the claims. If the first attempt cancels during those
   writes, the queue retires its pins and retries with the survivors.
2. The [Repository Cell](src/cells/repository/git_publication.rs) checks the
   owner epoch, placement agreement and distinct refs, attempts and plans.
   It hashes each submitted transaction and checks the prepared descriptor,
   base root, existing branch edit and any recent push or attribution hints.
   One durable decision records the prepared descriptors and applies recent
   push and attribution hints once, including for a single survivor. Readers
   still require the matching receipt or visible transaction. Writers that
   fail validation drop out before the decision.
3. [Group publication](../crates/crab-write/src/capsule_protocol/group.rs) writes one
   intent per plan concurrently with the preparing record. All must succeed
   before any conditional ref head is staged. A single conditional
   update of the transaction record from preparing to committed makes every
   successor visible. Each ref digest maps to its own capsule transaction ID.
   A reader of one branch checks that binding without loading sibling refs.
4. The server waits for the shared immutable marker and verifies the ref epoch.
   Each intent plus that marker proves the individual push. Receipt resolution
   can persist a terminal copy later. [Receipt recovery](../crates/crab-metadata/src/capsule_protocol/plan.rs)
   repairs a missing marker only from a matching committed coordinator.
   A verified immutable marker needs no second conditional create.
   One Cellar command records
   the activation and a cleanup token, hands the Actions event of each member
   to planning and clears the pending decision.
   Only then can the server delete the decision pins, repository first.
   The next completion must acknowledge that exact token. A cold owner
   retries both deletes from the saved identity. A lost acknowledgement
   leaves either the pending decision or its cleanup token recoverable.
   Single survivors keep their original activation and version-one record.
5. [Recovery](src/git/receive/fence.rs) takes plan locks in order, then ref and
   GC leases, and rechecks the exact pending decision. It verifies an existing
   commit or aborts abandoned preparations and retries the entire group.
   A replacement activation requires durable receipts for every original plan
   before cleanup. Uncertain outcomes keep the decision and pins for retry.

Managed branch moves leave optional run folding to background checkpoints.
[Preparation](../crates/crab-write/docs/publication.md#defer-historical-work-in-format-2)
still enforces the 64-segment limit and uploads each recovery leaf.

The object store remains authoritative for committed Git refs, Xet and LFS.
Git success waits for publication there, including for logged pushes.
Retain the full storage root including shared Xet objects. Pending decisions
and collaboration still require durable Cellar data. A copy of the Git prefix
alone cannot restore a managed service.

**Upgrade readers first.** Single publications keep version 1 transaction
records. Groups use version 2. Deploy compatible server owners, CLI, readers
and maintenance workers before grouped writes. Earlier readers reject group
records. Draining pending Cell decisions alone cannot downgrade stored records.
The Cell keeps the existing singleton shape and an ordered array for a group.
Upgrade peers together. The batch command now sends the canonical transaction
in place of a ref name. Mixed peers reject mismatched command inputs.

### Log branch and tag pushes in the Cell

[The push log](src/git/receive/push_log/mod.rs) commits a push in the
Repository Cell before publishing its Git refs and capsules. Cellule owns the
decision. The installer proves that a direct reader can see the result.

```text
git push
  → validate, then prepare one leaf and note the refs it moves
  → append both to the Repository Cell with the push's side effects
  → show the push in the owner's live view
  → worker stores successive pushes of a branch as one run,
    then moves each ref head once
  → confirm installation through the accepted sequence
  → reply to Git
```

The push releases its ref locks and preparation slot before waiting. It
watches the same session's installed prefix. A later independent write can
finish first. A gap, closed session or disconnect cannot prove installation.
If the reply is lost, the decision still stands. A retry that finds a logged
receipt settles the log before returning success.

| `cells.durability` | What commits the Cell decision before Git publication |
| --- | --- |
| `bucket` (default), or a node without followers | One Cellule group commit in object storage, shared by concurrent pushes |
| `fleet` with followers | The required follower flushes or bucket publication |

#### Choose the path

| Publication | Path |
| --- | --- |
| Git pushes of branches and tags | Log |
| Other ref namespaces, ref names above 125 bytes, a first branch that has to become the default one | Direct |
| More than 256 refs in a repository with webhooks, whose deliveries then name a receipt instead of the refs | Direct |
| Merges, browser edits, ref APIs and S3 or Hub writes | Direct |
| Forks, mirrors, imports and organizations under billing | Direct |
| Deletions that retarget stacked pull requests, issue closures in other repositories | Direct |

Direct means the leases and the managed decision above. A direct publication
writes object storage itself. It first lets the worker install the whole log
and ends the session. A push that arrives meanwhile waits up to two seconds for
it, or publishes directly too.

#### Keep one order

| Rule | Bad outcome it prevents |
| --- | --- |
| One session of one owner epoch extends the log. The Cell refuses other appends | Two owners accept different pushes |
| A new owner installs the log before it serves any request | A fetch misses an acknowledged push |
| A node whose session failed refuses Git reads until someone installed its pushes | A request that began earlier reads object storage and misses one |
| Each push locks its refs locally, in name order, and reserves the names that it creates | Two pushes build on one head, or create `a` and `a/b` |
| Receipt, webhooks, pull request updates, issue closures and push hints commit with the push | An acknowledged push loses its side effects |
| The worker extends only the exact head that it expects | It overwrites a ref that something else moved |
| The refs of one push become visible together at the origin | A reader rejects a capture that shows only some of them |
| One GC pin covers the session. The worker checks both gates every ten seconds and ends the session if one is closed | A sweep deletes an accepted leaf, or never gets its turn |

Maintenance waits for the log, works on object storage, then moves the live
view to the root it published. It takes one of the server's maintenance slots
only once the wait is over, so a repository whose storage fails blocks no other.

#### Build on another branch

A new branch usually starts at a commit that another branch has. Its leaf lists
only the [difference to that branch's tip](#plan-per-ref-visibility), so readers
need the tip's closure to understand it. They keep closures of current tips only.

| Who | Keeps the tip readable by |
| --- | --- |
| The push | Appending while the other branch still has that tip. It holds a lock that moves of the branch need |
| The worker | Writing the head of the other branch at that tip first, then the new one, then the next move |
| A checkpoint | Folding whatever prefix the origin shows. That order makes every prefix complete |

If the branch moves while a push is prepared, the push starts over. A quick one
keeps the branch in place this time. One that took more than half a second lists
its full closure, because holding a busy branch that long would stop its pushes.

#### Keep object storage usable after every write

The worker can stop after any write, and other nodes read object storage at any
time. Independent branches become visible in any order. These pushes wait:

| A push that | Becomes visible after |
| --- | --- |
| Builds on the tip of another branch | The push that set that tip, and before the branch moves on |
| Shows commits or files that another push packed, as a merge does | That push |
| Takes a name that another push freed, such as `a/b` after `a` | The deletion |
| Has a leaf above 1 MiB, which the worker does not read | Every earlier push of its batch |

Log entries do not name these pushes. The worker finds them from the leaves,
which list what a push packs and what its refs show. See
[`order.rs`](../crates/crab-write/src/capsule_protocol/logged/order.rs).

#### Share appends

A Cell runs one request after another, and each has to become durable. The owner
keeps up to four [appends](src/git/receive/push_log/appends.rs) on their way.
Pushes that find all four taken go together in the next one, up to 32 pushes and
2 MiB. Each ref counts as 2 KiB beside the leaves, so an append changes at most
1,024 refs, which is what one push can name.

The owner refreshes grants with 100 ms or less left before queueing. If every
grant in a waiting group has 100 ms or less left, the pushes retry without
sending a command. For mixed groups the Cell checks each grant, then checks
the earliest accepted expiry before commit.

| In one append | What happens |
| --- | --- |
| Policy changed, or another session took over | It refuses all pushes, as it would refuse each |
| The access check of one push expired | Only that push is checked and sent again |
| It fails for another reason | Nothing is committed. Each push goes alone and reports its own error |
| Its reply is lost | Each push waits for the session to close, then looks for its transaction in the log |

#### Store each push in one row

Every node that proves a commit writes each changed page of the Cell's database
several times. So a push changes few pages: it adds
[one row](src/cells/repository/git_log/record.rs) with all that belongs to it.
Its leaf is compressed.

```text
git push                             later, for 32 or more pushes at once
  → add one row to the log             → move their hints to the readers' records
      names    request, transaction    → keep their names as one receipts row
      header   accepted refs, hints    → delete their rows
      leaf     compressed
```

Later appends file the installed pushes, the oldest first. A log that ends its
session files the rest, so nothing is left in it when a direct publication starts.
Filing a push of many refs can outlast the access check of the pushes that wait
behind it. They are then checked again, but the append keeps what it filed.

| Reader | Finds a push that is not filed yet |
| --- | --- |
| Recent pushes of a user, attribution of a merge | In the log's rows, before it looks at the records |
| A client that repeats its request | In the log's rows, then in the receipts |
| The next owner | In the log's rows. It installs what the origin lacks |

#### Share storage writes

An accepted push wakes the worker for its sequence. The worker installs
ready entries together. Pushes arriving during a write share the next batch.

Before returning any result, the sender checks that the Cell returned one
outcome per push. Each accepted sequence must be unique within the group
and newer than that push's observed position. A malformed reply leaves
the commit uncertain, so each caller resolves its transaction by identity.

| Waiting pushes | Writes to object storage |
| --- | --- |
| Up to 64 pushes of one branch, up to 896 KiB of leaves | One run and one head |
| One push to each of several branches | One leaf and one head per branch |
| A push that moves several refs | One run, one group commit and one head per ref |
| A leaf above 1 MiB | Stored before the append. After 24 of them in a row on one ref the next push goes direct |

Branches that move in separate pushes share nothing, so the worker writes many of
them at a time. It takes the next pushes once all writes of these have ended.
Until then up to 4,096 more can gather. A branch gets one run and one head for
all of its pushes that gathered, so these hardly take longer than fewer would.

All repositories of a node share these writes: 32 at a time at first, up to 128
while storage answers within half a second, and fewer when it takes longer. A
single disk completes a fixed number of writes a second, so more of them at a
time only make each one wait. The renewal of the node's lease would wait among
them, and a node without its lease stops.

A run is the leaves one after another with one combined directory, the format
that repacking already writes. A log entry holds no head. The owner builds its
own from the entry's facts, and only the worker builds those of the origin. See
[linked ref history](../crates/crab-metadata/docs/roots.md#capture-linked-ref-history).

#### Read from the live view

Fetches, clones and ref lists on the owner read refs from the open view instead
of object storage. It opens as soon as a client asks for the refs to push to,
while that client still builds its request. Three Git reads within ten seconds
open it too, because opening costs about as many requests as one fetch.

A client lists refs and asks for their commits in two requests. While the view
is closed, the second one uses the refs that a client listed within the last ten
seconds, if they name every commit that it wants.

Without an open view, a request asks object storage for the root and for a list
of the ref heads at the same time. If neither changed, it uses the
[last view](src/repository/views.rs) of the repository. If one did, it reads
only what that view lacks. A new session starts from the last view as well, and
leaves the one of the origin behind when its log ends. These views may take 1/32
of the process's memory.

Only the owner can accept a push, so its view was complete when it last proved
that it is the owner. A node that lost the repository closes its view and
forwards requests to the new owner.

Git reads use such a proof for up to 100 ms from the moment before the owner
asked for it. Every accepted push renews it. The next owner shows nothing newer
for its first 110 ms, so a client never misses a push that another one already
saw accepted:

| Next owner | Waits before it |
| --- | --- |
| Finds accepted pushes that object storage lacks | Serves its first request |
| Opens the log | Accepts the first push |
| Publishes directly | Writes the first ref |

Requests that come earlier take part of that time. A node that loads its own
repository again waits for nobody, because every owner takes the next epoch.
All other requests need a proof from after their arrival. A node runs at most four
lookups for a repository at a time. All requests that arrive meanwhile share the
next one.

An open session also keeps the last opened Git view: pack locators, proofs of
what each ref reaches, and the layers of the last checkpoint. The next push or
fetch adds only the leaves that were accepted since. Its cost therefore does
not grow with the number of pushes since the last checkpoint. Copies of a view
[share](../crates/crab-metadata/src/shared_collections.rs) everything that the new
leaves did not change.

The view names each push by its own leaf, which the origin may only have inside
a run. A session therefore keeps those leaves in memory, and so does every view
derived from it. The worker moves the session to the origin's runs after each
checkpoint, once 32 MiB of installed leaves gather, and before it ends the log. A
clone that started before keeps the earlier leaves until it ends. Caches copy the
parts of a leaf that they keep, so none of them holds on to a leaf.

The leaves of all repositories may take an eighth of the process's memory. A
push that finds no room there goes direct. That also ends its session and frees
the leaves that it kept.

A checkpoint becomes urgent once a pushed branch has 1,024 pushes since the last
one, or the repository has 4,096 or 64 MiB of them. It costs about the same for
each push, however many it takes. The limits are for processes without an open
session. These follow every branch back to the last checkpoint, and released
clients preview Crab files only while less than 128 MiB came after it.

After 8,192 pushes to one branch or 1 GiB in the repository without a checkpoint,
the next push goes direct and has to make one first. The server cannot open a
repository that has more than 2 GiB of them.

GitHub names the repository of a GraphQL request in its body. The handler finds
it there and forwards the request like any other. Forks take no logged pushes
and open no view, so object storage always has their refs.

#### Stay open after a push

Opening a session takes four to seven requests to object storage one after another.
The push that ends a pause would wait for them, so the session outlasts the pause.

| Once | The worker |
| --- | --- |
| No push came for ten seconds | Ends the log. Nobody has to recover it if the owner stops, and the session keeps no leaves. The next push starts the log again |
| No push came for five minutes, and no Git read for ten seconds | Closes the session |
| A gate of garbage collection closes | Closes the session, because the sweep waits for its pin |
| Cellar unloads the Cell after the log ended | Closes the session. Other nodes ask the owner of each pin whether it still runs, which would load the Cell again |

An open session reads the two gates every ten seconds. Five minutes of that cost
less than opening another one. A session only stays open that long while its view
is one of the last views that the server keeps, so both share one memory limit.

#### Read a repository that another node owns

Only the owner shows a push at once. Another node reads object storage, which
lags until the worker has installed the push.

| Work | How it sees every accepted push |
| --- | --- |
| Auto-merge, CI pipelines, table maintenance, browse and code indexes | Runs on the owner. Other nodes skip the repository |
| Fork sync, new forks, fork pull request updates, copies between repositories, linked branches, dataset jobs, file deliveries, CI checkouts | Calls `Server::catch_up`, which has the owner install its accepted pushes first |
| Dashboards, workspace search and other lists over many repositories | Can lag. Nothing is decided from them |

Catching up costs two requests between nodes and none to object storage. It
fails with a retryable 503 if the owner cannot be reached.

#### Bound how old an authorization can be

The append checks the repository's own rules by version. Access and
organization rules live in other Cells, so the Cell cannot check them. A push
must execute its append within 500 ms of starting to read them. Later than
that, the owner reads them again.

Every change that can refuse a push or a fetch waits 550 ms after it is durable
and before it reports success. This covers members, teams, repository grants,
visibility, automation credentials, rulesets, properties, names, transfers and
deletion. Nobody who saw such a change succeed can see a later push commit, or a
later fetch start, under the old rules. A push that executed before the change
can still appear shortly after it.

Pushes and fetches of the same moment share their access reads. A request may
use another's answer while more than half of the 500 ms is left. A push then has
only the rest of that time. If requests keep coming, one of them starts the next
read early, so that none has to wait for it. A shared answer can allow a request
but never refuse one. A request that would be refused reads again on its own.
Forks and direct publications always do.

A Cell holds back every answer, also to a read, until all of its earlier commits
are durable. A read of the Repository Cell would wait for other people's pushes,
so a push sends it nothing but the append. The open session holds the branch
rules and the auto-merge setting, and the append compares both.

#### Recover

| Failure | Result |
| --- | --- |
| The Cell refuses an append | Nothing committed. The push is checked again and retried, or published directly |
| An append gets no answer | The session ends. Its worker installs what committed, and the receipt answers the push |
| Object storage fails after a Cell decision | Success waits for installation. The worker retries. A disconnected client can have an uncertain outcome |
| The owner stops or crashes | The next owner reads the whole log from the Cell, finds which of its heads the origin shows, and installs the rest |
| A head differs from the log | The worker keeps the push, retries and logs it. It never drops an acknowledged push |

A client that repeats the same request within an hour gets the original answer
unless its refs moved since. Receipts of the latest 131,072 pushes stay that long.
Earlier ones can go after ten minutes, because a search may have to read them all.

The server searches only if it knows every commit that the request names. A push
that lost a race usually brings a new one, so it is refused without a search.

Leaves above 1 MiB go to object storage before the append, and their entry names
the stored object.

A copy of the Git prefix alone lacks the pushes that still wait in the log.
Keep the whole storage root, which also holds the Cells.

#### Upgrade all nodes at once

Stop every older node before the first new one starts, as the Helm chart does.
Update other programs that open the storage root directly as well, such as the
S3 gateway and the CLI. New versions read everything that older ones wrote.

There is no way back once a push has been logged. Older nodes know nothing of
the log or, as v2.0.0-alpha.3 and v2.0.0-alpha.4, refuse the rows of newer ones.
Older versions also refuse a ref head whose run holds several pushes,
and [evidence that starts from another branch](../crates/crab-metadata/docs/visibility.md#start-from-another-refs-closure).
To return to one, restore the whole storage root from
[before the upgrade](deploy/operations.md#replace-a-version-or-restore-a-deployment).

### Acquire resources in one order

A logged push takes no storage lease. It holds its local ref locks, then the
shared LFS lock list, then the lock for new names. Every other publication uses
this fixed order:

1. Sort and deduplicate edited ref names
2. Acquire each per-ref lease
3. Acquire the global GC writer fence
4. Acquire the repository GC writer fence
5. Run the publication callback
6. Stop heartbeats and release fences in reverse order
7. Release ref leases in reverse order unless handed off as described above

An empty ref set uses the shared batch resource. Partial admission always releases earlier resources before returning or retrying.

The five-minute leases renew at one third of their lifetime. Renewal failure cancels the owned operation, which still drains its stateful work and cleanup before release.

### Serialize ref namespaces

Per-ref locks do not prevent this race:

```text
writer A creates refs/heads/feature
writer B creates refs/heads/feature/child
```

Both names have different locks, but Git forbids their coexistence. `crab-write::journal::commit_edits` therefore acquires `git-ref-namespace` after edited-ref and GC admission when a batch creates or deletes refs.

Under that namespace lease, the journal rereads one coherent snapshot and validates the complete candidate namespace. An atomic delete of the parent and creation of its child remains valid.

Existing-ref updates need only their per-ref leases because they cannot introduce a new namespace collision.

### Recover durable lock holders

Ref leases carry holder identities into prepared journal edits. A successor can release an abandoned holder only when a visible transaction proves that exact ref and holder committed.

Matching by holder prevents cleanup from deleting a successor's lease. The server retains leases through commitment and explicitly awaits release on every outcome.

## Upload immutable artifacts

`Prepared::upload` runs while ref leases and both GC fences remain held. It changes no refs.

The upload sequence is:

1. Confirm that the prepared reader matches the supplied repository snapshot
2. Prove every external Crab and LFS dependency
3. Upload any Crab-native xorb and shard artifacts attached by a composing caller
4. Upload the self-contained Git pack
5. Upload kind, index, and reverse-index sidecars when the store permits direct evidence
6. Upload each per-ref visibility edit
7. Build journal edits that bind ref names, old and new OIDs, peeled tags, holders, and evidence hashes

Failure can leave unreferenced immutable objects. It cannot expose refs because the active journal marker has not been attempted.

Immutable objects may be safely deduplicated by their content identity. Cleanup must never remove committed objects or content inside the GC grace period.

## Commit the ref journal

`Artifacts::commit` first checks that the prepared repository remains current. It then calls `crab-write::journal::commit_edits` with the admitted snapshot, ref edits, optional symbolic HEAD change, pack entries, shard entries, and original cancellation token.

### Build the transaction

The journal commit:

- Compares every expected old OID with the snapshot captured under retained leases
- Reads causal parents for each ref
- Writes immutable transaction data
- Writes prepared per-ref heads
- Attempts one active marker that makes the complete batch visible
- Promotes or cleans prepared heads only after classifying the marker outcome

The active marker is the atomic visibility boundary. Pack uploads alone do not change refs. Prepared heads alone do not form an accepted ref state.

### Handle marker write errors

A failed marker request does not prove that storage rejected the write. The metadata journal attempts bounded readback:

```text
Write active marker
  ├─ Success → committed
  └─ Other result → read back exact marker bytes
       ├─ Match → committed
       └─ Different or unreadable → check compaction frontier
            ├─ All edited refs descend from transaction → committed
            └─ Proof missing → RefJournalCommitUncertain
```

An absent marker counts as rejection only when every edited ref's immutable compaction frontier proves that the attempted transaction did not become authoritative. A different, oversized, or unreadable marker remains uncertain.

`RefJournalCommitUncertain` preserves the transaction ID, original write error, and readback error. `crab_remote::publication::journal_outcome` maps it to `CommitOutcome::Indeterminate` instead of ordinary rejection.

Native Git has no idempotency header or Crab recovery-token field. The HTTP
server therefore hashes the exact receive wire body together with the
repository and authenticated subject, and uses that stable binding as the
publication plan identity.

A repeated identical push can resolve a committed
plan receipt after a lost response or a pod restart without parsing the pack
again.

If no receipt proves commitment, the server still fails the transport
without emitting a per-ref rejection; it must not replay an ambiguous plan
merely because the current ref value looks unchanged.

### Never roll back after the marker attempt

Cancellation before the active marker removes prepared heads and leaves refs unchanged. After the marker attempt, the operation must finish reconciliation and promotion.

A late namespace-lease, renewal, cleanup, or readiness failure cannot replace a known successful commitment with rejection. Prepared heads are never rolled back after marker attempt.

## Make committed refs readable

Journal commitment makes refs durable before the derived object catalog necessarily covers their objects. `crab-remote-git` returns `RepositoryIndexing` while active transactions still need compaction.

`crab-write::generation::make_readable` composes three operations:

```text
Compact committed transactions → publish catalog for generation
  ↓
Bind and recheck visibility
  ↓
Snapshot still current and journal clean?
  ├─ Yes → generation ready
  └─ No  → superseded or pending
```

### Compact the journal

`journal::compact_for_owner` folds committed transactions into the manifest under the renewable generation-owner lease. It waits for handoff, drains bounded waves, publishes the manifest conditionally, and cleans active markers and prepared heads.

Ref locks are released only when their holder matches the committed transaction. Cancellation is checked between complete waves; an active wave finishes its conditional write and cleanup first.

### Publish the object catalog

`generation::maintain_catalog` owns the catalog lease, planning reader, locator writer, checkpoint, and close lifecycle. It validates pack and sidecar evidence, writes current rows before sweeping stale slots, and rechecks the manifest before advancing coverage.

The normal catalog path reads bounded index sidecars and pack trailers.
If a standard Git `.idx` or `.rev` sidecar is absent, maintenance downloads the immutable canonical pack once under the manifest size bound, verifies its Git SHA-1, Crab BLAKE3 identity, and object count, then rebuilds both sidecars with Gitoxide in a bounded temporary directory.

Content-addressed storage publishes the regenerated bytes idempotently.
A present but malformed sidecar still fails closed; the repair path never overwrites existing bytes and never synthesizes visibility proof from pack contents.

Removed tips still require lookup even when surviving refs and new evidence do not mention them. This prevents a deletion from leaving stale locator coverage.

### Bind verified visibility

Readiness binds existing visibility proof to the exact catalog generation. Missing verified evidence returns `VisibilityUnavailable`. The server does not reconstruct proof from unverified object presence.

A newer manifest or active journal after publication returns a superseded result. Another pass captures fresh state.

### Keep readiness separate from acceptance

After a known ref commit or a verified receipt, receive invalidates local
probes before replying. It requests background maintenance unless an import
defers that work. Maintenance opens its own view, and scheduling failures
cannot reject or undo accepted refs. A subsequent Git fetch independently
opens a verified snapshot. The separate default-branch operation still
attempts a readiness reopen after changing symbolic HEAD.

After a logged push, or a direct move of one existing personal branch, the
first request can start maintenance immediately. Subsequent ones share a
rebuild scheduled up to 30 seconds later per repository. Further pushes do not
extend that timer. A branch that reaches 1,024 pushes since its last checkpoint
does not wait for it, and neither does a repository that reaches 4,096 or
64 MiB on all of its branches.
Background polls respect the same deadline. They continue outbox recovery
but skip source probes while a rebuild is queued or running. A waiting job
holds no admission permit and opens its view when it runs.
Shutdown, an explicit repair and a reader that needs the new index wake the
timer. Every other direct publication keeps normal scheduling.
Active builds still finish under the existing worker and sweep rules.
Foreground checkpoints and publication fencing are independent of this timer.

A pass that no reader asked for leaves the browse indexes to a later one in two
cases:

- Accepted pushes still wait for object storage. The next write would supersede
  the indexes.
- The last build took longer than 1.5 seconds and ended less than twenty times
  that long ago. A build names every object, so it takes longer the larger the
  repository is. With this pause it takes less than a twentieth of the time.

A busy or very large repository can therefore show pending browse indexes for
longer. A background poll builds them after the pause, and a reader that needs
them gets a build at once.

Only after a build that failed does a reader wait too: up to 30 seconds at first and
twice as long after each further failure, but never longer than after a success. A
failure can last, for example once an index outgrows its size limit. The pass still
brings the refs in the Repository Cell up to date for pull request filters, and
`tree-attribution` tells the browser when the next build can start.

The three-minute maintenance budget applies only to catalog-only publication.
A pass that also builds the browse indexes runs until it completes. With such a
limit, a large repository would repeat most of its origin reads on every
attempt. Parent cancellation still propagates to the worker, which awaits the
cooperative cleanup before the server closes its runtimes.

A disconnected reader does not own the job. The server drains it during shutdown before closing the remote-read runtime.

## Classify failures by commit boundary

The correct response depends on the last durable action, not the last Rust function that returned an error.

| Failure point | Ref outcome | Cleanup and response |
| --- | --- | --- |
| Header, authorization, or transfer admission | Unchanged | No publication resources acquired; return HTTP error |
| Body spool or receive framing | Unchanged | Remove private temporary directory |
| Lease or GC fence admission | Unchanged | Release partial admission in reverse order |
| Quarantine, graph, policy, or dependency proof | Unchanged | Report unpack or per-ref rejection when Git requested report status |
| Immutable artifact upload | Unchanged | Leave safe unreferenced immutable data for GC; release leases |
| Authorization, archive, or snapshot recheck | Unchanged | Do not attempt marker |
| Marker confirmed absent | Unchanged | Roll back prepared heads and return rejection or failure |
| Marker proven committed | Committed | Finish promotion; readiness may remain pending |
| Marker cannot be classified | Unknown | Preserve transaction evidence; fail transport without false ref rejection |
| Push log append refused | Unchanged | Authorize again and retry, or publish directly |
| Push log append without an answer | Unknown until the session closes | Let the worker settle the log, then answer from the request's receipt. Fail transport if the owner changed |
| Object storage unavailable after an append | Committed | Keep serving the live view; the worker retries |
| Catalog or commit-graph maintenance | Committed | Log pending readiness and retry through authorized maintenance |
| Client disconnect | Depends on boundary | Cancel worker, then drain it while it retains admission and fences |

HTTP error mapping intentionally exposes few details. Pack and graph errors become an invalid receive response. Storage and publication failures return HTTP 503 with instructions to inspect remote refs and server logs.

Git's [report-status contract](https://git-scm.com/docs/pack-protocol#_report_status) describes the actual result for every requested ref. It cannot honestly represent an unresolved historical marker as a known rejection.

## Keep protected-view translation separate

`crab-auth-server` protects a translated repository view. Its receive workflow consumes a `ProtectedPushPlan` with staged objects, a candidate manifest, and a base-bound dependency receipt.

Native Git receive has different inputs and semantics:

| Native HTTP receive | Protected-view receive |
| --- | --- |
| Ref commands plus a Git pack | Prepared push plan and staged objects |
| Must preserve exact submitted OIDs | Can materialize a translated source commit |
| Handles arbitrary branch, tag, and delete commands | Applies protected-view policy and translation |
| Uses native report-status | Uses protected-service response contracts |

`materialize_source_push_in` can synthesize a source commit when a protected view's old tip differs or an update is not a fast-forward. That behavior is valid for view translation and invalid for native push identity.

The HTTP server must not fabricate a protected plan or call another server crate as its publisher. Reusable mechanics belong in `crab-git`, `crab-read`, `crab-remote`, `crab-write`, `crab-metadata`, `crab-storage`, and `crab-coordination`.

Protected receive still publishes a complete manifest through its own finalizer. Active-active writers use a versioned coordinator and projection. Neither currently enters the native journal namespace gate, so coexistence needs separate authority and integration proof.

## Keep ownership at the correct layer

| Layer | Owns | Does not own |
| --- | --- | --- |
| HTTP composition | Authentication, token scope, content headers, request body, transfer slots, branch protection, archive state, report status | Git graph rules or storage layout |
| `crab-git` | Wire framing, pack parsing, delta reconstruction, object validation, ref policy inputs, visibility algorithms | Storage, Tokio, membership, or publication |
| `crab-read` and `crab-lfs` | Snapshot-bound pointer proof and origin content integrity | Ref authorization or commitment |
| `crab-remote` | Shared preparation, lease composition, immutable uploads, and outcome classification | Product authentication or protected-branch policy |
| `crab-write` | Ref journal, namespace gate, compaction, catalog lifecycle, and readiness | Receive wire or repository membership |
| `crab-metadata` | Durable formats, conditional markers, visibility, locators, and receipts | HTTP status mapping |
| `crab-storage` | Object paths, provider semantics, exact writes, multipart transfer, and error classification | Git ref policy |
| `crab-coordination` | Ref leases, internal leases, renewal, and GC fences | Object graph validity |

Callers must await stateful journal and catalog operations. A timeout cancels their token but must not abort their task or drop their future.

## Apply the resource model

The receive path layers independent bounds so one generous resource does not bypass another.

| Resource | Current bound |
| --- | ---: |
| Concurrent pushes | 4 to 64 per process, by memory |
| Concurrent fetch, LFS and archive work | 4 to 64 per process, by memory |
| Request, pack and graph limits | [Git receive limits](docs/git.md#apply-receive-limits) |
| Pointer dependencies | 1,024 |
| One dependency | Pointer-format and provider limits |
| Aggregate dependency bytes | No separate logical-byte cap |
| Dependency batch | 120s |
| Shard visits | 4,096 |
| Shard or xorb body | 128 MiB |
| Recipe entries or reconstructed chunks | 1,000,000 |
| Publication lease time to live | 5 minutes with renewal |

Transport retries have their own storage-client bounds. They do not increase logical graph, pointer, or body limits.

## Read the evidence map

The design is backed by component, composition, provider, and independent-client evidence. Each layer proves a different claim.

| Contract | Source | Tests or qualification |
| --- | --- | --- |
| Receive framing and report status | `crab-git::receive_wire` | Native command, deletion, empty-pack, unpack-failure, and atomic-report tests |
| Full and thin-pack quarantine | `crab-git::incoming_pack` | Native fixtures and remote-base reconstruction tests |
| Ref, graph, and changed-path validity | `crab-git::receive_plan` | Graph-kind, namespace, stale-tip, malformed-tree, rename, intermediate-commit, and policy tests |
| Self-contained pack and sidecars | `IncomingPack::prepare` | Independent Git index and byte reconstruction tests |
| Per-ref visibility | `receive_plan::plan_visibility` | Additive, replacement, tag, shared-subtree, malformed, and limit tests |
| Crab pointer proof | `crab-read::pointer_proof` | Repeated chunk, empty file, corruption, deletion, limit, and cancellation tests |
| Snapshot-bound lookup | `FileIndexLookupSession::for_snapshot` | Later-generation isolation, scan budget, and retained-admission tests |
| Combined Crab and LFS proof | `dependency_proof` and `LfsObjectStore` | Mixed pointer, deduplication, corruption, receipt bypass, and origin-only tests |
| Authoritative LFS path locking | `receive_plan::changed_paths`, `crab-lfs::LfsLockManager`, and `receive::publish` | Raw-path unit cases, shared-guard HTTP test, and native change-and-revert rejection |
| Logged push commit, order, recovery and authority | `receive::push_log` and the Repository Cell's `git_log` | `git_log/tests.rs`, `peer_e2e_tests/push_log.rs` with stock Git and held object storage, `organizations/tests/logged_pushes.rs` |
| Leases and uncertain outcome | `crab-remote::publication` | Contention, durable-holder recovery, marker readback, and cancellation tests |
| Journal and namespace gate | `crab-write::journal` | Conflicting sibling refs, atomic batches, compaction, and holder-safe cleanup tests |
| Read readiness | `crab-write::generation` | Superseded state, missing proof, cancellation, catalog close, and repeated pass tests |
| HTTP composition | `crab-server::receive` | `receive_tests.rs`, `receive_fault_tests.rs`, authentication tests, and RustFS ignored tests |
| Multi-cloud runtime | Helm chart and native Cellar integration | Native provider, crash/partition, restore, scale, and upgrade proof bound to the source, image, SDK, and workload identity; release publication remains blocked |

### Interpret the live fixtures

The existing live fixtures establish these end-to-end facts:

- A native client can push a root commit, updates, branches, lightweight tags, annotated tags, and deletions
- A depth-one client can push when omitted ancestry resolves from committed visibility
- Atomic rewrite rejection leaves every ref unchanged
- An independent client can fetch exact commit, tree, and blob bytes after source client removal
- Tag-only publication preserves the unborn default branch across restart
- A fresh server can classify injected lost replies and rejected marker writes
- Cancellation before and after the commit boundary preserves the expected ref outcome
- A cancelled writer keeps renewing GC fences until cleanup completes
- Browser content writes, branch management, releases, and pull merges use the same publication path

Component timing observations and localhost RustFS timings are diagnostic only. Shared caches, small fixtures, and one machine cannot establish production throughput or latency.

### Repeat focused proof

Build the embedded frontend before compiling this crate. Use a target directory unique to this checkout:

```sh
npm ci --prefix packages/ui
npm run build --prefix packages/ui
CARGO_TARGET_DIR="$HOME/Workspace/crabbuild-target/crab-server-dev" \
  cargo test -p crab-server --locked --lib git::receive::tests
CARGO_TARGET_DIR="$HOME/Workspace/crabbuild-target/crab-server-dev" \
  cargo test -p crab-server --locked --lib git::receive::tests::faults
```

The ignored RustFS commands and fresh-prefix requirements live in [Native Git push](docs/git.md#native-git-push).

## Track remaining recovery and coexistence work

The current implementation does not satisfy these production claims:

- **Abrupt process crash:** Existing tests use cooperative cancellation, graceful shutdown, and fresh server instances. They do not kill the process at every marker and cleanup boundary.
- **Durable client receipt:** Native Git now gets deterministic server-side plan attribution for an identical wire retry. A marker with no committed receipt remains intentionally indeterminate and needs operator inspection or a newly prepared client request; the protocol still cannot carry a portable recovery token.
- **Visibility receipt reconstruction:** Missing journal or visibility evidence cannot yet be rebuilt from a durable verified receipt after restart. Standard Git locator sidecars are repaired from the verified canonical pack body during catalog maintenance; that repair does not replace the visibility proof.
- **Active-active coexistence:** Versioned coordinator writers do not share the native journal namespace gate or commitment authority.
- **Protected-view coexistence:** Protected receive publishes a complete manifest through another finalizer and needs explicit namespace and authority proof.
- **Multi-instance admission:** Interactive-read, application, maintenance and transfer admission are process-local. A deployment-wide limit has to come from its ingress or replica count. Transfer slots assume 256 MiB each and still need load qualification with large repositories.
- **Production scale:** The portable live gate qualifies one cross-replica
  rollout when an operator runs it, but no EKS/GKE/AKS receipt is checked in.
  It does not establish Kubernetes-size push throughput, temporary-disk sizing,
  provider latency, version-selected provider restore, or regional failure
  behavior. The ECS stop limit is shorter than the maximum operation budget.

Do not solve these gaps with a raw manifest upload, journal-only endpoint, fabricated protected plan, fallback reader, or OID rewrite. Each shortcut violates an ownership or outcome invariant above.

## Trace the implementation

Read these sources in order before changing the design:

1. `server/src/git/receive/mod.rs`: HTTP admission, body spool, worker ownership, and public error mapping
2. `server/src/git/receive/publish.rs`: policy, leases, snapshot recheck, upload, commit, and readiness. `push_log/mod.rs` and `push_log/worker.rs` beside it commit logged pushes and install them later. Start with the end-to-end tests in `src/server/peer_e2e_tests/push_log.rs`
3. `server/src/git/receive/validate.rs`: server-selected graph and pack limits
4. `crates/crab-remote/src/prepare/mod.rs`: quarantine, graph validation, visibility, immutable upload, and artifact commitment
5. `crates/crab-remote/src/publication.rs`: sorted leases, GC fences, renewal, uncertain outcomes, and readiness classification
6. `crates/crab-write/src/journal.rs`: ref batch validation, namespace gate, prepared heads, marker commitment, and compaction
7. `crates/crab-write/src/generation/mod.rs`: catalog maintenance and read readiness
8. `crates/crab-read/src/dependency_proof.rs`: captured-snapshot Crab and LFS content proof
9. `crates/crab-git/src/incoming_pack/mod.rs`: untrusted pack and delta mechanics
10. `crates/crab-git/src/receive_plan/mod.rs`: exact ref and graph validation

Also inspect sibling protected-receive tests before moving shared code. A one-sided native fix needs proof that protected-view translation remains correct or an explicit follow-up boundary.
