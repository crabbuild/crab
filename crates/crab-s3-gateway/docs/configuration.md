# Configure the gateway

[Back to crab-s3-gateway](../README.md)

## Explicit configuration and qualification

For multiple repositories, GCS/Azure backends, issued client keys, branch
protection, or tuned resource limits, use
[`deploy/gateway.example.toml`](../deploy/gateway.example.toml) and start the same
image with `--config /etc/crab/s3-gateway.toml`, mounting that file and its private
credential files. Explicit configuration serves only; initialize empty
repository prefixes separately with `--initialize`.

The [Compose qualification guide](../deploy/README.md) runs two gateway instances
against an isolated RustFS backend and covers multipart recovery, metrics,
retained evidence, workload tests, and safe teardown. Helm/EKS and ECS profiles
also use explicit configuration and keep their existing initialization and
credential ownership.

## Configuration

Start from [`deploy/gateway.example.toml`](../deploy/gateway.example.toml). A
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
through the CDN.

Complete eligible LFS downloads can populate the existing
bounded local cache. The gateway verifies the cached bytes before delivery.
Partial LFS requests keep their native version proof. Control
reads, writes and shared bucket-global reads use the native store.

Gateway
ranges and ETags come from the pinned repository object and its attributes.
Container builds include `provider-cdn` and enable only qualified scopes.
The `GIT_SHA` build argument records the source revision for qualification.
Follow the [CDN release guide](../../../crab/docs/guides/provider-qualification.md#cdn-release-evidence)
to verify a deployment against a live provider.

### Background maintenance

The gateway schedules Capsule checkpoint and physical pack maintenance after a
five-second quiet window, using the same verified shared implementation as
other Capsule owners. Foreground publication independently bounds the frontier
by transaction count and bytes, so continuous traffic does not depend on an idle
maintenance pass for admission.

Each batch advances the observed write epoch,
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
warm batches, avoiding a repeated full broad-directory tree in every pack.

REF_DELTA bases are immutable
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
