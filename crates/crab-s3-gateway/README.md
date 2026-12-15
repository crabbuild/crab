# Crab S3 gateway

`crab-s3-gateway` exposes configured [Crab](https://crab.build)
repositories through the S3 REST API. Applications keep using their existing
S3 operations and configure the gateway endpoint, region, and credentials.

```text
S3 client  ->  crab-s3-gateway  ->  Crab repository  ->  S3, GCS, or Azure
                  |                       |
             S3 auth and API        Git history and
             compatibility          Xet deduplication
```

Each logical S3 bucket maps to one configured Crab repository. An object key
selects a Git ref and a repository path:

```text
s3://<logical-repository>/<ref>/<path>
s3://analytics/main/tables/events.parquet
```

Reads can address branches, tags, or complete commit IDs. Writes publish a Git
commit immediately and are accepted only on writable branches.

## When to use it

Use the gateway when an application already speaks S3 but the data should live
in a versioned, deduplicated Crab repository. The gateway is designed for data
tools, SDKs, and services that need ordinary object operations, listings, byte
ranges, checksums, conditional writes, or multipart uploads.

The gateway is not an AWS control-plane emulator. It intentionally does not
create buckets, manage IAM or bucket policies, issue STS credentials, or expose
AWS bucket version IDs. Git history remains the version model. See the
[protocol contract](../../crab/docs/architecture/s3-gateway-contract.md) for
the exact supported and excluded surface.

## Run your own Docker container

Only three settings are required: an existing AWS S3 bucket,
`AWS_ACCESS_KEY_ID`, and `AWS_SECRET_ACCESS_KEY`. The AWS identity needs bucket
listing and object read/write/delete permissions. Temporary AWS credentials
also need `AWS_SESSION_TOKEN`.

From the repository root, build the image:

```sh
docker build -f crates/crab-s3-gateway/deploy/Dockerfile \
  --build-arg "GIT_SHA=$(git rev-parse HEAD)" \
  -t crab-s3-gateway:local .
```

With your AWS credentials already exported in your shell, start the container:

```sh
docker run -d --name crab-s3-gateway --restart unless-stopped \
  -p 127.0.0.1:8080:8080 \
  -v crab-s3-gateway-state:/var/lib/crab/gateway \
  -e AWS_BUCKET=your-existing-bucket \
  -e AWS_ACCESS_KEY_ID -e AWS_SECRET_ACCESS_KEY -e AWS_SESSION_TOKEN \
  crab-s3-gateway:local
```

The container discovers the AWS bucket region, generates separate gateway
client credentials, initializes an empty Crab v2 repository, and starts serving.
There is no TOML file, secret mount, ownership change, or separate initialization
command to prepare. Existing v2 data is reopened; incompatible or corrupt
repository data fails startup without being converted.

The defaults are:

| Setting | Value |
| --- | --- |
| S3 endpoint | `http://127.0.0.1:8080` |
| Client region | `us-east-1` (independent of the backend region) |
| Logical S3 bucket | `repository` |
| Default branch | `main` |
| Backing Crab repository | `crab://your-existing-bucket/repositories/default` |
| Local read cache | 2 GiB, disposable |
| Management listener | Container loopback only, port 8081 |

Retrieve the generated client environment into a private local file, then try
a signed upload and download:

```sh
umask 077
client_dir="$HOME/.config/crab-s3-gateway"
mkdir -p "$client_dir"
docker exec crab-s3-gateway cat /var/lib/crab/gateway/client.env > "$client_dir/client.env"

# Use a client subshell so your backend AWS credentials remain in the parent shell.
(
  . "$client_dir/client.env"
  aws --endpoint-url http://127.0.0.1:8080 \
    s3 cp ./example.parquet s3://repository/main/data/example.parquet
  aws --endpoint-url http://127.0.0.1:8080 \
    s3 cp s3://repository/main/data/example.parquet ./downloaded.parquet
)
```

Keep the generated client file private and outside source control. Keep the
named Docker volume when replacing or upgrading the container: it preserves
the gateway credentials and bucket binding. Repository contents and multipart
recovery state live in the backing bucket. A different backing bucket requires
a separate state volume.

Check backend readiness with:

```sh
docker exec crab-s3-gateway crab-s3-gateway \
  --config /etc/crab/s3-gateway.toml --readiness-check
```

`AWS_REGION` or `AWS_DEFAULT_REGION` can explicitly select a backend region,
including environments that cannot reach AWS's global region-discovery endpoint.
For S3-compatible storage, also pass `AWS_ENDPOINT_URL_S3`; its default signing
region is `us-east-1`. Plain HTTP test endpoints additionally require
`AWS_ALLOW_HTTP=true`. These are backend settings; clients still use the gateway
endpoint and generated credentials.

For remote access, terminate HTTPS at your ingress and publish only port 8080
to that private network. The management port must remain private.

## Explicit configuration and qualification

For multiple repositories, GCS/Azure backends, issued client keys, branch
protection, or tuned resource limits, use
[`deploy/gateway.example.toml`](deploy/gateway.example.toml) and start the same
image with `--config /etc/crab/s3-gateway.toml`, mounting that file and its private
credential files. Explicit configuration serves only; initialize empty
repository prefixes separately with `--initialize`.

The [Compose qualification guide](deploy/README.md) runs two gateway instances
against an isolated RustFS backend and covers multipart recovery, metrics,
retained evidence, workload tests, and safe teardown. Helm/EKS and ECS profiles
also use explicit configuration and keep their existing initialization and
credential ownership.

## Configure a client

Configure clients with four values:

- endpoint: the gateway's S3 listener
- region: the gateway's configured `region`
- access key and secret: a gateway credential, not backend cloud credentials
- addressing style: path-style, unless `endpoint_domain` and wildcard DNS/TLS
  are configured for virtual-hosted requests

For example, Boto3 needs no Crab-specific adapter:

```python
import boto3

s3 = boto3.client(
    "s3",
    endpoint_url="http://127.0.0.1:8080",
    region_name="us-east-1",  # Source the generated client.env before running this script.
)

s3.put_object(
    Bucket="repository",
    Key="main/data/example.json",
    Body=b'{"ready":true}\n',
    ContentType="application/json",
)

response = s3.get_object(
    Bucket="repository",
    Key="main/data/example.json",
    Range="bytes=0-14",
)
print(response["Body"].read())
```

Temporary SigV4 credentials also require the configured session token. The
gateway accepts SigV4 headers, presigned SigV4 queries, signed streaming
uploads, and legacy SigV2 headers and queries. It does not support SigV4a or
issue/refresh STS credentials.

## Namespace and Git behavior

One configured repository is one logical bucket. Its backing provider bucket
and prefix are never returned to clients.

The first key component selects a ref:

| Key | Meaning | Writable |
| --- | --- | --- |
| `main/path/file` | Branch `refs/heads/main` | Yes, unless protected |
| `feature%2Fdata/path/file` | Branch `refs/heads/feature/data` | Yes, unless protected |
| `refs%2Ftags%2Fv1/path/file` | Tag `refs/tags/v1` | No |
| `<40-hex-commit>/path/file` | Exact Git commit | No |

An empty listing prefix returns the authorized branch prefixes. Reads pin one
commit for a consistent view.

A verified capsule-protocol root is required for reads and writes. Missing or
corrupt Capsule authority fails closed; stored Crab pack-v1 repositories are not
served or converted. The explicit initializer accepts empty prefixes and
idempotently adopts an existing Capsule root.
Each native read rechecks the root and visible ref transactions before reusing
its validated immutable view. Stable reads avoid downloading capsule payloads
again; external ref updates remain visible without a freshness TTL.

S3 mutations of v2 repositories publish the generated Git pack, all four pack components,
and exact visibility delta as one immutable capsule before the independently
mutable ref-head CAS. Generated packs declare bounded cross-pack tree delta bases,
matching native Git publication; shared readers and checkpoints resolve those bases
from the pinned view. Planned multipart retries resolve the v2 plan receipt,
and idle maintenance compacts the capsule frontier through the shared verified
checkpoint path.

A busy ref checkpoints synchronously after the native 500-transaction roll-up
window, or when its physical run frontier reaches 1 GiB. The native writer
compacts runs within the unchanged 64-segment/512-transaction-per-run limits;
those segment counts are distinct from original transaction counts. Publication
charges the exact prepared frontier bytes and rejects a successor above the
2 GiB read budget before its ref CAS. Cold captures after restart or cache eviction
use the same checkpoint admission as warm branches.

### Mutation batching and publication

Each successful state-changing
PUT, COPY, single DELETE, or completed multipart upload owns one commit.

Compatible same-branch
requests wait up to 10 ms for a bounded batch of at most 32 requests or 32 MiB
of Git payload. Their conditions are evaluated in FIFO order, their commits form
one parent chain, and their Git objects share one pack and publication.
Independent append-only leaf updates may prepare collision-checked blob and
tree identities concurrently, bounded by available CPUs across the process.
Reuse requires the original blob buffer or the exact tree base and suffix;
FIFO conditions and edits remain serialized, and unused results expire with
the batch.
Cold preparation pins one repository view and gives each mutation its own
read-operation budget. An over-budget request returns `SlowDown` without spending
its neighbors' allowances; failed reads publish no commit. Locator close or
deadline failures after tree construction abort the batch before publication.

One ref worker may retain the global and repository GC-writer
fences for at most eight consecutive ordinary batches. Every batch still owns
its own ref lease, parent revalidation, pack, commit chain, and protocol-native
transaction; multipart completion releases the shared fences before its
isolated publication plan executes. The cap amortizes object-store fence
round trips without allowing a busy branch to exclude GC indefinitely.

### Generated packs

Trusted generated objects retain their bounded, already-owned decoded buffers
through canonical pack and sidecar preparation. Preparation reuses an identity
only while the original immutable buffer and length match; other inputs are
hashed without writing and rereading a decoded scratch copy. Untrusted
wire packs retain the shared quarantine spool and verification path.
The canonical writer uses fast zlib compression for trees to reduce growing
directory latency; blobs retain default compression and all output limits apply.
Immutable attribute uploads run concurrently with pack preparation. Publication
waits for both branches to succeed; failures drain both branches before releasing
the writer fences and scratch ownership.
Shutdown cancels admission and drains admitted mutation workers, their catalog
and readability maintenance, and attribute checkpoints before closing the read
runtime. Acknowledging a batch does not transfer its cleanup to runtime teardown.

Warm directories retain canonical encoded bytes and entry offsets. Path edits
copy unchanged byte ranges and encode only changed entries, while complete tree
identities remain collision checked and prepared pack checksums remain verified.
The encoded bytes and offsets count toward the existing warm-state memory limit.

Caller-proven predecessor relationships delta-compress
successive generated tree versions inside a batch. Across packs, warm state
retains a verified full-tree anchor by immutable Git object ID, so successive
batches do not extend the previous batch's delta chain. Each anchor's first
refresh happens after a stable 1-to-64-batch phase derived from its object ID,
so directories do not all re-encode their full anchors together; later refreshes
stay 64 batches apart. This bounds entries retransmitted since an increasingly
stale base while spreading refresh work across writes. Anchor bytes count toward
the warm-state budget. A cold process, a missing anchor, depth eight within a
batch, or a target that is already an ancestor of the proposed base emits a new
full base. The checksummed kind sidecar records
each external base so catalog and fallback readers select an acyclic physical
representation when the same Git object exists in more than one pack.

Pack offsets and entry CRCs are collected during that write, so preparation can emit standard
Git indexes without decoding every growing tree a second time; checksum,
inventory, locator, repack, GC-retention, fetch-materialization, and native-Git
tests guard compatibility.

Generated packs through 8 MiB use one idempotent exact
backend PUT; larger packs retain bounded, retryable multipart streaming. A
single larger request runs alone. Multipart completion also runs
alone so its durable exactly-once receipt cannot be coupled to another request.

Once drained, a gateway-owned worker retains the batch even if an originating
HTTP connection closes; one disconnected client cannot cancel peer mutations.
Ref/GC renewal failure cancels only the owning write worker. Later requests and
other queues remain usable after backend recovery; service shutdown still cancels
every worker.
Multi-delete retains one result and commit per successful entry; grouping never
makes the whole request atomic.

### Warm state and attribute checkpoints

A process-local, 128 MiB warm-state budget may
retain the exact-tip Git directories and S3 attribute manifest between batches.
The cached parent is revalidated while holding the object-store ref lease before
publishing a commit or returning a prepared no-op or precondition result. It is
discarded on a tip mismatch, restart, or memory-pressure
eviction; idle branch state remains reusable below the shared watermark.
After native checkpointing, an exact-tip control capture refreshes the cached
transaction position, transaction count, and physical frontier bytes. Logical directories and attributes
remain reusable; physical tree anchors and ancestry are discarded because
consolidation can change their pack representations.

Object storage remains the authority and a cold request reconstructs the same state from
immutable repository objects.

Unborn branches skip catalog access and recheck
absence under their ref lease before publication.

The first cold publication and every 64 subsequent publication batches mark a commit for one
bounded attribute-checkpoint slot per branch. Journal publication remains the
acknowledgement point; a bounded background scheduler receives the exact
committed in-memory manifest, coalesces newer work for the same ref, serializes
outside the async runtime, and uses conditional replacement plus ancestry checks
so an older worker cannot displace a newer checkpoint. It does not reread 64
deltas to prepare derived state.

Queued and serializing checkpoint manifests share a separate 128 MiB process
pool, charged using the maintained decoded-size estimate before copying. Each
job reserves at least 512 KiB, bounding even empty jobs to 256. Full copies and
retirement run outside the scheduler's queue lock. The blocking serializer owns
its charge until it drops the decoded manifest, including during cancellation.
Pool exhaustion skips this derived checkpoint and increments
`crab_s3_gateway_attribute_checkpoints_skipped_total`; committed attribute deltas
remain readable and the next normal checkpoint interval can try again. This pool
bounds estimated manifest retention, separately from warm state, compressed
checkpoint output, and total process RSS.

During one process lineage, the scheduler
carries the manifest's proven predecessor; when the branch slot still names that
predecessor, one ETag-guarded replacement also avoids replaying those deltas
during publication.

A competing writer or divergent Git history falls back to canonical ancestry validation. A missing,
delayed, failed, or superseded slot
falls back to the immutable delta chain.

Checkpoint markers remain optional in
the existing version-2 delta format. Checkpoint serialization uses a bounded
64 KiB buffer before compression to avoid per-field compressor work.
Eligible checkpoints are gzip encoded and
retain the existing 32 MiB stored-object bound; readers also accept earlier
plain JSON checkpoints.

If the manifest's maintained decoded-size estimate
exceeds 128 MiB, publication keeps the delta chain authoritative and
skips the checkpoint before cloning or serializing the manifest. Eligibility is
rechecked after each later batch, so deletion can make a checkpoint possible
again without adding repository-sized work to oversized writes. The optimization
cannot reject an otherwise valid mutation.

### Listing and catalog acceleration

When the delta ancestry proves that the branch began empty and every
commit came from the gateway, the checkpoint is also a complete sorted S3
namespace index. `ListObjects` binds it to the current durable ref and pages it
with only the newer per-commit deltas since the last successful checkpoint,
without opening SlateDB or walking Git trees.

A missing delta, legacy checkpoint,
or Git-authored ancestor keeps canonical Git tree listing, so the accelerator
cannot hide Git-written objects.
An exact-tip warm manifest that is already known to be partial selects Git
listing immediately, without replaying attribute history merely to rediscover
that the namespace index is incomplete.

The Capsule root, per-ref heads and authenticated pack inventories own read
coverage. The gateway does not maintain a v1 manifest or SlateDB object catalog.
Foreground writers checkpoint at the native roll-up window or physical-frontier
byte limit before appending; this applies to cold and warm writers alike.
After a five-second local quiet window, one background owner performs shared
root-pinned checkpoint and physical pack maintenance. New writes cancel only a
scheduled pass; an admitted pass drains before the next owner starts.

### Key validation

Keys must be valid UTF-8 paths that Git trees can represent without loss. The
gateway rejects ambiguous or unsafe components such as empty segments, `.`,
`..`, and `.git`. Empty trailing-slash PUT and DELETE requests are accepted as
virtual directory hints but are not stored as marker objects.

## S3 compatibility

The supported data-plane surface includes:

| Area | Operations and behavior |
| --- | --- |
| Bucket discovery | `ListBuckets`, `HeadBucket`, `GetBucketLocation`, `GetBucketVersioning` |
| Objects | `GetObject`, `HeadObject`, `PutObject`, `DeleteObject`, `CopyObject`, `GetObjectAttributes` |
| Listings | `ListObjects`, `ListObjectsV2`, delimiter and continuation semantics |
| Metadata | user metadata, standard content headers, tagging, ETags, modeled checksums |
| Conditions | read ETag/date conditions; atomic strong `If-Match` for writes, copies, and deletes; `If-None-Match: *` for object creation/replacement |
| Ranges | one open, closed, or suffix byte range; multipart part-number reads |
| Batch delete | `DeleteObjects`, including quiet mode and per-key results |
| Multipart | create, upload, upload-copy, list, abort, and complete with durable recovery |

Single PUTs and multipart parts may be as large as 5 GiB. Completed multipart
objects may be as large as 50 TB, subject to the backing provider's own object
and multipart limits. Checksums are validated before publication. Unsupported
modeled fields fail explicitly rather than being silently ignored.

Notable exclusions include bucket creation/deletion, ACLs, bucket policies,
AWS version IDs, browser POST policies, Select, object lock, retention,
replication, notifications, and server-side-encryption request headers. The
[protocol contract](../../crab/docs/architecture/s3-gateway-contract.md) is the
canonical compatibility reference; this README is only an overview.

## Large objects, range reads, and deduplication

Large uploads use bounded temporary spools and Crab's verified LFS path.
Each content spool owns one temporary file, avoiding per-upload directory
creation and recursive cleanup; scratch accounting follows the file's lifetime.
`git_blob_max_bytes` is configured per repository, defaults to 1 MiB, and
accepts values through 64 MiB. Objects at or below that limit remain ordinary
Git blobs; larger PUTs and copies use LFS. Literal upload bytes that parse as a
Crab or LFS pointer also use LFS, so downloading a pointer-text file returns its
original text rather than the referenced content. PUT, COPY, and multipart
completion share this representation rule.

Multipart completion does not
assemble objects above the configured limit into a second full-size local file;
it validates and replays durable parts directly into LFS. Configure the same
limit on every gateway instance serving a repository so writers use one
representation policy.

Objects already represented by Crab/Xet keep their deduplication. A byte-range
GET reconstructs only overlapping Xet chunks and streams the selected bytes
through bounded backpressure. It does not hydrate the complete logical file or
create response-sized scratch. Complete GETs retain whole-file verification.
Every Xet response withholds its final chunk until reconstruction reaches
successful EOF, including range responses. Multipart range copies use the same
verified stream directly into their upload spool, avoiding a second on-disk copy.

GET, HEAD, and listing share lazy attribute replay for each immutable commit.
A lookup stops at the newest delta that answers its path; other paths reuse
inspected changes and checkpoints. Blob-ID checks prevent a Git edit from
inheriting metadata for older content.

The process uses a required local read cache shared by its configured
repositories. Put the cache on a private, capacity-limited volume separate from
request scratch. Cache contents are disposable; Crab repository state remains
authoritative.

## Configuration

Start from [`deploy/gateway.example.toml`](deploy/gateway.example.toml). A
minimal configuration defines:

- separate S3 and private management listeners
- a region and per-process request budget
- an absolute cache directory and retention limit
- access keys mapped to Crab principals, with secrets read from protected files
- logical repositories, backing placements, member access, protected branches,
  the Git blob limit, and durable multipart limits

```toml
listen = "0.0.0.0:8080"
management_listen = "0.0.0.0:8081"
region = "us-east-1"
max_in_flight_requests = 32

[cache]
directory = "/var/lib/crab/cache-volume/cache"
max_bytes = 2147483648

[[credentials]]
access_key = "issued-access-key"
secret_key_file = "/run/secrets/crab-s3-secret"
principal = "service-account:analytics"

[[repositories]]
name = "analytics"
provider = "s3"
bucket = "physical-storage-bucket"
prefix = "repositories/analytics"
default_branch = "main"
protected_branches = ["release"]
git_blob_max_bytes = 1048576

[[repositories.members]]
principal = "service-account:analytics"
access = "write"
```

Backend access uses Crab's provider credential chain. For S3-compatible
backends, the shared storage layer recognizes `AWS_ENDPOINT_URL_S3`,
`AWS_ALLOW_HTTP`, and `AWS_VIRTUAL_HOSTED_STYLE_REQUEST`. These backend
credentials are independent of client-facing gateway credentials.

Secret files must be private to the process owner or effective group. Never put
secrets on the command line or in the TOML file. Set `endpoint_domain` only
when deployment DNS and TLS cover its wildcard hosts.

Every gateway instance serving the same repository must use an identical Git
blob limit and identical multipart session, byte-budget, and expiry settings.

### Provider CDN qualification

Build the gateway with `--features provider-cdn-qualification` to test an
operator-owned CDN binding. The physical origin must match the repository's
resolved native S3 bucket, GCS bucket, or Azure account and container. Use
`access = "public"` with an `export_origin` for a separate approved bucket
or container in the same cloud. Set `publication` with the absolute receipt
`path` and publisher-reported `sha256` to accelerate the listed objects.

```toml
[repositories.cdn]
origin = "s3://team-repos"
base_url = "https://downloads.example.com"
access = "private"
approval_sha256 = "<reviewed private-binding receipt SHA-256>"

[repositories.cdn.issuer]
endpoint = "https://auth.example.com/v1/credentials"
oidc_issuer = "https://login.example.com"
client_id = "crab-gateway"
token_cache_directory = "/var/lib/crab/gateway/issuer-tokens"
```

Use the gateway process's installed Crab Auth login for that deployment. The
issuer must authorize the exact full repository and pin the same private
approval digest. The gateway applies its own
client permissions before serving verified Git reads or full LFS downloads
through the CDN. Complete eligible LFS downloads can populate the existing
bounded local cache. The gateway verifies the cached bytes before delivery.
Partial LFS requests keep their native version proof. Control
reads, writes and shared bucket-global reads use the native store. Gateway
ranges and ETags come from the pinned repository object and its attributes.
Container builds include `provider-cdn` and enable only qualified scopes.
The `GIT_SHA` build argument records the source revision for qualification.
Follow the [CDN release guide](../../crab/docs/guides/provider-qualification.md#cdn-release-evidence)
to verify a deployment against a live provider.

### Background maintenance

The gateway schedules Capsule checkpoint and physical pack maintenance after a
five-second quiet window, using the same verified shared implementation as
other Capsule owners. Foreground publication independently bounds the frontier
by transaction count and bytes, so continuous traffic does not depend on an idle
maintenance pass for admission. Each batch advances the observed write epoch,
including batches sharing GC fences; a running owner schedules another pass
when later publications require it.

Maintenance failure does not change an acknowledged publication. Storage
recovery and broader repository maintenance remain explicit operator work;
normal serving never creates v1 metadata or repairs a missing Capsule root.

### Branch serialization and routing

One branch is one Git ref and therefore one serialized publication domain.
Additional replicas improve availability and scale independent repositories and
branches, but they cannot make concurrent writes to the same ref commit in
parallel.

Generated objects carry collision-checked identities with immutable owned bytes
from tree construction through batch deduplication and visibility evidence;
pack preparation independently verifies
the bytes before publication. Generated packs use bounded tree deltas across
warm batches, avoiding a repeated full broad-directory tree in every pack. REF_DELTA bases are immutable
Git object IDs retained by the repository object inventory; readers resolve them
across packs, repack preserves the complete object universe, and client fetch
materializes required bases. The depth-eight and cold-start full entries bound
both reconstruction and recovery cost.

Independent appends prepare verified tree bytes and entry offset indexes on the
bounded hash workers. The serial builder shares both results only for an exact
base and suffix match. Shared indexes remain fully charged to the warm-state budget.

Prefer load-balancer affinity on repository plus branch (the
bucket and first key component) so same-branch requests reach one process-local
batch;
the shared ref lease and CAS remain authoritative when affinity changes.

Preserve the signed Host, path, query, and headers when routing. Scale very high write
fanout across branches, then merge through ordinary Git policy.

## Initialize and run

Native Git must be available on `PATH` for capsule checkpoint and repack work.
The packaged image includes this runtime dependency.

Build from the repository root. Keep Cargo artifacts on the mounted workspace
volume:

```sh
CARGO_TARGET_DIR=/Volumes/Workspace/crabbuild-target/crab-s3-gateway \
  cargo build --release -p crab-s3-gateway --locked

/Volumes/Workspace/crabbuild-target/crab-s3-gateway/release/crab-s3-gateway \
  --config /etc/crab/s3-gateway.toml --initialize
/Volumes/Workspace/crabbuild-target/crab-s3-gateway/release/crab-s3-gateway \
  --config /etc/crab/s3-gateway.toml
```

`--initialize` creates native v2 capsule roots only for empty configured
prefixes, then exits. Existing v2 roots are adopted without changes. Nonempty
prefixes without a v2 root are rejected, including stored pack-v1 repositories. Normal serving never initializes, migrates, or converts storage.

SIGTERM and SIGINT trigger graceful connection draining.

## Health and observability

The management listener is intentionally separate and unauthenticated. Keep it
private.

| Endpoint or command | Purpose |
| --- | --- |
| `GET /livez` or `--healthcheck` | Process can accept requests |
| `GET /readyz` or `--readiness-check` | Every configured repository has a fresh, safe read view |
| `GET /metrics` | Prometheus request, admission, mutation-batch, multipart, backend, cache, and scratch metrics |

Readiness returns `503 Service Unavailable` with `Retry-After: 5` when any
repository cannot be served safely. Metric labels never contain repository
names, refs, keys, upload IDs, principals, access keys, or secrets.

Requests use bounded control, read, and transfer admission pools. A saturated
pool waits for bounded capacity, then returns S3 `SlowDown` with
`Retry-After: 1`. Standard S3 SDK retry policies handle this response; custom
clients should use exponential backoff with jitter. Scratch capacity is also
reserved before work begins so overload fails predictably instead of filling
the filesystem.

For write-efficiency diagnosis, compare
`crab_s3_gateway_mutation_batch_requests_total` and
`crab_s3_gateway_mutation_batch_commits_total` with
`crab_s3_gateway_mutation_batches_total`. The first ratio is requests drained
per local execution and the second is commits amortized over each durable pack.
Compare `crab_s3_gateway_mutation_fence_burst_batches_total` with
`crab_s3_gateway_mutation_fence_bursts_total` to see how many consecutive
ordinary batches amortize one GC-fence acquisition. The ratio is bounded by
eight; a value near one means traffic is too sparse to benefit.

`crab_s3_gateway_mutation_queue_wait_seconds` and
`crab_s3_gateway_mutation_batch_duration_seconds` separate collection/admission
delay from object-store publication latency. These metrics use no repository,
ref, key, principal, or credential labels.

Operational alerts, capacity guidance, credential rotation, maintenance,
backup/restore, upgrades, and rollback are documented in the
[operations runbook](deploy/operations.md).

## Deployment

The gateway runs standalone, or inside `crab-server` so that one process also
serves the browser, the APIs, and Git. Both use the same configuration file and
behave the same way; see
[Host the S3 gateway](../crab-server/docs/s3.md#host-the-s3-gateway).

Build the checked container from the repository root:

```sh
docker build -f crates/crab-s3-gateway/deploy/Dockerfile -t crab-s3-gateway .
```

Production deployments should terminate TLS at a trusted ingress, load
balancer, or service mesh. Expose the S3 listener only through that ingress and
the management listener only to the workload's probe network. Run the container
as its non-root user with a read-only root filesystem, a bounded scratch mount,
a separate bounded cache mount, and read-only credential files.

Deployment assets are available for:

- [Docker Compose](deploy/README.md)
- [Kubernetes and EKS](deploy/helm/crab-s3-gateway/README.md)
- [ECS Fargate](deploy/ecs/README.md)

Static validation of an artifact is not evidence of a live cloud deployment.
The deployment guides state their current qualification boundary.

## Development and qualification

Run focused crate checks from the repository root, with a target directory
dedicated to this checkout:

```sh
CARGO_TARGET_DIR=/Volumes/Workspace/crabbuild-target/crab-s3-gateway \
  cargo test -p crab-s3-gateway --locked
CARGO_TARGET_DIR=/Volumes/Workspace/crabbuild-target/crab-s3-gateway \
  cargo clippy -p crab-s3-gateway --all-targets --locked -- -D warnings
cargo fmt --check -p crab-s3-gateway
```

The packaged-image qualification exercises signed AWS CLI and Boto3 requests,
checksums, streaming uploads, multipart restart and multi-instance recovery,
large-object full and range reads, Xet deduplication, bounded listing, and
cleanup. The Boto3 client exercises all 23 supported operation names, including
bucket discovery, selective object attributes, V1/V2 listing pages, multipart
listing, part replacement through range copy, and abort visibility. The packaged
job also runs write/read fixtures through DuckDB, LanceDB, Spark S3A,
Arrow and dataframe libraries, table formats, alternative S3 clients, and the
Java and Go AWS SDKs.

The on-demand workflow can also run the time-window
degradation gate for fifteen, thirty, or sixty minutes. The accepted release
matrix and the distinction between checked-in, local, and live-cloud evidence
are defined in the protocol contract.

## Further reading

- [Protocol contract](../../crab/docs/architecture/s3-gateway-contract.md) —
  canonical S3 behavior and exclusions
- [Architecture and implementation record](../../crab/docs/architecture/crab-s3-gateway.md) —
  ownership, data flow, and phased qualification
- [Compose qualification](deploy/README.md) — local packaged-image smoke and
  retained evidence
- [Operations runbook](deploy/operations.md) — production alerts and procedures
- [Example configuration](deploy/gateway.example.toml) — complete annotated
  configuration
- [Boto3 qualification client](../../crab/scripts/e2e/s3_gateway_boto3.py) —
  executable official-SDK coverage
- [Ecosystem qualification client](../../crab/scripts/e2e/s3_gateway_ecosystem.py) —
  executable data-tool, table-format, CLI, and SDK interoperability coverage
- [Sustained-write qualification](../../crab/scripts/e2e/s3_gateway_workload.py) —
  signed concurrent writes with integrity and time-window degradation gates
