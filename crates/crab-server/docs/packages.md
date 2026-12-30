# Organization package registries

Crab Server hosts one ecosystem per organization registry. Use a server
with [team sign-in](sign-in.md) and a canonical HTTPS origin. The package
routes and organization Packages tab are unavailable with managed billing.
Keep paid tenants disabled until their storage, upload and egress costs can
be attributed and enforced.

## Publish and verify a release

1. As an organization owner, open **Packages → New registry**. Choose
   **Generic**, set the slug to `releases` and keep the registry private.
2. Open **Access Tokens** and issue a short-lived write token. Store the
   secret immediately. The token list only shows its metadata.
3. In a shell with `CRAB_PKG_TOKEN` set by your secret manager, set
   `CRAB_ORIGIN` to the server origin without a trailing slash and
   `CRAB_ORG` to the organization handle. From the directory containing
   `tool.tar.gz`, publish to a new version.

   ```sh
   url="$CRAB_ORIGIN/pkg/$CRAB_ORG/releases/generic/tool/1.0.0/tool.tar.gz"
   curl -fsS -H "Authorization: Bearer $CRAB_PKG_TOKEN" --upload-file tool.tar.gz "$url"
   ```

4. Open **Packages**, filter by the slug prefix `rel` and open `releases`.
   Inspect `tool` at `1.0.0`. Compare the file digest with the local SHA-256.
5. Switch the environment variable to a read token. Verify that the
   downloaded bytes match. A successful comparison prints nothing.

   ```sh
   curl -fsS -H "Authorization: Bearer $CRAB_PKG_TOKEN" "$url" | cmp tool.tar.gz -
   ```

## Choose a client

Open **CLI & CI Setup** on a registry for its endpoint and examples. Use
the package or image inspector for commands specific to a version.

| Ecosystem | Publish | Consume |
| --- | --- | --- |
| OCI | Docker, Helm, ORAS | Pull by tag or digest |
| npm | npm publish | Install from the registry |
| PyPI | Twine | pip or uv with the Simple index |
| Cargo | Cargo publish | Cargo sparse index |
| Maven | Maven deploy or browser | Maven or Gradle |
| NuGet | dotnet nuget push | NuGet V3 source |
| RubyGems | gem push | Bundler or gem install |
| Generic | HTTP PUT or browser | HTTP GET with optional byte range |

Browser uploads accept up to 64 MiB per file. Generic and Maven protocol
uploads accept up to 256 MiB per file. A file at an existing coordinate
cannot be replaced with different bytes. Check the published file before
retrying an interrupted upload. For HTTP 429 or 503, honor `Retry-After`
when present. Retrying an identical multi-file upload returns its original
publication ID and leaves newer tags in place. For immutable single-file
releases a retry can return a conflict. Compare the published digest before
treating that conflict as a success.

## Manage access and deletion

Organization members can inspect registries and download files through
their browser session. Owners manage settings, browser uploads, tokens
and recovery. Public registries also allow anonymous protocol reads.
Private and internal registries require credentials for protocol reads.

Use separate expiring tokens for each automation. Read permits downloads,
write adds publication, and admin adds protocol deletes where supported.
Rotate by updating clients with a new token, checking a pull or publish,
then revoking the old token. Keep the same publisher identity throughout a
resumable OCI upload. If it loses access, start a fresh upload.

The registry rechecks write tokens in the publication transaction after
staging. It rechecks personal grants or the browser session and owner role
immediately before dispatch. A change on the separate account or membership
authority after the check can still race the commit. Revocation does not interrupt an
already authorized download.

Deleting a version detaches its tags. Owners can use **Recently deleted**
for up to 30 days, even when the last live version disappeared. Restore
requires all referenced content to remain available. Reassign tags
explicitly after recovery. Retention protects a restored package version
for 24 hours. Tag it or change the policy during that time to keep it longer.
An explicit delete still takes effect immediately. A soft delete does not
free storage. Never delete shared Xet content to reclaim a package.

## Limit publishers and stored bytes

Use **Settings & Policy** as an organization owner. Each PATCH to
`/api/package-registries/{registry_id}` needs the current
`expected_policy_revision`. Omitted fields keep their values.

| Setting | Enforcement |
| --- | --- |
| `short_lived_writers: true` | Publishing, tag changes, yanks and protocol deletes require a registry token with the correct scope and an original lifetime of at most one hour. Browser uploads and personal tokens lose write access. |
| `publisher_teams` | Array of up to 100 distinct active team UUIDs in this organization. Restricts personal-token publishing to owners and effective members of those teams. Owners retain exclusive personal-token delete permission. |
| `quota_bytes` | Maximum committed payload size in bytes, up to 9,007,199,254,740,991. Zero disables the limit. Read `stored_bytes` for the current charge. |

**For CI**, enable short-lived writers, then issue a 15 or 45 minute write
token under **Access Tokens**. The token API accepts an absolute
`expires_at_ms` in Unix milliseconds. Use one identity for the entire upload.
Longer-lived registry tokens retain read access and regain their original
scope if the restriction is removed. Revoke unused tokens before relaxing
the policy. Owners can still manage credentials, restore versions and run
retention. Pause writes to block those content changes too.

**For team publishing**, configure `publisher_teams` through the API.
Read the saved IDs with an owner session at
`GET /api/package-registries/{registry_id}/publisher-teams`. A deleted team
grants no access. Send an empty array to allow all organization members
again. Test with a member's repo-scoped personal token before and after
removing team access. Pulls should continue and a new push should fail.
The team list does not restrict registry tokens. Short-lived writer mode
takes precedence over all personal-token grants.

**For capacity**, count every blob digest once per registry and every OCI
manifest body once per image and digest, including untagged content.
Retries, mounts and restores can reuse bytes at the limit. A new payload
that would exceed the limit fails with 403 after staging. Lowering a quota
keeps existing content. Activity shows live sizes, which can count a shared
layer in several images or omit deleted versions. Neither measure predicts
physical storage costs. Reserve separate space for upload parts, staging,
metadata, shared Xet content and provider versions.

## Reclaim interrupted OCI uploads

Upload sessions expire 24 hours after creation. New uploads and a daily
sweep close up to four expired sessions and detach at most 64 parts per
batch. Each active OCI registry gets one scheduled check per day, shared
across replicas. The worker takes up to ten batches per claim and reschedules
remaining work. It skips paused registries.

A committed close queues the exact part keys before deletion. A failed
DELETE or lost acknowledgment leaves those keys for retry. Missing objects
count as removed. Monitor `crab_registry_retention_failures_total` and check
storage permissions on failures. This covers parts recorded by the registry.
An object staged without a committed part record still needs reconciliation.

## Pause writes to a registry

1. As an organization owner, open **Settings & Policy**, select **Pause
   content writes** and save. The API equivalent is a PATCH to
   `/api/package-registries/{registry_id}` with `writes_paused: true` and
   the current `expected_policy_revision`. A stale revision returns 409.
2. Verify **Writes paused** after a reload. Pull a known digest and check its
   bytes. Native writes return 403 for a valid writer. The browser hides
   upload controls and its upload API rejects a known pause with 409.
   The pause also blocks tag moves, yanks, content deletes, restores and
   retention. Owners can still revoke tokens, change policy or retire the
   registry.
3. Keep the pause in place while draining in-flight writes. A commit ordered
   before the pause can succeed even if its response arrives later. A commit
   during the pause fails even if staging started earlier. Wait for old
   requests to finish before resuming, since the pause only applies while set.
4. Verify access changes and acknowledged versions on a peer. Clear the
   checkbox and save. Publish and read back a new version with a valid writer.

The pause persists across restarts. It covers one registry's content.
For a complete backup, follow the [full drain procedure](#upgrade-and-recover).
An older server cannot enforce the pause. Keep writers disconnected during
rollback until you verify the restored policy and grants.

## Size and verify a deployment

The directory requests 12 records per page and reads at most eight registry
Cells concurrently per request. Opening activity loads usage for that
registry. Package totals and recent activity use transactional counters and
indexes. OCI totals sum one row per image. Registry prefix filters
and cursor pages avoid walking earlier directory pages. Package substring
search can still scan all live versions to match historical display names.
Retention visits older candidates first. Histories with no eligible versions
can still require a full pass. RubyGems ranks releases across platform builds.

Each node admits up to 32 browser registry reads including waiters. They
wait up to two seconds for one of the eight shared application slots.
Browser writes fail immediately on saturation. A separate pool admits
64 native requests per router through authentication, upload and response
headers. Additional native requests receive 429 with a one-second retry hint. File and OCI blob downloads share
the node's 12 bulk read slots and hold capacity through the final bytes.
HEAD requests skip payload reads.

Each node queues registry catalog reads in order. Each active registry
has a separate queue for metadata reads. One read runs at a time per registry.
Waiting counts against the Cell request deadline. Bulk transfers and retry
delays release the queue. Registries still share node capacity.

| Action | Package payload budget before retries |
| --- | --- |
| Directory, token list, recovery list or activity | No payload operations or polling |
| Browser HEAD for a file | No payload operations |
| Whole blob download or single range | One GET for the requested bytes |
| New 1 MiB whole file | One conditional PUT, 1 MiB retained |
| New 64 MiB whole file with Xet off | Multipart initiation, eight 8 MiB part PUTs and completion, 64 MiB retained |
| Repeated upload of identical whole bytes | Same staging writes, then one best-effort DELETE of the redundant object |
| OCI upload cleanup | One DELETE per recorded part, no payload reads or LIST, up to 640 scheduled deletes per claim before retries |
| Xet download | Recipe and reconstruction reads for the requested content |

These budgets exclude Cell metadata, cold restores, authentication and provider
retries. Before dispatching a browser publication, the session recheck adds
up to three GETs per attempt for the session, marker and account records,
at most 256 KiB combined. Slow verification can take three attempts before
provider retries. This cost is independent of registry size.
A 1 MiB whole file and a 10 MiB whole file each need one GET. A 1 KiB
range requests 1 KiB from either. No HEAD, LIST, PUT or DELETE is required
for those payload reads. Downloads add no retained payload bytes.

Before rollout, repeat the publish and download with each deployed client.
Test a nonmember, a revoked token and a recovery after restart. Measure
cold and warm page latency, concurrent upload admission, memory, storage
requests and error rates at the expected tenant and version counts.

The [browser handler](../src/api/packages.rs) checks membership and resolves
a live file before calling the [streaming reader](../src/packages/protocols/mod.rs).
The [HTTP tests](../src/packages/protocols/tests.rs) include
`browser_download_requires_membership_and_streams_only_live_files` for
publication, range reads, denial, deletion and payload request accounting.

## Upgrade and recover

Follow the [coordinated replacement procedure](../deploy/operations.md#replace-a-version-or-restore-a-deployment).
Plan downtime. Mixed versions on the same root are unsupported. Registry
Cell operation 12 still accepts a unit request and returns the newest 200
tokens. Cursor pages use operation 14. Older nodes cannot answer the new
filters, pages or recovery queries. Operation 64 selects version retention or upload
cleanup. Operations 28 and 29 claim and acknowledge upload cleanup. Operation
65 reads publisher team IDs. Existing registries start with writes enabled,
no team restriction and no quota.

1. Stop publication, close public ingress, pause automation and drain every
   node including retention workers. Record the image, schema, credential
   key version, active upload IDs and last verified publication digests.
2. Capture the complete root and matching secret backup. Include registry
   routes, tokens, receipts, staged upload parts, manifests, whole blobs,
   Xet recipes and shared objects. Keep the previous image and chart.
3. Start the candidate on an isolated copy with cold caches. First access
   installs indexes and backfills [usage counters](../src/cells/package_registry/usage.sql)
   from versions, assets, manifests and edges in one transaction. Allow
   temporary disk space for sorting and measure the first open on the
   largest registry. Check active and revoked tokens, last-page cursors,
   tag targets, full and ranged bytes, and an interrupted publication.
4. Stop one owner and repeat through its peer. Restore the backup to a new
   empty root and repeat with the previous image. Require identical digests,
   grants and receipts through the cutoff before admitting writes.
5. If validation fails, keep ingress closed and restore the coordinated
   point. If writes resumed, stop again and reconcile all later publications
   and revocations before rollback. An older backup can revive revoked tokens.

Record the last accepted write missing after recovery and the time from
closing ingress to verified service. The isolated drill requires zero missing
acknowledged writes through the drained cutoff. Establish the permitted
recovery time and backup interval with the deployment owner.

## Monitor and qualify capacity

Enable the [Helm alert rules](../deploy/helm/crab-server/README.md#install-baseline-alert-rules).
The private metrics endpoint exposes only bounded status labels. Scope
queries by namespace and release. The following are initial alert thresholds.

| Signal | Investigate |
| --- | --- |
| `crab_registry_responses_total` | Five-minute 429, 503 and other 5xx share above 1% for five minutes, denominator at least 100 |
| `crab_registry_admission_wait_seconds` | Five-minute p95 above 250 ms for five minutes with at least 100 waits per window |
| `crab_registry_cell_retries_total` | More than ten metadata retries in five minutes, sustained for five minutes |
| `crab_registry_retention_failures_total` | Any failed sweep or individual claim in 15 minutes |

At expected peak and twice peak, measure cold and warm catalogs, concurrent
layers and small reads from unrelated organizations. Suggested staging
acceptance targets are p95 below 500 ms for a warm directory page, at least
80% of the isolated transfer throughput under mixed traffic, peak resident
memory below 80% of the container limit and fewer than 0.1% unexpected
failures. Require zero digest mismatches and unauthorized successes.
Check the payload budgets above and account separately for Cell traffic,
Xet reuse and provider retries. Record the offered load and results before
assigning a per-node capacity.

## Check the embedded UI and clients

The [Linux qualification job](../../../.github/workflows/architecture.yml)
installs the toolchain and records versions, digests and test results in
`crab-registry.log`. The client check needs the matching embedded UI,
Playwright Chromium, Node.js, npm, Cargo, Python with Twine and pip, a JDK,
Maven, Gradle, the .NET SDK, RubyGems, Bundler, Helm, ORAS and the
[OCI distribution-spec v1.1.1 runner](https://github.com/opencontainers/distribution-spec/tree/v1.1.1/conformance)
named `conformance.test` on PATH. Run from the repository root.

```sh
cargo test -p crab-server --locked --lib embedded_registry_browser_round_trip -- --ignored --nocapture
```

The [browser scenario](../../../packages/ui/tests/qualification/package-registry.mjs)
uses disposable loopback identities and real storage operations. Its
[client checks](../../../packages/ui/tests/qualification/package-clients.mjs)
use fresh homes and compare restored content. They exercise scoped and
unscoped npm installs, a locked `npm ci`, tag changes, deprecation and
`pip install --require-hashes`. The browser pauses and resumes writes. The separate Docker and
Buildx test needs a Linux daemon that can reach the listener on loopback.
Run the two RustFS tests only against a disposable local bucket with the
same environment as the Linux job.

```sh
cargo test -p crab-server --locked --lib live_docker_login_push_pull_end_to_end -- --ignored
cargo test -p crab-server --locked --lib rustfs_registry_ -- --ignored --test-threads=1 --nocapture
cargo test -p crab-server --locked --lib registry_handoff_and_isolated_backup -- --nocapture
```

The backup fixture copies a quiescent development metadata bucket and
payload store independently. The RustFS handoff uses two nodes on the same
build with bucket durability. It pauses writes before handoff, checks refusal
on the surviving node, resumes and replays a lost response. The backup drill
also checks the pause, short-lived writer policy, quota, charged bytes,
revocations, receipts, tags and payload bytes after restore.

The [RustFS meter](../../../crab/scripts/e2e/qualify_registry_storage.py)
accepts the compiled `crab-server` library test executable. It counts payload
traffic for two tenants publishing one 17 MiB Xet layer each, then serving
32 cold and 32 warm 64 KiB ranges at concurrency eight. The combined budget
is four PUTs, 144 GETs, eight HEADs, zero LISTs or DELETEs, 35 MiB sent and
10 MiB received. Attempts include retries. Linux also records peak test
process memory, including the source buffers used to verify each range.

On registry server changes, Linux CI runs the
[coordinated upgrade drill](../src/server/peer_e2e_tests/package_registry.rs)
against the pull request base and saves both executable digests and the
cutover times in `crab-registry.log`. To repeat it in the same disposable
RustFS environment, set `CRAB_HTTP_CELL_TEST_BINARY`
and `CRAB_HTTP_CELL_TEST_PREVIOUS_BINARY` to absolute paths to distinct
candidate and previous Crab Server executables. Run from the repository root.

```sh
AWS_ENDPOINT_URL_S3="$CRAB_HTTP_CELL_TEST_ENDPOINT" AWS_ALLOW_HTTP=true \
  AWS_VIRTUAL_HOSTED_STYLE_REQUEST=false \
  cargo test -p crab-server --locked --lib rustfs_coordinated_registry_upgrade_and_rollback -- --ignored --nocapture
```

The previous server publishes a file. The candidate publishes a second
version and revokes the writer. Both replicas must serve both versions and
reject the revoked writer before and after rollback. Each transition stops
the previous processes. Repeat with the exact release images and storage
configuration before rollout.

## Measure local concurrency

On Unix, run the following from the repository root after building the UI.

```sh
cargo test -p crab-server --locked --lib registry_concurrent_publishes_and_reads -- --ignored --nocapture
```

The test publishes 128 distinct 64 KiB files with four concurrent writers.
It then times 128 catalog reads and 384 downloads with 32 concurrent requests.
Expect p50, p95 and p99 timings, byte equality and exactly 384 payload GETs.
It uses loopback HTTP, real Cells and an in-memory object store. Measure your
deployment separately with the intended database and storage configuration.

The regular Cell test `deleted_versions_page_across_the_last_live_release`
reopens persistent storage and checks pagination across a restart.
