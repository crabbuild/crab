# Organization package registries

Crab Server hosts one ecosystem per organization registry. Use a server
with [team sign-in](sign-in.md) and a canonical HTTPS origin. The package
routes are unavailable when managed billing is enabled.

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
when present.

## Manage access and deletion

Organization members can inspect registries and download files through
their browser session. Owners manage settings, browser uploads, tokens
and recovery. Public registries also allow anonymous protocol reads.
Private and internal registries require credentials for protocol reads.

Use separate expiring tokens for each automation. Read permits downloads,
write adds publication, and admin adds protocol deletes where supported.
Rotate by updating clients with a new token, checking a pull or publish,
then revoking the old token.

Deleting a version detaches its tags. Owners can use **Recently deleted**
for up to 30 days, even when the last live version disappeared. Restore
requires all referenced content to remain available. Reassign tags
explicitly after recovery. Review retention rules before restoring to
avoid another automatic deletion.

## Size and verify a deployment

The directory requests 12 records per page and reads at most eight registry
Cells concurrently per request. Opening activity loads usage for that
registry. Aggregation cost depends on its contents. Registry prefix filters
and cursor pages avoid walking earlier directory pages. Package substring
search can still scan names within the selected registry.

Each node admits up to 32 browser registry reads including waiters. They
wait up to two seconds for one of the eight shared application slots.
Writes fail immediately on saturation. File and OCI blob downloads share
the node's 12 bulk read slots and hold capacity through the final bytes.
HEAD requests skip payload reads.

Each node queues registry catalog reads in order.
Individual registries share 256 queues selected by the last byte of the
registry UUID. Each queue admits one metadata read at a time, so a large directory
doesn't require a separate allocation per registry. Two registries can
share a queue. Wait time counts against the Cell request deadline.
Bulk transfer time doesn't occupy a metadata slot.

| Action | Package payload budget before retries |
| --- | --- |
| Directory, token list, recovery list or activity | No payload operations or polling |
| Browser HEAD for a file | No payload operations |
| Whole blob download or single range | One GET for the requested bytes |
| New 1 MiB whole file | One conditional PUT, 1 MiB retained |
| New 64 MiB whole file with Xet off | Multipart initiation, eight 8 MiB part PUTs and completion, 64 MiB retained |
| Repeated upload of identical whole bytes | Same staging writes, then one best-effort DELETE of the redundant object |
| Xet download | Recipe and reconstruction reads for the requested content |

These budgets exclude Cell metadata, cold restores, and provider retries.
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

## Check the embedded UI

After [building the UI](../README.md#from-source) and installing Playwright
Chromium, run this from the repository root with Node.js and npm on PATH.

```sh
cargo test -p crab-server --locked --lib embedded_registry_browser_round_trip -- --ignored
```

Expect one passing test. The [browser scenario](../../../packages/ui/tests/qualification/package-registry.mjs)
uses a local identity provider and isolated storage. It checks creation and setup
for every ecosystem, OCI push and layer inspection, npm publish and install
with separate caches, Maven and Generic uploads and downloads, and Generic
deletion, recovery and token revocation.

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
