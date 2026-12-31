# Operate a native Cellar deployment

Use [CELLAR.md](../CELLAR.md) for runtime ownership and durability, and the
[Helm guide](helm/crab-server/README.md) for deployment configuration.
Release publication is disabled until the native provider, fault, restore,
scale, and upgrade matrix is qualified against an exact source and image.

## Know the state boundaries

The [single-container profile](README.md#run-one-container-with-your-aws-bucket)
persists its generated config, signing region and peer identity in
`/var/lib/crab/server` on its named volume. Preserve that directory during cache
cleanup and replacement; incomplete identity or a changed bucket binding fails
startup. Peer certificates have a ten-year lifetime and require explicit
rotation before expiry. Bucket durability keeps cloud storage authoritative.
Keep publication on host loopback, and allow 180 seconds for container stop so
the proxy and native server drain together. Managed `--config` deployments
bypass this bootstrap and retain their own identity and lifecycle configuration.

The configured storage root contains the repository catalog, identity state,
Git objects, shared xorbs/shards, and native `.crab/cellar/` objects. Protect the
complete root as one recovery unit. A different prefix creates another
deployment; it does not migrate application data.

Local staging and Cellar cache have separate owners. `local_disk_limit_bytes`
bounds Crab staging admission and Crab's copies of repository data. Put the Cellar cache on a filesystem with an
appropriate quota; the SDK does not share Crab's staging reservation budget.
Keep recovery files until the native node has completed shutdown.

## Recover a standalone Unix server after lease fencing

Kubernetes and other process managers should run `serve` directly. A process
that receives a Cellar `Fenced` outcome exits with status 75. It has lost
authority and cannot resume serving. The external process manager can
start a fresh generation after that exit.

Crab preserves a confirmed fence even if catalog loading, repository
verification or a worker fails first. A later drain timeout is logged
and the child still exits with status 75. A timeout, closed domain or
HTTP 503 alone cannot authorize a replacement. Check the old host for
outstanding sandboxes after an incomplete drain. A restart alone does
not prove that a job stopped or that its capacity can be released.

For a standalone Unix deployment without a process manager, use the
[supervisor](../src/cli/supervise.rs) with the existing server config.

```sh
crab-server --config server.toml supervise
```

The supervisor waits for the child to exit. After status 75 it sleeps
for 1, 2, 4, 8, 16 and 32 seconds on successive attempts. Each check waits
up to 30 seconds for the peer address's serving lease to expire. An
unreadable or current lease blocks replacement. A replacement always
performs normal Cellar startup, recovery and readiness checks. The parent
never deletes lease records or reuses a generation. Six unsuccessful
checks exhaust the budget. Repeated fences share the same budget until a
child runs for five minutes. Startup errors and other unexpected exits
stop the supervisor. Check storage health and peer address uniqueness
before restarting it.

Send SIGTERM or SIGINT to the supervisor to drain the serving child or
cancel a pending restart. Keep the config, storage root, peer identity
and data directory stable for the lifetime of the supervisor. Stop it
before changing them. Use the application readiness endpoint to decide
when to route requests. A live supervisor can be waiting for storage.

## Build one candidate

The Dockerfile serializes Rust compiler processes to avoid overlapping the
large Cellar and server compilation heaps. Registry and architecture-specific
target caches persist on the builder, with private mounts for concurrent
writers. A missing cache rebuilds the same locked source; it does not change
the release profile or runtime features. The final image copies the completed
binary out of the cache before packaging it with its embedded UI.

These cache mounts are local to the builder and are not included in Docker's
exported layer cache. A fresh CI runner still performs a cold compilation;
the image job allows three hours for that work. Size builder memory and swap
separately from the service's runtime resource limits.

## Run preflight checks

Before starting a deployment:

1. Verify workload identity can access only the configured storage root.
2. Keep the management listener private. Nodes require the same peer CA and a
   valid client/server certificate. Permit peer traffic and monitoring through
   the intended network policy.
3. Configure the same storage root, identity provider, public URL, and state key
   on every server. Register the exact sign-in and back-channel logout URLs.
   Service/storage readiness and `team-preflight` do not probe the external IdP;
   verify a normal sign-in separately before first enrollment or provider changes.
   Same-root restart can serve valid durable credentials during an IdP outage;
   new sign-ins and provider logout tokens still require fresh verification.
4. Check filesystem quota, staging capacity, descriptors, and memory against the
   deployment's resource limits.
5. Render the Helm chart and review the image digest, workload identity,
   listener addresses, network rules, secret mounts, and termination settings.

Run these commands with the deployment's config and ambient storage credentials:

```sh
crab-server --config /etc/crab/server.toml storage-probe
crab-server --config /etc/crab/server.toml cells capacity --json
crab-server --config /etc/crab/server.toml cells runtime
```

Create or adopt repositories through the catalog CLI. Initialization publishes
the empty repository Cell with bucket durability before marking it ready.
Serving verifies every ready repository's existing schema before opening the
public listener; missing application state is an error.

## Observe requests and capacity

The private mTLS listener exposes `/healthz`, `/readyz`, `/integrityz`,
`/capacity`, and `/metrics`. Readiness includes native admission, catalog health,
and repository Git read readiness.

```sh
crab-server --config /etc/crab/server.toml cells capacity --json --live
crab-server --config /etc/crab/server.toml cells metrics
crab-server --config /etc/crab/server.toml cells status --owner team --name project
```

Watch request errors and latency, transfer/admission rejections, catalog refresh
failures, staging pressure, and failed Git projection builds. Native samples include
`crab_cellar_pending_events`, `crab_cellar_retired_events_total`,
`crab_cellar_rss_bytes`, and `crab_cellar_open_file_descriptors`.

A mutation response can be lost after commitment. Retry the original submission
ID with the same payload to recover its decision. A new ID represents a new
mutation. Preserve request IDs and diagnostic logs when investigating uncertain
writes; keep credentials and raw identity tokens out of logs.

### Monitor Crab Agent

Scrape `/metrics` on each server. The following process-local series use
the `crab_agent_` prefix. No repository, actor, prompt or command labels
are exported. Counters reset on restart.

| Suffix | What to watch |
| --- | --- |
| `active_attempts`, `attempt_seconds` | Local claimed work and its duration, including cancelled attempts |
| `missed_wakes_total{reason}` | Local notifications lost to listener lag, full worker capacity, unavailable repository routing or failed admission |
| `retry_attempts_total` | Claims after an abandoned or failed attempt in the same turn, including explicit retries |
| `claim_delay_seconds` | Age of the last journal update at claim time, including waits for a lost lease |
| `first_decision_seconds` | Time after claim to the first new saved decision. Replay alone adds no sample |
| `model_seconds`, `checkpoint_seconds` | Gateway through checkpoint or interruption, and successful worker writes including history sealing |
| `tool_seconds`, `tool_output_bytes_total` | New tool observations through checkpoint and JSON bytes excluding captured files |
| `reserved_microusd_total`, `decision_microusd_total` | Maximum charge entering the gateway and cost of newly acknowledged decisions before settlement |
| `unconfirmed_calls_total` | Gateway calls that ended locally without an acknowledged decision, including cancellation |
| `unconfirmed_writes_total{operation}` | Publish attempts without a receipt or budget writes that need reconciliation. See the operation labels below. |

If claim delays rise, compare missed wakes on each peer. Check listener
backlog for `lagged`, active slots for `capacity`, catalog readiness for
`repository` and access, profile or claim conflicts for `admission`. A
queued session schedules another wake before local delivery. A retry can
replay saved decisions without another provider request. Correlate it
with `model_seconds_count` before estimating new calls.

The optional [Helm rules](helm/crab-server/README.md#install-baseline-alert-rules)
aggregate samples per namespace and release. They add no repository reads.

| Warning | Trigger | Response |
| --- | --- | --- |
| `CrabAgentWorkerPressure` | Every evaluation for five minutes finds a rise in `capacity` or `lagged` misses for the same reason over the preceding five minutes | Compare claim delays with available slots and listener backlog. An isolated miss can recover on the next wake. |
| `CrabAgentUnconfirmedModelCall` | A rise in `unconfirmed_calls_total` over 15 minutes, including interrupted requests | Compare the original session and repository debit with provider usage before retrying. The warning clears when the rise leaves the window, even if a debit remains unresolved. |
| `CrabAgentUnconfirmedPublication` | A rise over 15 minutes for `branch` or `draft` | Check [publication recovery](../CELLAR.md#restore-an-unconfirmed-publication) with the original approval. A receipt check cannot create a new effect. |
| `CrabAgentBudgetReconciliation` | A rise over 15 minutes for `reservation` or `settlement` | Check the active hold, saved decision and both repository and organization debits against provider usage. |

A publication attempt can lose its reply during the owner call or while
saving the receipt. Server errors and cancellation count even if the write
never committed. A client rejection, a known draft rejection and **Check
publication** do not increment the counter.

A `reservation` warning covers the interval from the first debit attempt
until gateway entry. An ordinary budget denial with a confirmed release of
any local hold raises no warning. A `settlement` warning follows a saved
model decision when the worker cannot confirm all applicable ledgers.
A later successful retry leaves the original observation in the counter.
Warnings count attempts, so use the durable records to identify work
still pending.

Abrupt process death can prevent the local counter from advancing. After a crash check
the [repository debit](../CELLAR.md#drain-the-agent-pilot), provider and
saved session status before authorizing further spend. The
maximum reservation normally exceeds the final charge. Subtracting these
counters cannot establish outstanding debt. Only the durable ledgers govern
admission. Check [drain status](../CELLAR.md#drain-the-agent-pilot) separately
for waiting sessions, publication and cleanup.

## Manage membership and sessions

Use **Settings → Members** or `repository set-members` to update
membership. Both publish the catalog revision and durable audit event. Servers
refresh the catalog periodically; already-admitted operations can finish under
their captured membership.

Operators can suspend sign-in, browser sessions, and their derived Git and LFS
credentials for a subject from this deployment's configured identity provider.
Run these through the private management listener on a current replica:

```sh
crab-server --config /etc/crab/server.toml accounts status --subject SUBJECT
crab-server --config /etc/crab/server.toml accounts suspend --subject SUBJECT --expected-revision 0
crab-server --config /etc/crab/server.toml accounts reactivate --subject SUBJECT --expected-revision 1
```

Use the revision returned by `status`. The numbers above are for a subject's
first suspension and reactivation. A conflict calls for reading current status
before retrying. After suspension, new requests using browser or Git credentials
fail across replicas. Reactivation requires a fresh sign-in. Repository and
organization membership are managed through their existing controls. Coordinate
replacement of all replicas before using account suspension.

Back-channel logout accepts signed, subject-scoped OIDC Logout Tokens. Test with
a dedicated identity: sign in twice, issue a Git token, deliver logout, and verify
that both browser sessions and the derived credential fail on their next request.
The identity-session index is mandatory. Sessions without a matching marker are
rejected; the server neither repairs old records nor scans the entire session
namespace during revocation.

Scope one-day expiration only to `preflight/` beneath
`.crab/http-server/v1/auth/`. Remove lifecycle expiration from `flows/`, `git-tokens/`,
`identity-sessions/` and `sessions/` before admitting credentials: these objects
retain source events and cleanup inventory until exact sink acknowledgement.
The explicit accounts audit preparation retires legacy in-flight login attempts;
start a fresh sign-in after upgrade. It preserves actual existing sessions. Users
and groups under `auth/scim/` and suspension records under
`.crab/http-server/v1/accounts/` are persistent.

If the bucket has a one-day rule for the whole `auth/` prefix, replace it
with the scoped rules before enabling or resuming SCIM. The previous policy
can still run for up to 24 hours on
[Google Cloud Storage](https://cloud.google.com/storage/docs/lifecycle).
For an existing SCIM deployment, verify that both user and group records are
present. If a directory was expired, verify a version-selected recovery in an
isolated root. After restoring an older root, reconcile account state and
group membership with the IdP and verify revoked credentials fail before
reopening public ingress.
Account and identity-session security events in AccountV3 and preparation state under
`auth/security-audit/` are persistent: exclude them from auth-prefix TTL rules.
Retain the Directory security-event rows and permanent receipts in full-root
backups. Source deltas may be cleared only after the same event ID and digest are
acknowledged; never purge account objects to clear a delivery backlog. Stop all
old writers, prepare Directory and AccountV3/session formats explicitly with
`cells prepare-security-audit` then `accounts prepare-security-audit` before reopening ingress,
and verify sink export plus credential denial before resuming ordinary operation.
The account upgrade preserves revision0 and independent holds without creating
historical events; already-written AccountV3, MarkerV2, static session2 and Git token3 are not
readable by old binaries. Preparation preserves valid tagged session pairs and
only the old parent’s authorizing Git inventory, without historical issue events.
Missing/mismatched/expired pairs remain denied. Strict serving reads never decode
legacy credentials. This explicit upgrade applies to native, container and
Kubernetes installations; bootstrap/health readiness alone is not preparation.
New human session/Git issuance and provider logout effects require completed
source preparation. `team-preflight` checks source and sink readiness, including
the issuer Snapshot when `auth.scim_token_file` is configured. Stop old
provisioning writers and run `provisioning prepare` for the format2 upgrade; a
never-written issuer needs no initialization. Keep public
ingress closed until these explicit private commands finish. Local-trust containers
have no human authentication to prepare; entrypoint does not migrate existing
authentication state automatically.

Logout replay records live separately under `.crab/http-server/v1/logout-replays/`;
retain incomplete and uncertain attempts for operator review. Terminal records
may be collected after signed expiry only when their source event is acknowledged
and their exact account receipt is cleared. Legacy incomplete deliveries remain
explicitly uncertain and cannot resume against later sign-ins. New deliveries
freeze their session-generation fence before mutation; completed or covered
replays never select a newer session generation. Provider logout leaves PAT/S3
account-revision policy unchanged.
For durable PAT/S3 features, run `accounts prepare-credentials` only after
account/session preparation, stopped old writers and full-root/external-key
backup. `accounts credential-status` reports readiness. Unknown/unindexed legacy
material and valid inventory overflow require explicit operator review; do not
clear evidence to force readiness. Credential authorities, material and account
indexes must also be excluded from expiry rules. Terminal primaries are permanent;
material/index cleanup follows exact source ACK. A key mismatch fails closed for
request-based operations; it never initializes a replacement request namespace.
Known credential-ID DELETE can still fence an existing format2 primary.

Keep the state key stable across replicas and process replacement. Rotate peer
certificates with valid overlap under the configured CA and verify mTLS before
withdrawing the previous certificate.

## Drain or restart a node

Normal termination uses native `Preserve` shutdown for restart at the same peer
address. Public handlers and background work drain before Cellar; the private
peer transport remains available until native shutdown finishes. The server
has a 110-second shutdown deadline and reports an incomplete drain as an error.
Cellar has 90 seconds within that deadline to complete a progressing handoff;
its 25-second no-progress bound still detects a stalled drain.
The chart retains its pre-stop routing delay and termination grace period.

A stopped node keeps its repositories until its 10-second lease expires. A node
that starts meanwhile waits for them before it serves. It exits with an error if
they are still unavailable after 30 seconds.

For permanent scale-down, keep a successor running and send an authenticated
mTLS request to the node's private management address:

```sh
curl --fail --cacert /run/secrets/crab-peer/ca.crt \
  --cert /run/secrets/crab-peer/tls.crt \
  --key /run/secrets/crab-peer/tls.key \
  --request POST https://NODE:8789/internal/cells/v1/scale-down
```

HTTP 202 acknowledges the handoff request. Verify process shutdown and a
successful repository read/write through a surviving node before removing its
storage. The last node uses normal termination, since handoff needs a successor.
Do not assume mixed-version rollback or cross-provider restore works without
qualification against the chosen SDK and provider.

## Replace a version or restore a deployment

Version replacement is coordinated and includes downtime. The
Helm Deployment uses `Recreate`; this orders pods within that Deployment. It does
not stop another release, a direct `crab://` writer or an external automation job
that can write the same storage root. Stop every writer before taking the
recovery point. Do not run mixed application/Cellar versions against that root.

1. Close public ingress (see [AWS maintenance rules](#show-maintenance-on-an-aws-application-load-balancer))
   and pause automation and direct-storage writers. Record
   the exact source, image/chart digests, Cellar version, storage root and schema
   preparation state. Keep private management available while draining.
2. Stop the existing servers normally and confirm successful shutdown. A handoff
   needs a live successor; the final node uses normal termination. An incomplete
   drain is a failed precondition for replacement, not a successful backup point.
3. Preserve the **complete** root in an independent recovery location. Include
   catalog/auth records, Git objects and refs, LFS payloads, shared xorbs/shards,
   Cellar/LTX objects and release assets. Preserve required metadata and tags.
   Check the source remained unchanged throughout capture. Keep the state key,
   IdP configuration and peer trust/key material in the operator's protected
   secret backup; an object-root copy does not contain those external secrets.
4. Deploy the verified replacement image and chart. Keep ingress closed while
   checking repository readiness, Directory status and the relevant organization
   and repository preparation commands for that version. Serving does not
   install or migrate feature tables implicitly.
5. Exercise authenticated browse, Git fetch/push and representative LFS/Xet
   transfers through the actual ingress. Check original submission recovery,
   public identities and permissions, metrics and alarms before reopening traffic.
6. If recovery is needed, stop the replacement writers first. Restore the whole
   selected recovery point into a clean root, restore its matching secrets and
   start with an empty local cache. Use only an image qualified for that state.
   Changing the image alone or running Helm `--atomic` does not revert durable
   state. Restoring a pre-upgrade point can discard later writes; choose and
   document that recovery policy before reopening traffic.

Measure the accepted data-loss window and recovery time on the selected provider
and workload. A second prefix in the same storage service is useful for fixture
proof, but is not an independent failure-domain backup. Online consistent backup,
zero-downtime version transitions and cross-provider restore require their own
qualified protocols; this procedure does not promise them.

The isolated process harness exercises SIGKILL, an object-store outage with
native lease-expiry fencing, complete-root SHA-256/metadata copy verification
and restoration into an empty cache. It selects bucket durability explicitly;
a mutation during the outage must not acknowledge success. After storage returns,
the exact uncertain submission must recover without duplication. This is a
single-process storage partition, not a peer/zone partition or cloud-provider proof.
Install its pinned tools
in a disposable virtual environment, then run:

```sh
python -m pip install -r server/tests/process-requirements.txt
python server/tests/qualify_cellar_process.py \
  --binary "$CARGO_TARGET_DIR/debug/crab-server" --recovery \
  --large-file-bytes 3221225472 \
  --artifacts "$CARGO_TARGET_DIR/native-recovery-proof"
```

This creates and destroys only its own local RustFS resources. The receipt
records actual copied bytes/objects, application/ref comparisons and elapsed
offline copy/restore time. It separately records termination-to-verified-read,
partition process-stop and application recovery times so large-file verification
is not mistaken for service recovery time. Those observations do not establish
an RTO/RPO until accepted against the declared workload and deployment objectives.
The receipt includes the compiled UI manifest hash, source/runtime build identity,
pinned RustFS image, harness hash and selected binary/image identity. All container
commands use the resolved image ID; changing a temporary tag cannot switch the
tested image between restarts. A binary changing during qualification fails the run.
It qualifies the tested image's recovery mechanics,
not compatibility with a different runtime or application version. Production
upgrade qualification must exercise the exact previous/candidate version pair.

For large LFS files on slow storage, align the client's inactivity timeout with
the server's existing 30-minute transfer/verification budget:

```sh
git config --local lfs.activitytimeout 1800
git -c lfs.activitytimeout=1800 clone https://YOUR_SERVER/git/OWNER/REPO.git
```

Git LFS normally allows only [30 seconds without socket activity](https://github.com/git-lfs/git-lfs/blob/main/docs/man/git-lfs-config.adoc).
Crab acknowledges an upload after verified object publication; that work can
continue after the client finishes sending bytes. A shorter client timeout can
start overlapping retries while the original publication still drains. The
qualification receipt records the selected client timeout.

### Show maintenance on an AWS Application Load Balancer

For step 1, [maintenance.py](maintenance.py) builds temporary HTTPS listener
rules for a single hostname. Check that priorities 1 and 2 are free and
precede the normal host rule. With the deployment directory on the Python
path, call `maintenance_rules(hostname)` and pass each result to
`elbv2.create_rule(ListenerArn=listener, **rule)` in order. Record each
returned rule ARN immediately, including on a partial install.

Both rules return HTTP 503 without contacting the servers. Browser GETs that
accept HTML get the [standalone page](maintenance.html), which retries the
same URL every 30 seconds. Other requests get plain text. Verify both
responses before stopping writers. If setup fails while the original
servers are healthy, remove the rules created by this attempt. During
recovery keep ingress closed until the replacement is ready. Remove the
recorded rules in reverse order and verify normal ingress.

Keep the page self-contained and within the
[ALB fixed-response limit](https://docs.aws.amazon.com/elasticloadbalancing/latest/APIReference/API_FixedResponseActionConfig.html)
of 1,024 characters. No server assets are available during replacement.

## Qualify changes

For local Kubernetes, use the disposable three-node Kind fixture. Install Kind
0.33.0, Helm 3.19.0, kubectl, Git LFS, OpenSSL and the pinned Python tools from
`tests/process-requirements.txt`. Build the Linux image with its source label,
or load the image artifact from `http-server-container.yml`. Keep VM disks and
artifacts on the workspace volume. Then run:

```sh
docker run --rm --user 0 --network none --read-only \
  --volume /tmp/crab-kubernetes-objectstore:/prepare \
  --entrypoint /usr/bin/chown crab-server:test 10001:10001 /prepare
kind create cluster --name crab-local \
  --kubeconfig "$CARGO_TARGET_DIR/kind-kubeconfig" \
  --config server/tests/kind.yaml \
  --image kindest/node:v1.37.0@sha256:a1ed56cfb0e7b93589bdf97c8cd566405a265939e3620fc4f5de89adff580ae5
kubectl --kubeconfig "$CARGO_TARGET_DIR/kind-kubeconfig" \
  taint node crab-local-control-plane node-role.kubernetes.io/control-plane:NoSchedule-
python server/tests/qualify_cellar_kubernetes.py \
  --kubeconfig "$CARGO_TARGET_DIR/kind-kubeconfig" --cluster crab-local \
  --image crab-server:test --source-revision "$(git rev-parse HEAD)" \
  --large-file-bytes 3221225472 \
  --artifacts "$CARGO_TARGET_DIR/kubernetes-proof"
kind delete cluster --name crab-local
```

The harness requires exactly the selected Kind nodes and checks their Docker
cluster labels before creating its own namespace. It runs the actual Helm chart
with an immutable image manifest, three native server pods and isolated RustFS.
Public listeners remain loopback-only and clients use port forwarding. Synthetic
storage credentials are injected only by the fixture renderer; production chart
workload-identity restrictions remain enforced. The receipt binds source, image
ID/manifest, platform, runtime and harness hash to actual cross-pod submission
replay, container SIGKILL, large-file clones/ranges and full-root restoration
into replacement pods with empty caches. CI consumes the process-qualified
image artifact and runs this drill with a 3 GiB file unless a size is selected.
Each initial/restored peer must report the same compiled runtime and UI identity.
The receipt also records the complete chart source hash and the observed
crash/restore intervals through a verified application read. Chart source identity
does not replace an OCI chart digest or exact previous/candidate upgrade evidence.

The default `bucket` profile also pauses this fixture's captured RustFS
container while all three pods run against that provider. Pass
`--durability fleet` to qualify follower durability and skip this outage phase.
The phase requires no successful acknowledgement
of its new immutable issue submission, native lease-expiry fencing in each old
container's logs, and an ordinary nonzero process exit before the 140-second
observation deadline. Signal exits (including 137/143), OOM, kubelet termination,
lost container identity or timeout fail the phase; the harness does not relabel those as native
supervision. It resumes the captured provider task in `finally`, then measures
kubelet restart and verifies exact submission replay, the earlier acknowledged
issue, Git refs, and the unchanged large-file clone/range workload. Failed phase
data stays in `storage-outage.json`. The deadline is an observation bound, not a
qualified recovery objective.

This is a whole-provider outage, not an owner-only storage partition or a held
native blocking-task process test. After all application Pods drain, the restore
phase captures its actual ConfigMap, state/peer Secrets, CA signing key and
fixture storage authentication alongside the object-root backup. The external
backup directory is mode0700 and its files mode0600; keep it private and never
upload it with public qualification artifacts. The harness deletes the original
ConfigMap/Secrets, recreates fresh-named resources from that capture, and changes
only the copied storage-root URL. Restored credential injection reads the backup,
not the original renderer environment. New resource/Pod identities, empty caches,
private mTLS readiness, submission replay and unchanged Git/LFS/range checks must
all pass. The CA signing key is preserved for recovery, not rotated in this drill.

This harness uses local authentication: OIDC registration, client secrets and
SCIM tokens are absent, so its mounted state key does not prove authenticated
session recovery. The result explicitly leaves OIDC/SCIM unexercised. Independent
IdP/registration recovery and a previous-to-candidate version upgrade remain open;
a baseline version needs its own matching archived chart.

All three local nodes share one machine and the zone labels are synthetic.
The object-store fixture uses its own namespaced directory in the Kind worker's
`/crab-objectstore` mount. Back the Docker host's
`/tmp/crab-kubernetes-objectstore` with adequate disk outside the node-staging
filesystem. Bulk staging on the same filesystem can delay object-store lease
updates and correctly fence a native node. The receipt records both filesystem
IDs so the tested layout is visible; it does not weaken lease fencing.
This qualifies local Kubernetes wiring and recovery, not independent failure
domains, production ingress/OIDC, NetworkPolicy enforcement, cloud workload
identity, other provider faults or TB/PB scale. The harness deletes only its own
namespace/registry; its caller owns cluster creation and removal.

Run the isolated native process smoke described in
[CELLAR.md](../CELLAR.md#verification). It exercises issue mutation/replay, Git
push, process restart, and persisted application state against RustFS. Native
peer tests cover mTLS and stale-owner handoff. Container CI binds its smoke
receipt to the checked-out source and image digest.

Production release still requires native multi-process crash and partition
proof, complete-root restore, provider identity and fault behavior, measured
scale/resource envelopes, and upgrade/rollback proof. Preserve raw evidence and
bind it to source, image, SDK version, provider, and configuration. A smoke
receipt alone cannot open the release publication gate.


## Retire a proved unpublished import offline

Follow the complete writer-drain and full-root backup procedure above before
using `repository inspect-import-recovery` or `repository
abandon-unpublished-import`. The candidate's delivered server binary contains
both commands; they use the same configured root and require no separate CLI
artifact or private HTTP mutation. Their bounded input/output contract is in
[Git imports](../docs/repository-apis.md#legacy-imports-and-offline-unpublished-retirement).

Keep a legacy pending Git root unupgraded until inspection. A successor root
whose predecessor/control history cannot be proved is unsupported; a copied
backup JSON manifest does not change that result. Never delete/reset a job,
staging object, root or reservation manually to release the name. Refusal keeps
all original evidence for a separately reviewed recovery.

Preserve the inspection, exact execution input/receipt, executable/source identity
and pre-operation backup. The mutation may initialize/renew/release canonical
coordination state; its only product authority is one catalog retirement CAS.
It preserves the original job/root/ref epoch/payload bytes. Keep compatible
readers only when restarting; older deny-unknown readers cannot consume a
nonempty retirement catalog. Tombstones and original job/data belong in the
same full-root retention and capacity accounting, without automatic expiry.
A physical restore to an earlier recovery point can discard later retirement
facts just as it can discard other later writes; record that RPO decision.

After restart, verify the original job reports terminal `abandoned`, cannot
resume or reclaim its UUID/prefix, and remains exportable in the browser. A
human then explicitly reviews/submits a new import; matching the old name does
not reuse its physical identity. This procedure does not promise online
cancellation of an arbitrary paused physical write or an old executable.

## Native tenant administration

Use the private management listener. The mTLS operator supplies the acting
Directory UUID. Restrict this listener to trusted operators who may act as
tenant administrators. The tenant audit records the selected actor.

1. Choose a new UUID. Run `tenants bootstrap --tenant UUID --input-file team.json`
   with `{"name":"Team","owner":{"issuer":"ISSUER","subject":"SUBJECT"}}`.
   Save the returned administrator UUID. For team sign-in use the exact issuer.
2. Register existing identities in Directory. Use
   `tenants set-account --tenant UUID --account ACCOUNT --input-file grant.json`
   with `{"actor":"ADMIN","expected_version":0,"active":true,"administrator":false}`.
   Use `tenants account --tenant UUID --actor ADMIN --account ACCOUNT` for the
   current version before changing a grant. Keep a second active administrator.
   Deactivation only affects this tenant. Reactivation starts a new incarnation.
3. Before attaching an organization, check that members have tenant grants.
   Run `tenants bind-organization --tenant UUID --organization ORG --actor ADMIN`.
   The actor must also own the organization. Binding is permanent. Organization
   and repository roles remain necessary after binding.
4. Inspect `tenants status --tenant UUID --actor ADMIN` and page
   `tenants audit --tenant UUID --actor ADMIN` using `--after`.
   To pause participation use `tenants set-availability --tenant UUID --input-file state.json`
   with `{"actor":"ADMIN","expected_revision":1,"enabled":false,"reason":"Maintenance"}`.
   Substitute the observed revision. Inspect status before restoring with a
   fresh revision and `enabled` set to true. Private administration remains available.

Qualify all replicas before binding production organizations. Current checks
cover organization HTTP access, catalog listing and creation, repository
membership including private fork parents, deletion and recovery, visibility,
transfers and import admission. Transfer acceptance checks both the accepting
user and the original requester's current enrollment. Public anonymous reads retain their
existing policy. Service credentials check tenant availability and retain their
separate repository permissions. Background jobs and other adapters require
separate qualification before relying on tenant isolation.

### Approve personal credentials

Bound organizations require approval in addition to existing credential and
repository permissions. Use `tenants set-approval --tenant UUID --input-file approval.json`
with the current tenant revision, target account and public credential identifier.

```json
{"actor":"ADMIN","account":"ACCOUNT","expected_revision":3,"credential":{"kind":"pat","id":"TOKEN_UUID"},"approved":true,"reason":"Release job"}
```

For S3 use `{"kind":"s3","access_key_id":"ACCESS_KEY_ID"}`. Never supply the
secret. To revoke, submit the same identifier with the current revision,
`approved` set to false and an audit reason. Inspect the tenant audit after
a lost reply. An approval does not issue credentials or override expiration,
revocation or repository policy. Reactivating a deactivated member requires
fresh approvals. These controls apply at tenant admission. Qualify each
transport before rollout.
